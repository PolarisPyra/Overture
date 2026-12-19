//! CASTV2 framing and Cast media protocol messages.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_cast::chromecast::message::{CastMessage, MAX_MESSAGE_SIZE, Payload, take_frame};
use overture_cast::chromecast::protocol::{
    self, DEFAULT_MEDIA_RECEIVER, NS_CONNECTION, NS_MEDIA, RECEIVER_ID, SENDER_ID, media_error,
    parse_item_ids, parse_media_status, parse_receiver_status,
};
use overture_cast::{CastMedia, PlaybackState};
use serde_json::{Value, json};

#[test]
fn message_roundtrips_through_frames() {
    let message = CastMessage::text(
        SENDER_ID,
        RECEIVER_ID,
        NS_CONNECTION,
        r#"{"type":"CONNECT"}"#,
    );
    let frame = message.to_frame();
    let len = u32::from_be_bytes(frame[..4].try_into().expect("4 bytes")) as usize;
    assert_eq!(len, frame.len() - 4);

    let mut buffer = frame.clone();
    let decoded = take_frame(&mut buffer)
        .expect("decodes")
        .expect("complete frame");
    assert_eq!(decoded, message);
    assert_eq!(decoded.text_payload(), Some(r#"{"type":"CONNECT"}"#));
    assert!(buffer.is_empty());
}

#[test]
fn encoding_matches_hand_computed_protobuf() {
    let message = CastMessage::text("s", "r", "n", "p");
    // protocol_version=0 (field 1, varint), source_id, destination_id, namespace,
    // payload_type=STRING (field 5 = 0), payload_utf8 (field 6).
    let expected: &[u8] = &[
        0x08, 0x00, 0x12, 0x01, b's', 0x1a, 0x01, b'r', 0x22, 0x01, b'n', 0x28, 0x00, 0x32, 0x01,
        b'p',
    ];
    assert_eq!(message.encode(), expected);
}

#[test]
fn binary_payload_and_long_varints_roundtrip() {
    let message = CastMessage {
        source: "sender-0".to_owned(),
        destination: "receiver-0".to_owned(),
        namespace: "urn:x-cast:com.google.cast.tp.deviceauth".to_owned(),
        payload: Payload::Binary(vec![0xAB; 300]),
    };
    let decoded = CastMessage::decode(&message.encode()).expect("decodes");
    assert_eq!(decoded, message);
    assert_eq!(decoded.text_payload(), None);
}

#[test]
fn partial_frames_wait_for_more_data() {
    let first = CastMessage::text(
        SENDER_ID,
        RECEIVER_ID,
        NS_MEDIA,
        r#"{"type":"GET_STATUS","requestId":1}"#,
    );
    let second = CastMessage::text(
        SENDER_ID,
        RECEIVER_ID,
        NS_MEDIA,
        r#"{"type":"PLAY","requestId":2}"#,
    );
    let mut stream = first.to_frame();
    stream.extend(second.to_frame());

    let mut buffer = Vec::new();
    let mut decoded = Vec::new();
    for byte in stream {
        buffer.push(byte);
        if let Some(message) = take_frame(&mut buffer).expect("valid stream") {
            decoded.push(message);
        }
    }
    assert_eq!(decoded, vec![first, second]);
    assert!(buffer.is_empty());
    assert!(take_frame(&mut vec![0, 0]).expect("short header").is_none());
}

#[test]
fn oversized_and_garbage_frames_are_rejected() {
    let too_big = u32::try_from(MAX_MESSAGE_SIZE + 1).expect("fits u32");
    let mut buffer = too_big.to_be_bytes().to_vec();
    assert!(take_frame(&mut buffer).is_err());

    let mut garbage = vec![0, 0, 0, 3, 0xFF, 0xFF, 0xFF];
    assert!(take_frame(&mut garbage).is_err());
}

fn media() -> CastMedia {
    CastMedia {
        url: "http://192.168.1.2:8000/m/1.flac".to_owned(),
        mime: "audio/flac".to_owned(),
        title: "Track".to_owned(),
        artist: Some("Artist".to_owned()),
        album: Some("Album".to_owned()),
        art_url: Some("http://192.168.1.2:8000/a/1.jpg".to_owned()),
        duration: Some(Duration::from_millis(181_500)),
        size: None,
        transcoded: false,
    }
}

#[test]
fn load_uses_music_track_metadata() {
    let load = protocol::load("session-1", &media(), Duration::from_secs(10), true);
    assert_eq!(load["type"], "LOAD");
    assert_eq!(load["sessionId"], "session-1");
    assert_eq!(load["autoplay"], true);
    assert_eq!(load["currentTime"], 10.0);
    let info = &load["media"];
    assert_eq!(info["contentId"], "http://192.168.1.2:8000/m/1.flac");
    assert_eq!(info["contentType"], "audio/flac");
    assert_eq!(info["streamType"], "BUFFERED");
    assert_eq!(info["duration"], 181.5);
    assert_eq!(info["metadata"]["metadataType"], 3);
    assert_eq!(info["metadata"]["title"], "Track");
    assert_eq!(info["metadata"]["artist"], "Artist");
    assert_eq!(info["metadata"]["albumName"], "Album");
    assert_eq!(
        info["metadata"]["images"][0]["url"],
        "http://192.168.1.2:8000/a/1.jpg"
    );
}

#[test]
fn queue_and_control_messages() {
    let queue = protocol::queue_load("s", &[media(), media()], 1, false);
    assert_eq!(queue["type"], "QUEUE_LOAD");
    assert_eq!(queue["items"].as_array().map(Vec::len), Some(2));
    assert_eq!(queue["startIndex"], 1);
    assert_eq!(queue["items"][0]["autoplay"], false);

    let insert = protocol::queue_insert(7, &media());
    assert_eq!(insert["type"], "QUEUE_INSERT");
    assert_eq!(insert["mediaSessionId"], 7);
    assert!(insert.get("insertBefore").is_none());

    assert_eq!(
        protocol::queue_remove(7, &[3, 4]),
        json!({"type": "QUEUE_REMOVE", "mediaSessionId": 7, "itemIds": [3, 4]})
    );
    assert_eq!(
        protocol::media_command("PAUSE", 7),
        json!({"type": "PAUSE", "mediaSessionId": 7})
    );
    assert_eq!(
        protocol::seek(7, Duration::from_millis(1500))["currentTime"],
        1.5
    );
    assert_eq!(protocol::set_volume_level(1.5)["volume"]["level"], 1.0);
    assert_eq!(
        protocol::set_volume_muted(true),
        json!({"type": "SET_VOLUME", "volume": {"muted": true}})
    );
}

#[test]
fn parses_receiver_status() {
    let message: Value = serde_json::from_str(&format!(
        r#"{{"type":"RECEIVER_STATUS","requestId":3,"status":{{"applications":[{{"appId":"{DEFAULT_MEDIA_RECEIVER}","displayName":"Default Media Receiver","sessionId":"abc-123","transportId":"web-5","namespaces":[{{"name":"urn:x-cast:com.google.cast.media"}}]}}],"volume":{{"controlType":"master","level":0.35,"muted":false,"stepInterval":0.05}}}}}}"#
    ))
    .expect("json");
    let status = parse_receiver_status(&message);
    assert_eq!(status.apps.len(), 1);
    assert_eq!(status.apps[0].app_id, DEFAULT_MEDIA_RECEIVER);
    assert_eq!(status.apps[0].session_id, "abc-123");
    assert_eq!(status.apps[0].transport_id, "web-5");
    assert_eq!(status.volume, Some(0.35));
    assert_eq!(status.muted, Some(false));
}

#[test]
fn parses_media_status() {
    let playing = json!({"type": "MEDIA_STATUS", "requestId": 0, "status": [{
        "mediaSessionId": 4, "playbackRate": 1, "playerState": "PLAYING", "currentTime": 42.25,
        "currentItemId": 12, "volume": {"level": 1, "muted": false},
        "media": {"contentId": "http://h/m/1.flac", "duration": 181.5}
    }]});
    let status = parse_media_status(&playing).expect("media status");
    assert_eq!(status.media_session_id, 4);
    assert_eq!(status.playback_state(), PlaybackState::Playing);
    assert_eq!(status.current_time, 42.25);
    assert_eq!(status.duration, Some(181.5));
    assert_eq!(status.current_item_id, Some(12));
    assert_eq!(status.content_id.as_deref(), Some("http://h/m/1.flac"));

    let finished = json!({"type": "MEDIA_STATUS", "status": [{"mediaSessionId": 4, "playerState": "IDLE", "idleReason": "FINISHED"}]});
    assert_eq!(
        parse_media_status(&finished).map(|s| s.playback_state()),
        Some(PlaybackState::Finished)
    );
    let cancelled = json!({"type": "MEDIA_STATUS", "status": [{"mediaSessionId": 4, "playerState": "IDLE", "idleReason": "CANCELLED"}]});
    assert_eq!(
        parse_media_status(&cancelled).map(|s| s.playback_state()),
        Some(PlaybackState::Stopped)
    );
    let buffering = json!({"status": [{"mediaSessionId": 4, "playerState": "BUFFERING"}]});
    assert_eq!(
        parse_media_status(&buffering).map(|s| s.playback_state()),
        Some(PlaybackState::Buffering)
    );
    assert!(parse_media_status(&json!({"type": "MEDIA_STATUS", "status": []})).is_none());
}

#[test]
fn parses_item_ids_and_errors() {
    assert_eq!(
        parse_item_ids(&json!({"type": "QUEUE_ITEM_IDS", "itemIds": [1, 2, 3]})),
        vec![1, 2, 3]
    );
    assert!(parse_item_ids(&json!({})).is_empty());
    assert!(media_error(&json!({"type": "LOAD_FAILED", "requestId": 2})).is_some());
    assert!(media_error(&json!({"type": "MEDIA_STATUS"})).is_none());
}
