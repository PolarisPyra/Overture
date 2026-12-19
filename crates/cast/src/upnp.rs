//! UPnP AV / DLNA renderer control: AVTransport, RenderingControl, ConnectionManager.
//!
//! [`UpnpRenderer`] implements [`Renderer`] on top of the three standard services. Gapless
//! playback uses `SetNextAVTransportURI` when the device's AVTransport SCPD lists it.
//! Status is obtained by polling `GetTransportInfo`, `GetPositionInfo` and `GetVolume`.

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::description::{
    AV_TRANSPORT, CONNECTION_MANAGER, DeviceDescription, RENDERING_CONTROL, Service,
    scpd_has_action,
};
use crate::didl::{
    ProtocolInfo, didl_lite, format_time, parse_protocol_info_list, parse_time, protocol_info,
};
use crate::error::{Error, Result};
use crate::http::Http;
use crate::renderer::{
    Capabilities, CastMedia, CastStatus, PlaybackState, Renderer, RendererKind, volume_percent,
};
use crate::soap;

/// How long `load` waits for the transport to leave `TRANSITIONING` before seeking.
const SEEK_SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// A UPnP service endpoint able to invoke actions.
#[derive(Debug, Clone)]
pub struct ServiceClient {
    http: Http,
    control_url: String,
    service_type: String,
}

impl ServiceClient {
    /// Creates a client for `service` using requests that time out after `timeout`.
    #[must_use]
    pub fn new(service: &Service, timeout: Duration) -> Self {
        Self::from_parts(
            Http::new(timeout),
            &service.control_url,
            &service.service_type,
        )
    }

    pub(crate) fn from_parts(http: Http, control_url: &str, service_type: &str) -> Self {
        Self {
            http,
            control_url: control_url.to_owned(),
            service_type: service_type.to_owned(),
        }
    }

    /// Invokes `action` with `args` and returns its out arguments.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn call(&self, action: &str, args: &[(&str, &str)]) -> Result<HashMap<String, String>> {
        soap::call(
            &self.http,
            &self.control_url,
            &self.service_type,
            action,
            args,
        )
    }
}

/// `GetTransportInfo` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportInfo {
    /// `CurrentTransportState`, e.g. `PLAYING`.
    pub state: String,
    /// `CurrentTransportStatus`, e.g. `OK` or `ERROR_OCCURRED`.
    pub status: String,
}

impl TransportInfo {
    /// Maps the UPnP transport state onto [`PlaybackState`].
    #[must_use]
    pub fn playback_state(&self) -> PlaybackState {
        match self.state.as_str() {
            "PLAYING" => PlaybackState::Playing,
            "PAUSED_PLAYBACK" | "PAUSED_RECORDING" => PlaybackState::Paused,
            "TRANSITIONING" => PlaybackState::Buffering,
            _ => PlaybackState::Stopped,
        }
    }
}

/// `GetPositionInfo` result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PositionInfo {
    /// Track number within the current URI (queue index on Sonos, 1-based).
    pub track: u32,
    /// Track duration, when reported.
    pub duration: Option<Duration>,
    /// Position within the track, when reported.
    pub rel_time: Option<Duration>,
    /// URI of the current track.
    pub uri: Option<String>,
    /// DIDL-Lite metadata of the current track.
    pub metadata: Option<String>,
}

/// Builds the in arguments of `SetAVTransportURI` (and `SetNextAVTransportURI` with `next`).
#[must_use]
pub fn set_uri_args<'a>(uri: &'a str, metadata: &'a str, next: bool) -> [(&'a str, &'a str); 3] {
    if next {
        [
            ("InstanceID", "0"),
            ("NextURI", uri),
            ("NextURIMetaData", metadata),
        ]
    } else {
        [
            ("InstanceID", "0"),
            ("CurrentURI", uri),
            ("CurrentURIMetaData", metadata),
        ]
    }
}

/// Parses `GetTransportInfo` out arguments.
#[must_use]
pub fn parse_transport_info(out: &HashMap<String, String>) -> TransportInfo {
    TransportInfo {
        state: out
            .get("CurrentTransportState")
            .cloned()
            .unwrap_or_default(),
        status: out
            .get("CurrentTransportStatus")
            .cloned()
            .unwrap_or_default(),
    }
}

/// Parses `GetPositionInfo` out arguments.
#[must_use]
pub fn parse_position_info(out: &HashMap<String, String>) -> PositionInfo {
    let present = |key: &str| {
        out.get(key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty() && *v != "NOT_IMPLEMENTED")
            .map(str::to_owned)
    };
    PositionInfo {
        track: out
            .get("Track")
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0),
        duration: present("TrackDuration")
            .and_then(|d| parse_time(&d))
            .filter(|d| !d.is_zero()),
        rel_time: present("RelTime").and_then(|t| parse_time(&t)),
        uri: present("TrackURI"),
        metadata: present("TrackMetaData"),
    }
}

/// The AVTransport service of a renderer.
#[derive(Debug, Clone)]
pub struct AvTransport {
    client: ServiceClient,
}

impl AvTransport {
    /// Wraps a service client for AVTransport.
    #[must_use]
    pub fn new(client: ServiceClient) -> Self {
        Self { client }
    }

    /// The underlying service client, for vendor-specific actions.
    #[must_use]
    pub fn client(&self) -> &ServiceClient {
        &self.client
    }

    /// Sets the current URI with DIDL-Lite metadata.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn set_uri(&self, uri: &str, metadata: &str) -> Result<()> {
        self.client
            .call("SetAVTransportURI", &set_uri_args(uri, metadata, false))
            .map(drop)
    }

    /// Sets the URI to play after the current one (gapless).
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn set_next_uri(&self, uri: &str, metadata: &str) -> Result<()> {
        self.client
            .call("SetNextAVTransportURI", &set_uri_args(uri, metadata, true))
            .map(drop)
    }

    /// Starts playback at normal speed.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn play(&self) -> Result<()> {
        self.client
            .call("Play", &[("InstanceID", "0"), ("Speed", "1")])
            .map(drop)
    }

    /// Pauses playback.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn pause(&self) -> Result<()> {
        self.client.call("Pause", &[("InstanceID", "0")]).map(drop)
    }

    /// Stops playback.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn stop(&self) -> Result<()> {
        self.client.call("Stop", &[("InstanceID", "0")]).map(drop)
    }

    /// Seeks to a position (`REL_TIME` unit).
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn seek(&self, position: Duration) -> Result<()> {
        let target = format_time(position);
        self.client
            .call(
                "Seek",
                &[
                    ("InstanceID", "0"),
                    ("Unit", "REL_TIME"),
                    ("Target", &target),
                ],
            )
            .map(drop)
    }

    /// Jumps to track `number` (1-based, `TRACK_NR` unit) of a multi-track URI.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn seek_track(&self, number: u32) -> Result<()> {
        let target = number.to_string();
        self.client
            .call(
                "Seek",
                &[
                    ("InstanceID", "0"),
                    ("Unit", "TRACK_NR"),
                    ("Target", &target),
                ],
            )
            .map(drop)
    }

    /// Queries the transport state.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn transport_info(&self) -> Result<TransportInfo> {
        Ok(parse_transport_info(
            &self
                .client
                .call("GetTransportInfo", &[("InstanceID", "0")])?,
        ))
    }

    /// Queries the current track and position.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn position_info(&self) -> Result<PositionInfo> {
        Ok(parse_position_info(
            &self
                .client
                .call("GetPositionInfo", &[("InstanceID", "0")])?,
        ))
    }
}

/// The RenderingControl service of a renderer (master channel).
#[derive(Debug, Clone)]
pub struct RenderingControl {
    client: ServiceClient,
}

impl RenderingControl {
    /// Wraps a service client for RenderingControl.
    #[must_use]
    pub fn new(client: ServiceClient) -> Self {
        Self { client }
    }

    /// Reads the master volume (`0..=100`).
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures, SOAP faults and non-numeric answers.
    pub fn volume(&self) -> Result<u8> {
        let out = self
            .client
            .call("GetVolume", &[("InstanceID", "0"), ("Channel", "Master")])?;
        parse_u8(&out, "CurrentVolume")
    }

    /// Sets the master volume (`0..=100`).
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn set_volume(&self, volume: u8) -> Result<()> {
        let value = volume.min(100).to_string();
        self.client
            .call(
                "SetVolume",
                &[
                    ("InstanceID", "0"),
                    ("Channel", "Master"),
                    ("DesiredVolume", &value),
                ],
            )
            .map(drop)
    }

    /// Reads the master mute state.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn mute(&self) -> Result<bool> {
        let out = self
            .client
            .call("GetMute", &[("InstanceID", "0"), ("Channel", "Master")])?;
        Ok(parse_bool(out.get("CurrentMute").map(String::as_str)))
    }

    /// Sets the master mute state.
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn set_mute(&self, muted: bool) -> Result<()> {
        let value = if muted { "1" } else { "0" };
        self.client
            .call(
                "SetMute",
                &[
                    ("InstanceID", "0"),
                    ("Channel", "Master"),
                    ("DesiredMute", value),
                ],
            )
            .map(drop)
    }
}

/// The ConnectionManager service of a renderer.
#[derive(Debug, Clone)]
pub struct ConnectionManager {
    client: ServiceClient,
}

impl ConnectionManager {
    /// Wraps a service client for ConnectionManager.
    #[must_use]
    pub fn new(client: ServiceClient) -> Self {
        Self { client }
    }

    /// Returns the protocol infos the renderer accepts (`Sink`).
    ///
    /// # Errors
    ///
    /// Returns an error on transport failures and SOAP faults.
    pub fn sink_protocol_info(&self) -> Result<Vec<ProtocolInfo>> {
        let out = self.client.call("GetProtocolInfo", &[])?;
        Ok(parse_protocol_info_list(
            out.get("Sink").map_or("", String::as_str),
        ))
    }
}

pub(crate) fn parse_u8(out: &HashMap<String, String>, key: &str) -> Result<u8> {
    out.get(key)
        .and_then(|v| v.trim().parse::<u32>().ok())
        .map(|v| u8::try_from(v.min(100)).unwrap_or(100))
        .ok_or_else(|| Error::protocol(format!("missing or invalid {key}")))
}

pub(crate) fn parse_bool(value: Option<&str>) -> bool {
    matches!(value.map(str::trim), Some("1" | "true" | "True" | "TRUE"))
}

/// MIME types (deduplicated, `http-get` only) from a sink protocol info list.
#[must_use]
pub fn sink_mimes(infos: &[ProtocolInfo]) -> Vec<String> {
    let mut mimes: Vec<String> = Vec::new();
    for info in infos {
        if (info.protocol == "http-get" || info.protocol == "*") && !mimes.contains(&info.mime) {
            mimes.push(info.mime.clone());
        }
    }
    mimes
}

/// A generic UPnP AV MediaRenderer.
#[derive(Debug)]
pub struct UpnpRenderer {
    id: String,
    name: String,
    av: AvTransport,
    rc: Option<RenderingControl>,
    formats: Vec<String>,
    gapless: AtomicBool,
}

impl UpnpRenderer {
    /// Creates a renderer from a device description, querying its formats and abilities.
    ///
    /// The ConnectionManager sink list and the AVTransport SCPD are fetched best-effort:
    /// when unavailable, formats are reported as unknown and gapless support is assumed
    /// until the device rejects `SetNextAVTransportURI`.
    ///
    /// # Errors
    ///
    /// Returns an `is_unsupported` error when the device has no AVTransport service.
    pub fn new(description: &DeviceDescription, timeout: Duration) -> Result<Self> {
        let av_service = description
            .service(AV_TRANSPORT)
            .ok_or_else(|| Error::unsupported("device has no AVTransport service"))?;
        let http = Http::new(timeout);
        let av = AvTransport::new(ServiceClient::from_parts(
            http.clone(),
            &av_service.control_url,
            &av_service.service_type,
        ));
        let rc = description.service(RENDERING_CONTROL).map(|s| {
            RenderingControl::new(ServiceClient::from_parts(
                http.clone(),
                &s.control_url,
                &s.service_type,
            ))
        });
        let formats = description
            .service(CONNECTION_MANAGER)
            .and_then(|s| {
                ConnectionManager::new(ServiceClient::from_parts(
                    http.clone(),
                    &s.control_url,
                    &s.service_type,
                ))
                .sink_protocol_info()
                .ok()
            })
            .map(|infos| sink_mimes(&infos))
            .unwrap_or_default();
        let gapless = http
            .get_text(&av_service.scpd_url)
            .ok()
            .and_then(|scpd| scpd_has_action(&scpd, "SetNextAVTransportURI").ok())
            .unwrap_or(true);
        Ok(Self {
            id: description.udn.clone(),
            name: description.display_name().to_owned(),
            av,
            rc,
            formats,
            gapless: AtomicBool::new(gapless),
        })
    }

    /// The AVTransport service, for direct access.
    #[must_use]
    pub fn av_transport(&self) -> &AvTransport {
        &self.av
    }

    /// The RenderingControl service, when the device has one.
    #[must_use]
    pub fn rendering_control(&self) -> Option<&RenderingControl> {
        self.rc.as_ref()
    }

    fn metadata(media: &CastMedia) -> String {
        didl_lite(media, &protocol_info(&media.mime, media.transcoded))
    }

    /// Waits until the transport leaves `TRANSITIONING` (renderers reject seeks meanwhile).
    fn wait_settled(&self) {
        let deadline = Instant::now() + SEEK_SETTLE_TIMEOUT;
        while Instant::now() < deadline {
            match self.av.transport_info() {
                Ok(info) if info.state == "TRANSITIONING" => {
                    thread::sleep(Duration::from_millis(200));
                }
                _ => return,
            }
        }
    }

    fn rendering(&self) -> Result<&RenderingControl> {
        self.rc
            .as_ref()
            .ok_or_else(|| Error::unsupported("device has no RenderingControl"))
    }
}

impl Renderer for UpnpRenderer {
    fn kind(&self) -> RendererKind {
        RendererKind::Upnp
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            gapless_next: self.gapless.load(Ordering::Relaxed),
            volume: self.rc.is_some(),
            mute: self.rc.is_some(),
            seek: true,
            groups: false,
            formats: self.formats.clone(),
        }
    }

    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> Result<()> {
        let metadata = Self::metadata(media);
        match self.av.set_uri(&media.url, &metadata) {
            // 701 "transition not available" / 705 "transport locked": some renderers
            // only accept a new URI from the stopped state.
            Err(e) if matches!(e.upnp_error_code(), Some(701 | 705)) => {
                self.av.stop()?;
                self.av.set_uri(&media.url, &metadata)?;
            }
            other => other?,
        }
        if autoplay || !start.is_zero() {
            self.av.play()?;
        }
        if !start.is_zero() {
            self.wait_settled();
            self.av.seek(start)?;
            if !autoplay {
                self.av.pause()?;
            }
        }
        Ok(())
    }

    fn set_next(&self, media: Option<&CastMedia>) -> Result<()> {
        if !self.gapless.load(Ordering::Relaxed) {
            return Err(Error::unsupported("SetNextAVTransportURI"));
        }
        let result = match media {
            Some(media) => self.av.set_next_uri(&media.url, &Self::metadata(media)),
            None => self.av.set_next_uri("", ""),
        };
        match result {
            // 401 "invalid action" / 602 "optional action not implemented".
            Err(e) if matches!(e.upnp_error_code(), Some(401 | 602)) => {
                self.gapless.store(false, Ordering::Relaxed);
                Err(Error::unsupported("SetNextAVTransportURI"))
            }
            other => other,
        }
    }

    fn play(&self) -> Result<()> {
        self.av.play()
    }

    fn pause(&self) -> Result<()> {
        self.av.pause()
    }

    fn stop(&self) -> Result<()> {
        self.av.stop()
    }

    fn seek(&self, position: Duration) -> Result<()> {
        self.av.seek(position)
    }

    fn set_volume(&self, volume: f32) -> Result<()> {
        self.rendering()?.set_volume(volume_percent(volume))
    }

    fn set_mute(&self, muted: bool) -> Result<()> {
        self.rendering()?.set_mute(muted)
    }

    fn status(&self) -> Result<CastStatus> {
        let transport = self.av.transport_info()?;
        let position = self.av.position_info()?;
        let (volume, muted) = match &self.rc {
            Some(rc) => (
                rc.volume().ok().map(|v| f32::from(v) / 100.0),
                rc.mute().ok(),
            ),
            None => (None, None),
        };
        Ok(CastStatus {
            state: transport.playback_state(),
            position: position.rel_time.unwrap_or_default(),
            duration: position.duration,
            volume,
            muted,
            current_url: position.uri,
        })
    }
}
