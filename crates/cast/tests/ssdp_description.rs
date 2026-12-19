//! SSDP datagram and UPnP device description parsing.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_cast::RendererKind;
use overture_cast::description::{self, AV_TRANSPORT, CONNECTION_MANAGER, RENDERING_CONTROL};
use overture_cast::discovery::upnp_target;
use overture_cast::ssdp::{self, ST_MEDIA_RENDERER};

const SEARCH_RESPONSE: &str = "HTTP/1.1 200 OK\r\n\
CACHE-CONTROL: max-age=1800\r\n\
DATE: Sat, 12 Dec 2026 10:00:00 GMT\r\n\
EXT:\r\n\
LOCATION: http://192.168.1.50:49152/description.xml\r\n\
SERVER: Linux/5.10 UPnP/1.0 gmrender-resurrect/0.0.9\r\n\
ST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\
USN: uuid:4d696e69-444c-164e-9d41-b827eb54e939::urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";

#[test]
fn search_request_is_well_formed() {
    let request = ssdp::search_request(ST_MEDIA_RENDERER, 3);
    assert!(request.starts_with("M-SEARCH * HTTP/1.1\r\n"));
    assert!(request.contains("HOST: 239.255.255.250:1900\r\n"));
    assert!(request.contains("MAN: \"ssdp:discover\"\r\n"));
    assert!(request.contains("MX: 3\r\n"));
    assert!(request.contains(&format!("ST: {ST_MEDIA_RENDERER}\r\n")));
    assert!(request.ends_with("\r\n\r\n"));
}

#[test]
fn parses_search_response() {
    let response = ssdp::parse_response(SEARCH_RESPONSE).expect("valid response");
    assert_eq!(
        response.location,
        "http://192.168.1.50:49152/description.xml"
    );
    assert_eq!(response.search_target, ST_MEDIA_RENDERER);
    assert_eq!(
        response.uuid(),
        Some("4d696e69-444c-164e-9d41-b827eb54e939")
    );
    assert_eq!(response.max_age, Some(Duration::from_secs(1800)));
    assert_eq!(
        response.server.as_deref(),
        Some("Linux/5.10 UPnP/1.0 gmrender-resurrect/0.0.9")
    );
    assert_eq!(response.notification, None);
}

#[test]
fn headers_are_case_insensitive_and_lf_only_works() {
    let datagram = "HTTP/1.1 200 OK\nlocation: http://10.0.0.2/d.xml\nst: upnp:rootdevice\nusn: uuid:abc::upnp:rootdevice\ncache-control: no-cache, max-age = 60\n\n";
    let response = ssdp::parse_response(datagram).expect("valid response");
    assert_eq!(response.location, "http://10.0.0.2/d.xml");
    assert_eq!(response.uuid(), Some("abc"));
}

#[test]
fn parses_notify_alive_and_byebye() {
    let alive = "NOTIFY * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nNT: urn:schemas-upnp-org:device:ZonePlayer:1\r\nNTS: ssdp:alive\r\nLOCATION: http://192.168.1.60:1400/xml/device_description.xml\r\nUSN: uuid:RINCON_000E58A0B1C201400::urn:schemas-upnp-org:device:ZonePlayer:1\r\nCACHE-CONTROL: max-age = 1800\r\n\r\n";
    let notify = ssdp::parse_response(alive).expect("alive");
    assert_eq!(notify.notification.as_deref(), Some("ssdp:alive"));
    assert_eq!(notify.uuid(), Some("RINCON_000E58A0B1C201400"));

    let byebye = "NOTIFY * HTTP/1.1\r\nNT: upnp:rootdevice\r\nNTS: ssdp:byebye\r\nUSN: uuid:gone::upnp:rootdevice\r\n\r\n";
    let notify = ssdp::parse_response(byebye).expect("byebye");
    assert_eq!(notify.location, "");
    assert_eq!(notify.uuid(), Some("gone"));
}

#[test]
fn rejects_requests_errors_and_incomplete_messages() {
    assert!(ssdp::parse_response(&ssdp::search_request(ST_MEDIA_RENDERER, 1)).is_none());
    assert!(ssdp::parse_response("HTTP/1.1 404 Not Found\r\n\r\n").is_none());
    assert!(ssdp::parse_response("HTTP/1.1 200 OK\r\nST: x\r\nUSN: uuid:y\r\n\r\n").is_none());
    assert!(ssdp::parse_response("garbage").is_none());
}

const RENDERER_DESCRIPTION: &str = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <device>
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
    <friendlyName>Kitchen &amp; Dining</friendlyName>
    <manufacturer>gmrender-resurrect</manufacturer>
    <modelName>gmediarender</modelName>
    <modelNumber>0.0.9</modelNumber>
    <UDN>uuid:4d696e69-444c-164e-9d41-b827eb54e939</UDN>
    <iconList>
      <icon><mimetype>image/png</mimetype><width>64</width><height>64</height><depth>24</depth><url>/icon.png</url></icon>
    </iconList>
    <serviceList>
      <service>
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>
        <SCPDURL>/upnp/avtransport.xml</SCPDURL>
        <controlURL>/upnp/control/avtransport1</controlURL>
        <eventSubURL>/upnp/event/avtransport1</eventSubURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:RenderingControl</serviceId>
        <SCPDURL>upnp/renderingcontrol.xml</SCPDURL>
        <controlURL>upnp/control/renderingcontrol1</controlURL>
        <eventSubURL>upnp/event/renderingcontrol1</eventSubURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:ConnectionManager</serviceId>
        <SCPDURL>http://192.168.1.50:49152/upnp/connmgr.xml</SCPDURL>
        <controlURL>/upnp/control/connmgr1</controlURL>
        <eventSubURL>/upnp/event/connmgr1</eventSubURL>
      </service>
    </serviceList>
  </device>
</root>"#;

#[test]
fn parses_renderer_description() {
    let location = "http://192.168.1.50:49152/description.xml";
    let desc = description::parse(RENDERER_DESCRIPTION, location).expect("valid description");
    assert_eq!(desc.friendly_name, "Kitchen & Dining");
    assert_eq!(desc.uuid(), "4d696e69-444c-164e-9d41-b827eb54e939");
    assert_eq!(desc.manufacturer, "gmrender-resurrect");
    assert_eq!(desc.model_number.as_deref(), Some("0.0.9"));
    assert!(desc.is_media_renderer());
    assert!(!desc.is_sonos());
    assert_eq!(desc.address(), Some("192.168.1.50".parse().expect("ip")));
    assert_eq!(desc.icons.len(), 1);
    assert_eq!(desc.icons[0].url, "http://192.168.1.50:49152/icon.png");

    let av = desc.service(AV_TRANSPORT).expect("AVTransport");
    assert_eq!(
        av.control_url,
        "http://192.168.1.50:49152/upnp/control/avtransport1"
    );
    assert_eq!(
        av.scpd_url,
        "http://192.168.1.50:49152/upnp/avtransport.xml"
    );
    let rc = desc.service(RENDERING_CONTROL).expect("RenderingControl");
    assert_eq!(
        rc.control_url,
        "http://192.168.1.50:49152/upnp/control/renderingcontrol1"
    );
    let cm = desc.service(CONNECTION_MANAGER).expect("ConnectionManager");
    assert_eq!(cm.scpd_url, "http://192.168.1.50:49152/upnp/connmgr.xml");

    let target = upnp_target(desc).expect("renderer target");
    assert_eq!(target.kind, RendererKind::Upnp);
    assert_eq!(target.name, "Kitchen & Dining");
    assert_eq!(target.model.as_deref(), Some("gmediarender"));
}

/// A Sonos root ZonePlayer whose AVTransport lives in an embedded MediaRenderer device,
/// with a URLBase overriding the location.
const SONOS_DESCRIPTION: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <URLBase>http://192.168.1.60:1400/</URLBase>
  <device>
    <deviceType>urn:schemas-upnp-org:device:ZonePlayer:1</deviceType>
    <friendlyName>192.168.1.60 - Sonos One - RINCON_000E58A0B1C201400</friendlyName>
    <manufacturer>Sonos, Inc.</manufacturer>
    <modelName>Sonos One</modelName>
    <roomName>Living Room</roomName>
    <UDN>uuid:RINCON_000E58A0B1C201400</UDN>
    <serviceList>
      <service>
        <serviceType>urn:schemas-upnp-org:service:ZoneGroupTopology:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:ZoneGroupTopology</serviceId>
        <controlURL>/ZoneGroupTopology/Control</controlURL>
        <eventSubURL>/ZoneGroupTopology/Event</eventSubURL>
        <SCPDURL>/xml/ZoneGroupTopology1.xml</SCPDURL>
      </service>
    </serviceList>
    <deviceList>
      <device>
        <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
        <friendlyName>Living Room - Sonos One Media Renderer</friendlyName>
        <UDN>uuid:RINCON_000E58A0B1C201400_MR</UDN>
        <serviceList>
          <service>
            <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
            <serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>
            <controlURL>/MediaRenderer/AVTransport/Control</controlURL>
            <eventSubURL>/MediaRenderer/AVTransport/Event</eventSubURL>
            <SCPDURL>/xml/AVTransport1.xml</SCPDURL>
          </service>
          <service>
            <serviceType>urn:schemas-sonos-com:service:GroupRenderingControl:1</serviceType>
            <serviceId>urn:upnp-org:serviceId:GroupRenderingControl</serviceId>
            <controlURL>/MediaRenderer/GroupRenderingControl/Control</controlURL>
            <eventSubURL>/MediaRenderer/GroupRenderingControl/Event</eventSubURL>
            <SCPDURL>/xml/GroupRenderingControl1.xml</SCPDURL>
          </service>
        </serviceList>
      </device>
    </deviceList>
  </device>
</root>"#;

#[test]
fn parses_sonos_description_with_embedded_devices() {
    let desc = description::parse(
        SONOS_DESCRIPTION,
        "http://192.168.1.60:1400/xml/device_description.xml",
    )
    .expect("valid description");
    assert!(desc.is_sonos());
    assert_eq!(desc.uuid(), "RINCON_000E58A0B1C201400");
    assert_eq!(desc.room_name.as_deref(), Some("Living Room"));
    assert_eq!(desc.display_name(), "Living Room");
    let av = desc.service(AV_TRANSPORT).expect("embedded AVTransport");
    assert_eq!(
        av.control_url,
        "http://192.168.1.60:1400/MediaRenderer/AVTransport/Control"
    );
    assert_eq!(
        av.device_type,
        "urn:schemas-upnp-org:device:MediaRenderer:1"
    );
    assert!(
        desc.service("urn:schemas-sonos-com:service:GroupRenderingControl")
            .is_some()
    );

    let target = upnp_target(desc).expect("sonos target");
    assert_eq!(target.kind, RendererKind::Sonos);
    assert_eq!(target.id, "RINCON_000E58A0B1C201400");
}

#[test]
fn devices_without_av_transport_are_not_targets() {
    let xml = r#"<root xmlns="urn:schemas-upnp-org:device-1-0"><device>
        <deviceType>urn:schemas-upnp-org:device:MediaServer:1</deviceType>
        <friendlyName>NAS</friendlyName><manufacturer>Acme</manufacturer><modelName>N1</modelName>
        <UDN>uuid:nas</UDN><serviceList/></device></root>"#;
    let desc = description::parse(xml, "http://10.0.0.9/desc.xml").expect("valid description");
    assert!(!desc.is_media_renderer());
    assert!(upnp_target(desc).is_none());
}

#[test]
fn malformed_description_is_an_error() {
    assert!(description::parse("<root><device>", "http://10.0.0.9/d.xml").is_err());
    assert!(description::parse("<root/>", "http://10.0.0.9/d.xml").is_err());
}

#[test]
fn relative_urls_resolve() {
    assert_eq!(
        description::resolve_url("http://h:1/a/b.xml", "/c"),
        "http://h:1/c"
    );
    assert_eq!(
        description::resolve_url("http://h:1/a/b.xml", "c"),
        "http://h:1/a/c"
    );
    assert_eq!(
        description::resolve_url("http://h:1/", "http://x/y"),
        "http://x/y"
    );
}
