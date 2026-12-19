//! Google Cast (Chromecast) playback over the CASTV2 protocol.
//!
//! The sender opens a TLS connection to port 8009, connects to the platform receiver,
//! launches the Default Media Receiver (`CC1AD845`) and drives it through the media
//! namespace. Gapless-ish playback uses the receiver queue: the next track is appended with
//! `QUEUE_INSERT` and preloaded by the device before the current one ends.

// Rust guideline compliant 2026-10-09

mod channel;
pub mod message;
pub mod protocol;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use self::channel::Channel;
use self::protocol::{
    DEFAULT_MEDIA_RECEIVER, MediaStatus, NS_CONNECTION, NS_MEDIA, NS_RECEIVER, RECEIVER_ID,
    ReceiverApp, media_command, media_error, parse_item_ids, parse_media_status,
    parse_receiver_status,
};
use crate::error::{Error, Result};
use crate::renderer::{Capabilities, CastMedia, CastStatus, Renderer, RendererKind};

/// Formats the Default Media Receiver plays (Chrome's audio decoders).
const SUPPORTED_FORMATS: &[&str] = &[
    "audio/mpeg",
    "audio/mp4",
    "audio/aac",
    "audio/flac",
    "audio/wav",
    "audio/ogg",
    "audio/webm",
];

/// How long to wait for the Default Media Receiver to appear after `LAUNCH`.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Default)]
struct State {
    app: Option<ReceiverApp>,
    media_session_id: Option<i64>,
    /// Content URL of each queue item this sender created or saw.
    item_urls: HashMap<i64, String>,
}

/// A Chromecast (or Cast-enabled speaker/group) driven through the Default Media Receiver.
#[derive(Debug)]
pub struct ChromecastRenderer {
    id: String,
    name: String,
    timeout: Duration,
    channel: Channel,
    state: Mutex<State>,
}

impl ChromecastRenderer {
    /// Connects to the Cast device at `addr` (usually port 8009).
    ///
    /// `id` and `name` come from discovery (the mDNS `id` and `fn` TXT records).
    /// `timeout` bounds connecting and each request.
    ///
    /// # Errors
    ///
    /// Returns an error when the TCP or TLS connection cannot be established.
    pub fn connect(addr: SocketAddr, id: &str, name: &str, timeout: Duration) -> Result<Self> {
        let channel = Channel::connect(addr, timeout)?;
        Ok(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            timeout,
            channel,
            state: Mutex::new(State::default()),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn receiver_request(&self, payload: Value) -> Result<Value> {
        self.channel
            .request(NS_RECEIVER, RECEIVER_ID, payload, self.timeout)
    }

    /// Returns the running Default Media Receiver, launching and connecting it if needed.
    fn ensure_app(&self) -> Result<ReceiverApp> {
        if let Some(app) = self.state().app.clone()
            && !self.channel.transport_closed(&app.transport_id)
        {
            return Ok(app);
        }
        let find = |status: &Value| {
            parse_receiver_status(status)
                .apps
                .into_iter()
                .find(|a| a.app_id == DEFAULT_MEDIA_RECEIVER)
        };
        let mut app = find(&self.receiver_request(json!({ "type": "GET_STATUS" }))?);
        if app.is_none() {
            let reply = self
                .receiver_request(json!({ "type": "LAUNCH", "appId": DEFAULT_MEDIA_RECEIVER }))?;
            if reply["type"] == "LAUNCH_ERROR" {
                return Err(Error::protocol(format!(
                    "launch failed: {}",
                    reply["reason"]
                )));
            }
            app = find(&reply);
            let deadline = Instant::now() + LAUNCH_TIMEOUT;
            while app.is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(300));
                app = find(&self.receiver_request(json!({ "type": "GET_STATUS" }))?);
            }
        }
        let app = app.ok_or_else(|| Error::timeout("Default Media Receiver did not start"))?;
        self.channel.reset_transport(&app.transport_id);
        self.channel.send(
            NS_CONNECTION,
            &app.transport_id,
            &json!({ "type": "CONNECT" }),
        )?;
        let mut state = self.state();
        if state.app.as_ref().map(|a| &a.session_id) != Some(&app.session_id) {
            state.media_session_id = None;
            state.item_urls.clear();
        }
        state.app = Some(app.clone());
        Ok(app)
    }

    /// Sends a media request and records the media session and item URLs it reports.
    fn media_request(&self, payload: Value) -> Result<Value> {
        let app = self.ensure_app()?;
        let reply = self
            .channel
            .request(NS_MEDIA, &app.transport_id, payload, self.timeout)?;
        if let Some(error) = media_error(&reply) {
            return Err(Error::protocol(error));
        }
        if let Some(status) = parse_media_status(&reply) {
            self.remember(&status);
        }
        Ok(reply)
    }

    fn remember(&self, status: &MediaStatus) {
        let mut state = self.state();
        state.media_session_id = Some(status.media_session_id);
        if let (Some(item), Some(url)) = (status.current_item_id, &status.content_id) {
            state.item_urls.insert(item, url.clone());
        }
    }

    fn media_status(&self) -> Result<Option<MediaStatus>> {
        let reply = self.media_request(json!({ "type": "GET_STATUS" }))?;
        Ok(parse_media_status(&reply))
    }

    fn media_session_id(&self) -> Result<i64> {
        if let Some(id) = self.state().media_session_id {
            return Ok(id);
        }
        self.media_status()?
            .map(|s| s.media_session_id)
            .ok_or_else(|| Error::protocol("no media session is active"))
    }

    fn command(&self, kind: &str) -> Result<()> {
        let session = self.media_session_id()?;
        self.media_request(media_command(kind, session)).map(drop)
    }

    fn queue_item_ids(&self, session: i64) -> Result<Vec<i64>> {
        Ok(parse_item_ids(&self.media_request(media_command(
            "QUEUE_GET_ITEM_IDS",
            session,
        ))?))
    }

    /// Loads several tracks as the receiver queue, starting at `start_index`.
    ///
    /// # Errors
    ///
    /// Returns an error when the receiver rejects the queue.
    pub fn load_queue(
        &self,
        items: &[CastMedia],
        start_index: usize,
        autoplay: bool,
    ) -> Result<()> {
        let app = self.ensure_app()?;
        self.media_request(protocol::queue_load(
            &app.session_id,
            items,
            start_index,
            autoplay,
        ))?;
        let session = self.media_session_id()?;
        let ids = self.queue_item_ids(session)?;
        let mut state = self.state();
        for (id, media) in ids.iter().zip(items) {
            state.item_urls.insert(*id, media.url.clone());
        }
        Ok(())
    }
}

impl Renderer for ChromecastRenderer {
    fn kind(&self) -> RendererKind {
        RendererKind::Chromecast
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            gapless_next: true,
            volume: true,
            mute: true,
            seek: true,
            groups: false,
            formats: SUPPORTED_FORMATS.iter().map(|f| (*f).to_owned()).collect(),
        }
    }

    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> Result<()> {
        let app = self.ensure_app()?;
        self.state().item_urls.clear();
        let reply = self.media_request(protocol::load(&app.session_id, media, start, autoplay))?;
        if let Some(status) = parse_media_status(&reply)
            && let Some(item) = status.current_item_id
        {
            self.state().item_urls.insert(item, media.url.clone());
        }
        Ok(())
    }

    fn set_next(&self, media: Option<&CastMedia>) -> Result<()> {
        let session = self.media_session_id()?;
        let current = self.media_status()?.and_then(|s| s.current_item_id);
        let before = self.queue_item_ids(session)?;
        let position = current.and_then(|c| before.iter().position(|id| *id == c));
        let stale: Vec<i64> = match position {
            Some(p) => before[p + 1..].to_vec(),
            None => Vec::new(),
        };
        if !stale.is_empty() {
            self.media_request(protocol::queue_remove(session, &stale))?;
        }
        if let Some(media) = media {
            self.media_request(protocol::queue_insert(session, media))?;
            let after = self.queue_item_ids(session)?;
            let mut state = self.state();
            for id in after.iter().filter(|id| !before.contains(id)) {
                state.item_urls.insert(*id, media.url.clone());
            }
        }
        Ok(())
    }

    fn play(&self) -> Result<()> {
        self.command("PLAY")
    }

    fn pause(&self) -> Result<()> {
        self.command("PAUSE")
    }

    fn stop(&self) -> Result<()> {
        self.command("STOP")
    }

    fn seek(&self, position: Duration) -> Result<()> {
        let session = self.media_session_id()?;
        self.media_request(protocol::seek(session, position))
            .map(drop)
    }

    fn set_volume(&self, volume: f32) -> Result<()> {
        self.receiver_request(protocol::set_volume_level(volume))
            .map(drop)
    }

    fn set_mute(&self, muted: bool) -> Result<()> {
        self.receiver_request(protocol::set_volume_muted(muted))
            .map(drop)
    }

    fn status(&self) -> Result<CastStatus> {
        if self.channel.is_closed() {
            return Err(Error::closed());
        }
        let receiver =
            parse_receiver_status(&self.receiver_request(json!({ "type": "GET_STATUS" }))?);
        let running = receiver
            .apps
            .iter()
            .any(|a| a.app_id == DEFAULT_MEDIA_RECEIVER);
        // Narrowing the device's f64 volume to the f32 API is intended.
        let volume = receiver.volume.map(|v| v as f32);
        if !running {
            self.state().app = None;
            return Ok(CastStatus {
                volume,
                muted: receiver.muted,
                ..CastStatus::default()
            });
        }
        let Some(media) = self.media_status()? else {
            return Ok(CastStatus {
                volume,
                muted: receiver.muted,
                ..CastStatus::default()
            });
        };
        let current_url = media.content_id.clone().or_else(|| {
            media
                .current_item_id
                .and_then(|id| self.state().item_urls.get(&id).cloned())
        });
        Ok(CastStatus {
            state: media.playback_state(),
            position: Duration::try_from_secs_f64(media.current_time).unwrap_or_default(),
            duration: media
                .duration
                .and_then(|d| Duration::try_from_secs_f64(d).ok()),
            volume,
            muted: receiver.muted,
            current_url,
        })
    }
}
