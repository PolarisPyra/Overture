//! Kodi media centers controlled over JSON-RPC 2.0 on HTTP.
//!
//! Requests are POSTed to `http://<host>:<port>/jsonrpc`. Playback uses the audio playlist
//! (id 0) so that the next track can be queued for gapless transitions. Kodi's web server may
//! require HTTP basic authentication; credentials are supplied by the caller.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::error::{Error, Result};
use crate::http::Http;
use crate::renderer::{
    Capabilities, CastMedia, CastStatus, PlaybackState, Renderer, RendererKind, volume_percent,
};

/// Id of Kodi's audio playlist.
pub const AUDIO_PLAYLIST: u8 = 0;

/// First JSON-RPC API major version (Kodi 19) taking `Player.Seek` as `{ "time": … }`.
const SEEK_TIME_OBJECT_API: u64 = 12;

/// Username and password for Kodi's web server.
#[derive(Clone, PartialEq, Eq)]
pub struct KodiCredentials {
    /// Web server username.
    pub username: String,
    /// Web server password.
    pub password: String,
}

impl fmt::Debug for KodiCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KodiCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

/// Builds a JSON-RPC 2.0 request object.
#[must_use]
pub fn request(method: &str, params: Value, id: u64) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": id })
}

/// Extracts `result` from a JSON-RPC reply.
///
/// # Errors
///
/// Returns a protocol error carrying Kodi's message when the reply holds an `error`.
pub fn parse_reply(reply: &Value) -> Result<Value> {
    if let Some(error) = reply.get("error") {
        let code = error["code"].as_i64().unwrap_or_default();
        let message = error["message"].as_str().unwrap_or("unknown error");
        return Err(Error::protocol(format!("Kodi error {code}: {message}")));
    }
    reply
        .get("result")
        .cloned()
        .ok_or_else(|| Error::protocol("JSON-RPC reply has no result"))
}

/// Converts a Kodi time object (`hours`, `minutes`, `seconds`, `milliseconds`).
#[must_use]
pub fn parse_time(value: &Value) -> Duration {
    let field = |name: &str| value[name].as_u64().unwrap_or(0);
    Duration::from_millis(
        ((field("hours") * 60 + field("minutes")) * 60 + field("seconds")) * 1000
            + field("milliseconds"),
    )
}

/// Builds a Kodi time object.
#[must_use]
pub fn time_object(d: Duration) -> Value {
    let secs = d.as_secs();
    json!({
        "hours": secs / 3600,
        "minutes": (secs / 60) % 60,
        "seconds": secs % 60,
        "milliseconds": d.subsec_millis(),
    })
}

/// Builds `Player.Seek` parameters for the given JSON-RPC API major version.
#[must_use]
pub fn seek_params(player_id: i64, position: Duration, api_major: u64) -> Value {
    let value = if api_major >= SEEK_TIME_OBJECT_API {
        json!({ "time": time_object(position) })
    } else {
        time_object(position)
    };
    json!({ "playerid": player_id, "value": value })
}

/// Player properties read by [`KodiRenderer::status`](Renderer::status).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerProperties {
    /// Position in the track.
    pub time: Duration,
    /// Track length.
    pub total: Duration,
    /// Playback speed: 0 when paused, 1 when playing.
    pub speed: i64,
    /// Index of the current playlist item, -1 when none.
    pub position: i64,
}

/// Parses a `Player.GetProperties` result.
#[must_use]
pub fn parse_player_properties(result: &Value) -> PlayerProperties {
    PlayerProperties {
        time: parse_time(&result["time"]),
        total: parse_time(&result["totaltime"]),
        speed: result["speed"].as_i64().unwrap_or(0),
        position: result["position"].as_i64().unwrap_or(-1),
    }
}

/// A Kodi instance.
#[derive(Debug)]
pub struct KodiRenderer {
    id: String,
    name: String,
    endpoint: String,
    http: Http,
    auth: Option<String>,
    next_id: AtomicU64,
    api_major: OnceLock<u64>,
}

impl KodiRenderer {
    /// Creates a renderer for the Kodi web server at `base_url` (`http://host:port`).
    ///
    /// No request is made until the first command.
    #[must_use]
    pub fn new(
        base_url: &str,
        id: &str,
        name: &str,
        credentials: Option<&KodiCredentials>,
        timeout: Duration,
    ) -> Self {
        let auth = credentials.map(|c| {
            let token = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{}", c.username, c.password));
            format!("Basic {token}")
        });
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            endpoint: format!("{}/jsonrpc", base_url.trim_end_matches('/')),
            http: Http::new(timeout),
            auth,
            next_id: AtomicU64::new(1),
            api_major: OnceLock::new(),
        }
    }

    /// Invokes a JSON-RPC method and returns its `result`.
    ///
    /// # Errors
    ///
    /// Returns an error on HTTP failures (401 when credentials are wrong) and RPC errors.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = request(method, params, id).to_string();
        let mut headers = vec![("Content-Type", "application/json")];
        if let Some(auth) = &self.auth {
            headers.push(("Authorization", auth));
        }
        let (status, text) = self.http.post(&self.endpoint, &headers, &body)?;
        if status != 200 {
            return Err(Error::status(status));
        }
        parse_reply(&serde_json::from_str(&text)?)
    }

    fn api_major(&self) -> u64 {
        if let Some(v) = self.api_major.get() {
            return *v;
        }
        let major = self
            .call("JSONRPC.Version", json!({}))
            .ok()
            .and_then(|r| r["version"]["major"].as_u64())
            .unwrap_or(SEEK_TIME_OBJECT_API);
        *self.api_major.get_or_init(|| major)
    }

    /// The id of the active audio (or any) player, if one is running.
    fn active_player(&self) -> Result<Option<i64>> {
        let players = self.call("Player.GetActivePlayers", json!({}))?;
        let players = players.as_array().cloned().unwrap_or_default();
        let audio = players
            .iter()
            .find(|p| p["type"] == "audio")
            .or_else(|| players.first());
        Ok(audio.and_then(|p| p["playerid"].as_i64()))
    }

    fn require_player(&self) -> Result<i64> {
        self.active_player()?
            .ok_or_else(|| Error::protocol("Kodi has no active player"))
    }

    fn playlist_len(&self) -> Result<i64> {
        let items = self.call("Playlist.GetItems", json!({ "playlistid": AUDIO_PLAYLIST }))?;
        Ok(items["limits"]["total"].as_i64().unwrap_or_else(|| {
            items["items"]
                .as_array()
                .map_or(0, |a| i64::try_from(a.len()).unwrap_or(0))
        }))
    }

    fn properties(&self, player: i64) -> Result<PlayerProperties> {
        let result = self.call(
            "Player.GetProperties",
            json!({ "playerid": player, "properties": ["time", "totaltime", "speed", "position"] }),
        )?;
        Ok(parse_player_properties(&result))
    }
}

impl Renderer for KodiRenderer {
    fn kind(&self) -> RendererKind {
        RendererKind::Kodi
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self) -> Capabilities {
        // Kodi decodes through FFmpeg and plays practically every audio format.
        Capabilities {
            gapless_next: true,
            volume: true,
            mute: true,
            seek: true,
            groups: false,
            formats: Vec::new(),
        }
    }

    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> Result<()> {
        self.call("Playlist.Clear", json!({ "playlistid": AUDIO_PLAYLIST }))?;
        self.call(
            "Playlist.Add",
            json!({ "playlistid": AUDIO_PLAYLIST, "item": { "file": media.url } }),
        )?;
        self.call(
            "Player.Open",
            json!({ "item": { "playlistid": AUDIO_PLAYLIST, "position": 0 } }),
        )?;
        if !start.is_zero() || !autoplay {
            let player = self.require_player()?;
            if !start.is_zero() {
                self.call("Player.Seek", seek_params(player, start, self.api_major()))?;
            }
            if !autoplay {
                self.call(
                    "Player.PlayPause",
                    json!({ "playerid": player, "play": false }),
                )?;
            }
        }
        Ok(())
    }

    fn set_next(&self, media: Option<&CastMedia>) -> Result<()> {
        let current = match self.active_player()? {
            Some(player) => self.properties(player)?.position.max(0),
            None => 0,
        };
        let len = self.playlist_len()?;
        // Remove from the end so earlier indices stay valid.
        for index in (current + 1..len).rev() {
            self.call(
                "Playlist.Remove",
                json!({ "playlistid": AUDIO_PLAYLIST, "position": index }),
            )?;
        }
        if let Some(media) = media {
            self.call(
                "Playlist.Add",
                json!({ "playlistid": AUDIO_PLAYLIST, "item": { "file": media.url } }),
            )?;
        }
        Ok(())
    }

    fn play(&self) -> Result<()> {
        let player = self.require_player()?;
        self.call(
            "Player.PlayPause",
            json!({ "playerid": player, "play": true }),
        )
        .map(drop)
    }

    fn pause(&self) -> Result<()> {
        let player = self.require_player()?;
        self.call(
            "Player.PlayPause",
            json!({ "playerid": player, "play": false }),
        )
        .map(drop)
    }

    fn stop(&self) -> Result<()> {
        match self.active_player()? {
            Some(player) => self
                .call("Player.Stop", json!({ "playerid": player }))
                .map(drop),
            None => Ok(()),
        }
    }

    fn seek(&self, position: Duration) -> Result<()> {
        let player = self.require_player()?;
        self.call(
            "Player.Seek",
            seek_params(player, position, self.api_major()),
        )
        .map(drop)
    }

    fn set_volume(&self, volume: f32) -> Result<()> {
        self.call(
            "Application.SetVolume",
            json!({ "volume": volume_percent(volume) }),
        )
        .map(drop)
    }

    fn set_mute(&self, muted: bool) -> Result<()> {
        self.call("Application.SetMute", json!({ "mute": muted }))
            .map(drop)
    }

    fn status(&self) -> Result<CastStatus> {
        let app = self.call(
            "Application.GetProperties",
            json!({ "properties": ["volume", "muted"] }),
        )?;
        // Kodi volume is an integer percentage; it converts to f32 exactly.
        let volume = app["volume"]
            .as_i64()
            .map(|v| v.clamp(0, 100) as f32 / 100.0);
        let muted = app["muted"].as_bool();
        let Some(player) = self.active_player()? else {
            return Ok(CastStatus {
                volume,
                muted,
                ..CastStatus::default()
            });
        };
        let props = self.properties(player)?;
        let item = self.call(
            "Player.GetItem",
            json!({ "playerid": player, "properties": ["file"] }),
        )?;
        let current_url = item["item"]["file"]
            .as_str()
            .filter(|f| !f.is_empty())
            .map(str::to_owned);
        Ok(CastStatus {
            state: if props.speed == 0 {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            },
            position: props.time,
            duration: (!props.total.is_zero()).then_some(props.total),
            volume,
            muted,
            current_url,
        })
    }
}
