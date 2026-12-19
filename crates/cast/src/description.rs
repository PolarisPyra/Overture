//! UPnP device descriptions: names, models and service control URLs.
//!
//! The XML document at an SSDP `LOCATION` describes a root device, its embedded devices
//! and their services. This module flattens services of all devices into one list with
//! absolute URLs, which is what control code needs.

// Rust guideline compliant 2026-10-09

use std::net::IpAddr;
use std::time::Duration;

use crate::error::{Error, Result};
use crate::http::Http;
use crate::net::url_host;
use crate::xml::Element;

/// Service type prefix of the AVTransport service.
pub const AV_TRANSPORT: &str = "urn:schemas-upnp-org:service:AVTransport:";
/// Service type prefix of the RenderingControl service.
pub const RENDERING_CONTROL: &str = "urn:schemas-upnp-org:service:RenderingControl:";
/// Service type prefix of the ConnectionManager service.
pub const CONNECTION_MANAGER: &str = "urn:schemas-upnp-org:service:ConnectionManager:";

/// A service offered by a device, with absolute URLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Full service type, e.g. `urn:schemas-upnp-org:service:AVTransport:1`.
    pub service_type: String,
    /// Service id, e.g. `urn:upnp-org:serviceId:AVTransport`.
    pub service_id: String,
    /// Absolute URL receiving SOAP actions.
    pub control_url: String,
    /// Absolute URL for GENA subscriptions.
    pub event_url: String,
    /// Absolute URL of the service description (SCPD).
    pub scpd_url: String,
    /// Type of the (possibly embedded) device offering this service.
    pub device_type: String,
}

/// An icon advertised by a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Icon {
    /// Icon MIME type.
    pub mime: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Absolute icon URL.
    pub url: String,
}

/// A parsed UPnP device description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDescription {
    /// URL the description was fetched from.
    pub location: String,
    /// Base URL against which relative URLs were resolved.
    pub base_url: String,
    /// Root device UDN, e.g. `uuid:4d696e69-444c-164e-9d41-b827eb54e939`.
    pub udn: String,
    /// Root device type.
    pub device_type: String,
    /// User-visible name.
    pub friendly_name: String,
    /// Manufacturer.
    pub manufacturer: String,
    /// Model name.
    pub model_name: String,
    /// Model number.
    pub model_number: Option<String>,
    /// Model description.
    pub model_description: Option<String>,
    /// Sonos room name, when present.
    pub room_name: Option<String>,
    /// Icons of the root device.
    pub icons: Vec<Icon>,
    /// Services of the root and all embedded devices.
    pub services: Vec<Service>,
}

impl DeviceDescription {
    /// The first service whose type starts with `type_prefix` (version-agnostic lookup).
    #[must_use]
    pub fn service(&self, type_prefix: &str) -> Option<&Service> {
        self.services
            .iter()
            .find(|s| s.service_type.starts_with(type_prefix))
    }

    /// Returns true for devices that can render media (they offer AVTransport).
    #[must_use]
    pub fn is_media_renderer(&self) -> bool {
        self.service(AV_TRANSPORT).is_some()
    }

    /// Returns true for Sonos zone players.
    #[must_use]
    pub fn is_sonos(&self) -> bool {
        self.device_type.contains(":ZonePlayer:")
            || self.manufacturer.to_ascii_lowercase().contains("sonos")
    }

    /// The UDN without the `uuid:` prefix (for Sonos, the `RINCON_…` id).
    #[must_use]
    pub fn uuid(&self) -> &str {
        self.udn.strip_prefix("uuid:").unwrap_or(&self.udn)
    }

    /// The device's IP address, taken from the description URL.
    #[must_use]
    pub fn address(&self) -> Option<IpAddr> {
        url_host(&self.location)
    }

    /// The display name: the Sonos room name when present, else the friendly name.
    #[must_use]
    pub fn display_name(&self) -> &str {
        self.room_name.as_deref().unwrap_or(&self.friendly_name)
    }
}

/// Parses a device description fetched from `location`.
///
/// # Errors
///
/// Returns an XML error when the document is malformed or has no `<device>` element.
pub fn parse(xml: &str, location: &str) -> Result<DeviceDescription> {
    let root = Element::parse(xml)?;
    let device = root
        .child("device")
        .ok_or_else(|| Error::xml("description has no device"))?;
    let base_url = root
        .child_text("URLBase")
        .map_or_else(|| location.to_owned(), str::to_owned);
    let text = |name: &str| device.child_text(name).unwrap_or_default().to_owned();
    let mut services = Vec::new();
    collect_services(device, &base_url, &mut services);
    let icons = device
        .child("iconList")
        .map(|list| {
            list.children_named("icon")
                .filter_map(|icon| {
                    Some(Icon {
                        mime: icon.child_text("mimetype").unwrap_or_default().to_owned(),
                        width: icon
                            .child_text("width")
                            .and_then(|w| w.parse().ok())
                            .unwrap_or(0),
                        height: icon
                            .child_text("height")
                            .and_then(|h| h.parse().ok())
                            .unwrap_or(0),
                        url: resolve_url(&base_url, icon.child_text("url")?),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(DeviceDescription {
        location: location.to_owned(),
        udn: text("UDN"),
        device_type: text("deviceType"),
        friendly_name: text("friendlyName"),
        manufacturer: text("manufacturer"),
        model_name: text("modelName"),
        model_number: device.child_text("modelNumber").map(str::to_owned),
        model_description: device.child_text("modelDescription").map(str::to_owned),
        room_name: device.child_text("roomName").map(str::to_owned),
        icons,
        services,
        base_url,
    })
}

fn collect_services(device: &Element, base: &str, out: &mut Vec<Service>) {
    let device_type = device.child_text("deviceType").unwrap_or_default();
    if let Some(list) = device.child("serviceList") {
        for service in list.children_named("service") {
            let field = |name: &str| service.child_text(name).unwrap_or_default();
            out.push(Service {
                service_type: field("serviceType").to_owned(),
                service_id: field("serviceId").to_owned(),
                control_url: resolve_url(base, field("controlURL")),
                event_url: resolve_url(base, field("eventSubURL")),
                scpd_url: resolve_url(base, field("SCPDURL")),
                device_type: device_type.to_owned(),
            });
        }
    }
    if let Some(list) = device.child("deviceList") {
        for embedded in list.children_named("device") {
            collect_services(embedded, base, out);
        }
    }
}

/// Fetches and parses the device description at `location`.
///
/// # Errors
///
/// Returns an error when the request fails or the document cannot be parsed.
pub fn fetch(location: &str, timeout: Duration) -> Result<DeviceDescription> {
    let http = Http::new(timeout);
    parse(&http.get_text(location)?, location)
}

/// Resolves a possibly relative URL reference against an absolute base URL.
#[must_use]
pub fn resolve_url(base: &str, reference: &str) -> String {
    let reference = reference.trim();
    if reference.contains("://") {
        return reference.to_owned();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("http", base));
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if reference.is_empty() {
        return format!("{scheme}://{authority}{path}");
    }
    if reference.starts_with('/') {
        return format!("{scheme}://{authority}{reference}");
    }
    let path = path.split(['?', '#']).next().unwrap_or("/");
    let dir = &path[..=path.rfind('/').unwrap_or(0)];
    format!("{scheme}://{authority}{dir}{reference}")
}

/// Returns true if the SCPD document lists an action called `action`.
pub(crate) fn scpd_has_action(scpd: &str, action: &str) -> Result<bool> {
    let root = Element::parse(scpd)?;
    Ok(root.child("actionList").is_some_and(|l| {
        l.children_named("action")
            .any(|a| a.child_text("name") == Some(action))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_resolution() {
        let base = "http://10.0.0.2:49152/description.xml";
        assert_eq!(
            resolve_url(base, "/ctl/AVT"),
            "http://10.0.0.2:49152/ctl/AVT"
        );
        assert_eq!(
            resolve_url(base, "ctl/AVT"),
            "http://10.0.0.2:49152/ctl/AVT"
        );
        assert_eq!(resolve_url("http://h:1/a/b/c.xml", "d"), "http://h:1/a/b/d");
        assert_eq!(resolve_url("http://h:1", "x"), "http://h:1/x");
        assert_eq!(resolve_url(base, "http://other/x"), "http://other/x");
    }

    #[test]
    fn scpd_action_lookup() {
        let scpd = "<scpd><actionList><action><name>SetNextAVTransportURI</name></action></actionList></scpd>";
        assert!(scpd_has_action(scpd, "SetNextAVTransportURI").unwrap());
        assert!(!scpd_has_action(scpd, "Play").unwrap());
    }
}
