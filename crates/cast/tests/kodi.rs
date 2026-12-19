//! Kodi JSON-RPC request and reply shapes, plus a round trip against a fake Kodi.

// Rust guideline compliant 2026-10-09

mod common;

use std::time::Duration;

use overture_cast::kodi::{
    self, AUDIO_PLAYLIST, KodiCredentials, KodiRenderer, parse_player_properties, parse_reply,
    seek_params, time_object,
};
use overture_cast::{CastMedia, PlaybackState, Renderer};
use serde_json::{Value, json};

#[test]
fn request_shape() {
    let request = kodi::request(
        "Player.Open",
        json!({"item": {"file": "http://h/m/1.flac"}}),
        7,
    );
    assert_eq!(
        request,
        json!({"jsonrpc": "2.0", "method": "Player.Open", "params": {"item": {"file": "http://h/m/1.flac"}}, "id": 7})
    );
}

#[test]
fn reply_and_error_shapes() {
    assert_eq!(
        parse_reply(&json!({"jsonrpc": "2.0", "id": 1, "result": "OK"})).expect("result"),
        json!("OK")
    );
    let error = parse_reply(&json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32602, "message": "Invalid params."}}))
        .expect_err("rpc error");
    assert!(error.is_protocol());
    assert!(error.to_string().contains("-32602"));
    assert!(parse_reply(&json!({"jsonrpc": "2.0", "id": 1})).is_err());
}

#[test]
fn time_objects() {
    let time = time_object(Duration::from_millis(3_723_456));
    assert_eq!(
        time,
        json!({"hours": 1, "minutes": 2, "seconds": 3, "milliseconds": 456})
    );
    assert_eq!(kodi::parse_time(&time), Duration::from_millis(3_723_456));
    assert_eq!(kodi::parse_time(&json!(null)), Duration::ZERO);
}

#[test]
fn seek_shape_depends_on_api_version() {
    let modern = seek_params(0, Duration::from_secs(90), 12);
    assert_eq!(
        modern,
        json!({"playerid": 0, "value": {"time": {"hours": 0, "minutes": 1, "seconds": 30, "milliseconds": 0}}})
    );
    let legacy = seek_params(0, Duration::from_secs(90), 6);
    assert_eq!(
        legacy,
        json!({"playerid": 0, "value": {"hours": 0, "minutes": 1, "seconds": 30, "milliseconds": 0}})
    );
}

#[test]
fn player_properties() {
    let props = parse_player_properties(&json!({
        "time": {"hours": 0, "minutes": 1, "seconds": 2, "milliseconds": 0},
        "totaltime": {"hours": 0, "minutes": 3, "seconds": 0, "milliseconds": 0},
        "speed": 1, "position": 0
    }));
    assert_eq!(props.time, Duration::from_secs(62));
    assert_eq!(props.total, Duration::from_secs(180));
    assert_eq!(props.speed, 1);
    assert_eq!(props.position, 0);
}

#[test]
fn credentials_are_redacted_in_debug() {
    let credentials = KodiCredentials {
        username: "kodi".to_owned(),
        password: "hunter2".to_owned(),
    };
    let debug = format!("{credentials:?}");
    assert!(debug.contains("kodi"));
    assert!(!debug.contains("hunter2"));
}

/// Answers the JSON-RPC methods `KodiRenderer` uses with canned results.
fn fake_kodi(request: &common::Recorded) -> common::Reply {
    let body: Value = serde_json::from_str(&request.body).unwrap_or(Value::Null);
    let result = match body["method"].as_str().unwrap_or_default() {
        "JSONRPC.Version" => json!({"version": {"major": 13, "minor": 5, "patch": 0}}),
        "Player.GetActivePlayers" => {
            json!([{"playerid": 0, "playertype": "internal", "type": "audio"}])
        }
        "Player.GetProperties" => json!({
            "time": {"hours": 0, "minutes": 0, "seconds": 30, "milliseconds": 0},
            "totaltime": {"hours": 0, "minutes": 4, "seconds": 0, "milliseconds": 0},
            "speed": 1, "position": 0
        }),
        "Application.GetProperties" => json!({"volume": 40, "muted": false}),
        "Playlist.GetItems" => {
            json!({"items": [{"file": "http://h/m/1.flac", "label": "x"}], "limits": {"total": 1}})
        }
        "Player.GetItem" => json!({"item": {"file": "http://h/m/1.flac", "label": "x"}}),
        _ => json!("OK"),
    };
    let reply = json!({"jsonrpc": "2.0", "id": body["id"], "result": result});
    (200, "application/json", reply.to_string())
}

#[test]
fn renderer_round_trip_against_fake_kodi() {
    let server = common::FakeServer::start(fake_kodi);
    let credentials = KodiCredentials {
        username: "kodi".to_owned(),
        password: "secret".to_owned(),
    };
    let renderer = KodiRenderer::new(
        &server.url(""),
        "kodi:test",
        "Test Kodi",
        Some(&credentials),
        Duration::from_secs(2),
    );
    let media = CastMedia {
        url: "http://h/m/1.flac".to_owned(),
        mime: "audio/flac".to_owned(),
        title: "T".to_owned(),
        ..CastMedia::default()
    };
    renderer.load(&media, Duration::ZERO, true).expect("load");
    renderer.seek(Duration::from_secs(90)).expect("seek");
    renderer.set_volume(0.5).expect("volume");
    let status = renderer.status().expect("status");
    assert_eq!(status.state, PlaybackState::Playing);
    assert_eq!(status.position, Duration::from_secs(30));
    assert_eq!(status.duration, Some(Duration::from_secs(240)));
    assert_eq!(status.volume, Some(0.4));

    let requests = server.recorded();
    assert!(
        requests
            .iter()
            .all(|r| r.path == "/jsonrpc" && r.method == "POST")
    );
    // "kodi:secret" in Base64.
    assert!(
        requests
            .iter()
            .all(|r| r.header("Authorization") == Some("Basic a29kaTpzZWNyZXQ="))
    );
    let calls: Vec<Value> = requests
        .iter()
        .map(|r| serde_json::from_str(&r.body).expect("json body"))
        .collect();
    let methods: Vec<&str> = calls.iter().filter_map(|c| c["method"].as_str()).collect();
    assert!(methods.contains(&"Playlist.Clear"), "{methods:?}");
    assert!(methods.contains(&"Playlist.Add"), "{methods:?}");
    assert!(methods.contains(&"Player.Open"), "{methods:?}");
    let add = calls
        .iter()
        .find(|c| c["method"] == "Playlist.Add")
        .expect("Playlist.Add");
    assert_eq!(add["params"]["playlistid"], u64::from(AUDIO_PLAYLIST));
    assert_eq!(add["params"]["item"]["file"], "http://h/m/1.flac");
    let seek = calls
        .iter()
        .find(|c| c["method"] == "Player.Seek")
        .expect("Player.Seek");
    assert_eq!(seek["params"]["value"]["time"]["minutes"], 1);
    let volume = calls
        .iter()
        .find(|c| c["method"] == "Application.SetVolume")
        .expect("SetVolume");
    assert_eq!(volume["params"]["volume"], 50);
}
