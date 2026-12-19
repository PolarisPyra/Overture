//! Desktop media controls: MPRIS on Linux, so media keys and shell widgets drive Overture.
//!
//! [`MediaControls::start`] registers Overture with the desktop. Simple requests
//! (play, pause, next, seek, volume) arrive as [`MediaCommand`]s on
//! [`MediaControls::commands`]; the rest (stop, shuffle, repeat, rate, raise,
//! quit, open a URI, play a playlist) arrive as [`MediaRequest`]s on
//! [`MediaControls::requests`]. The app publishes its state with
//! [`MediaControls::update_state`] (or the older [`MediaControls::update`]),
//! the playback position with [`MediaControls::set_position`] and
//! [`MediaControls::seeked`], and its playlists with
//! [`MediaControls::set_playlists`].
//!
//! On Linux this implements the `org.mpris.MediaPlayer2`, `.Player` and
//! `.Playlists` interfaces. On other platforms every method is a no-op and no
//! request ever arrives.

// Rust guideline compliant 2026-10-09

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use overture_playback::Repeat;

use crate::{
    settings::{MAX_SPEED, MIN_SPEED},
    tray::Tray,
};

/// A request from the desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MediaCommand {
    /// Play or pause.
    PlayPause,
    /// Start playing.
    Play,
    /// Pause.
    Pause,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
    /// Jump to an absolute position.
    SetPosition(Duration),
    /// Set the volume from 0 to 1.
    SetVolume(f32),
}

/// A request from the desktop beyond the basic transport [`MediaCommand`]s.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaRequest {
    /// Stop playback.
    Stop,
    /// Turn shuffle on or off.
    SetShuffle(bool),
    /// Change the repeat mode.
    SetRepeat(Repeat),
    /// Change the playback speed, already clamped to the supported range.
    SetRate(f64),
    /// Bring the main window to the front.
    Raise,
    /// Quit the app.
    Quit,
    /// Play a file or URL.
    OpenUri(String),
    /// Play the playlist with this app-side id (see [`MediaPlaylist::id`]).
    ActivatePlaylist(String),
}

/// What the desktop shows about the current track (the original, short form).
///
/// Prefer [`MediaState`], which carries ids, artwork and capabilities.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NowPlaying {
    /// Title of the track.
    pub title: String,
    /// Artist of the track.
    pub artist: String,
    /// Album of the track.
    pub album: String,
    /// Length of the track.
    pub duration: Duration,
    /// Whether audio is playing.
    pub playing: bool,
    /// Output volume from 0 to 1.
    pub volume: f32,
    /// Repeat mode.
    pub repeat: Repeat,
    /// Whether shuffle is on.
    pub shuffle: bool,
}

/// Everything the desktop shows about the player and its current track.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaState {
    /// Whether a track is loaded; without one, metadata is empty and play is disabled.
    pub has_track: bool,
    /// Library id of the track, used for its MPRIS track id.
    pub track_id: Option<i64>,
    /// Title of the track.
    pub title: String,
    /// Track artists.
    pub artists: Vec<String>,
    /// Album title.
    pub album: String,
    /// Album artists.
    pub album_artists: Vec<String>,
    /// Genres.
    pub genres: Vec<String>,
    /// Track number on its disc.
    pub track_number: Option<u32>,
    /// Disc number.
    pub disc_number: Option<u32>,
    /// Length of the track; zero when unknown.
    pub duration: Duration,
    /// Local cover image, published as a `file://` URL.
    pub art: Option<PathBuf>,
    /// Remote cover URL, used when [`MediaState::art`] is `None`.
    pub art_url: Option<String>,
    /// Location of the audio: a local path or a URL.
    pub url: Option<String>,
    /// User rating from 0 to 1.
    pub rating: Option<f64>,
    /// Whether audio is playing.
    pub playing: bool,
    /// Whether playback is stopped rather than paused.
    pub stopped: bool,
    /// Output volume from 0 to 1.
    pub volume: f32,
    /// Repeat mode.
    pub repeat: Repeat,
    /// Whether shuffle is on.
    pub shuffle: bool,
    /// Playback speed, 1 being normal.
    pub rate: f64,
    /// Whether [`MediaCommand::Next`] would do anything.
    pub can_go_next: bool,
    /// Whether [`MediaCommand::Previous`] would do anything.
    pub can_go_previous: bool,
    /// Whether the track can seek (false for live streams).
    pub can_seek: bool,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            has_track: false,
            track_id: None,
            title: String::new(),
            artists: Vec::new(),
            album: String::new(),
            album_artists: Vec::new(),
            genres: Vec::new(),
            track_number: None,
            disc_number: None,
            duration: Duration::ZERO,
            art: None,
            art_url: None,
            url: None,
            rating: None,
            playing: false,
            stopped: true,
            volume: 1.0,
            repeat: Repeat::Off,
            shuffle: false,
            rate: 1.0,
            can_go_next: false,
            can_go_previous: false,
            can_seek: false,
        }
    }
}

impl From<NowPlaying> for MediaState {
    fn from(now: NowPlaying) -> Self {
        let has_track = !now.title.is_empty() || !now.duration.is_zero();
        Self {
            has_track,
            title: now.title,
            artists: if now.artist.is_empty() {
                Vec::new()
            } else {
                vec![now.artist]
            },
            album: now.album,
            duration: now.duration,
            playing: now.playing,
            stopped: !has_track,
            volume: now.volume,
            repeat: now.repeat,
            shuffle: now.shuffle,
            can_go_next: has_track,
            can_go_previous: has_track,
            can_seek: !now.duration.is_zero(),
            ..Self::default()
        }
    }
}

impl MediaState {
    /// The MPRIS object path naming the current track.
    ///
    /// Tracks with a library id get `/org/overture/track/<id>`; others get a
    /// path hashed from their title, artists and album, so it stays stable
    /// while the same track plays. Without a track this is the MPRIS
    /// `NoTrack` path.
    #[must_use]
    pub fn track_path(&self) -> String {
        if !self.has_track {
            return NO_TRACK_PATH.to_owned();
        }
        match self.track_id {
            Some(id) if id >= 0 => format!("{TRACK_PREFIX}{id}"),
            Some(id) => format!("{TRACK_PREFIX}n{}", id.unsigned_abs()),
            None => {
                let mut hasher = DefaultHasher::new();
                (&self.title, &self.artists, &self.album, &self.url).hash(&mut hasher);
                format!("{TRACK_PREFIX}h{:016x}", hasher.finish())
            }
        }
    }

    /// The cover image as a URL, local files first.
    #[must_use]
    pub fn art_uri(&self) -> Option<String> {
        self.art
            .as_deref()
            .map(file_url)
            .or_else(|| self.art_url.clone().filter(|url| !url.is_empty()))
    }

    /// The audio location as a URL; plain paths become `file://` URLs.
    #[must_use]
    pub fn url_uri(&self) -> Option<String> {
        let url = self.url.as_deref().filter(|url| !url.is_empty())?;
        Some(if url.contains("://") {
            url.to_owned()
        } else {
            file_url(Path::new(url))
        })
    }

    /// Whether the metadata shown by the desktop differs from `other`'s.
    fn metadata_differs(&self, other: &Self) -> bool {
        self.has_track != other.has_track
            || self.track_id != other.track_id
            || self.title != other.title
            || self.artists != other.artists
            || self.album != other.album
            || self.album_artists != other.album_artists
            || self.genres != other.genres
            || self.track_number != other.track_number
            || self.disc_number != other.disc_number
            || self.duration != other.duration
            || self.art != other.art
            || self.art_url != other.art_url
            || self.url != other.url
            || self.rating != other.rating
    }
}

/// A playlist the desktop can start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaPlaylist {
    /// The app's id, sent back in [`MediaRequest::ActivatePlaylist`].
    pub id: String,
    /// Name shown to the user.
    pub name: String,
    /// Optional local image for the playlist.
    pub icon: Option<PathBuf>,
}

/// The MPRIS path meaning "no track".
const NO_TRACK_PATH: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";
/// Prefix of the object paths naming tracks.
const TRACK_PREFIX: &str = "/org/overture/track/";
/// Prefix of the object paths naming playlists.
const PLAYLIST_PREFIX: &str = "/org/overture/playlist/";

/// A `file://` URL for `path`, percent-encoding everything but unreserved bytes.
#[must_use]
fn file_url(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut url = String::from("file://");
    if !text.starts_with('/') {
        // Windows drive paths need a leading slash: file:///C:/Music.
        url.push('/');
    }
    for byte in text.bytes() {
        match byte {
            b'\\' => url.push('/'),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                url.push(char::from(byte));
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

/// A D-Bus object path for the playlist with app-side `id`.
///
/// Object path elements allow only `[A-Za-z0-9_]`, so every other byte (and
/// `_` itself) is written as `_` plus two hex digits, keeping paths unique.
fn playlist_path(id: &str) -> String {
    let mut path = String::from(PLAYLIST_PREFIX);
    if id.is_empty() {
        path.push('_');
    }
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() {
            path.push(char::from(byte));
        } else {
            path.push_str(&format!("_{byte:02x}"));
        }
    }
    path
}

/// What a relative MPRIS `Seek` should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeekOutcome {
    /// Jump to this position.
    To(Duration),
    /// The seek runs past the end: go to the next track, as MPRIS requires.
    Next,
}

/// Where seeking by `offset_micros` from `position` lands in a track of `length`.
///
/// Seeking before the start lands on the start; an unknown (zero) length
/// never skips to the next track.
fn seek_outcome(position: Duration, offset_micros: i64, length: Duration) -> SeekOutcome {
    let magnitude = Duration::from_micros(offset_micros.unsigned_abs());
    let target = if offset_micros < 0 {
        position.saturating_sub(magnitude)
    } else {
        position.saturating_add(magnitude)
    };
    if !length.is_zero() && target > length {
        SeekOutcome::Next
    } else {
        SeekOutcome::To(target)
    }
}

/// The rate to request for an MPRIS `Rate` write, or `None` to ignore it.
///
/// MPRIS says a rate of zero means pause, which callers handle separately.
fn requested_rate(rate: f64) -> Option<f64> {
    (rate.is_finite() && rate > 0.0).then(|| rate.clamp(f64::from(MIN_SPEED), f64::from(MAX_SPEED)))
}

/// The playback position, extrapolated between updates.
#[derive(Debug, Clone, Copy)]
struct Clock {
    position: Duration,
    since: Instant,
    playing: bool,
    rate: f64,
}

impl Clock {
    fn new(now: Instant) -> Self {
        Self {
            position: Duration::ZERO,
            since: now,
            playing: false,
            rate: 1.0,
        }
    }

    /// The position at `now`, never past `length` when it is known.
    fn at(&self, now: Instant, length: Duration) -> Duration {
        let mut position = self.position;
        if self.playing {
            let elapsed = now.saturating_duration_since(self.since).as_secs_f64() * self.rate;
            position = position
                .saturating_add(Duration::try_from_secs_f64(elapsed).unwrap_or(Duration::ZERO));
        }
        if length.is_zero() {
            position
        } else {
            position.min(length)
        }
    }

    /// Restarts extrapolation from `position` at `now`.
    fn set(&mut self, position: Duration, now: Instant) {
        self.position = position;
        self.since = now;
    }

    /// Freezes the current position and applies new play state and rate.
    fn retime(&mut self, now: Instant, length: Duration, playing: bool, rate: f64) {
        self.position = self.at(now, length);
        self.since = now;
        self.playing = playing;
        self.rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
    }
}

/// A message from [`MediaControls`] to the service thread.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux runs a service")
)]
#[derive(Debug)]
enum Update {
    State(Box<MediaState>),
    Position {
        position: Duration,
        seeked: bool,
    },
    Playlists {
        list: Vec<MediaPlaylist>,
        active: Option<String>,
    },
}

/// A connection to the desktop's media controls.
///
/// Commands arrive on [`MediaControls::commands`] and
/// [`MediaControls::requests`]; state goes out with
/// [`MediaControls::update_state`]. Dropping it unregisters the player.
#[derive(Debug)]
pub struct MediaControls {
    /// Transport requests from the desktop, in arrival order.
    pub commands: async_channel::Receiver<MediaCommand>,
    /// Other requests from the desktop, in arrival order.
    pub requests: async_channel::Receiver<MediaRequest>,
    updates: async_channel::Sender<Update>,
    /// The tray icon, whose clicks also arrive on [`MediaControls::requests`].
    _tray: Tray,
}

impl MediaControls {
    /// Registers with the desktop; `wake` is called whenever a request arrives.
    ///
    /// On Linux the MPRIS service runs on its own thread. If no session bus
    /// is available, the controls stay silent. On every platform this also
    /// shows the tray icon, so call it on the main thread once the event loop
    /// runs.
    #[must_use]
    pub fn start(wake: impl Fn() + Send + 'static) -> Self {
        let (command_sender, commands) = async_channel::unbounded();
        let (request_sender, requests) = async_channel::unbounded();
        let (updates, update_receiver) = async_channel::unbounded();
        let tray = Tray::start(request_sender.clone());
        #[cfg(target_os = "linux")]
        {
            let channels = linux::Channels {
                commands: command_sender,
                requests: request_sender,
                updates: update_receiver,
            };
            // The D-Bus service runs on its own thread so it never blocks a frame.
            let _ = std::thread::Builder::new()
                .name("overture-mpris".into())
                .spawn(move || linux::serve(channels, wake));
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (command_sender, request_sender, update_receiver, wake);
        }
        Self {
            commands,
            requests,
            updates,
            _tray: tray,
        }
    }

    /// Publishes the current track and state from the short [`NowPlaying`] form.
    pub fn update(&self, now: NowPlaying) {
        self.update_state(MediaState::from(now));
    }

    /// Publishes the current track, state and capabilities; unchanged state is not resent.
    ///
    /// A new track restarts the position at zero; call
    /// [`MediaControls::set_position`] afterwards when resuming mid-track.
    pub fn update_state(&self, state: MediaState) {
        let _ = self.updates.try_send(Update::State(Box::new(state)));
    }

    /// Corrects the position after normal playback drift, without telling the desktop.
    ///
    /// The position is extrapolated from playing state and rate in between,
    /// so calling this every few seconds is plenty.
    pub fn set_position(&self, position: Duration) {
        let _ = self.updates.try_send(Update::Position {
            position,
            seeked: false,
        });
    }

    /// Reports a jump in position, emitting MPRIS's `Seeked` signal.
    pub fn seeked(&self, position: Duration) {
        let _ = self.updates.try_send(Update::Position {
            position,
            seeked: true,
        });
    }

    /// Publishes the playlists the desktop may start, and which one is playing.
    pub fn set_playlists(&self, list: Vec<MediaPlaylist>, active: Option<String>) {
        let _ = self.updates.try_send(Update::Playlists { list, active });
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{cell::RefCell, rc::Rc, time::Instant};

    use mpris_server::{
        LocalPlayerInterface, LocalPlaylistsInterface, LocalRootInterface, LocalServer, LoopStatus,
        Metadata, PlaybackRate, PlaybackStatus, Playlist, PlaylistId, PlaylistOrdering,
        PlaylistsProperty, Property, Signal, Time, TrackId, Volume,
        zbus::{self, fdo, zvariant::OwnedObjectPath},
    };

    use super::{
        Clock, MediaCommand, MediaPlaylist, MediaRequest, MediaState, Repeat, SeekOutcome, Update,
        file_url, playlist_path, requested_rate, seek_outcome,
    };
    use crate::settings::{MAX_SPEED, MIN_SPEED};

    /// The channels connecting the service thread to the app.
    pub(super) struct Channels {
        pub(super) commands: async_channel::Sender<MediaCommand>,
        pub(super) requests: async_channel::Sender<MediaRequest>,
        pub(super) updates: async_channel::Receiver<Update>,
    }

    /// What the service knows about the player.
    struct Shared {
        state: MediaState,
        clock: Clock,
        playlists: Vec<MediaPlaylist>,
        active_playlist: Option<String>,
    }

    /// The MPRIS implementation; lives on the service thread only.
    struct Imp {
        commands: async_channel::Sender<MediaCommand>,
        requests: async_channel::Sender<MediaRequest>,
        wake: Rc<dyn Fn()>,
        shared: RefCell<Shared>,
    }

    impl Imp {
        fn command(&self, command: MediaCommand) {
            let _ = self.commands.try_send(command);
            (self.wake)();
        }

        fn request(&self, request: MediaRequest) {
            let _ = self.requests.try_send(request);
            (self.wake)();
        }

        fn position(&self) -> std::time::Duration {
            let shared = self.shared.borrow();
            shared.clock.at(Instant::now(), shared.state.duration)
        }

        fn metadata(&self) -> Metadata {
            metadata(&self.shared.borrow().state)
        }

        fn playlist(&self, list: &MediaPlaylist) -> Option<Playlist> {
            mpris_playlist(list)
        }
    }

    /// Converts a duration to MPRIS time, saturating.
    fn time(duration: std::time::Duration) -> Time {
        Time::from_micros(i64::try_from(duration.as_micros()).unwrap_or(i64::MAX))
    }

    /// The MPRIS metadata map for `state`.
    fn metadata(state: &MediaState) -> Metadata {
        let mut metadata = Metadata::new();
        if !state.has_track {
            metadata.set_trackid(Some(TrackId::NO_TRACK));
            return metadata;
        }
        let track = TrackId::try_from(state.track_path()).unwrap_or(TrackId::NO_TRACK);
        metadata.set_trackid(Some(track));
        metadata.set_title(Some(state.title.clone()));
        if !state.artists.is_empty() {
            metadata.set_artist(Some(state.artists.clone()));
        }
        if !state.album.is_empty() {
            metadata.set_album(Some(state.album.clone()));
        }
        if !state.album_artists.is_empty() {
            metadata.set_album_artist(Some(state.album_artists.clone()));
        }
        if !state.genres.is_empty() {
            metadata.set_genre(Some(state.genres.clone()));
        }
        metadata.set_track_number(state.track_number.and_then(|n| i32::try_from(n).ok()));
        metadata.set_disc_number(state.disc_number.and_then(|n| i32::try_from(n).ok()));
        if !state.duration.is_zero() {
            metadata.set_length(Some(time(state.duration)));
        }
        metadata.set_art_url(state.art_uri());
        metadata.set_url(state.url_uri());
        metadata.set_user_rating(state.rating.map(|rating| rating.clamp(0.0, 1.0)));
        metadata
    }

    fn playback_status(state: &MediaState) -> PlaybackStatus {
        if state.playing {
            PlaybackStatus::Playing
        } else if state.stopped || !state.has_track {
            PlaybackStatus::Stopped
        } else {
            PlaybackStatus::Paused
        }
    }

    fn loop_status(repeat: Repeat) -> LoopStatus {
        match repeat {
            Repeat::Off => LoopStatus::None,
            Repeat::All => LoopStatus::Playlist,
            Repeat::One => LoopStatus::Track,
        }
    }

    fn repeat(status: LoopStatus) -> Repeat {
        match status {
            LoopStatus::None => Repeat::Off,
            LoopStatus::Playlist => Repeat::All,
            LoopStatus::Track => Repeat::One,
        }
    }

    fn mpris_playlist(list: &MediaPlaylist) -> Option<Playlist> {
        Some(Playlist {
            id: OwnedObjectPath::try_from(playlist_path(&list.id)).ok()?,
            name: list.name.clone(),
            icon: list.icon.as_deref().map(file_url).unwrap_or_default(),
        })
    }

    impl LocalRootInterface for Imp {
        async fn raise(&self) -> fdo::Result<()> {
            self.request(MediaRequest::Raise);
            Ok(())
        }

        async fn quit(&self) -> fdo::Result<()> {
            self.request(MediaRequest::Quit);
            Ok(())
        }

        async fn can_quit(&self) -> fdo::Result<bool> {
            Ok(true)
        }

        async fn fullscreen(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn set_fullscreen(&self, _fullscreen: bool) -> zbus::Result<()> {
            Ok(())
        }

        async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn can_raise(&self) -> fdo::Result<bool> {
            Ok(true)
        }

        async fn has_track_list(&self) -> fdo::Result<bool> {
            Ok(false)
        }

        async fn identity(&self) -> fdo::Result<String> {
            Ok("Overture".to_owned())
        }

        async fn desktop_entry(&self) -> fdo::Result<String> {
            Ok("overture".to_owned())
        }

        async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
            Ok(vec![
                "file".to_owned(),
                "http".to_owned(),
                "https".to_owned(),
            ])
        }

        async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
            Ok([
                "audio/mpeg",
                "audio/flac",
                "audio/x-flac",
                "audio/ogg",
                "audio/opus",
                "audio/aac",
                "audio/mp4",
                "audio/x-m4a",
                "audio/wav",
                "audio/x-wav",
                "audio/x-aiff",
                "audio/x-ape",
                "audio/x-wavpack",
                "audio/x-mpegurl",
                "audio/x-scpls",
            ]
            .map(str::to_owned)
            .to_vec())
        }
    }

    impl LocalPlayerInterface for Imp {
        async fn next(&self) -> fdo::Result<()> {
            if self.shared.borrow().state.can_go_next {
                self.command(MediaCommand::Next);
            }
            Ok(())
        }

        async fn previous(&self) -> fdo::Result<()> {
            if self.shared.borrow().state.can_go_previous {
                self.command(MediaCommand::Previous);
            }
            Ok(())
        }

        async fn pause(&self) -> fdo::Result<()> {
            self.command(MediaCommand::Pause);
            Ok(())
        }

        async fn play_pause(&self) -> fdo::Result<()> {
            self.command(MediaCommand::PlayPause);
            Ok(())
        }

        async fn stop(&self) -> fdo::Result<()> {
            self.request(MediaRequest::Stop);
            Ok(())
        }

        async fn play(&self) -> fdo::Result<()> {
            self.command(MediaCommand::Play);
            Ok(())
        }

        async fn seek(&self, offset: Time) -> fdo::Result<()> {
            let (can_seek, length) = {
                let shared = self.shared.borrow();
                (
                    shared.state.can_seek && shared.state.has_track,
                    shared.state.duration,
                )
            };
            if !can_seek {
                return Ok(());
            }
            match seek_outcome(self.position(), offset.as_micros(), length) {
                SeekOutcome::To(position) => self.command(MediaCommand::SetPosition(position)),
                SeekOutcome::Next => self.command(MediaCommand::Next),
            }
            Ok(())
        }

        async fn set_position(&self, track_id: TrackId, position: Time) -> fdo::Result<()> {
            let (current, length, can_seek) = {
                let shared = self.shared.borrow();
                (
                    shared.state.track_path(),
                    shared.state.duration,
                    shared.state.can_seek,
                )
            };
            // MPRIS: ignore stale track ids and positions outside the track.
            if !can_seek || track_id.as_str() != current || position.is_negative() {
                return Ok(());
            }
            let target = std::time::Duration::from_micros(position.as_micros().unsigned_abs());
            if !length.is_zero() && target > length {
                return Ok(());
            }
            self.command(MediaCommand::SetPosition(target));
            Ok(())
        }

        async fn open_uri(&self, uri: String) -> fdo::Result<()> {
            self.request(MediaRequest::OpenUri(uri));
            Ok(())
        }

        async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
            Ok(playback_status(&self.shared.borrow().state))
        }

        async fn loop_status(&self) -> fdo::Result<LoopStatus> {
            Ok(loop_status(self.shared.borrow().state.repeat))
        }

        async fn set_loop_status(&self, status: LoopStatus) -> zbus::Result<()> {
            self.request(MediaRequest::SetRepeat(repeat(status)));
            Ok(())
        }

        async fn rate(&self) -> fdo::Result<PlaybackRate> {
            Ok(self.shared.borrow().state.rate)
        }

        async fn set_rate(&self, rate: PlaybackRate) -> zbus::Result<()> {
            match requested_rate(rate) {
                Some(rate) => self.request(MediaRequest::SetRate(rate)),
                None if rate == 0.0 => self.command(MediaCommand::Pause),
                None => {}
            }
            Ok(())
        }

        async fn shuffle(&self) -> fdo::Result<bool> {
            Ok(self.shared.borrow().state.shuffle)
        }

        async fn set_shuffle(&self, shuffle: bool) -> zbus::Result<()> {
            self.request(MediaRequest::SetShuffle(shuffle));
            Ok(())
        }

        async fn metadata(&self) -> fdo::Result<Metadata> {
            Ok(self.metadata())
        }

        async fn volume(&self) -> fdo::Result<Volume> {
            Ok(f64::from(self.shared.borrow().state.volume))
        }

        async fn set_volume(&self, volume: Volume) -> zbus::Result<()> {
            if volume.is_finite() {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "volume is clamped to 0..=1"
                )]
                let volume = volume.clamp(0.0, 1.0) as f32;
                self.command(MediaCommand::SetVolume(volume));
            }
            Ok(())
        }

        async fn position(&self) -> fdo::Result<Time> {
            Ok(time(self.position()))
        }

        async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
            Ok(f64::from(MIN_SPEED))
        }

        async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
            Ok(f64::from(MAX_SPEED))
        }

        async fn can_go_next(&self) -> fdo::Result<bool> {
            Ok(self.shared.borrow().state.can_go_next)
        }

        async fn can_go_previous(&self) -> fdo::Result<bool> {
            Ok(self.shared.borrow().state.can_go_previous)
        }

        async fn can_play(&self) -> fdo::Result<bool> {
            Ok(self.shared.borrow().state.has_track)
        }

        async fn can_pause(&self) -> fdo::Result<bool> {
            Ok(self.shared.borrow().state.has_track)
        }

        async fn can_seek(&self) -> fdo::Result<bool> {
            let shared = self.shared.borrow();
            Ok(shared.state.has_track && shared.state.can_seek)
        }

        async fn can_control(&self) -> fdo::Result<bool> {
            Ok(true)
        }
    }

    impl LocalPlaylistsInterface for Imp {
        async fn activate_playlist(&self, playlist_id: PlaylistId) -> fdo::Result<()> {
            let id = self
                .shared
                .borrow()
                .playlists
                .iter()
                .find(|list| playlist_path(&list.id) == playlist_id.as_str())
                .map(|list| list.id.clone());
            match id {
                Some(id) => {
                    self.request(MediaRequest::ActivatePlaylist(id));
                    Ok(())
                }
                None => Err(fdo::Error::InvalidArgs(format!(
                    "unknown playlist {}",
                    playlist_id.as_str()
                ))),
            }
        }

        async fn get_playlists(
            &self,
            index: u32,
            max_count: u32,
            order: PlaylistOrdering,
            reverse_order: bool,
        ) -> fdo::Result<Vec<Playlist>> {
            let shared = self.shared.borrow();
            let alphabetical = matches!(order, PlaylistOrdering::Alphabetical);
            let page = super::page_playlists(
                &shared.playlists,
                index,
                max_count,
                alphabetical,
                reverse_order,
            );
            Ok(page
                .into_iter()
                .filter_map(|list| self.playlist(list))
                .collect())
        }

        async fn playlist_count(&self) -> fdo::Result<u32> {
            Ok(u32::try_from(self.shared.borrow().playlists.len()).unwrap_or(u32::MAX))
        }

        async fn orderings(&self) -> fdo::Result<Vec<PlaylistOrdering>> {
            Ok(vec![
                PlaylistOrdering::UserDefined,
                PlaylistOrdering::Alphabetical,
            ])
        }

        async fn active_playlist(&self) -> fdo::Result<Option<Playlist>> {
            let shared = self.shared.borrow();
            Ok(active_playlist(&shared))
        }
    }

    fn active_playlist(shared: &Shared) -> Option<Playlist> {
        let active = shared.active_playlist.as_deref()?;
        shared
            .playlists
            .iter()
            .find(|list| list.id == active)
            .and_then(mpris_playlist)
    }

    /// Runs the MPRIS service until the app drops its [`super::MediaControls`].
    pub(super) fn serve(channels: Channels, wake: impl Fn() + Send + 'static) {
        let Channels {
            commands,
            requests,
            updates,
        } = channels;
        let wake: Rc<dyn Fn()> = Rc::new(wake);
        smol::block_on(async {
            let imp = || Imp {
                commands: commands.clone(),
                requests: requests.clone(),
                wake: Rc::clone(&wake),
                shared: RefCell::new(Shared {
                    state: MediaState::default(),
                    clock: Clock::new(Instant::now()),
                    playlists: Vec::new(),
                    active_playlist: None,
                }),
            };
            // A second running instance already owns the plain name.
            let fallback = format!("overture.instance{}", std::process::id());
            let server = match LocalServer::new_with_playlists("overture", imp()).await {
                Ok(server) => server,
                Err(_) => match LocalServer::new_with_playlists(&fallback, imp()).await {
                    Ok(server) => server,
                    Err(_) => return,
                },
            };
            let publish = async {
                while let Ok(update) = updates.recv().await {
                    apply(&server, update).await;
                }
            };
            smol::future::or(server.run(), publish).await;
        });
    }

    async fn apply(server: &LocalServer<Imp>, update: Update) {
        let imp = server.imp();
        let now = Instant::now();
        match update {
            Update::State(state) => {
                let state = *state;
                let changed = {
                    let mut shared = imp.shared.borrow_mut();
                    let old = std::mem::replace(&mut shared.state, state);
                    let new = &shared.state;
                    let new_track = old.track_path() != new.track_path();
                    let (length, playing, rate) = (new.duration, new.playing, new.rate);
                    let changed = changed_properties(&old, &shared.state);
                    if new_track {
                        shared.clock.set(std::time::Duration::ZERO, now);
                    }
                    shared.clock.retime(now, length, playing, rate);
                    changed
                };
                if !changed.is_empty() {
                    let _ = server.properties_changed(changed).await;
                }
            }
            Update::Position { position, seeked } => {
                {
                    let mut shared = imp.shared.borrow_mut();
                    shared.clock.set(position, now);
                }
                if seeked {
                    let _ = server
                        .emit(Signal::Seeked {
                            position: time(position),
                        })
                        .await;
                }
            }
            Update::Playlists { list, active } => {
                let (count_changed, active_changed, count, active_list) = {
                    let mut shared = imp.shared.borrow_mut();
                    let count_changed = shared.playlists.len() != list.len();
                    let old_active = active_playlist(&shared);
                    shared.playlists = list;
                    shared.active_playlist = active;
                    let new_active = active_playlist(&shared);
                    (
                        count_changed,
                        old_active != new_active,
                        u32::try_from(shared.playlists.len()).unwrap_or(u32::MAX),
                        new_active,
                    )
                };
                let mut properties = Vec::new();
                if count_changed {
                    properties.push(PlaylistsProperty::PlaylistCount(count));
                }
                if active_changed {
                    properties.push(PlaylistsProperty::ActivePlaylist(active_list));
                }
                if !properties.is_empty() {
                    let _ = server.playlists_properties_changed(properties).await;
                }
            }
        }
    }

    /// The player properties that differ between `old` and `new`.
    fn changed_properties(old: &MediaState, new: &MediaState) -> Vec<Property> {
        let mut changed = Vec::new();
        if old.metadata_differs(new) {
            changed.push(Property::Metadata(metadata(new)));
        }
        if playback_status(old) != playback_status(new) {
            changed.push(Property::PlaybackStatus(playback_status(new)));
        }
        if old.volume.to_bits() != new.volume.to_bits() {
            changed.push(Property::Volume(f64::from(new.volume)));
        }
        if old.shuffle != new.shuffle {
            changed.push(Property::Shuffle(new.shuffle));
        }
        if old.repeat != new.repeat {
            changed.push(Property::LoopStatus(loop_status(new.repeat)));
        }
        if old.rate.to_bits() != new.rate.to_bits() {
            changed.push(Property::Rate(new.rate));
        }
        if old.can_go_next != new.can_go_next {
            changed.push(Property::CanGoNext(new.can_go_next));
        }
        if old.can_go_previous != new.can_go_previous {
            changed.push(Property::CanGoPrevious(new.can_go_previous));
        }
        if old.has_track != new.has_track {
            changed.push(Property::CanPlay(new.has_track));
            changed.push(Property::CanPause(new.has_track));
        }
        if (old.has_track && old.can_seek) != (new.has_track && new.can_seek) {
            changed.push(Property::CanSeek(new.has_track && new.can_seek));
        }
        changed
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn loop_status_round_trips() {
            for mode in [Repeat::Off, Repeat::All, Repeat::One] {
                assert_eq!(repeat(loop_status(mode)), mode);
            }
        }

        #[test]
        fn metadata_carries_ids_and_art() {
            let state = MediaState {
                has_track: true,
                track_id: Some(42),
                title: "Song".to_owned(),
                art: Some("/covers/a b.jpg".into()),
                duration: std::time::Duration::from_secs(90),
                ..MediaState::default()
            };
            let metadata = metadata(&state);
            assert_eq!(
                metadata.trackid().map(|id| id.to_string()).as_deref(),
                Some("/org/overture/track/42")
            );
            assert_eq!(
                metadata.art_url(),
                Some("file:///covers/a%20b.jpg".to_owned())
            );
            assert_eq!(metadata.length(), Some(Time::from_secs(90)));
        }

        #[test]
        fn changes_are_detected_per_property() {
            let old = MediaState::default();
            let new = MediaState {
                shuffle: true,
                ..MediaState::default()
            };
            let changed = changed_properties(&old, &new);
            assert_eq!(changed, vec![Property::Shuffle(true)]);
            assert!(changed_properties(&new, &new).is_empty());
        }

        #[test]
        fn playlists_map_to_object_paths() {
            let list = MediaPlaylist {
                id: "mix/1".to_owned(),
                name: "Mix".to_owned(),
                icon: None,
            };
            let playlist = mpris_playlist(&list).unwrap();
            assert_eq!(playlist.id.as_str(), "/org/overture/playlist/mix_2f1");
            assert_eq!(playlist.icon, "");
        }
    }
}

/// One page of `playlists` for MPRIS `GetPlaylists`.
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "only Linux runs a service")
)]
fn page_playlists(
    playlists: &[MediaPlaylist],
    index: u32,
    max_count: u32,
    alphabetical: bool,
    reverse: bool,
) -> Vec<&MediaPlaylist> {
    let mut ordered: Vec<&MediaPlaylist> = playlists.iter().collect();
    if alphabetical {
        ordered.sort_by_cached_key(|list| list.name.to_lowercase());
    }
    if reverse {
        ordered.reverse();
    }
    let start = usize::try_from(index).unwrap_or(usize::MAX);
    let count = usize::try_from(max_count).unwrap_or(usize::MAX);
    ordered.into_iter().skip(start).take(count).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_paths_are_stable_object_paths() {
        let mut state = MediaState {
            has_track: true,
            track_id: Some(7),
            ..MediaState::default()
        };
        assert_eq!(state.track_path(), "/org/overture/track/7");
        state.track_id = Some(-3);
        assert_eq!(state.track_path(), "/org/overture/track/n3");
        state.track_id = None;
        state.title = "Song".to_owned();
        let hashed = state.track_path();
        assert!(hashed.starts_with("/org/overture/track/h"));
        assert_eq!(hashed, state.clone().track_path());
        state.has_track = false;
        assert_eq!(state.track_path(), NO_TRACK_PATH);
    }

    #[test]
    fn file_urls_are_percent_encoded() {
        assert_eq!(
            file_url(Path::new("/music/AC DC/#1.flac")),
            "file:///music/AC%20DC/%231.flac"
        );
        assert_eq!(file_url(Path::new("/é")), "file:///%C3%A9");
        let state = MediaState {
            url: Some("/a b.mp3".to_owned()),
            art_url: Some("https://x/y.jpg".to_owned()),
            ..MediaState::default()
        };
        assert_eq!(state.url_uri().as_deref(), Some("file:///a%20b.mp3"));
        assert_eq!(state.art_uri().as_deref(), Some("https://x/y.jpg"));
    }

    #[test]
    fn playlist_paths_are_unique_and_valid() {
        assert_eq!(playlist_path("abc"), "/org/overture/playlist/abc");
        assert_ne!(playlist_path("a_b"), playlist_path("a-b"));
        assert_eq!(playlist_path(""), "/org/overture/playlist/_");
        assert!(
            playlist_path("ünï code/..")
                .trim_start_matches(PLAYLIST_PREFIX)
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        );
    }

    #[test]
    fn relative_seek_clamps_and_skips() {
        let length = Duration::from_secs(100);
        let at = Duration::from_secs(10);
        assert_eq!(
            seek_outcome(at, 5_000_000, length),
            SeekOutcome::To(Duration::from_secs(15))
        );
        assert_eq!(
            seek_outcome(at, -20_000_000, length),
            SeekOutcome::To(Duration::ZERO)
        );
        assert_eq!(seek_outcome(at, 95_000_000, length), SeekOutcome::Next);
        assert_eq!(
            seek_outcome(at, 95_000_000, Duration::ZERO),
            SeekOutcome::To(Duration::from_secs(105))
        );
    }

    #[test]
    fn rates_are_clamped_and_zero_is_rejected() {
        assert_eq!(requested_rate(1.5), Some(1.5));
        assert_eq!(requested_rate(10.0), Some(f64::from(MAX_SPEED)));
        assert_eq!(requested_rate(0.1), Some(f64::from(MIN_SPEED)));
        assert_eq!(requested_rate(0.0), None);
        assert_eq!(requested_rate(f64::NAN), None);
    }

    #[test]
    fn clock_extrapolates_while_playing() {
        let start = Instant::now();
        let mut clock = Clock::new(start);
        clock.set(Duration::from_secs(10), start);
        let later = start + Duration::from_secs(4);
        assert_eq!(clock.at(later, Duration::ZERO), Duration::from_secs(10));
        clock.retime(start, Duration::ZERO, true, 2.0);
        assert_eq!(clock.at(later, Duration::ZERO), Duration::from_secs(18));
        assert_eq!(
            clock.at(later, Duration::from_secs(12)),
            Duration::from_secs(12)
        );
        clock.retime(later, Duration::ZERO, false, 1.0);
        assert_eq!(
            clock.at(later + Duration::from_secs(9), Duration::ZERO),
            Duration::from_secs(18)
        );
    }

    #[test]
    fn now_playing_converts() {
        let state = MediaState::from(NowPlaying {
            title: "T".to_owned(),
            artist: "A".to_owned(),
            duration: Duration::from_secs(3),
            playing: true,
            ..NowPlaying::default()
        });
        assert!(state.has_track && state.can_seek && state.can_go_next);
        assert_eq!(state.artists, vec!["A".to_owned()]);
        assert!(!MediaState::from(NowPlaying::default()).has_track);
    }

    #[test]
    fn playlists_page_and_sort() {
        let lists: Vec<MediaPlaylist> = ["b", "C", "a"]
            .iter()
            .map(|name| MediaPlaylist {
                id: (*name).to_owned(),
                name: (*name).to_owned(),
                icon: None,
            })
            .collect();
        let names =
            |page: Vec<&MediaPlaylist>| page.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(page_playlists(&lists, 0, 10, true, false)),
            ["a", "b", "C"]
        );
        assert_eq!(names(page_playlists(&lists, 1, 1, false, true)), ["C"]);
        assert!(page_playlists(&lists, 5, 10, false, false).is_empty());
    }

    #[test]
    fn controls_accept_updates_without_a_desktop() {
        let controls = MediaControls::start(|| {});
        controls.update(NowPlaying::default());
        controls.set_position(Duration::from_secs(1));
        controls.seeked(Duration::from_secs(2));
        controls.set_playlists(Vec::new(), None);
        assert!(controls.commands.try_recv().is_err());
    }
}
