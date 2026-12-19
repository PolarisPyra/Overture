//! JSON messages of the Cast receiver and media namespaces.
//!
//! Builders produce request payloads (without `requestId`, which the channel adds);
//! parsers extract the fields this crate uses from `RECEIVER_STATUS` and `MEDIA_STATUS`.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use serde_json::{Value, json};

use crate::renderer::{CastMedia, PlaybackState};

/// Namespace of virtual connections.
pub const NS_CONNECTION: &str = "urn:x-cast:com.google.cast.tp.connection";
/// Namespace of keep-alive pings.
pub const NS_HEARTBEAT: &str = "urn:x-cast:com.google.cast.tp.heartbeat";
/// Namespace of the platform receiver (apps, volume).
pub const NS_RECEIVER: &str = "urn:x-cast:com.google.cast.receiver";
/// Namespace of media playback.
pub const NS_MEDIA: &str = "urn:x-cast:com.google.cast.media";
/// App id of the Default Media Receiver.
pub const DEFAULT_MEDIA_RECEIVER: &str = "CC1AD845";
/// Sender id used by this crate.
pub const SENDER_ID: &str = "sender-0";
/// Id of the platform receiver.
pub const RECEIVER_ID: &str = "receiver-0";

/// `metadataType` of `MusicTrackMediaMetadata`.
const MUSIC_TRACK_METADATA: u8 = 3;

/// Seconds of the next queue item the receiver preloads before the current one ends.
const QUEUE_PRELOAD_SECS: u32 = 20;

/// Builds the `MediaInformation` object for a track.
#[must_use]
pub fn media_information(media: &CastMedia) -> Value {
    let mut metadata = json!({
        "metadataType": MUSIC_TRACK_METADATA,
        "title": media.title,
    });
    if let Some(artist) = &media.artist {
        metadata["artist"] = json!(artist);
    }
    if let Some(album) = &media.album {
        metadata["albumName"] = json!(album);
    }
    if let Some(art) = &media.art_url {
        metadata["images"] = json!([{ "url": art }]);
    }
    let mut info = json!({
        "contentId": media.url,
        "contentUrl": media.url,
        "streamType": "BUFFERED",
        "contentType": media.mime,
        "metadata": metadata,
    });
    if let Some(duration) = media.duration {
        info["duration"] = json!(duration.as_secs_f64());
    }
    info
}

/// Builds a `LOAD` request for the app session `session_id`.
#[must_use]
pub fn load(session_id: &str, media: &CastMedia, start: Duration, autoplay: bool) -> Value {
    json!({
        "type": "LOAD",
        "sessionId": session_id,
        "media": media_information(media),
        "autoplay": autoplay,
        "currentTime": start.as_secs_f64(),
    })
}

/// Builds a `QUEUE_INSERT` request appending `media` to the queue.
#[must_use]
pub fn queue_insert(media_session_id: i64, media: &CastMedia) -> Value {
    json!({
        "type": "QUEUE_INSERT",
        "mediaSessionId": media_session_id,
        "items": [{
            "media": media_information(media),
            "autoplay": true,
            "preloadTime": QUEUE_PRELOAD_SECS,
        }],
    })
}

/// Builds a `QUEUE_LOAD` request playing `items` from `start_index`.
#[must_use]
pub fn queue_load(
    session_id: &str,
    items: &[CastMedia],
    start_index: usize,
    autoplay: bool,
) -> Value {
    let items: Vec<Value> = items
        .iter()
        .map(|m| json!({ "media": media_information(m), "autoplay": autoplay, "preloadTime": QUEUE_PRELOAD_SECS }))
        .collect();
    json!({
        "type": "QUEUE_LOAD",
        "sessionId": session_id,
        "items": items,
        "startIndex": start_index,
        "repeatMode": "REPEAT_OFF",
    })
}

/// Builds a `QUEUE_REMOVE` request.
#[must_use]
pub fn queue_remove(media_session_id: i64, item_ids: &[i64]) -> Value {
    json!({ "type": "QUEUE_REMOVE", "mediaSessionId": media_session_id, "itemIds": item_ids })
}

/// Builds a media command without arguments (`PLAY`, `PAUSE`, `STOP`, `QUEUE_GET_ITEM_IDS`).
#[must_use]
pub fn media_command(kind: &str, media_session_id: i64) -> Value {
    json!({ "type": kind, "mediaSessionId": media_session_id })
}

/// Builds a `SEEK` request.
#[must_use]
pub fn seek(media_session_id: i64, position: Duration) -> Value {
    json!({ "type": "SEEK", "mediaSessionId": media_session_id, "currentTime": position.as_secs_f64() })
}

/// Builds a receiver `SET_VOLUME` request for the level (`0.0..=1.0`).
#[must_use]
pub fn set_volume_level(level: f32) -> Value {
    json!({ "type": "SET_VOLUME", "volume": { "level": f64::from(level.clamp(0.0, 1.0)) } })
}

/// Builds a receiver `SET_VOLUME` request for the mute state.
#[must_use]
pub fn set_volume_muted(muted: bool) -> Value {
    json!({ "type": "SET_VOLUME", "volume": { "muted": muted } })
}

/// A running receiver application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverApp {
    /// Application id, e.g. `CC1AD845`.
    pub app_id: String,
    /// Session id used in `LOAD`.
    pub session_id: String,
    /// Transport id to address media messages to.
    pub transport_id: String,
}

/// The parts of `RECEIVER_STATUS` used here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReceiverStatus {
    /// Running applications.
    pub apps: Vec<ReceiverApp>,
    /// Device volume level.
    pub volume: Option<f64>,
    /// Device mute state.
    pub muted: Option<bool>,
}

/// Parses a `RECEIVER_STATUS` message.
#[must_use]
pub fn parse_receiver_status(message: &Value) -> ReceiverStatus {
    let status = &message["status"];
    let apps = status["applications"]
        .as_array()
        .map(|apps| {
            apps.iter()
                .filter_map(|a| {
                    Some(ReceiverApp {
                        app_id: a["appId"].as_str()?.to_owned(),
                        session_id: a["sessionId"].as_str()?.to_owned(),
                        transport_id: a["transportId"].as_str()?.to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    ReceiverStatus {
        apps,
        volume: status["volume"]["level"].as_f64(),
        muted: status["volume"]["muted"].as_bool(),
    }
}

/// The parts of a `MEDIA_STATUS` entry used here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaStatus {
    /// Media session id for subsequent commands.
    pub media_session_id: i64,
    /// `IDLE`, `PLAYING`, `PAUSED` or `BUFFERING`.
    pub player_state: String,
    /// `FINISHED`, `CANCELLED`, `INTERRUPTED` or `ERROR` when idle.
    pub idle_reason: Option<String>,
    /// Position in seconds.
    pub current_time: f64,
    /// Duration in seconds, when the media is loaded.
    pub duration: Option<f64>,
    /// Queue item currently playing.
    pub current_item_id: Option<i64>,
    /// `contentId` of the current media, when included.
    pub content_id: Option<String>,
    /// Stream volume level.
    pub volume: Option<f64>,
    /// Stream mute state.
    pub muted: Option<bool>,
}

impl MediaStatus {
    /// Maps the player state onto [`PlaybackState`].
    #[must_use]
    pub fn playback_state(&self) -> PlaybackState {
        match self.player_state.as_str() {
            "PLAYING" => PlaybackState::Playing,
            "PAUSED" => PlaybackState::Paused,
            "BUFFERING" | "LOADING" => PlaybackState::Buffering,
            _ if self.idle_reason.as_deref() == Some("FINISHED") => PlaybackState::Finished,
            _ => PlaybackState::Stopped,
        }
    }
}

/// Parses the first entry of a `MEDIA_STATUS` message; `None` when no media session exists.
#[must_use]
pub fn parse_media_status(message: &Value) -> Option<MediaStatus> {
    let status = message["status"].as_array()?.first()?;
    Some(MediaStatus {
        media_session_id: status["mediaSessionId"].as_i64()?,
        player_state: status["playerState"].as_str().unwrap_or("IDLE").to_owned(),
        idle_reason: status["idleReason"].as_str().map(str::to_owned),
        current_time: status["currentTime"].as_f64().unwrap_or(0.0),
        duration: status["media"]["duration"].as_f64().filter(|d| *d > 0.0),
        current_item_id: status["currentItemId"].as_i64(),
        content_id: status["media"]["contentId"].as_str().map(str::to_owned),
        volume: status["volume"]["level"].as_f64(),
        muted: status["volume"]["muted"].as_bool(),
    })
}

/// Item ids from a `QUEUE_ITEM_IDS` reply.
#[must_use]
pub fn parse_item_ids(message: &Value) -> Vec<i64> {
    message["itemIds"]
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

/// Returns an error description when `message` is a media error reply.
#[must_use]
pub fn media_error(message: &Value) -> Option<String> {
    let kind = message["type"].as_str()?;
    matches!(
        kind,
        "LOAD_FAILED" | "LOAD_CANCELLED" | "INVALID_REQUEST" | "INVALID_PLAYER_STATE" | "ERROR"
    )
    .then(|| {
        match message["reason"]
            .as_str()
            .or_else(|| message["detailedErrorCode"].as_str())
        {
            Some(reason) => format!("{kind}: {reason}"),
            None => kind.to_owned(),
        }
    })
}
