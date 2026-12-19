//! The desktop around the player: media controls, later launches and the control API.
//!
//! After every change the store publishes its state here ([`Store::publish`]):
//! to the desktop's media controls with the cover as a file, to the local
//! control API, and to the cast target. Requests come back the other way:
//! MPRIS requests beyond play and pause, the arguments of later launches of
//! the app, and commands sent to the API.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hasher as _},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, Instant},
};

use gpui::{AppContext as _, AsyncApp, Context, Global, Task, WeakEntity};
use overture_library::{Library, ScanOptions, Track, TrackId, cover_for, reread};
use overture_playback::{PlayerState, Repeat};
use overture_system::{
    MediaPlaylist, MediaRequest, MediaState,
    api::{ApiCommand, ApiServer, ApiStatus, ApiTrack, ensure_token},
    artwork_cache_dir,
    instance::{LaunchAction, LaunchArgs, PrimaryInstance},
    secrets::Secrets,
};

use super::{Store, StoreEvent};

/// How often the position the API reports is refreshed.
const API_POSITION_INTERVAL: Duration = Duration::from_secs(1);
/// How often launches waiting for the library check whether it has loaded.
const LIBRARY_WAIT: Duration = Duration::from_millis(250);
/// Prefix of the ids the desktop gets for playlists.
const PLAYLIST_PREFIX: &str = "playlist-";

/// Launches of the app, handed from startup to the store.
///
/// `app::run` installs it as a global once this process is the primary
/// instance; the store takes the first launch's arguments and listens for
/// the ones that later launches forward.
#[derive(Debug, Default)]
pub struct LaunchInbox {
    /// The listener for later launches; it stops when dropped, so the global keeps it.
    pub primary: Option<PrimaryInstance>,
    /// What this launch asked for; handled once the library is loaded.
    pub first: Option<LaunchArgs>,
}

impl Global for LaunchInbox {}

/// What the desktop module keeps between changes.
#[derive(Default)]
pub(super) struct DesktopState {
    session_tracks: Vec<Track>,
    opening: Option<Task<()>>,
    /// Cover files written for the desktop, by the audio file they come from; `None` without a cover.
    art: HashMap<PathBuf, Option<PathBuf>>,
    /// Audio files whose cover is being written.
    art_pending: HashSet<PathBuf>,
    /// Whether playback was stopped rather than paused.
    pub stopped: bool,
    /// Launches waiting for the library to load.
    pending: Vec<LaunchArgs>,
    /// Whether a task waits for the library to hand it [`DesktopState::pending`].
    waiting: bool,
    /// The running control API.
    api: Option<ApiServer>,
    /// Command and position tasks of the running API.
    api_tasks: Vec<Task<()>>,
    /// What the API reports, refreshed on every change.
    api_status: Arc<RwLock<ApiStatus>>,
    /// Grows with each API restart, so a start that was superseded is dropped.
    api_generation: u64,
    /// The volume before muting, restored by unmuting.
    pub unmuted: Option<f32>,
    /// Whether the mini player window is open.
    pub mini_player_open: bool,
    /// When the sleep timer pauses playback, and the task that will.
    pub sleep: Option<(Instant, Task<()>)>,
    /// The playlists last sent to the desktop.
    playlists: Vec<MediaPlaylist>,
    /// The A-B loop being repeated or marked.
    pub ab: Option<super::ab_loop::AbLoop>,
    /// Seeks back to A while a whole loop is marked.
    pub ab_task: Option<Task<()>>,
}

impl std::fmt::Debug for DesktopState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopState")
            .field("covers", &self.art.len())
            .field("stopped", &self.stopped)
            .field("pending", &self.pending.len())
            .field("api", &self.api)
            .field("mini_player_open", &self.mini_player_open)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Starts listening to the desktop, to later launches and to the API.
    pub(super) fn start_shell(&mut self, cx: &mut Context<Self>) {
        let requests = self.media.requests.clone();
        self._tasks.push(
            cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                while let Ok(request) = requests.recv().await {
                    if this
                        .update(cx, |store, cx| store.request(request, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }),
        );
        if cx.has_global::<LaunchInbox>() {
            let inbox = cx.global_mut::<LaunchInbox>();
            let first = inbox.first.take();
            let launches = inbox
                .primary
                .as_ref()
                .map(|primary| primary.launches.clone());
            // A bare launch only opens the window, which is happening anyway.
            if let Some(first) = first.filter(|first| {
                !first.open.is_empty() || !first.actions.is_empty() || !first.unknown.is_empty()
            }) {
                self.launch(first, cx);
            }
            if let Some(launches) = launches {
                self._tasks.push(cx.spawn(
                    async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                        while let Ok(args) = launches.recv().await {
                            if this.update(cx, |store, cx| store.launch(args, cx)).is_err() {
                                break;
                            }
                        }
                    },
                ));
            }
        }
        self.restart_api(cx);
        self.start_cast(cx);
        self.refresh_theme(cx);
    }

    /// Shares `player` with the desktop, the API and the cast target, and follows track changes.
    pub(super) fn publish(&mut self, player: &mut PlayerState, cx: &mut Context<Self>) {
        if player.playing {
            self.shell.desktop.stopped = false;
        }
        if player.track != self.player.track {
            if let Some(id) = player.track {
                self.load_lyrics(id, cx);
            }
            self.follow_cover(player.track, cx);
        }
        self.mirror_cast(player, cx);
        let state = self.media_state(player, cx);
        self.media.update_state(state);
        self.media.set_position(player.position);
        self.publish_playlists();
        self.refresh_api(player);
    }

    /// Tells the desktop the position jumped.
    pub(super) fn seeked(&mut self) {
        let position = self.live().position;
        self.media.seeked(position);
        self.cast_seek(position);
    }

    /// Whether the mini player window is open.
    #[must_use]
    pub fn mini_player_open(&self) -> bool {
        self.shell.desktop.mini_player_open
    }

    /// Opens the mini player, or closes it when it is open.
    pub fn toggle_mini_player(&mut self, cx: &mut Context<Self>) {
        cx.emit(StoreEvent::ToggleMiniPlayer);
    }

    /// Records whether the mini player window is open, for the buttons that toggle it.
    pub fn set_mini_player_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.shell.desktop.mini_player_open != open {
            self.shell.desktop.mini_player_open = open;
            cx.notify();
        }
    }

    /// Turns the local control API on or off, starting or stopping its server.
    pub fn set_api_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.api.enabled == enabled {
            return;
        }
        self.config.api.enabled = enabled;
        self.save_later(cx);
        self.restart_api(cx);
        cx.notify();
    }

    /// Moves the local control API to `port` on the loopback address.
    pub fn set_api_port(&mut self, port: u16, cx: &mut Context<Self>) {
        if self.config.api.port == port {
            return;
        }
        self.config.api.port = port;
        self.save_later(cx);
        self.restart_api(cx);
        cx.notify();
    }

    /// The address the control API listens on, while it runs.
    #[must_use]
    pub fn api_address(&self) -> Option<SocketAddr> {
        self.shell.desktop.api.as_ref().map(ApiServer::address)
    }

    /// Carries out a desktop request beyond the basic transport.
    fn request(&mut self, request: MediaRequest, cx: &mut Context<Self>) {
        match request {
            MediaRequest::Stop => self.stop(cx),
            MediaRequest::SetShuffle(shuffle) => self.set_shuffle(shuffle, cx),
            MediaRequest::SetRepeat(repeat) => self.set_repeat(repeat, cx),
            // The engine plays at normal speed only; republishing tells the desktop so.
            MediaRequest::SetRate(_) => self.sync(cx),
            MediaRequest::Raise => cx.emit(StoreEvent::Raise),
            MediaRequest::Quit => cx.quit(),
            MediaRequest::OpenUri(uri) => self.open(&[uri], cx),
            MediaRequest::ActivatePlaylist(id) => {
                if let Some(id) = id
                    .strip_prefix(PLAYLIST_PREFIX)
                    .and_then(|id| id.parse().ok())
                {
                    self.play_playlist(id, cx);
                }
            }
        }
    }

    /// Plays playlist `id` from its first track.
    pub fn play_playlist(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(playlist) = self.playlists.iter().find(|playlist| playlist.id == id) else {
            return;
        };
        let indices: Vec<usize> = playlist
            .tracks
            .iter()
            .filter_map(|&track| self.library.index_of(track))
            .collect();
        self.play(&indices, 0, cx);
    }

    /// Carries out what a launch of the app asked for, once the library is loaded.
    fn launch(&mut self, args: LaunchArgs, cx: &mut Context<Self>) {
        if self.loading_library {
            self.shell.desktop.pending.push(args);
            self.wait_for_library(cx);
            return;
        }
        if !args.open.is_empty() {
            self.open(&args.open, cx);
        }
        for action in args.actions {
            match action {
                LaunchAction::PlayPause => self.toggle(cx),
                LaunchAction::Play if !self.player.playing => self.toggle(cx),
                LaunchAction::Pause if self.player.playing => self.toggle(cx),
                LaunchAction::Play | LaunchAction::Pause => {}
                LaunchAction::Next => self.next(cx),
                LaunchAction::Previous => self.previous(cx),
                LaunchAction::Stop => self.stop(cx),
                LaunchAction::Quit => cx.quit(),
            }
        }
        if !args.unknown.is_empty() {
            self.error = Some(format!("Unknown option: {}", args.unknown.join(" ")).into());
            cx.notify();
        }
        if args.show {
            cx.emit(StoreEvent::Raise);
        }
    }

    /// Hands the waiting launches over once the library has loaded.
    fn wait_for_library(&mut self, cx: &mut Context<Self>) {
        if self.shell.desktop.waiting {
            return;
        }
        self.shell.desktop.waiting = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(LIBRARY_WAIT).await;
                let done = this.update(cx, |store, cx| {
                    if store.loading_library {
                        return false;
                    }
                    store.shell.desktop.waiting = false;
                    for args in std::mem::take(&mut store.shell.desktop.pending) {
                        store.launch(args, cx);
                    }
                    true
                });
                if done.unwrap_or(true) {
                    break;
                }
            }
        })
        .detach();
    }

    /// What the desktop shows for `player`.
    fn media_state(&mut self, player: &PlayerState, cx: &mut Context<Self>) -> MediaState {
        let Some(index) = player.track.and_then(|id| self.library.index_of(id)) else {
            return MediaState {
                volume: player.volume,
                repeat: player.repeat,
                shuffle: player.shuffle,
                ..MediaState::default()
            };
        };
        let art = self.cover_file(index, cx);
        let queue = self.controller.queue();
        // "Next" wraps around even with repeat one, like the controller.
        let next_repeat = if player.repeat == Repeat::One {
            Repeat::All
        } else {
            player.repeat
        };
        let can_go_next = queue.peek_next(next_repeat).is_some();
        let track = &self.library.tracks[index];
        let names = |names: &[Arc<str>], fallback: &Arc<str>| -> Vec<String> {
            if names.is_empty() {
                (!fallback.is_empty())
                    .then(|| fallback.to_string())
                    .into_iter()
                    .collect()
            } else {
                names.iter().map(ToString::to_string).collect()
            }
        };
        MediaState {
            has_track: true,
            track_id: Some(track.id.0),
            title: track.title.to_string(),
            artists: names(&track.artists, &track.artist),
            album: track.album.to_string(),
            album_artists: names(&track.album_artists, &track.album_artist),
            genres: names(&track.genres, &track.genre),
            track_number: track.track_no,
            disc_number: track.disc_no,
            duration: player.duration,
            art,
            art_url: None,
            url: Some(track.path.to_string_lossy().into_owned()),
            rating: track
                .rating
                .map(|rating| f64::from(rating.min(MAX_RATING)) / f64::from(MAX_RATING)),
            playing: player.playing,
            stopped: self.shell.desktop.stopped,
            volume: player.volume,
            repeat: player.repeat,
            shuffle: player.shuffle,
            rate: 1.0,
            can_go_next,
            can_go_previous: true,
            can_seek: !player.duration.is_zero(),
        }
    }

    /// The cover of library track `index` as a file, written in the background on first use.
    ///
    /// Returns `None` while it is being written; the desktop is updated once it is.
    fn cover_file(&mut self, index: usize, cx: &mut Context<Self>) -> Option<PathBuf> {
        let source = self.cover_source(index)?;
        if let Some(file) = self.shell.desktop.art.get(&source) {
            return file.clone();
        }
        if !self.shell.desktop.art_pending.insert(source.clone()) {
            return None;
        }
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let read = source.clone();
            let file = cx.background_spawn(async move { write_cover(&read) }).await;
            let _ = this.update(cx, |store, cx| {
                store.shell.desktop.art_pending.remove(&source);
                let found = file.is_some();
                store.shell.desktop.art.insert(source, file);
                if found {
                    store.sync(cx);
                }
            });
        })
        .detach();
        None
    }

    /// The audio file whose cover stands for library track `index`.
    ///
    /// Covers are per album, read from its first track like the views do.
    pub(super) fn cover_source(&self, index: usize) -> Option<PathBuf> {
        let source = self
            .library
            .album_of
            .get(index)
            .and_then(|album| self.library.albums.get(album.0))
            .and_then(|album| album.tracks.first().copied())
            .unwrap_or(index);
        Some(self.library.tracks.get(source)?.path.clone())
    }

    /// Sends the playlists to the desktop when they changed.
    fn publish_playlists(&mut self) {
        let list: Vec<MediaPlaylist> = self
            .playlists
            .iter()
            .map(|playlist| MediaPlaylist {
                id: format!("{PLAYLIST_PREFIX}{}", playlist.id),
                name: playlist.name.to_string(),
                icon: None,
            })
            .collect();
        if list != self.shell.desktop.playlists {
            self.media.set_playlists(list.clone(), None);
            self.shell.desktop.playlists = list;
        }
    }

    /// Stops the API and starts it again with the current settings, if enabled.
    fn restart_api(&mut self, cx: &mut Context<Self>) {
        let desktop = &mut self.shell.desktop;
        desktop.api = None;
        desktop.api_tasks.clear();
        desktop.api_generation += 1;
        if !self.config.api.enabled {
            return;
        }
        let generation = desktop.api_generation;
        let settings = self.config.api.clone();
        let status = Arc::clone(&desktop.api_status);
        let (sender, commands) = async_channel::unbounded();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            // The token may come from the system keyring, which can be slow.
            let started = cx
                .background_spawn(async move {
                    let token = ensure_token(&Secrets::new(), &settings)
                        .map_err(|error| error.to_string())?;
                    ApiServer::start(settings.port, token, status, sender, || {})
                        .map_err(|error| error.to_string())
                })
                .await;
            let _ = this.update(cx, |store, cx| {
                if store.shell.desktop.api_generation != generation {
                    return;
                }
                match started {
                    Ok(server) => {
                        store.shell.desktop.api = Some(server);
                        store.serve_api(commands, cx);
                        store.sync(cx);
                    }
                    Err(error) => {
                        store.error = Some(format!("Cannot start the control API: {error}").into());
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Carries out API commands and keeps the reported position current.
    fn serve_api(&mut self, commands: async_channel::Receiver<ApiCommand>, cx: &mut Context<Self>) {
        let serving = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok(command) = commands.recv().await {
                if this
                    .update(cx, |store, cx| store.api_command(command, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let ticking = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            loop {
                cx.background_executor().timer(API_POSITION_INTERVAL).await;
                let updated = this.update(cx, |store, _| {
                    let position = store.live().position;
                    let sleep = store.sleep_remaining().map(|left| left.as_secs());
                    let mut status = store
                        .shell
                        .desktop
                        .api_status
                        .write()
                        .unwrap_or_else(PoisonError::into_inner);
                    status.position_ms = millis(position);
                    status.sleep_remaining_secs = sleep;
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        self.shell.desktop.api_tasks = vec![serving, ticking];
    }

    /// Refreshes what the API reports, while it runs.
    fn refresh_api(&self, player: &PlayerState) {
        if self.shell.desktop.api.is_none() {
            return;
        }
        let library = &self.library;
        let describe = |id: TrackId| {
            library.index_of(id).map(|index| {
                let track = &library.tracks[index];
                ApiTrack {
                    id: track.id.0,
                    title: track.title.to_string(),
                    artist: track.artist.to_string(),
                    album: track.album.to_string(),
                    duration_ms: millis(track.duration),
                    rating: track.rating,
                }
            })
        };
        let queue = self.controller.queue();
        let tracks: Vec<ApiTrack> = queue
            .tracks()
            .iter()
            .filter_map(|&id| describe(id))
            .collect();
        // Positions only line up when every queued track is in the library.
        let queue_index = (tracks.len() == queue.tracks().len() && queue.current().is_some())
            .then(|| queue.position());
        let status = ApiStatus {
            playing: player.playing,
            track: player.track.and_then(describe),
            position_ms: millis(player.position),
            volume: player.volume,
            shuffle: player.shuffle,
            repeat: player.repeat,
            queue: tracks,
            queue_index,
            sleep_remaining_secs: self.sleep_remaining().map(|left| left.as_secs()),
        };
        *self
            .shell
            .desktop
            .api_status
            .write()
            .unwrap_or_else(PoisonError::into_inner) = status;
    }

    /// Carries out a command sent to the control API.
    fn api_command(&mut self, command: ApiCommand, cx: &mut Context<Self>) {
        match command {
            ApiCommand::Play if !self.player.playing => self.toggle(cx),
            ApiCommand::Pause if self.player.playing => self.toggle(cx),
            ApiCommand::Play | ApiCommand::Pause => {}
            ApiCommand::Toggle => self.toggle(cx),
            ApiCommand::Next => self.next(cx),
            ApiCommand::Previous => self.previous(cx),
            ApiCommand::Seek(position) => self.seek(position, cx),
            ApiCommand::SetVolume(volume) => self.set_volume(volume, cx),
            ApiCommand::Shuffle(Some(shuffle)) => self.set_shuffle(shuffle, cx),
            ApiCommand::Shuffle(None) => self.toggle_shuffle(cx),
            ApiCommand::Repeat(Some(repeat)) => self.set_repeat(repeat, cx),
            ApiCommand::Repeat(None) => self.cycle_repeat(cx),
            ApiCommand::Enqueue { ids, next } => {
                let ids: Vec<TrackId> = ids
                    .into_iter()
                    .map(TrackId)
                    .filter(|&id| self.library.index_of(id).is_some())
                    .collect();
                if next {
                    self.play_next(&ids, cx);
                } else {
                    self.enqueue(&ids, cx);
                }
            }
            ApiCommand::PlayTrack(id) => {
                if let Some(index) = self.library.index_of(TrackId(id)) {
                    self.play(&[index], 0, cx);
                }
            }
            ApiCommand::Sleep { minutes } => self.set_sleep_timer(
                (minutes > 0).then(|| Duration::from_secs(u64::from(minutes) * 60)),
                cx,
            ),
            ApiCommand::Rate { id, rating } => {
                self.set_rating(TrackId(id), (rating > 0).then_some(rating), cx);
            }
        }
    }
}

/// Highest rating, in half stars.
pub(super) const MAX_RATING: u8 = 10;

/// `duration` in whole milliseconds, saturating.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Writes the cover of the audio file `source` to the artwork cache and returns the file.
///
/// Files are named after a hash of the image, so albums sharing a cover share
/// a file and a changed cover gets a new one.
fn write_cover(source: &Path) -> Option<PathBuf> {
    let bytes = cover_for(source)?;
    let mut hasher = DefaultHasher::new();
    hasher.write(&bytes);
    let folder = artwork_cache_dir();
    let file = folder.join(format!(
        "desktop-{:016x}.{}",
        hasher.finish(),
        image_extension(&bytes)
    ));
    if !file.exists() {
        std::fs::create_dir_all(&folder).ok()?;
        std::fs::write(&file, &bytes).ok()?;
    }
    Some(file)
}

/// The file extension matching the image format of `bytes`, JPEG when unknown.
fn image_extension(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG") {
        "png"
    } else if bytes.starts_with(b"GIF8") {
        "gif"
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        "webp"
    } else if bytes.starts_with(b"BM") {
        "bmp"
    } else {
        "jpg"
    }
}

/// The local path named by `location`: a path, or a `file://` URI with percent escapes.
///
/// Returns `None` for other URI schemes.
fn local_path(location: &str) -> Option<PathBuf> {
    let Some(rest) = location.strip_prefix("file://") else {
        return (!location.contains("://")).then(|| PathBuf::from(location));
    };
    // `file://host/path`: only the local host is meaningful here.
    let path = if rest.starts_with('/') {
        rest
    } else {
        &rest[rest.find('/')?..]
    };
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%'
            && let Some(byte) = bytes
                .get(at + 1..at + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            decoded.push(byte);
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    Some(PathBuf::from(String::from_utf8(decoded).ok()?))
}

impl DesktopState {
    /// Keep desktop files playable across rescans without importing them.
    pub(super) fn with_session_tracks(
        &self,
        library: Library,
        grouping: overture_library::AlbumGrouping,
    ) -> Library {
        if self.session_tracks.is_empty() {
            return library;
        }
        let mut tracks = library.tracks;
        for track in &self.session_tracks {
            if !tracks.iter().any(|item| item.path == track.path) {
                tracks.push(track.clone());
            }
        }
        let mut combined = Library::with_grouping(tracks, grouping);
        combined.providers = library.providers;
        combined
    }
}

impl Store {
    fn open(&mut self, locations: &[String], cx: &mut Context<Self>) {
        self.shell.desktop.opening = None;
        let paths: Vec<_> = locations.iter().filter_map(|s| local_path(s)).collect();
        let missing: HashSet<_> = paths
            .iter()
            .filter(|path| !self.library.tracks.iter().any(|t| t.path == **path))
            .cloned()
            .collect();
        if missing.is_empty() {
            self.play_locations(locations, cx);
            return;
        }
        let locations = locations.to_vec();
        let reading = cx.background_executor().spawn(async move {
            let files: Vec<_> = missing.into_iter().filter(|p| p.is_file()).collect();
            reread(&files, &ScanOptions::default())
        });
        self.shell.desktop.opening = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                let tracks = reading.await;
                let _ = this.update(cx, |store, cx| {
                    if !tracks.is_empty() {
                        let session = &mut store.shell.desktop.session_tracks;
                        for mut track in tracks {
                            // Database row IDs are positive. Reserve negative IDs for this run.
                            track.id = TrackId(-1 - session.len() as i64);
                            session.push(track);
                        }
                        store.library = Arc::new(store.shell.desktop.with_session_tracks(
                            (*store.library).clone(),
                            super::tuning::grouping(&store.config.library),
                        ));
                        store.revision += 1;
                    }
                    store.play_locations(&locations, cx);
                });
            },
        ));
    }

    fn play_locations(&mut self, locations: &[String], cx: &mut Context<Self>) {
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for location in locations {
            match local_path(location).and_then(|path| {
                self.library
                    .tracks
                    .iter()
                    .position(|track| track.path == path)
            }) {
                Some(index) => found.push(index),
                None => missing.push(location.as_str()),
            }
        }
        if !found.is_empty() {
            self.play(&found, 0, cx);
        }
        if !missing.is_empty() {
            self.error = Some(format!("Could not open {}", missing.join(", ")).into());
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_file_is_playable_without_import_and_survives_refresh() {
        let track = Track {
            id: TrackId(-1),
            path: "/tmp/outside library.wav".into(),
            ..Track::default()
        };
        let desktop = DesktopState {
            session_tracks: vec![track],
            ..DesktopState::default()
        };
        let library = desktop.with_session_tracks(Library::default(), Default::default());
        let library = desktop.with_session_tracks(library, Default::default());
        assert_eq!(library.tracks.len(), 1);
        assert_eq!(
            library.track(TrackId(-1)).unwrap().path,
            local_path("file:///tmp/outside%20library.wav").unwrap()
        );
    }

    #[test]
    fn file_uris_decode_to_paths() {
        assert_eq!(
            local_path("file:///music/A%20B/%C3%A9t%C3%A9.flac"),
            Some(PathBuf::from("/music/A B/été.flac"))
        );
        assert_eq!(
            local_path("file://localhost/music/x.mp3"),
            Some(PathBuf::from("/music/x.mp3"))
        );
        assert_eq!(
            local_path("/music/x.mp3"),
            Some(PathBuf::from("/music/x.mp3"))
        );
        assert_eq!(local_path("https://example.com/x.mp3"), None);
        // A stray percent sign stays as written.
        assert_eq!(local_path("file:///a%zz"), Some(PathBuf::from("/a%zz")));
    }

    #[test]
    fn image_formats_get_their_extension() {
        assert_eq!(image_extension(b"\x89PNG\r\n\x1a\n"), "png");
        assert_eq!(image_extension(b"GIF89a"), "gif");
        assert_eq!(image_extension(b"RIFF\0\0\0\0WEBPVP8 "), "webp");
        assert_eq!(image_extension(b"BM\0\0"), "bmp");
        assert_eq!(image_extension(&[0xff, 0xd8, 0xff]), "jpg");
    }

    #[test]
    fn millis_saturate() {
        assert_eq!(millis(Duration::from_millis(1500)), 1500);
        assert_eq!(millis(Duration::MAX), u64::MAX);
    }
}
