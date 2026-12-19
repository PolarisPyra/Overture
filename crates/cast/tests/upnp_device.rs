//! A UPnP renderer driven against a fake device speaking SOAP over HTTP.

// Rust guideline compliant 2026-10-09

mod common;

use std::time::Duration;

use overture_cast::description;
use overture_cast::{CastMedia, PlaybackState, Renderer, RendererKind};

const AVT: &str = "urn:schemas-upnp-org:service:AVTransport:1";

fn description_xml() -> String {
    r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0"><device>
  <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
  <friendlyName>Fake Renderer</friendlyName><manufacturer>Test</manufacturer><modelName>Fake</modelName>
  <UDN>uuid:fake-renderer</UDN>
  <serviceList>
    <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType><serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>
      <SCPDURL>/avt.xml</SCPDURL><controlURL>/ctl/avt</controlURL><eventSubURL>/evt/avt</eventSubURL></service>
    <service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType><serviceId>urn:upnp-org:serviceId:RenderingControl</serviceId>
      <SCPDURL>/rc.xml</SCPDURL><controlURL>/ctl/rc</controlURL><eventSubURL>/evt/rc</eventSubURL></service>
    <service><serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType><serviceId>urn:upnp-org:serviceId:ConnectionManager</serviceId>
      <SCPDURL>/cm.xml</SCPDURL><controlURL>/ctl/cm</controlURL><eventSubURL>/evt/cm</eventSubURL></service>
  </serviceList>
</device></root>"#
        .to_owned()
}

const SCPD: &str = r#"<?xml version="1.0"?><scpd xmlns="urn:schemas-upnp-org:service-1-0"><actionList>
<action><name>SetAVTransportURI</name></action><action><name>SetNextAVTransportURI</name></action>
<action><name>Play</name></action></actionList></scpd>"#;

fn soap_reply(service: &str, action: &str, args: &[(&str, &str)]) -> String {
    // An envelope for "<Action>Response" has exactly the shape of a SOAP response.
    overture_cast::soap::envelope(service, &format!("{action}Response"), args)
}

fn fault(code: u32, description: &str) -> String {
    format!(
        r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body><s:Fault><faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail><UPnPError xmlns="urn:schemas-upnp-org:control-1-0"><errorCode>{code}</errorCode><errorDescription>{description}</errorDescription></UPnPError></detail></s:Fault></s:Body></s:Envelope>"#
    )
}

fn fake_device(request: &common::Recorded) -> common::Reply {
    let xml = "text/xml; charset=\"utf-8\"";
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/desc.xml") => (200, xml, description_xml()),
        ("GET", "/avt.xml") => (200, xml, SCPD.to_owned()),
        ("POST", path) => {
            let action = request
                .header("SOAPACTION")
                .and_then(|a| a.trim_matches('"').rsplit('#').next())
                .unwrap_or_default()
                .to_owned();
            let service = request
                .header("SOAPACTION")
                .unwrap_or_default()
                .trim_matches('"')
                .split('#')
                .next()
                .unwrap_or_default()
                .to_owned();
            let body = match (path, action.as_str()) {
                ("/ctl/cm", "GetProtocolInfo") => soap_reply(
                    &service,
                    &action,
                    &[
                        ("Source", ""),
                        ("Sink", "http-get:*:audio/flac:*,http-get:*:audio/mpeg:*"),
                    ],
                ),
                ("/ctl/avt", "GetTransportInfo") => soap_reply(
                    &service,
                    &action,
                    &[
                        ("CurrentTransportState", "PLAYING"),
                        ("CurrentTransportStatus", "OK"),
                        ("CurrentSpeed", "1"),
                    ],
                ),
                ("/ctl/avt", "GetPositionInfo") => soap_reply(
                    &service,
                    &action,
                    &[
                        ("Track", "1"),
                        ("TrackDuration", "0:03:00"),
                        ("TrackMetaData", ""),
                        ("TrackURI", "http://10.0.0.1/m/a.flac"),
                        ("RelTime", "0:00:42"),
                        ("AbsTime", "NOT_IMPLEMENTED"),
                    ],
                ),
                ("/ctl/avt", "Seek") => return (500, xml, fault(710, "Seek mode not supported")),
                ("/ctl/rc", "GetVolume") => {
                    soap_reply(&service, &action, &[("CurrentVolume", "35")])
                }
                ("/ctl/rc", "GetMute") => soap_reply(&service, &action, &[("CurrentMute", "1")]),
                _ => soap_reply(&service, &action, &[]),
            };
            (200, xml, body)
        }
        _ => (404, "text/plain", String::new()),
    }
}

#[test]
fn renderer_drives_fake_device() {
    let server = common::FakeServer::start(fake_device);
    let desc =
        description::fetch(&server.url("/desc.xml"), Duration::from_secs(2)).expect("description");
    let target = overture_cast::discovery::upnp_target(desc.clone()).expect("target");
    assert_eq!(target.kind, RendererKind::Upnp);

    let renderer =
        overture_cast::upnp::UpnpRenderer::new(&desc, Duration::from_secs(2)).expect("renderer");
    let caps = renderer.capabilities();
    assert!(caps.gapless_next);
    assert!(caps.volume);
    assert!(caps.supports_mime("audio/x-flac"));
    assert!(!caps.supports_mime("audio/ogg"));

    let media = CastMedia {
        url: "http://10.0.0.1/m/a.flac?x=1&y=2".to_owned(),
        mime: "audio/flac".to_owned(),
        title: "A & B".to_owned(),
        ..CastMedia::default()
    };
    renderer.load(&media, Duration::ZERO, true).expect("load");
    renderer.set_next(Some(&media)).expect("set next");
    renderer.set_volume(0.8).expect("volume");

    let status = renderer.status().expect("status");
    assert_eq!(status.state, PlaybackState::Playing);
    assert_eq!(status.position, Duration::from_secs(42));
    assert_eq!(status.duration, Some(Duration::from_secs(180)));
    assert_eq!(status.volume, Some(0.35));
    assert_eq!(status.muted, Some(true));
    assert_eq!(
        status.current_url.as_deref(),
        Some("http://10.0.0.1/m/a.flac")
    );

    let error = renderer
        .seek(Duration::from_secs(5))
        .expect_err("seek fault");
    assert_eq!(error.upnp_error_code(), Some(710));

    let actions = server.soap_actions();
    assert_eq!(
        actions,
        [
            "GetProtocolInfo",
            "SetAVTransportURI",
            "Play",
            "SetNextAVTransportURI",
            "SetVolume",
            "GetTransportInfo",
            "GetPositionInfo",
            "GetVolume",
            "GetMute",
            "Seek",
        ]
    );
    let requests = server.recorded();
    let set_uri = requests
        .iter()
        .find(|r| r.body.contains("SetAVTransportURI"))
        .expect("SetAVTransportURI");
    assert_eq!(
        set_uri.header("SOAPACTION"),
        Some(format!("\"{AVT}#SetAVTransportURI\"").as_str())
    );
    assert!(
        set_uri
            .body
            .contains("<CurrentURI>http://10.0.0.1/m/a.flac?x=1&amp;y=2</CurrentURI>")
    );
    assert!(
        set_uri
            .body
            .contains("&lt;dc:title&gt;A &amp;amp; B&lt;/dc:title&gt;")
    );
    let volume = requests
        .iter()
        .find(|r| r.body.contains("SetVolume"))
        .expect("SetVolume");
    assert!(volume.body.contains("<Channel>Master</Channel>"));
    assert!(volume.body.contains("<DesiredVolume>80</DesiredVolume>"));
}
