//! The shared model: library, player, playlists and settings.
//!
//! One [`Store`] entity lives for the whole window. Views read it while they
//! draw and call its methods to act; it notifies them only when something
//! they show changes. The playback position is not part of those
//! notifications: the scrubber and lyrics read it themselves each frame.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{AsyncApp, Context, SharedString, Task, WeakEntity};
use overture_library::{
    Database, DatabaseError, Library, PlaylistSummary, ScanProgress, StoredSmartPlaylist, TrackId,
    Watcher, scan, watch,
};
use overture_playback::{Analyzer, Change, Controller, PlayerState, Queue};
use overture_system::{
    Config, DockSide, MediaCommand, MediaControls, SongTable, Theme as Surfaces, database_file,
};

mod ab_loop;
mod accent;
mod caches;
mod cast;
mod collections;
mod convert;
mod desktop;
mod health;
mod lyrics;
mod queue_ops;
mod shell;
mod tags;
pub mod tuning;

pub use self::{
    caches::CacheUsage,
    cast::CastTarget,
    collections::Collections,
    convert::{ConvertProgress, convert_options, summary as conversion_summary},
    desktop::LaunchInbox,
    lyrics::{LyricLine, LyricWord, LyricsSource, LyricsStatus, TrackLyrics},
    shell::StoreEvent,
};

/// How long settings changes settle before they are written.
const SAVE_DELAY: Duration = Duration::from_millis(600);
/// How long the music folder stays quiet before a change rescans it.
const RESCAN_DELAY: Duration = Duration::from_millis(1500);
/// How long loudness measurements gather before they are stored together.
const LOUDNESS_BATCH: Duration = Duration::from_millis(500);
/// Threads measuring loudness in the background.
const LOUDNESS_WORKERS: usize = 2;
/// How often scan progress is redrawn.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// A user playlist.
#[derive(Debug, Clone)]
pub struct Playlist {
    /// Database row.
    pub id: i64,
    /// Name the user gave it.
    pub name: SharedString,
    /// Its tracks in order.
    pub tracks: Vec<TrackId>,
}

/// Everything the views share.
pub struct Store {
    /// All tracks, albums and artists.
    pub library: Arc<Library>,
    /// Bumped on every change to [`Store::library`], for views caching derived lists.
    pub revision: u64,
    /// Text used by the search page to filter track metadata.
    pub search_query: String,
    /// The player as of the last discrete change.
    pub player: PlayerState,
    /// Settings, saved shortly after each change.
    pub config: Config,
    /// User playlists, newest first.
    pub playlists: Vec<Playlist>,
    /// Progress of the running scan.
    pub scan: Option<Arc<ScanProgress>>,
    /// Whether the initial database load is still in progress.
    pub loading_library: bool,
    /// The last error worth telling the user about.
    pub error: Option<SharedString>,
    controller: Controller,
    analyzer: Analyzer,
    database: Option<Database>,
    media: MediaControls,
    watchers: Vec<Watcher>,
    rescan_pending: bool,
    save_pending: bool,
    last_prioritized: [Option<TrackId>; 2],
    /// Desktop, API, lyrics, theme and cast services; see the child modules.
    shell: shell::Shell,
    /// Playlist details, smart playlists and ratings; see `collections`.
    pub collections: Collections,
    /// Rescans every [`Config::auto_rescan_minutes`], while that is not zero.
    auto_rescan: Option<Task<()>>,
    _tasks: Vec<Task<()>>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("tracks", &self.library.tracks.len())
            .field("player", &self.player)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Starts the audio engine and media controls, then loads and rescans the library in the background.
    pub fn new(config: Config, cx: &mut Context<Self>) -> Self {
        let (wake, woken) = async_channel::bounded::<()>(1);
        let mut controller = Controller::new(move || {
            let _ = wake.try_send(());
        });
        let empty = Library::default();
        controller.set_volume(config.volume);
        controller.set_shuffle(&empty, config.shuffle);
        controller.set_repeat(&empty, config.repeat);
        controller.set_normalize(&empty, config.normalize_volume);
        let (measured, measurements) = async_channel::bounded::<()>(1);
        let analyzer = Analyzer::new(LOUDNESS_WORKERS, move || {
            let _ = measured.try_send(());
        });
        crate::startup::mark("store: audio engine and analyzer");
        let media = MediaControls::start(|| {});
        crate::startup::mark("store: media controls");
        let commands = media.commands.clone();
        let (database, error) = match Database::open(&database_file()) {
            Ok(database) => (Some(database), None),
            Err(error) => (
                None,
                Some(SharedString::from(format!(
                    "Cannot open the library database: {error}"
                ))),
            ),
        };
        crate::startup::mark("store: database opened");
        let polling = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while woken.recv().await.is_ok() {
                if this.update(cx, |store, cx| store.poll(cx)).is_err() {
                    break;
                }
            }
        });
        let commanding = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while let Ok(command) = commands.recv().await {
                if this
                    .update(cx, |store, cx| store.command(command, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let measuring = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while measurements.recv().await.is_ok() {
                cx.background_executor().timer(LOUDNESS_BATCH).await;
                if this.update(cx, |store, _| store.absorb_loudness()).is_err() {
                    break;
                }
            }
        });
        let mut store = Self {
            library: Arc::new(empty),
            revision: 0,
            search_query: String::new(),
            player: PlayerState::default(),
            config,
            playlists: Vec::new(),
            scan: None,
            loading_library: true,
            error,
            controller,
            analyzer,
            database,
            media,
            watchers: Vec::new(),
            rescan_pending: false,
            save_pending: false,
            last_prioritized: [None, None],
            shell: shell::Shell::default(),
            collections: Collections::default(),
            auto_rescan: None,
            _tasks: vec![polling, commanding, measuring],
        };
        store.apply_startup_settings();
        store.player = store.controller.state(&store.library);
        store.start_auto_rescan(cx);
        crate::startup::mark("store: watchers");
        store.load(cx);
        store.start_shell(cx);
        crate::startup::mark("store: shell");
        store
    }

    /// The player now, with the live position.
    #[must_use]
    pub fn live(&self) -> PlayerState {
        self.controller.state(&self.library)
    }

    /// Updates the text used by the search page.
    pub fn set_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.search_query != query {
            self.search_query = query;
            cx.notify();
        }
    }

    /// The queue in play order.
    #[must_use]
    pub fn queue(&self) -> &Queue {
        self.controller.queue()
    }

    /// Whether the position moves on its own, so position displays redraw every frame.
    #[must_use]
    pub fn is_advancing(&self) -> bool {
        self.controller.is_advancing()
    }

    /// Index in [`Library::tracks`] of the track in the transport.
    #[must_use]
    pub fn current_index(&self) -> Option<usize> {
        self.player.track.and_then(|id| self.library.index_of(id))
    }

    /// Track ids of the library indices `tracks`.
    #[must_use]
    pub fn ids(&self, tracks: &[usize]) -> Vec<TrackId> {
        tracks
            .iter()
            .filter_map(|&index| self.library.tracks.get(index))
            .map(|track| track.id)
            .collect()
    }

    /// Replaces the queue with library indices `tracks` and plays from `start`.
    pub fn play(&mut self, tracks: &[usize], start: usize, cx: &mut Context<Self>) {
        let ids = self.ids(tracks);
        if ids.is_empty() {
            return;
        }
        self.controller
            .play(&self.library, ids, start.min(tracks.len() - 1));
        self.sync(cx);
    }

    /// Plays `tracks` shuffled, whatever the shuffle setting.
    pub fn shuffle_play(&mut self, tracks: &[usize], cx: &mut Context<Self>) {
        if !self.config.shuffle {
            self.toggle_shuffle(cx);
        }
        let start = random_below(tracks.len());
        self.play(tracks, start, cx);
    }

    /// Pauses or resumes.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.controller.toggle(&self.library);
        self.sync(cx);
    }

    /// Skips to the next track.
    pub fn next(&mut self, cx: &mut Context<Self>) {
        self.controller.next(&self.library);
        self.sync(cx);
    }

    /// Restarts the track, or goes to the previous one near its start.
    pub fn previous(&mut self, cx: &mut Context<Self>) {
        self.controller.previous(&self.library);
        self.sync(cx);
    }

    /// Jumps to `position` in the current track.
    pub fn seek(&mut self, position: Duration, cx: &mut Context<Self>) {
        let duration = self.live().duration;
        self.controller.seek(&self.library, position.min(duration));
        self.sync(cx);
        self.seeked();
    }

    /// Moves the position by `step` forward, or back when `forward` is false.
    pub fn seek_by(&mut self, step: Duration, forward: bool, cx: &mut Context<Self>) {
        let position = self.live().position;
        let target = if forward {
            position + step
        } else {
            position.saturating_sub(step)
        };
        self.seek(target, cx);
    }

    /// Sets the volume from 0 to 1.
    pub fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        let volume = volume.clamp(0.0, 1.0);
        self.apply_volume(volume);
        self.config.volume = volume;
        self.save_later(cx);
        self.sync(cx);
    }

    /// Turns shuffle on or off.
    pub fn toggle_shuffle(&mut self, cx: &mut Context<Self>) {
        self.config.shuffle = !self.config.shuffle;
        self.controller
            .set_shuffle(&self.library, self.config.shuffle);
        self.save_later(cx);
        self.sync(cx);
    }

    /// Turns volume normalization on or off.
    pub fn set_normalize_volume(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.normalize_volume == enabled {
            return;
        }
        self.config.normalize_volume = enabled;
        self.controller.set_normalize(&self.library, enabled);
        if enabled {
            self.request_loudness();
        } else {
            self.analyzer.clear();
        }
        self.save_later(cx);
        self.sync(cx);
    }

    /// Moves to the next repeat mode.
    pub fn cycle_repeat(&mut self, cx: &mut Context<Self>) {
        self.config.repeat = self.config.repeat.cycle();
        self.controller
            .set_repeat(&self.library, self.config.repeat);
        self.save_later(cx);
        self.sync(cx);
    }

    /// Plays the queue entry at `index`.
    pub fn jump(&mut self, index: usize, cx: &mut Context<Self>) {
        self.controller.jump(&self.library, index);
        self.sync(cx);
    }

    /// Removes the queue entry at `index`.
    pub fn remove_from_queue(&mut self, index: usize, cx: &mut Context<Self>) {
        self.controller.remove(&self.library, index);
        self.sync(cx);
    }

    /// Plays `tracks` right after the current one.
    pub fn play_next(&mut self, tracks: &[TrackId], cx: &mut Context<Self>) {
        self.controller.play_next(&self.library, tracks);
        self.sync(cx);
    }

    /// Adds `tracks` to the end of the queue.
    pub fn enqueue(&mut self, tracks: &[TrackId], cx: &mut Context<Self>) {
        self.controller.enqueue(&self.library, tracks);
        self.sync(cx);
    }

    /// Marks track `id` as a favorite, or unmarks it.
    pub fn toggle_favorite(&mut self, id: TrackId, cx: &mut Context<Self>) {
        let Some(index) = self.library.index_of(id) else {
            return;
        };
        let favorite = !self.library.tracks[index].favorite;
        if let Some(database) = &self.database
            && let Err(error) = database.set_favorite(id, favorite)
        {
            self.report(&error);
        }
        Arc::make_mut(&mut self.library).tracks[index].favorite = favorite;
        self.revision += 1;
        cx.notify();
    }

    /// Creates an empty playlist named `name` and returns its id.
    pub fn create_playlist(&mut self, name: &str, cx: &mut Context<Self>) -> Option<i64> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let created = self.database.as_ref()?.create_playlist(name, now());
        match created {
            Ok(id) => {
                self.playlists.insert(
                    0,
                    Playlist {
                        id,
                        name: SharedString::from(name.to_owned()),
                        tracks: Vec::new(),
                    },
                );
                cx.notify();
                Some(id)
            }
            Err(error) => {
                self.report(&error);
                None
            }
        }
    }

    /// Appends `tracks` to playlist `id`.
    pub fn add_to_playlist(&mut self, id: i64, tracks: &[TrackId], cx: &mut Context<Self>) {
        let Some(database) = &mut self.database else {
            return;
        };
        if let Err(error) = database.add_to_playlist(id, tracks) {
            self.report(&error);
            return;
        }
        if let Some(playlist) = self.playlists.iter_mut().find(|playlist| playlist.id == id) {
            playlist.tracks.extend_from_slice(tracks);
        }
        cx.notify();
    }

    /// Switches between dark, black and light surfaces.
    pub fn set_surfaces(&mut self, surfaces: Surfaces, cx: &mut Context<Self>) {
        self.config.theme = surfaces;
        self.refresh_theme(cx);
        self.save_later(cx);
        cx.notify();
    }

    /// Changes the accent color, as `0xRRGGBB`.
    pub fn set_accent(&mut self, accent: u32, cx: &mut Context<Self>) {
        self.config.accent = accent;
        self.refresh_theme(cx);
        self.save_later(cx);
        cx.notify();
    }

    /// Applies sizing preferences without changing theme or library settings.
    pub fn change_sizing(&mut self, change: impl FnOnce(&mut Config), cx: &mut Context<Self>) {
        change(&mut self.config);
        self.save_later(cx);
        cx.notify();
    }

    /// Sets the relative density of the albums grid.
    pub fn set_album_columns(&mut self, columns: u8, cx: &mut Context<Self>) {
        if self.config.album_columns != columns {
            self.config.album_columns = columns;
            self.save_later(cx);
            cx.notify();
        }
    }

    /// Makes the album dock `width` pixels wide when it sits along a side edge.
    pub fn set_album_dock_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if (self.config.album_dock_width - width).abs() >= 0.5 {
            self.config.album_dock_width = width;
            self.save_later(cx);
        }
    }

    /// Attaches the album dock to `side` of the albums grid and saves it.
    pub fn set_album_dock_side(&mut self, side: DockSide, cx: &mut Context<Self>) {
        if self.config.album_dock_side != side {
            self.config.album_dock_side = side;
            self.save_later(cx);
        }
    }

    /// Changes the songs table layout or sort and saves it.
    pub fn update_songs_table(
        &mut self,
        change: impl FnOnce(&mut SongTable),
        cx: &mut Context<Self>,
    ) {
        let mut table = self.config.songs_table.clone();
        change(&mut table);
        if table != self.config.songs_table {
            self.config.songs_table = table;
            self.save_later(cx);
            cx.notify();
        }
    }

    /// Scans `folder` as the music folder from now on.
    pub fn set_music_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.add_music_folders(vec![folder], cx);
    }

    /// Adds valid folders to the library and rescans the configured roots.
    pub fn add_music_folders(&mut self, folders: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut configured = self.config.music_folders();
        for folder in folders {
            let path = std::fs::canonicalize(&folder).unwrap_or(folder);
            if path.is_dir() && !configured.contains(&path) {
                configured.push(path);
            }
        }
        self.set_music_roots(configured, cx);
    }

    /// Removes a folder from the library index without deleting its files.
    pub fn remove_music_folder(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let target = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
        let previous = self.config.music_folders();
        let mut configured = previous.clone();
        configured.retain(|path| path != &target);
        if configured.len() == previous.len() {
            return;
        }
        if let Some(database) = &mut self.database {
            if let Err(error) = database.remove_under(&target) {
                self.report(&error);
                return;
            }
            match database.tracks() {
                Ok(tracks) => self.replace_library(Library::new(tracks), cx),
                Err(error) => self.report(&error),
            }
        }
        self.set_music_roots(configured, cx);
    }

    /// The frames being played, for the visualizer.
    #[must_use]
    pub fn scope(&self) -> overture_audio::Scope {
        self.controller.scope()
    }

    /// Shows or hides the spectrum on the now-playing screen.
    pub fn set_visualizer(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.interface.visualizer != enabled {
            self.config.interface.visualizer = enabled;
            self.save_later(cx);
            cx.notify();
        }
    }

    /// Enables or disables automatic rescans when local files change.
    pub fn set_watch_folders(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.watch_folders != enabled {
            self.config.watch_folders = enabled;
            self.save_later(cx);
            let roots = self.config.music_folders();
            self.watch(&roots, cx);
            cx.notify();
        }
    }

    /// Chooses whether local music folders are scanned after startup.
    pub fn set_scan_folders_on_start(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.scan_folders_on_start != enabled {
            self.config.scan_folders_on_start = enabled;
            self.save_later(cx);
            cx.notify();
        }
    }

    /// Sets the interval between automatic local library rescans.
    pub fn set_auto_rescan_minutes(&mut self, minutes: u16, cx: &mut Context<Self>) {
        if self.config.auto_rescan_minutes != minutes {
            self.config.auto_rescan_minutes = minutes;
            self.start_auto_rescan(cx);
            self.save_later(cx);
            cx.notify();
        }
    }

    /// Schedules the automatic rescans, replacing any schedule before.
    ///
    /// With automatic rescans off nothing is scheduled, so the app does not
    /// wake to look at the setting; changing it schedules again.
    fn start_auto_rescan(&mut self, cx: &mut Context<Self>) {
        let interval = Duration::from_secs(u64::from(self.config.auto_rescan_minutes) * 60);
        if interval.is_zero() {
            self.auto_rescan = None;
            return;
        }
        self.auto_rescan = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    cx.background_executor().timer(interval).await;
                    if this.update(cx, |store, cx| store.rescan(cx)).is_err() {
                        return;
                    }
                }
            },
        ));
    }

    fn set_music_roots(&mut self, mut roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        if roots == self.config.music_folders() {
            return;
        }
        self.config.music_folder = if roots.is_empty() {
            None
        } else {
            Some(roots.remove(0))
        };
        self.config.additional_music_folders = roots;
        self.save_later(cx);
        self.rescan(cx);
    }

    /// Reads new and changed files in the music folder and drops the ones that are gone.
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        let roots = self.config.music_folders();
        self.watch(&roots, cx);
        if roots.is_empty() {
            return;
        }
        if self.scan.is_some() {
            self.rescan_pending = true;
            return;
        }
        let progress = Arc::new(ScanProgress::default());
        self.scan = Some(Arc::clone(&progress));
        cx.notify();
        let scanning = cx.background_executor().spawn({
            let progress = Arc::clone(&progress);
            async move { rescan(&database_file(), &roots, &progress) }
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let library = scanning.await;
            crate::startup::mark("rescan finished");
            let _ = this.update(cx, |store, cx| {
                store.scan = None;
                match library {
                    Ok(Some(library)) => store.replace_library(library, cx),
                    Ok(None) => {}
                    Err(error) => store.report(&error),
                }
                cx.notify();
                if std::mem::take(&mut store.rescan_pending) {
                    store.rescan(cx);
                }
            });
        })
        .detach();
        // Redraws the progress only when counts advance, until the scan is done.
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let mut last = (usize::MAX, usize::MAX);
            loop {
                cx.background_executor().timer(PROGRESS_INTERVAL).await;
                let running = this
                    .update(cx, |store, cx| {
                        let Some(scan) = &store.scan else {
                            return false;
                        };
                        let current = (
                            scan.done.load(Ordering::Relaxed),
                            scan.total.load(Ordering::Relaxed),
                        );
                        if current != last {
                            last = current;
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !running {
                    break;
                }
            }
        })
        .detach();
    }

    /// Loads the stored library, playlists and collections off the UI thread, then rescans.
    fn load(&mut self, cx: &mut Context<Self>) {
        struct LoadedState {
            library: Library,
            playlists: Vec<Playlist>,
            summaries: Vec<PlaylistSummary>,
            smart: Vec<StoredSmartPlaylist>,
            album_ratings: HashMap<(String, String), u8>,
            artist_ratings: HashMap<String, u8>,
            offline_tracks: HashSet<TrackId>,
        }
        let library_prefs = self.config.library.clone();
        let loading = cx.background_executor().spawn(async move {
            let database = Database::open(&database_file())?;
            let library = tuning::shaped(Library::new(database.tracks()?), &library_prefs);
            library.warm_search_index();
            let playlists = database
                .playlists()?
                .into_iter()
                .map(|(id, name, tracks)| Playlist {
                    id,
                    name: name.into(),
                    tracks,
                })
                .collect();
            let summaries = database.playlist_summaries()?;
            let smart = database.smart_playlists()?;
            let album_ratings = database.album_ratings()?;
            let artist_ratings = database.artist_ratings()?;
            let offline_tracks = database.offline_tracks()?;
            Ok::<_, DatabaseError>(LoadedState {
                library,
                playlists,
                summaries,
                smart,
                album_ratings,
                artist_ratings,
                offline_tracks,
            })
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let loaded = loading.await;
            crate::startup::mark("library read from database");
            let _ = this.update(cx, |store, cx| {
                store.loading_library = false;
                match loaded {
                    Ok(loaded) => {
                        store.playlists = loaded.playlists;
                        store.collections.summaries = loaded.summaries;
                        store.collections.smart = loaded.smart;
                        store.collections.album_ratings = loaded.album_ratings;
                        store.collections.artist_ratings = loaded.artist_ratings;
                        store.collections.offline_tracks = loaded.offline_tracks;
                        store.collections.revision += 1;
                        store.apply_shaped_library(loaded.library, cx);
                    }
                    Err(error) => store.report(&error),
                }
                crate::startup::mark("library applied");
                if store.config.scan_folders_on_start {
                    store.rescan(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_library(&mut self, library: Library, cx: &mut Context<Self>) {
        let shaped = tuning::shaped(library, &self.config.library);
        self.apply_shaped_library(shaped, cx);
    }

    fn apply_shaped_library(&mut self, shaped: Library, cx: &mut Context<Self>) {
        self.library = Arc::new(
            self.shell
                .desktop
                .with_session_tracks(shaped, tuning::grouping(&self.config.library)),
        );
        self.revision += 1;
        self.last_prioritized = [None, None];
        self.controller.refresh_gains(&self.library);
        self.request_loudness();
        self.player = self.controller.state(&self.library);
        cx.notify();
    }

    /// Queues every track not measured yet, when normalization is on.
    fn request_loudness(&self) {
        if !self.config.normalize_volume {
            return;
        }
        self.analyzer.request(
            self.library
                .tracks
                .iter()
                .filter(|track| track.loudness.is_none())
                .map(|track| (track.id, track.path.clone())),
        );
    }

    /// Measures the playing and next tracks first, so their level is right early.
    fn prioritize_loaded(&mut self) {
        if !self.config.normalize_volume {
            return;
        }
        let loaded = self.controller.loaded();
        if loaded == self.last_prioritized {
            return;
        }
        self.last_prioritized = loaded;
        // The current track goes in last, so it ends up first.
        for id in loaded.into_iter().rev().flatten() {
            if let Some(track) = self
                .library
                .index_of(id)
                .map(|index| &self.library.tracks[index])
                .filter(|track| track.loudness.is_none())
            {
                self.analyzer.prioritize(id, track.path.clone());
            }
        }
    }

    /// Stores the measurements gathered so far and adjusts the playing tracks.
    fn absorb_loudness(&mut self) {
        let measured: Vec<(TrackId, f32, f32)> = self
            .analyzer
            .take()
            .into_iter()
            .filter_map(|measured| {
                measured
                    .loudness
                    .map(|loudness| (measured.id, loudness.lufs, loudness.peak))
            })
            .collect();
        if measured.is_empty() {
            return;
        }
        if let Some(database) = &mut self.database
            && let Err(error) = database.set_loudness(&measured)
        {
            self.report(&error);
        }
        let library = Arc::make_mut(&mut self.library);
        for &(id, lufs, peak) in &measured {
            if let Some(index) = library.index_of(id) {
                library.tracks[index].loudness = Some(lufs);
                library.tracks[index].peak = Some(peak);
            }
        }
        let loaded = self.controller.loaded();
        if measured
            .iter()
            .any(|(id, _, _)| loaded.contains(&Some(*id)))
        {
            self.controller.refresh_gains(&self.library);
        }
    }

    fn load_playlists(&mut self) {
        let Some(database) = &self.database else {
            return;
        };
        match database.playlists() {
            Ok(playlists) => {
                self.playlists = playlists
                    .into_iter()
                    .map(|(id, name, tracks)| Playlist {
                        id,
                        name: name.into(),
                        tracks,
                    })
                    .collect();
            }
            Err(error) => self.report(&error),
        }
    }

    /// Rescans shortly after the music folder stops changing.
    fn watch(&mut self, roots: &[PathBuf], cx: &mut Context<Self>) {
        self.watchers.clear();
        if !self.config.watch_folders {
            return;
        }
        let (changed, changes) = async_channel::bounded::<()>(1);
        self.watchers = roots
            .iter()
            .filter_map(|root| {
                let changed = changed.clone();
                watch(root, move || {
                    let _ = changed.try_send(());
                })
            })
            .collect();
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            while changes.recv().await.is_ok() {
                cx.background_executor().timer(RESCAN_DELAY).await;
                while changes.try_recv().is_ok() {}
                if this.update(cx, |store, cx| store.rescan(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// Applies what the engine reported.
    fn poll(&mut self, cx: &mut Context<Self>) {
        for change in self.controller.poll(&self.library) {
            match change {
                Change::Finished(id) => {
                    let played_at = now();
                    if let Some(database) = &self.database
                        && let Err(error) = database.record_play(id, played_at)
                    {
                        self.report(&error);
                    }
                    if let Some(index) = self.library.index_of(id) {
                        let library = Arc::make_mut(&mut self.library);
                        let track = &mut library.tracks[index];
                        track.play_count = track.play_count.saturating_add(1);
                        track.last_played = Some(played_at);
                        self.revision = self.revision.wrapping_add(1);
                    }
                }
                Change::Failed(_, message) => {
                    self.error = Some(message.into());
                }
                Change::Started(_) => {}
            }
        }
        self.sync(cx);
    }

    /// Carries out a request from the desktop's media controls.
    fn command(&mut self, command: MediaCommand, cx: &mut Context<Self>) {
        match command {
            MediaCommand::PlayPause => self.toggle(cx),
            MediaCommand::Play if !self.player.playing => self.toggle(cx),
            MediaCommand::Pause if self.player.playing => self.toggle(cx),
            MediaCommand::Play | MediaCommand::Pause => {}
            MediaCommand::Next => self.next(cx),
            MediaCommand::Previous => self.previous(cx),
            MediaCommand::SetPosition(position) => self.seek(position, cx),
            MediaCommand::SetVolume(volume) => self.set_volume(volume, cx),
        }
    }

    /// Refreshes the player snapshot and the desktop's view of it, and redraws.
    fn sync(&mut self, cx: &mut Context<Self>) {
        self.prioritize_loaded();
        let mut player = self.controller.state(&self.library);
        self.publish(&mut player, cx);
        self.player = player;
        cx.notify();
    }

    /// Writes the settings off the UI thread once they stop changing.
    fn save_later(&mut self, cx: &mut Context<Self>) {
        if self.save_pending {
            return;
        }
        self.save_pending = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let snapshot = this
                .update(cx, |store, _| {
                    store.save_pending = false;
                    store.config.clone()
                })
                .ok();
            let Some(config) = snapshot else {
                return;
            };
            let result = cx
                .background_executor()
                .spawn(async move { config.save() })
                .await;
            if let Err(error) = result {
                let _ = this.update(cx, |store, cx| {
                    store.error = Some(format!("Cannot save settings: {error}").into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn report(&mut self, error: &DatabaseError) {
        self.error = Some(error.to_string().into());
    }
}

/// Opens its own connection, scans `root` and returns the updated library.
///
/// Returns `None` when nothing changed on disk, so the loaded library stays.
fn rescan(
    database: &Path,
    roots: &[PathBuf],
    progress: &ScanProgress,
) -> Result<Option<Library>, DatabaseError> {
    let mut database = Database::open(database)?;
    let known = database.file_stamps()?;
    let mut scanned_by_path = std::collections::HashMap::new();
    let mut gone = HashSet::new();
    for root in roots {
        let (scanned, removed) = scan(root, &known, progress);
        scanned_by_path.extend(scanned.into_iter().map(|track| (track.path.clone(), track)));
        gone.extend(removed);
    }
    let scanned: Vec<_> = scanned_by_path.into_values().collect();
    let gone: Vec<_> = gone.into_iter().collect();
    crate::startup::mark(&format!(
        "rescan walked: {} files reread, {} tracks changed, {} gone",
        progress.total.load(std::sync::atomic::Ordering::Relaxed),
        scanned.len(),
        gone.len()
    ));
    if scanned.is_empty() && gone.is_empty() {
        return Ok(None);
    }
    database.apply_scan(&scanned, &gone)?;
    database.tracks().map(Library::new).map(Some)
}

/// Seconds since the epoch.
pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A number below `bound`, varied enough to pick a starting track.
fn random_below(bound: usize) -> usize {
    if bound == 0 {
        return 0;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    usize::try_from(nanos).unwrap_or(0) % bound
}
