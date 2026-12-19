//! Playing on network devices: Chromecast, UPnP/DLNA renderers, Sonos and Kodi.
//!
//! The local engine stays the clock while casting: it keeps playing muted,
//! so the queue, gapless advance, scrobbling and the scrubber all work as
//! usual, and every change is mirrored to the device. Track changes load
//! the new track on the device from a small HTTP server, pause, resume and
//! seek follow, and the volume slider drives the device instead.
//!
//! Device calls block on the network, so one worker thread per connection
//! runs them in order.

// Rust guideline compliant 2026-10-09

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

use async_channel::{Receiver, Sender};
use gpui::{AsyncApp, Context, SharedString, WeakEntity};
use overture_cast::{
    CastMedia, ConnectOptions, Discovery, DiscoveryConfig, DiscoveryEvent, MediaServer, Renderer,
    ServerConfig, Target, Transcode, connect,
};
use overture_library::{TrackId, cover_for};
use overture_playback::PlayerState;
use overture_system::settings::{CastSettings, TranscodeFormat};

use super::Store;

/// A device music can be played on, for the "Play on" menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastTarget {
    /// Stable identifier, passed to [`Store::cast_to`].
    pub id: SharedString,
    /// Name the device advertises.
    pub name: SharedString,
    /// Protocol family, such as "Chromecast" or "Sonos".
    pub kind: SharedString,
}

/// What the store mirrors to the device.
#[derive(Debug, Default)]
pub(super) struct CastState {
    /// The device search, started when first needed.
    discovery: Option<Discovery>,
    /// Whether the device search is starting.
    discovering: bool,
    /// The device played on, while connecting or connected.
    active: Option<Active>,
}

/// A device being played on.
#[derive(Debug)]
struct Active {
    /// Its identifier.
    id: SharedString,
    /// Its name.
    name: SharedString,
    /// Commands for the worker; `None` while connecting.
    commands: Option<Sender<Command>>,
    /// The track last loaded on it.
    loaded: Option<TrackId>,
    /// Whether it was last told to play.
    playing: bool,
    /// Its volume, shown by the volume slider.
    volume: f32,
}

/// What the worker asks the device to do.
#[derive(Debug)]
enum Command {
    Load(Box<Load>),
    Play,
    Pause,
    Stop,
    Seek(Duration),
    Volume(f32),
}

/// A track to load on the device.
#[derive(Debug)]
struct Load {
    path: PathBuf,
    title: String,
    artist: String,
    album: String,
    duration: Duration,
    start: Duration,
    autoplay: bool,
}

impl Store {
    /// The devices found on the network, by name; empty until [`Store::discover_cast_targets`].
    #[must_use]
    pub fn cast_targets(&self) -> Vec<CastTarget> {
        self.shell
            .cast
            .discovery
            .as_ref()
            .map(|discovery| discovery.targets().iter().map(cast_target).collect())
            .unwrap_or_default()
    }

    /// The device played on, with whether it is still connecting.
    #[must_use]
    pub fn cast_active(&self) -> Option<(CastTarget, bool)> {
        let active = self.shell.cast.active.as_ref()?;
        let kind = self
            .shell
            .cast
            .discovery
            .as_ref()
            .and_then(|discovery| discovery.target(&active.id))
            .map(|target| SharedString::from(target.kind.to_string()))
            .unwrap_or_default();
        Some((
            CastTarget {
                id: active.id.clone(),
                name: active.name.clone(),
                kind,
            },
            active.commands.is_none(),
        ))
    }

    /// Whether the network is being searched for devices.
    #[must_use]
    pub fn is_discovering_cast_targets(&self) -> bool {
        self.shell.cast.discovering || self.shell.cast.discovery.is_some()
    }

    /// Starts searching the network for devices, or searches again right away.
    pub fn discover_cast_targets(&mut self, cx: &mut Context<Self>) {
        if let Some(discovery) = &self.shell.cast.discovery {
            discovery.refresh();
            return;
        }
        if self.shell.cast.discovering {
            return;
        }
        self.shell.cast.discovering = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let started = cx
                .background_executor()
                .spawn(async { Discovery::start(DiscoveryConfig::default()) })
                .await;
            let events = this
                .update(cx, |store, cx| {
                    store.shell.cast.discovering = false;
                    cx.notify();
                    match started {
                        Ok(discovery) => {
                            let events = discovery.events().clone();
                            store.shell.cast.discovery = Some(discovery);
                            Some(events)
                        }
                        Err(error) => {
                            store.error =
                                Some(format!("Cannot search for devices: {error}").into());
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            let Some(events) = events else {
                return;
            };
            while let Ok(event) = events.recv().await {
                if this
                    .update(cx, |store, cx| store.discovered(&event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Plays on the device `id`, or back on this computer for `None`.
    pub fn cast_to(&mut self, id: Option<SharedString>, cx: &mut Context<Self>) {
        if self.shell.cast.active.as_ref().map(|active| &active.id) == id.as_ref() {
            return;
        }
        self.disconnect_cast(cx);
        self.config.cast.last_target = id.as_ref().map(ToString::to_string);
        self.save_later(cx);
        let Some(id) = id else {
            return;
        };
        let Some(target) = self
            .shell
            .cast
            .discovery
            .as_ref()
            .and_then(|discovery| discovery.target(&id))
        else {
            self.error = Some("That device is no longer on the network".into());
            cx.notify();
            return;
        };
        let name = SharedString::from(target.name.clone());
        self.shell.cast.active = Some(Active {
            id: id.clone(),
            name: name.clone(),
            commands: None,
            loaded: None,
            playing: false,
            volume: self.config.volume,
        });
        cx.notify();
        let settings = self.config.cast.clone();
        let (failures, failed) = async_channel::unbounded::<String>();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let connected = cx
                .background_executor()
                .spawn(async move {
                    // Kodi servers needing a password are not supported: no credentials are stored.
                    let renderer = connect(&target, &ConnectOptions::default())
                        .map_err(|error| error.to_string())?;
                    let server = MediaServer::start(ServerConfig::new())
                        .map_err(|error| error.to_string())?;
                    spawn_worker(renderer, server, target.address, settings, failures)
                        .map_err(|error| error.to_string())
                })
                .await;
            let connected = this.update(cx, |store, cx| {
                let still_wanted = store
                    .shell
                    .cast
                    .active
                    .as_ref()
                    .is_some_and(|active| active.id == id && active.commands.is_none());
                if !still_wanted {
                    return false;
                }
                match connected {
                    Ok(commands) => {
                        if let Some(active) = &mut store.shell.cast.active {
                            active.commands = Some(commands);
                        }
                        store.controller.set_volume(0.0);
                        let volume = store.config.volume;
                        store.send_cast(Command::Volume(volume));
                        store.sync(cx);
                        true
                    }
                    Err(error) => {
                        store.shell.cast.active = None;
                        store.error = Some(format!("Cannot play on {name}: {error}").into());
                        cx.notify();
                        false
                    }
                }
            });
            if !connected.unwrap_or(false) {
                return;
            }
            while let Ok(error) = failed.recv().await {
                let _ = this.update(cx, |store, cx| {
                    store.error = Some(format!("Playing on {name}: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Reconnects to the last device when the settings ask for it.
    pub(super) fn start_cast(&mut self, cx: &mut Context<Self>) {
        let settings = &self.config.cast;
        if settings.discovery && settings.reconnect_on_start && settings.last_target.is_some() {
            self.discover_cast_targets(cx);
        }
    }

    /// Volume for the engine, or for the device while casting.
    pub(super) fn apply_volume(&mut self, volume: f32) {
        let casting = match &mut self.shell.cast.active {
            Some(active) => {
                active.volume = volume;
                true
            }
            None => false,
        };
        if casting {
            self.controller.set_volume(0.0);
            self.send_cast(Command::Volume(volume));
        } else {
            self.controller.set_volume(volume);
        }
    }

    /// Mirrors `player` to the device, and shows the device's volume instead of the muted engine's.
    pub(super) fn mirror_cast(&mut self, player: &mut PlayerState, _cx: &mut Context<Self>) {
        let Some(active) = &mut self.shell.cast.active else {
            return;
        };
        player.volume = active.volume;
        if active.commands.is_none() {
            return;
        }
        let mut commands = Vec::new();
        if player.track != active.loaded {
            active.loaded = player.track;
            active.playing = player.playing;
            match player
                .track
                .and_then(|id| self.library.index_of(id))
                .map(|index| &self.library.tracks[index])
            {
                Some(track) => commands.push(Command::Load(Box::new(Load {
                    path: track.path.clone(),
                    title: track.title.to_string(),
                    artist: track.artist.to_string(),
                    album: track.album.to_string(),
                    duration: track.duration,
                    start: player.position,
                    autoplay: player.playing,
                }))),
                None => commands.push(Command::Stop),
            }
        } else if player.playing != active.playing {
            active.playing = player.playing;
            commands.push(if player.playing {
                Command::Play
            } else {
                Command::Pause
            });
        }
        for command in commands {
            self.send_cast(command);
        }
    }

    /// Moves the device to `position` too.
    pub(super) fn cast_seek(&mut self, position: Duration) {
        self.send_cast(Command::Seek(position));
    }

    /// Hands `command` to the device's worker, when connected.
    fn send_cast(&self, command: Command) {
        if let Some(commands) = self
            .shell
            .cast
            .active
            .as_ref()
            .and_then(|active| active.commands.as_ref())
        {
            let _ = commands.try_send(command);
        }
    }

    /// Stops the device and plays here again.
    fn disconnect_cast(&mut self, cx: &mut Context<Self>) {
        if self.shell.cast.active.is_none() {
            return;
        }
        self.send_cast(Command::Stop);
        // Dropping the sender ends the worker after the stop.
        self.shell.cast.active = None;
        self.controller.set_volume(self.config.volume);
        self.sync(cx);
    }

    /// Follows a change in the devices found.
    fn discovered(&mut self, event: &DiscoveryEvent, cx: &mut Context<Self>) {
        match event {
            DiscoveryEvent::Found(target) | DiscoveryEvent::Updated(target) => {
                let wanted = self.config.cast.reconnect_on_start
                    && self.shell.cast.active.is_none()
                    && self.config.cast.last_target.as_deref() == Some(target.id.as_str());
                if wanted {
                    // Reconnect only once per start.
                    self.config.cast.reconnect_on_start = false;
                    self.cast_to(Some(target.id.clone().into()), cx);
                    self.config.cast.reconnect_on_start = true;
                }
            }
            DiscoveryEvent::Lost { id } => {
                if self
                    .shell
                    .cast
                    .active
                    .as_ref()
                    .is_some_and(|active| active.id.as_ref() == id)
                {
                    let name = self
                        .shell
                        .cast
                        .active
                        .as_ref()
                        .map(|active| active.name.clone())
                        .unwrap_or_default();
                    self.disconnect_cast(cx);
                    self.error = Some(format!("{name} left the network").into());
                }
            }
        }
        cx.notify();
    }
}

/// The menu entry for `target`.
fn cast_target(target: &Target) -> CastTarget {
    CastTarget {
        id: target.id.clone().into(),
        name: target.name.clone().into(),
        kind: target.kind.to_string().into(),
    }
}

/// Starts the thread that drives `renderer`, serving tracks from `server`.
///
/// Errors are reported on `failures`; the thread ends when the returned sender is dropped.
fn spawn_worker(
    renderer: Arc<dyn Renderer>,
    server: MediaServer,
    address: IpAddr,
    settings: CastSettings,
    failures: Sender<String>,
) -> std::io::Result<Sender<Command>> {
    let (commands, received) = async_channel::unbounded();
    thread::Builder::new()
        .name("cast-renderer".to_owned())
        .spawn(move || {
            work(
                &*renderer, &server, address, &settings, &received, &failures,
            )
        })?;
    Ok(commands)
}

/// Runs commands on the device until the store drops the connection.
fn work(
    renderer: &dyn Renderer,
    server: &MediaServer,
    address: IpAddr,
    settings: &CastSettings,
    commands: &Receiver<Command>,
    failures: &Sender<String>,
) {
    let mut stopped = false;
    while let Ok(command) = commands.recv_blocking() {
        let result = match command {
            Command::Load(load) => {
                stopped = false;
                load_on(renderer, server, address, settings, &load)
            }
            Command::Play => renderer.play().map_err(|error| error.to_string()),
            Command::Pause => renderer.pause().map_err(|error| error.to_string()),
            Command::Stop => {
                stopped = true;
                renderer.stop().map_err(|error| error.to_string())
            }
            Command::Seek(position) if !stopped => {
                renderer.seek(position).map_err(|error| error.to_string())
            }
            Command::Seek(_) => Ok(()),
            Command::Volume(volume) => {
                if renderer.capabilities().volume {
                    renderer
                        .set_volume(volume)
                        .map_err(|error| error.to_string())
                } else {
                    Ok(())
                }
            }
        };
        if let Err(error) = result {
            let _ = failures.try_send(error);
        }
    }
    let _ = renderer.stop();
}

/// Shares the track of `load` and plays it on the device.
fn load_on(
    renderer: &dyn Renderer,
    server: &MediaServer,
    address: IpAddr,
    settings: &CastSettings,
    load: &Load,
) -> Result<(), String> {
    server.clear();
    let mime = audio_mime(&load.path);
    let transcode = (settings.transcode && !renderer.capabilities().supports_mime(mime))
        .then(|| transcode_for(settings.transcode_settings.format));
    let token = server.add_track(&load.path, mime, transcode, Some(load.duration));
    let url = server
        .url(&token, address)
        .map_err(|error| error.to_string())?;
    let art_url = cover_for(&load.path).and_then(|bytes| {
        let mime = image_mime(&bytes);
        let art = server.add_artwork(bytes, mime);
        server.url(&art, address).ok()
    });
    let media = CastMedia {
        url,
        mime: server
            .served_mime(&token)
            .unwrap_or_else(|| mime.to_owned()),
        title: load.title.clone(),
        artist: (!load.artist.is_empty()).then(|| load.artist.clone()),
        album: (!load.album.is_empty()).then(|| load.album.clone()),
        art_url,
        duration: Some(load.duration),
        size: server.served_size(&token),
        transcoded: transcode.is_some(),
    };
    renderer
        .load(&media, load.start, load.autoplay)
        .map_err(|error| error.to_string())
}

/// The conversion the media server can do closest to `format`.
///
/// The server converts to FLAC, WAV and MP3 only; lossy targets become MP3.
fn transcode_for(format: TranscodeFormat) -> Transcode {
    match format {
        TranscodeFormat::Flac => Transcode::Flac,
        TranscodeFormat::Original
        | TranscodeFormat::Opus
        | TranscodeFormat::Mp3
        | TranscodeFormat::Aac => Transcode::Mp3,
    }
}

/// The MIME type of the audio file at `path`, by extension.
fn audio_mime(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match extension.as_str() {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "m4a" | "m4b" | "mp4" | "aac" | "alac" => "audio/mp4",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        "wv" => "audio/x-wavpack",
        "ape" => "audio/x-ape",
        "dsf" | "dff" => "audio/x-dsd",
        "wma" => "audio/x-ms-wma",
        _ => "application/octet-stream",
    }
}

/// The MIME type of the image in `bytes`, JPEG when unknown.
fn image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(b"GIF8") {
        "image/gif"
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_types_follow_the_extension() {
        assert_eq!(audio_mime(Path::new("/a/b.FLAC")), "audio/flac");
        assert_eq!(audio_mime(Path::new("/a/b.mp3")), "audio/mpeg");
        assert_eq!(audio_mime(Path::new("/a/b.opus")), "audio/ogg");
        assert_eq!(audio_mime(Path::new("/a/b.m4a")), "audio/mp4");
        assert_eq!(audio_mime(Path::new("/a/b")), "application/octet-stream");
    }

    #[test]
    fn lossy_targets_become_mp3() {
        assert_eq!(transcode_for(TranscodeFormat::Flac), Transcode::Flac);
        assert_eq!(transcode_for(TranscodeFormat::Opus), Transcode::Mp3);
        assert_eq!(transcode_for(TranscodeFormat::Original), Transcode::Mp3);
    }

    #[test]
    fn images_are_typed_by_their_header() {
        assert_eq!(image_mime(b"\x89PNG\r\n"), "image/png");
        assert_eq!(image_mime(&[0xff, 0xd8]), "image/jpeg");
    }
}
