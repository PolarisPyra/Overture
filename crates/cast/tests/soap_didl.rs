//! SOAP envelopes and responses, DIDL-Lite metadata and DLNA protocol info.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_cast::CastMedia;
use overture_cast::PlaybackState;
use overture_cast::didl::{self, INTERACTIVE_FLAGS, STREAMING_FLAGS};
use overture_cast::soap;
use overture_cast::upnp::{parse_position_info, parse_transport_info, set_uri_args, sink_mimes};

const AVT: &str = "urn:schemas-upnp-org:service:AVTransport:1";

#[test]
fn envelope_matches_fixture() {
    let xml = soap::envelope(
        AVT,
        "Seek",
        &[
            ("InstanceID", "0"),
            ("Unit", "REL_TIME"),
            ("Target", "0:01:30"),
        ],
    );
    assert_eq!(
        xml,
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">"#,
            r#"<s:Body><u:Seek xmlns:u="urn:schemas-upnp-org:service:AVTransport:1">"#,
            r#"<InstanceID>0</InstanceID><Unit>REL_TIME</Unit><Target>0:01:30</Target>"#,
            r#"</u:Seek></s:Body></s:Envelope>"#
        )
    );
    assert_eq!(
        soap::soap_action(AVT, "Seek"),
        "\"urn:schemas-upnp-org:service:AVTransport:1#Seek\""
    );
}

#[test]
fn envelope_escapes_arguments() {
    let xml = soap::envelope(
        AVT,
        "SetAVTransportURI",
        &[("CurrentURI", "http://h/a?x=1&y=<2>\"'")],
    );
    assert!(
        xml.contains("<CurrentURI>http://h/a?x=1&amp;y=&lt;2&gt;&quot;&apos;</CurrentURI>"),
        "{xml}"
    );
}

const TRANSPORT_INFO_RESPONSE: &str = r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <u:GetTransportInfoResponse xmlns:u="urn:schemas-upnp-org:service:AVTransport:1">
      <CurrentTransportState>PAUSED_PLAYBACK</CurrentTransportState>
      <CurrentTransportStatus>OK</CurrentTransportStatus>
      <CurrentSpeed>1</CurrentSpeed>
    </u:GetTransportInfoResponse>
  </s:Body>
</s:Envelope>"#;

#[test]
fn parses_action_response() {
    let out = soap::parse_response(TRANSPORT_INFO_RESPONSE, "GetTransportInfo").expect("response");
    assert_eq!(out["CurrentTransportState"], "PAUSED_PLAYBACK");
    assert_eq!(out["CurrentSpeed"], "1");
    let info = parse_transport_info(&out);
    assert_eq!(info.playback_state(), PlaybackState::Paused);
    assert_eq!(info.status, "OK");
}

#[test]
fn wrong_action_response_is_an_error() {
    assert!(soap::parse_response(TRANSPORT_INFO_RESPONSE, "GetPositionInfo").is_err());
}

const FAULT_RESPONSE: &str = r#"<?xml version="1.0"?>
<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/">
  <s:Body>
    <s:Fault>
      <faultcode>s:Client</faultcode>
      <faultstring>UPnPError</faultstring>
      <detail>
        <UPnPError xmlns="urn:schemas-upnp-org:control-1-0">
          <errorCode>701</errorCode>
          <errorDescription>Transition not available</errorDescription>
        </UPnPError>
      </detail>
    </s:Fault>
  </s:Body>
</s:Envelope>"#;

#[test]
fn parses_fault() {
    let error = soap::parse_response(FAULT_RESPONSE, "Play").expect_err("fault");
    assert!(error.is_soap_fault());
    assert_eq!(error.upnp_error_code(), Some(701));
    assert!(
        error.to_string().contains("Transition not available"),
        "{error}"
    );
}

#[test]
fn position_info_with_escaped_didl() {
    let metadata = didl::didl_lite(
        &CastMedia {
            url: "http://10.0.0.1:8000/m/abc.flac".to_owned(),
            mime: "audio/flac".to_owned(),
            title: "Song".to_owned(),
            ..CastMedia::default()
        },
        "http-get:*:audio/flac:*",
    );
    let envelope = format!(
        concat!(
            r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/"><s:Body>"#,
            r#"<u:GetPositionInfoResponse xmlns:u="{}"><Track>2</Track><TrackDuration>0:04:05.500</TrackDuration>"#,
            r#"<TrackMetaData>{}</TrackMetaData><TrackURI>http://10.0.0.1:8000/m/abc.flac</TrackURI>"#,
            r#"<RelTime>0:01:02</RelTime><AbsTime>NOT_IMPLEMENTED</AbsTime></u:GetPositionInfoResponse></s:Body></s:Envelope>"#
        ),
        AVT,
        overture_cast::soap::envelope("x", "y", &[("z", &metadata)])
            .split("<z>")
            .nth(1)
            .and_then(|s| s.split("</z>").next())
            .expect("escaped metadata")
    );
    let out = soap::parse_response(&envelope, "GetPositionInfo").expect("response");
    let info = parse_position_info(&out);
    assert_eq!(info.track, 2);
    assert_eq!(info.duration, Some(Duration::from_millis(245_500)));
    assert_eq!(info.rel_time, Some(Duration::from_secs(62)));
    assert_eq!(info.uri.as_deref(), Some("http://10.0.0.1:8000/m/abc.flac"));
    let item =
        didl::parse_didl_item(info.metadata.as_deref().expect("metadata")).expect("didl item");
    assert_eq!(item.title.as_deref(), Some("Song"));
    assert_eq!(item.url.as_deref(), Some("http://10.0.0.1:8000/m/abc.flac"));
}

fn sample_media() -> CastMedia {
    CastMedia {
        url: "http://192.168.1.2:8000/m/0f1e.flac?a=1&b=2".to_owned(),
        mime: "audio/flac".to_owned(),
        title: "Rock & Roll <Live>".to_owned(),
        artist: Some("AC/DC \"Bon\"".to_owned()),
        album: Some("If You Want Blood You've Got It".to_owned()),
        art_url: Some("http://192.168.1.2:8000/a/77.jpg".to_owned()),
        duration: Some(Duration::from_millis(3_723_250)),
        size: Some(31_457_280),
        transcoded: false,
    }
}

#[test]
fn didl_escapes_and_roundtrips() {
    let media = sample_media();
    let info = didl::protocol_info(&media.mime, false);
    let xml = didl::didl_lite(&media, &info);
    assert!(
        xml.contains("<dc:title>Rock &amp; Roll &lt;Live&gt;</dc:title>"),
        "{xml}"
    );
    assert!(
        xml.contains("<upnp:artist>AC/DC &quot;Bon&quot;</upnp:artist>"),
        "{xml}"
    );
    assert!(
        xml.contains("<upnp:album>If You Want Blood You&apos;ve Got It</upnp:album>"),
        "{xml}"
    );
    assert!(xml.contains("<upnp:class>object.item.audioItem.musicTrack</upnp:class>"));
    assert!(xml.contains(r#"duration="1:02:03.250""#), "{xml}");
    assert!(xml.contains(r#"size="31457280""#));
    assert!(
        xml.contains(">http://192.168.1.2:8000/m/0f1e.flac?a=1&amp;b=2</res>"),
        "{xml}"
    );

    let item = didl::parse_didl_item(&xml).expect("didl item");
    assert_eq!(item.title.as_deref(), Some("Rock & Roll <Live>"));
    assert_eq!(item.artist.as_deref(), Some("AC/DC \"Bon\""));
    assert_eq!(
        item.album.as_deref(),
        Some("If You Want Blood You've Got It")
    );
    assert_eq!(
        item.art_url.as_deref(),
        Some("http://192.168.1.2:8000/a/77.jpg")
    );
    assert_eq!(
        item.url.as_deref(),
        Some("http://192.168.1.2:8000/m/0f1e.flac?a=1&b=2")
    );
}

#[test]
fn didl_inside_soap_is_escaped_twice() {
    let media = sample_media();
    let metadata = didl::didl_lite(&media, &didl::protocol_info(&media.mime, false));
    let args = set_uri_args(&media.url, &metadata, false);
    assert_eq!(args[0], ("InstanceID", "0"));
    let envelope = soap::envelope(AVT, "SetAVTransportURI", &args);
    assert!(
        envelope
            .contains("<CurrentURI>http://192.168.1.2:8000/m/0f1e.flac?a=1&amp;b=2</CurrentURI>")
    );
    assert!(
        envelope
            .contains("&lt;dc:title&gt;Rock &amp;amp; Roll &amp;lt;Live&amp;gt;&lt;/dc:title&gt;"),
        "{envelope}"
    );
    let next = set_uri_args(&media.url, &metadata, true);
    assert_eq!(next[1].0, "NextURI");
    assert_eq!(next[2].0, "NextURIMetaData");
}

#[test]
fn dlna_content_features() {
    assert_eq!(
        didl::content_features("audio/flac", false),
        format!("DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS={STREAMING_FLAGS}")
    );
    assert_eq!(
        didl::content_features("audio/mpeg", true),
        format!("DLNA.ORG_PN=MP3;DLNA.ORG_OP=10;DLNA.ORG_CI=1;DLNA.ORG_FLAGS={STREAMING_FLAGS}")
    );
    assert!(didl::content_features("image/jpeg", false).ends_with(INTERACTIVE_FLAGS));
    assert!(
        didl::protocol_info("audio/flac", false)
            .starts_with("http-get:*:audio/flac:DLNA.ORG_OP=01")
    );
}

#[test]
fn sink_protocol_info_list() {
    let list = "http-get:*:audio/flac:*,http-get:*:audio/x-flac:*,http-get:*:audio/mpeg:DLNA.ORG_PN=MP3,rtsp-rtp-udp:*:audio/L16:*, http-get:*:audio/wav:*";
    let infos = didl::parse_protocol_info_list(list);
    assert_eq!(infos.len(), 5);
    assert_eq!(infos[2].additional, "DLNA.ORG_PN=MP3");
    let mimes = sink_mimes(&infos);
    assert!(mimes.contains(&"audio/flac".to_owned()));
    assert!(mimes.contains(&"audio/mpeg".to_owned()));
    assert!(mimes.contains(&"audio/wav".to_owned()));
}

#[test]
fn upnp_times() {
    assert_eq!(didl::format_time(Duration::from_secs(3723)), "1:02:03");
    assert_eq!(
        didl::format_duration(Duration::from_millis(61_005)),
        "0:01:01.005"
    );
    assert_eq!(
        didl::parse_time("00:03:21.5"),
        Some(Duration::from_millis(201_500))
    );
    assert_eq!(didl::parse_time("3:21"), Some(Duration::from_secs(201)));
    assert_eq!(
        didl::parse_time("0:00:01.1/2"),
        Some(Duration::from_millis(1500))
    );
    assert_eq!(didl::parse_time("NOT_IMPLEMENTED"), None);
    assert_eq!(didl::parse_time(""), None);
}
