//! Background discovery of play-on targets.
//!
//! [`Discovery`] runs two independent browsers:
//!
//! - **SSDP** periodically multicasts `M-SEARCH` for UPnP media renderers and Sonos zone
//!   players, fetches each device description once and keeps targets alive while they keep
//!   answering.
//! - **mDNS** (DNS-SD) browses `_googlecast._tcp` (Chromecast, Google/Nest speakers, Cast
//!   groups) and `_xbmc-jsonrpc-h._tcp` (Kodi's HTTP JSON-RPC).
//!
//! Changes are published as [`DiscoveryEvent`]s; [`Discovery::targets`] returns the
//! current list. [`connect`] turns a [`Target`] into a [`Renderer`].

// Rust guideline compliant 2026-10-09

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use mdns_sd::{ResolvedService, ServiceDaemon, ServiceEvent};

use crate::chromecast::ChromecastRenderer;
use crate::description::{self, DeviceDescription};
use crate::error::Result;
use crate::kodi::{KodiCredentials, KodiRenderer};
use crate::renderer::{Renderer, RendererKind};
use crate::sonos::{SonosRenderer, SonosSpeaker};
use crate::ssdp::{self, ST_MEDIA_RENDERER, ST_ZONE_PLAYER, SsdpResponse};
use crate::upnp::UpnpRenderer;

/// DNS-SD service type of Google Cast receivers.
pub const MDNS_GOOGLECAST: &str = "_googlecast._tcp.local.";
/// DNS-SD service type of Kodi's JSON-RPC over HTTP.
pub const MDNS_KODI: &str = "_xbmc-jsonrpc-h._tcp.local.";

/// How long one SSDP search listens for answers.
const SSDP_WAIT: Duration = Duration::from_secs(3);
/// A UPnP target is dropped after missing this many searches in a row.
const MISSED_SEARCHES: u32 = 3;
/// Granularity at which the mDNS thread checks for shutdown.
const MDNS_POLL: Duration = Duration::from_millis(250);

/// How to reach a target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// A UPnP device (generic renderer or Sonos), with its parsed description.
    Upnp {
        /// The device description.
        description: Box<DeviceDescription>,
    },
    /// A Cast receiver's CASTV2 endpoint (TLS, usually port 8009).
    Chromecast {
        /// Socket address of the receiver.
        addr: SocketAddr,
    },
    /// A Kodi web server.
    Kodi {
        /// `http://host:port` of the web server.
        base_url: String,
    },
}

/// A discovered play-on target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Stable identifier (UPnP UDN, Cast device id, or Kodi instance name).
    pub id: String,
    /// The protocol family.
    pub kind: RendererKind,
    /// User-visible name.
    pub name: String,
    /// Device IP address.
    pub address: IpAddr,
    /// Manufacturer, when advertised.
    pub manufacturer: Option<String>,
    /// Model, when advertised.
    pub model: Option<String>,
    /// How to connect.
    pub endpoint: Endpoint,
}

/// A change in the set of discovered targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryEvent {
    /// A new target appeared.
    Found(Target),
    /// A known target changed (name, address, description).
    Updated(Target),
    /// A target disappeared.
    Lost {
        /// Id of the lost target.
        id: String,
    },
}

/// Discovery settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryConfig {
    /// Search for UPnP/DLNA renderers and Sonos speakers.
    pub ssdp: bool,
    /// Browse for Chromecast and Kodi.
    pub mdns: bool,
    /// Pause between SSDP searches.
    pub search_interval: Duration,
    /// Timeout for fetching device descriptions.
    pub http_timeout: Duration,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            ssdp: true,
            mdns: true,
            search_interval: Duration::from_secs(30),
            http_timeout: Duration::from_secs(5),
        }
    }
}

/// The set of known targets with optional expiry, producing change events.
#[derive(Debug, Default)]
pub struct Registry {
    entries: HashMap<String, (Target, Option<Instant>)>,
}

impl Registry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or refreshes `target`; returns `Found`/`Updated` when something changed.
    ///
    /// `expires` of `None` keeps the target until it is removed explicitly.
    pub fn upsert(&mut self, target: Target, expires: Option<Instant>) -> Option<DiscoveryEvent> {
        match self.entries.get_mut(&target.id) {
            Some((known, deadline)) => {
                *deadline = expires;
                if *known == target {
                    None
                } else {
                    known.clone_from(&target);
                    Some(DiscoveryEvent::Updated(target))
                }
            }
            None => {
                self.entries
                    .insert(target.id.clone(), (target.clone(), expires));
                Some(DiscoveryEvent::Found(target))
            }
        }
    }

    /// Removes a target; returns `Lost` when it was known.
    pub fn remove(&mut self, id: &str) -> Option<DiscoveryEvent> {
        self.entries
            .remove(id)
            .map(|_| DiscoveryEvent::Lost { id: id.to_owned() })
    }

    /// Removes every target whose expiry is before `now`.
    pub fn expire(&mut self, now: Instant) -> Vec<DiscoveryEvent> {
        let expired: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, (_, deadline))| deadline.is_some_and(|d| d <= now))
            .map(|(id, _)| id.clone())
            .collect();
        expired
            .into_iter()
            .filter_map(|id| self.remove(&id))
            .collect()
    }

    /// The known targets, sorted by name.
    #[must_use]
    pub fn targets(&self) -> Vec<Target> {
        let mut targets: Vec<Target> = self.entries.values().map(|(t, _)| t.clone()).collect();
        targets.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        targets
    }

    /// Looks up a target by id.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Target> {
        self.entries.get(id).map(|(t, _)| t)
    }
}

/// Builds a target from a UPnP description; `None` for devices that cannot play media.
#[must_use]
pub fn upnp_target(description: DeviceDescription) -> Option<Target> {
    let kind = if description.is_sonos() {
        RendererKind::Sonos
    } else if description.is_media_renderer() {
        RendererKind::Upnp
    } else {
        return None;
    };
    let address = description.address()?;
    let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_owned());
    Some(Target {
        id: description.uuid().to_owned(),
        kind,
        name: description.display_name().to_owned(),
        address,
        manufacturer: non_empty(&description.manufacturer),
        model: non_empty(&description.model_name),
        endpoint: Endpoint::Upnp {
            description: Box::new(description),
        },
    })
}

/// The readable instance name of a DNS-SD full name (`Living Room._googlecast._tcp.local.`).
fn instance_name(fullname: &str, service_type: &str) -> String {
    let instance = fullname
        .strip_suffix(service_type)
        .unwrap_or(fullname)
        .trim_end_matches('.');
    instance.replace("\\.", ".").replace("\\\\", "\\")
}

fn preferred_address(service: &ResolvedService) -> Option<IpAddr> {
    let mut addresses: Vec<IpAddr> = service
        .addresses
        .iter()
        .map(mdns_sd::ScopedIp::to_ip_addr)
        .collect();
    // IPv4 first: renderers fetch media from URLs we build, and v4 is what they all support.
    addresses.sort_by_key(|a| (a.is_ipv6(), *a));
    addresses.into_iter().next()
}

/// Builds a target from a resolved DNS-SD service; `None` for unknown types.
#[must_use]
pub fn mdns_target(service: &ResolvedService) -> Option<Target> {
    let address = preferred_address(service)?;
    if service.ty_domain == MDNS_GOOGLECAST {
        let id = service
            .get_property_val_str("id")
            .map_or_else(|| service.fullname.clone(), str::to_owned);
        let name = service.get_property_val_str("fn").map_or_else(
            || instance_name(&service.fullname, MDNS_GOOGLECAST),
            str::to_owned,
        );
        Some(Target {
            id: format!("cast:{id}"),
            kind: RendererKind::Chromecast,
            name,
            address,
            manufacturer: None,
            model: service.get_property_val_str("md").map(str::to_owned),
            endpoint: Endpoint::Chromecast {
                addr: SocketAddr::new(address, service.port),
            },
        })
    } else if service.ty_domain == MDNS_KODI {
        let name = instance_name(&service.fullname, MDNS_KODI);
        let base_url = match address {
            IpAddr::V4(v4) => format!("http://{v4}:{}", service.port),
            IpAddr::V6(v6) => format!("http://[{v6}]:{}", service.port),
        };
        Some(Target {
            id: format!("kodi:{}", service.fullname),
            kind: RendererKind::Kodi,
            name,
            address,
            manufacturer: Some("Kodi".to_owned()),
            model: None,
            endpoint: Endpoint::Kodi { base_url },
        })
    } else {
        None
    }
}

#[derive(Debug)]
struct Shared {
    registry: Mutex<Registry>,
    sender: Sender<DiscoveryEvent>,
    stop: AtomicBool,
}

impl Shared {
    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn publish(&self, event: Option<DiscoveryEvent>) {
        if let Some(event) = event {
            // The receiver lives in `Discovery`, so sending only fails during shutdown.
            let _ = self.sender.try_send(event);
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// Runs SSDP and mDNS discovery in the background.
pub struct Discovery {
    shared: Arc<Shared>,
    events: Receiver<DiscoveryEvent>,
    ssdp: Option<JoinHandle<()>>,
    mdns: Option<ServiceDaemon>,
}

impl std::fmt::Debug for Discovery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discovery")
            .field("targets", &self.shared.registry().targets().len())
            .field("ssdp", &self.ssdp.is_some())
            .field("mdns", &self.mdns.is_some())
            .finish_non_exhaustive()
    }
}

impl Discovery {
    /// Starts the browsers enabled in `config`.
    ///
    /// # Errors
    ///
    /// Returns an error when a thread cannot be spawned or the mDNS daemon cannot start.
    pub fn start(config: DiscoveryConfig) -> Result<Self> {
        let (sender, events) = async_channel::unbounded();
        let shared = Arc::new(Shared {
            registry: Mutex::new(Registry::new()),
            sender,
            stop: AtomicBool::new(false),
        });
        let mdns = if config.mdns {
            Some(start_mdns(&shared)?)
        } else {
            None
        };
        let ssdp = if config.ssdp {
            let ssdp_shared = Arc::clone(&shared);
            Some(
                thread::Builder::new()
                    .name("cast-ssdp".to_owned())
                    .spawn(move || ssdp_loop(&ssdp_shared, &config))?,
            )
        } else {
            None
        };
        Ok(Self {
            shared,
            events,
            ssdp,
            mdns,
        })
    }

    /// The event stream; clone it to consume events elsewhere.
    #[must_use]
    pub fn events(&self) -> &Receiver<DiscoveryEvent> {
        &self.events
    }

    /// The currently known targets, sorted by name.
    #[must_use]
    pub fn targets(&self) -> Vec<Target> {
        self.shared.registry().targets()
    }

    /// Looks up a known target by id.
    #[must_use]
    pub fn target(&self, id: &str) -> Option<Target> {
        self.shared.registry().get(id).cloned()
    }

    /// Triggers an immediate SSDP search (mDNS updates continuously).
    pub fn refresh(&self) {
        if let Some(ssdp) = &self.ssdp {
            ssdp.thread().unpark();
        }
    }
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(daemon) = &self.mdns {
            let _ = daemon.shutdown();
        }
        // The SSDP thread is not joined: it may be inside a search or a description fetch.
        self.refresh();
    }
}

fn ssdp_loop(shared: &Shared, config: &DiscoveryConfig) {
    let mut cache: HashMap<String, DeviceDescription> = HashMap::new();
    let lifetime = config
        .search_interval
        .saturating_add(SSDP_WAIT)
        .saturating_mul(MISSED_SEARCHES);
    while !shared.stopped() {
        if let Ok(responses) = ssdp::search(&[ST_MEDIA_RENDERER, ST_ZONE_PLAYER], SSDP_WAIT) {
            handle_ssdp_round(shared, config, &mut cache, &responses, lifetime);
        }
        let expired = shared.registry().expire(Instant::now());
        for event in expired {
            shared.publish(Some(event));
        }
        if shared.stopped() {
            return;
        }
        thread::park_timeout(config.search_interval);
    }
}

fn handle_ssdp_round(
    shared: &Shared,
    config: &DiscoveryConfig,
    cache: &mut HashMap<String, DeviceDescription>,
    responses: &[SsdpResponse],
    lifetime: Duration,
) {
    let mut seen = HashSet::new();
    let mut descriptions = Vec::new();
    for response in responses {
        if response.location.is_empty() || !seen.insert(response.location.clone()) {
            continue;
        }
        let description = match cache.get(&response.location) {
            Some(d) => d.clone(),
            None => match description::fetch(&response.location, config.http_timeout) {
                Ok(d) => {
                    cache.insert(response.location.clone(), d.clone());
                    d
                }
                Err(_) => continue,
            },
        };
        let max_age = response
            .max_age
            .unwrap_or(lifetime)
            .min(lifetime)
            .max(config.search_interval);
        descriptions.push((description, max_age));
    }
    // Sonos satellites and subwoofers answer too but cannot be controlled on their own.
    let hidden = sonos_hidden_members(descriptions.iter().map(|(d, _)| d), config.http_timeout);
    let now = Instant::now();
    for (description, max_age) in descriptions {
        if hidden.contains(description.uuid()) {
            if let Some(event) = shared.registry().remove(description.uuid()) {
                shared.publish(Some(event));
            }
            continue;
        }
        if let Some(target) = upnp_target(description) {
            let event = shared.registry().upsert(target, Some(now + max_age));
            shared.publish(event);
        }
    }
}

fn sonos_hidden_members<'a>(
    descriptions: impl Iterator<Item = &'a DeviceDescription>,
    timeout: Duration,
) -> HashSet<String> {
    for description in descriptions.filter(|d| d.is_sonos()) {
        let groups =
            SonosSpeaker::new(description, timeout).and_then(|speaker| speaker.zone_groups());
        if let Ok(groups) = groups {
            return groups
                .iter()
                .flat_map(|g| g.members.iter())
                .filter(|m| m.invisible)
                .map(|m| m.uuid.clone())
                .collect();
        }
    }
    HashSet::new()
}

fn start_mdns(shared: &Arc<Shared>) -> Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()
        .map_err(|e| crate::error::Error::protocol(format!("mDNS daemon: {e}")))?;
    let mut receivers = Vec::new();
    for service_type in [MDNS_GOOGLECAST, MDNS_KODI] {
        let receiver = daemon.browse(service_type).map_err(|e| {
            crate::error::Error::protocol(format!("mDNS browse {service_type}: {e}"))
        })?;
        receivers.push(receiver);
    }
    let mdns_shared = Arc::clone(shared);
    thread::Builder::new()
        .name("cast-mdns".to_owned())
        .spawn(move || {
            // DNS-SD full name -> target id, to resolve removals.
            let mut ids: HashMap<String, String> = HashMap::new();
            while !mdns_shared.stopped() {
                let mut idle = true;
                for receiver in &receivers {
                    while let Ok(event) = receiver.try_recv() {
                        idle = false;
                        handle_mdns_event(&mdns_shared, &mut ids, event);
                    }
                }
                if idle {
                    thread::sleep(MDNS_POLL);
                }
            }
        })?;
    Ok(daemon)
}

fn handle_mdns_event(shared: &Shared, ids: &mut HashMap<String, String>, event: ServiceEvent) {
    match event {
        ServiceEvent::ServiceResolved(service) => {
            if let Some(target) = mdns_target(&service) {
                ids.insert(service.fullname.clone(), target.id.clone());
                let event = shared.registry().upsert(target, None);
                shared.publish(event);
            }
        }
        ServiceEvent::ServiceRemoved(_, fullname) => {
            if let Some(id) = ids.remove(&fullname) {
                let event = shared.registry().remove(&id);
                shared.publish(event);
            }
        }
        _ => {}
    }
}

/// Options for [`connect`].
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Network timeout for every request.
    pub timeout: Duration,
    /// Credentials for Kodi's web server, when it requires authentication.
    pub kodi_credentials: Option<KodiCredentials>,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            kodi_credentials: None,
        }
    }
}

/// Connects to a discovered target.
///
/// UPnP and Sonos targets query their services, Chromecast opens the TLS channel; Kodi
/// makes no request until the first command.
///
/// # Errors
///
/// Returns an error when the device cannot be reached or lacks required services.
pub fn connect(target: &Target, options: &ConnectOptions) -> Result<Arc<dyn Renderer>> {
    Ok(match &target.endpoint {
        Endpoint::Upnp { description } if target.kind == RendererKind::Sonos => {
            Arc::new(SonosRenderer::new(description, options.timeout)?)
        }
        Endpoint::Upnp { description } => {
            Arc::new(UpnpRenderer::new(description, options.timeout)?)
        }
        Endpoint::Chromecast { addr } => Arc::new(ChromecastRenderer::connect(
            *addr,
            &target.id,
            &target.name,
            options.timeout,
        )?),
        Endpoint::Kodi { base_url } => Arc::new(KodiRenderer::new(
            base_url,
            &target.id,
            &target.name,
            options.kodi_credentials.as_ref(),
            options.timeout,
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_names_unescape() {
        assert_eq!(
            instance_name("Living Room._googlecast._tcp.local.", MDNS_GOOGLECAST),
            "Living Room"
        );
        assert_eq!(
            instance_name("Kodi\\.TV._xbmc-jsonrpc-h._tcp.local.", MDNS_KODI),
            "Kodi.TV"
        );
    }
}
