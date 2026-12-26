//! Offline copies of remote tracks: pinned downloads, rules and a rolling play cache.

// Rust guideline compliant 2026-10-09

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::Duration;

use overture_library::{
    AlbumGrouping, CacheState, Library, OfflineEntry, OfflineRule, OfflineSource, Track, TrackId,
    smart,
};
use overture_providers::{CancelToken, DownloadKind, StreamOptions, Transfer};
use overture_system::settings::{OfflineSettings, TranscodeFormat};

use crate::build::provider_options;
use crate::error::{Error, Result};
use crate::events::ServiceEvent;
use crate::shared::{Shared, file_key, lock, now};
use crate::sync::ProviderSync;

/// Downloads that run at the same time unless changed with [`OfflineCache::set_concurrency`].
const DEFAULT_CONCURRENCY: usize = 2;
/// Quality prefix marking entries of the rolling play cache, which may be evicted.
const ROLLING: &str = "rolling ";
/// How often idle download workers check whether the services were dropped.
const WORKER_POLL: Duration = Duration::from_secs(1);
/// Progress events are sent at most once per this many bytes.
const PROGRESS_STEP: u64 = 256 * 1024;
/// Upper bound for [`OfflineSource::MostPlayed`] rules without their own limit.
const MOST_PLAYED_DEFAULT: usize = 100;
const MIB: u64 = 1024 * 1024;
const DAY: i64 = 24 * 60 * 60;

/// Tracks to keep offline, for [`OfflineCache::pin`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum PinTarget {
    /// These tracks.
    Tracks(Vec<TrackId>),
    /// An album, by album artist and title.
    Album {
        /// Album artist.
        artist: String,
        /// Album title.
        title: String,
    },
    /// Every track an artist performs on.
    Artist(String),
    /// A stored playlist.
    Playlist(i64),
    /// A smart playlist, evaluated now.
    SmartPlaylist(i64),
    /// Every track of a genre.
    Genre(String),
}

/// Disk usage of offline copies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct OfflineUsage {
    /// Bytes of pinned and rule copies.
    pub pinned_bytes: u64,
    /// Bytes of the rolling play cache.
    pub rolling_bytes: u64,
    /// Tracks available offline.
    pub tracks: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Pin(Option<i64>),
    Rolling,
}

#[derive(Debug, Clone, Copy)]
struct Job {
    track: TrackId,
    purpose: Purpose,
}

struct Inner {
    shared: Arc<Shared>,
    sync: ProviderSync,
    queue: Mutex<VecDeque<Job>>,
    wake: Condvar,
    active: Mutex<Vec<(TrackId, CancelToken)>>,
    workers: AtomicUsize,
    concurrency: AtomicUsize,
    paused: AtomicBool,
    metered: AtomicBool,
    offline_mode: AtomicBool,
}

/// Keeps remote tracks available without a network connection.
///
/// Pinned tracks and tracks matched by offline rules stay until unpinned; the
/// rolling cache keeps recently played remote tracks up to
/// [`OfflineSettings::rolling_cache_mb`] and evicts the least recently played
/// first. Downloads run on background threads, at most [`OfflineCache::set_concurrency`]
/// at a time, and report through [`ServiceEvent`]s. State lives in the library's
/// offline tables, so it survives restarts.
#[derive(Clone)]
pub struct OfflineCache {
    inner: Arc<Inner>,
}

impl fmt::Debug for OfflineCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OfflineCache")
            .field("queued", &lock(&self.inner.queue).len())
            .field("paused", &self.is_paused())
            .field("offline_mode", &self.is_offline_mode())
            .finish_non_exhaustive()
    }
}

/// Whether `entry` belongs to the rolling play cache.
fn is_rolling(entry: &OfflineEntry) -> bool {
    entry.quality.starts_with(ROLLING)
}

/// Download options and their quality label for the given transcoding settings.
fn download_kind(settings: &OfflineSettings) -> (DownloadKind, String) {
    let format = match settings.transcode.format {
        TranscodeFormat::Original => return (DownloadKind::Original, "original".to_owned()),
        TranscodeFormat::Opus => "opus",
        TranscodeFormat::Mp3 => "mp3",
        TranscodeFormat::Aac => "aac",
        TranscodeFormat::Flac => "flac",
    };
    let bitrate = u32::from(settings.transcode.bitrate_kbps());
    let options = StreamOptions {
        max_bitrate_kbps: Some(bitrate),
        format: Some(format.to_owned()),
        start_offset_ms: None,
    };
    (DownloadKind::Transcoded(options), format!("{format} {bitrate}"))
}

/// Picks entries to evict, least recently used first, until `used` fits in `budget`.
fn evictions(mut candidates: Vec<OfflineEntry>, mut used: u64, budget: u64) -> Vec<OfflineEntry> {
    candidates.sort_by_key(|entry| entry.cached_at);
    let mut chosen = Vec::new();
    for entry in candidates {
        if used <= budget {
            break;
        }
        used = used.saturating_sub(entry.size);
        chosen.push(entry);
    }
    chosen
}

/// The remote tracks of `library` that `source` selects, in order.
pub(crate) fn select(
    library: &Library,
    source: &OfflineSource,
    playlists: &dyn Fn(i64) -> Vec<TrackId>,
    smart_playlists: &dyn Fn(i64) -> Vec<TrackId>,
    time: i64,
) -> Vec<TrackId> {
    let tracks = library.tracks.iter();
    let ids: Vec<TrackId> = match source {
        OfflineSource::Playlist { id } => playlists(*id),
        OfflineSource::SmartPlaylist { id } => smart_playlists(*id),
        OfflineSource::Album { artist, title } => tracks
            .filter(|t| &*t.album_artist == artist && &*t.album == title)
            .map(|t| t.id)
            .collect(),
        OfflineSource::Artist { name } => tracks
            .filter(|t| performs(t, name))
            .map(|t| t.id)
            .collect(),
        OfflineSource::Favorites => tracks.filter(|t| t.favorite).map(|t| t.id).collect(),
        OfflineSource::RecentlyPlayed { days } => tracks
            .filter(|t| {
                t.last_played
                    .is_some_and(|played| time - played <= i64::from(*days) * DAY)
            })
            .map(|t| t.id)
            .collect(),
        OfflineSource::MostPlayed => {
            let mut played: Vec<&Track> = tracks.filter(|t| t.play_count > 0).collect();
            played.sort_by(|a, b| b.play_count.cmp(&a.play_count));
            played
                .into_iter()
                .take(MOST_PLAYED_DEFAULT)
                .map(|t| t.id)
                .collect()
        }
        OfflineSource::RecentlyAdded { days } => tracks
            .filter(|t| time - t.added_at <= i64::from(*days) * DAY)
            .map(|t| t.id)
            .collect(),
    };
    ids.into_iter()
        .filter(|id| library.track(*id).is_some_and(Track::is_remote))
        .collect()
}

fn performs(track: &Track, name: &str) -> bool {
    &*track.artist == name
        || &*track.album_artist == name
        || track.artists.iter().any(|artist| &**artist == name)
}

impl OfflineCache {
    pub(crate) fn new(shared: Arc<Shared>, sync: ProviderSync) -> Self {
        Self {
            inner: Arc::new(Inner {
                shared,
                sync,
                queue: Mutex::new(VecDeque::new()),
                wake: Condvar::new(),
                active: Mutex::new(Vec::new()),
                workers: AtomicUsize::new(0),
                concurrency: AtomicUsize::new(DEFAULT_CONCURRENCY),
                paused: AtomicBool::new(false),
                metered: AtomicBool::new(false),
                offline_mode: AtomicBool::new(false),
            }),
        }
    }

    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    fn settings(&self) -> OfflineSettings {
        self.shared().with_config(|config| config.offline.clone())
    }

    /// Where offline copies are stored.
    #[must_use]
    pub fn storage_location(&self) -> PathBuf {
        self.settings().cache_dir()
    }

    /// Every offline entry, including queued and failed ones.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn entries(&self) -> Result<Vec<OfflineEntry>> {
        Ok(self.shared().db().offline_entries()?)
    }

    /// The offline copy of `track`, if it is complete and still on disk.
    #[must_use]
    pub fn cached_path(&self, track: TrackId) -> Option<PathBuf> {
        let entry = self.shared().db().offline_entry(track).ok()??;
        (entry.state == CacheState::Cached && entry.cached_path.is_file())
            .then_some(entry.cached_path)
    }

    /// How much space offline copies use.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn usage(&self) -> Result<OfflineUsage> {
        let mut usage = OfflineUsage::default();
        for entry in self.entries()? {
            if entry.state != CacheState::Cached {
                continue;
            }
            usage.tracks += 1;
            if is_rolling(&entry) {
                usage.rolling_bytes += entry.size;
            } else {
                usage.pinned_bytes += entry.size;
            }
        }
        Ok(usage)
    }

    /// Sets how many downloads run at once (at least one).
    pub fn set_concurrency(&self, downloads: usize) {
        self.inner
            .concurrency
            .store(downloads.max(1), Ordering::Relaxed);
        self.inner.wake.notify_all();
    }

    /// Holds queued downloads; running ones finish.
    pub fn pause(&self) {
        self.inner.paused.store(true, Ordering::Relaxed);
    }

    /// Continues queued downloads.
    pub fn resume(&self) {
        self.inner.paused.store(false, Ordering::Relaxed);
        self.inner.wake.notify_all();
    }

    /// Whether downloads are paused by [`OfflineCache::pause`].
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::Relaxed)
    }

    /// Tells whether the network is metered; downloads then wait unless
    /// [`OfflineSettings::allow_metered`] is set.
    pub fn set_metered(&self, metered: bool) {
        self.inner.metered.store(metered, Ordering::Relaxed);
        self.inner.wake.notify_all();
    }

    fn held(&self) -> bool {
        self.is_paused()
            || (self.inner.metered.load(Ordering::Relaxed) && !self.settings().allow_metered)
    }

    /// Restricts playback to local files and offline copies.
    pub fn set_offline_mode(&self, offline: bool) {
        self.inner.offline_mode.store(offline, Ordering::Relaxed);
        self.shared().emit(ServiceEvent::LibraryChanged);
    }

    /// Whether offline mode is on.
    #[must_use]
    pub fn is_offline_mode(&self) -> bool {
        self.inner.offline_mode.load(Ordering::Relaxed)
    }

    /// Whether `track` can play without a network: local files and complete copies.
    #[must_use]
    pub fn is_available(&self, track: &Track) -> bool {
        !track.is_remote() || self.cached_path(track.id).is_some()
    }

    /// The tracks playable without a network, for the offline mode filter.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn available(&self, tracks: &[Track]) -> Result<HashSet<TrackId>> {
        let cached: HashSet<TrackId> = self
            .entries()?
            .into_iter()
            .filter(|entry| entry.state == CacheState::Cached)
            .map(|entry| entry.track)
            .collect();
        Ok(tracks
            .iter()
            .filter(|track| !track.is_remote() || cached.contains(&track.id))
            .map(|track| track.id)
            .collect())
    }

    /// Downloads every remote track of `target` and keeps it until unpinned.
    ///
    /// Returns how many downloads were queued.
    ///
    /// # Errors
    ///
    /// Returns database errors and an I/O error when no worker thread can start.
    pub fn pin(&self, target: &PinTarget) -> Result<usize> {
        let library = self.shared().db().library(AlbumGrouping::default())?;
        let ids = match target {
            PinTarget::Tracks(ids) => ids.clone(),
            PinTarget::Genre(genre) => library
                .tracks
                .iter()
                .filter(|t| t.genres.iter().any(|g| g.eq_ignore_ascii_case(genre)))
                .map(|t| t.id)
                .collect(),
            PinTarget::Album { artist, title } => self.resolve_source(
                &library,
                &OfflineSource::Album {
                    artist: artist.clone(),
                    title: title.clone(),
                },
            )?,
            PinTarget::Artist(name) => {
                self.resolve_source(&library, &OfflineSource::Artist { name: name.clone() })?
            }
            PinTarget::Playlist(id) => {
                self.resolve_source(&library, &OfflineSource::Playlist { id: *id })?
            }
            PinTarget::SmartPlaylist(id) => {
                self.resolve_source(&library, &OfflineSource::SmartPlaylist { id: *id })?
            }
        };
        let remote: Vec<TrackId> = ids
            .into_iter()
            .filter(|id| library.track(*id).is_some_and(Track::is_remote))
            .collect();
        self.enqueue(&remote, Purpose::Pin(None))
    }

    /// Removes the offline copies of `tracks`.
    ///
    /// # Errors
    ///
    /// Returns database and file system errors.
    pub fn unpin(&self, tracks: &[TrackId]) -> Result<()> {
        for track in tracks {
            self.cancel(*track);
            self.discard(*track)?;
        }
        self.shared().emit(ServiceEvent::LibraryChanged);
        Ok(())
    }

    /// Stops the download of `track`, queued or running.
    pub fn cancel(&self, track: TrackId) {
        lock(&self.inner.queue).retain(|job| job.track != track);
        for (active, token) in lock(&self.inner.active).iter() {
            if *active == track {
                token.cancel();
            }
        }
    }

    /// Stops every queued and running download.
    pub fn cancel_all(&self) {
        let queued: Vec<TrackId> = lock(&self.inner.queue).drain(..).map(|job| job.track).collect();
        for track in queued {
            drop(self.shared().db().remove_offline(track));
        }
        for (_, token) in lock(&self.inner.active).iter() {
            token.cancel();
        }
    }

    /// Deletes every offline copy and entry.
    ///
    /// # Errors
    ///
    /// Returns database and file system errors.
    pub fn remove_all(&self) -> Result<()> {
        self.cancel_all();
        for entry in self.entries()? {
            self.discard(entry.track)?;
        }
        self.shared().emit(ServiceEvent::LibraryChanged);
        Ok(())
    }

    /// Drops failed entries, entries whose file vanished and files no entry knows.
    ///
    /// Returns how many entries and files were removed.
    ///
    /// # Errors
    ///
    /// Returns database and file system errors.
    pub fn cleanup(&self) -> Result<usize> {
        let mut removed = 0;
        let mut known = HashSet::new();
        for entry in self.entries()? {
            let broken = entry.state == CacheState::Failed
                || (entry.state == CacheState::Cached && !entry.cached_path.is_file());
            if broken {
                self.discard(entry.track)?;
                removed += 1;
            } else {
                known.insert(entry.cached_path);
            }
        }
        let root = self.storage_location();
        for folder in ["pinned", "rolling"] {
            removed += remove_unknown(&root.join(folder), &known)?;
        }
        Ok(removed)
    }

    /// Moves every offline copy to `location` and saves it in the configuration.
    ///
    /// # Errors
    ///
    /// Returns file system, database and configuration errors; files already moved
    /// stay valid because each entry is updated right after its file moves.
    pub fn set_storage_location(&self, location: &Path) -> Result<()> {
        let old = self.storage_location();
        if old == location {
            return Ok(());
        }
        self.pause();
        let outcome = self.move_files(&old, location);
        self.resume();
        outcome?;
        let location = location.to_owned();
        self.shared()
            .change_config(move |config| config.offline.cache_dir = Some(location))?;
        Ok(())
    }

    fn move_files(&self, old: &Path, location: &Path) -> Result<()> {
        for mut entry in self.entries()? {
            let Ok(relative) = entry.cached_path.strip_prefix(old) else {
                continue;
            };
            let target = location.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            if entry.cached_path.is_file() && fs::rename(&entry.cached_path, &target).is_err() {
                // Different file systems: copy, then remove the original.
                fs::copy(&entry.cached_path, &target)?;
                fs::remove_file(&entry.cached_path)?;
            }
            entry.cached_path = target;
            self.shared().db().set_offline(&entry)?;
        }
        Ok(())
    }

    /// Offline rules stored in the library.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn rules(&self) -> Result<Vec<OfflineRule>> {
        Ok(self.shared().db().offline_rules()?)
    }

    /// Adds a rule and downloads what it matches.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn add_rule(&self, rule: &OfflineRule) -> Result<i64> {
        let id = self.shared().db().add_offline_rule(rule)?;
        self.apply_rules()?;
        Ok(id)
    }

    /// Changes a rule and applies it again.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn update_rule(&self, rule: &OfflineRule) -> Result<()> {
        self.shared().db().update_offline_rule(rule)?;
        self.apply_rules()?;
        Ok(())
    }

    /// Removes a rule together with the copies only it kept.
    ///
    /// # Errors
    ///
    /// Returns database and file system errors.
    pub fn remove_rule(&self, id: i64) -> Result<()> {
        self.shared().db().remove_offline_rule(id)?;
        self.apply_rules()?;
        Ok(())
    }

    fn resolve_source(&self, library: &Library, source: &OfflineSource) -> Result<Vec<TrackId>> {
        let db = self.shared().db();
        let playlists = |id: i64| {
            db.playlist(id)
                .ok()
                .flatten()
                .map(|playlist| playlist.tracks)
                .unwrap_or_default()
        };
        let stored = db.smart_playlists()?;
        let offline: HashSet<TrackId> = db.offline_tracks()?;
        let time = now();
        let smart_playlists = |id: i64| {
            stored
                .iter()
                .find(|playlist| playlist.id == id)
                .map(|playlist| {
                    let context = smart::Context {
                        now: time,
                        offline: Some(&offline),
                        seed: 0,
                    };
                    playlist.definition.evaluate(library, &context)
                })
                .unwrap_or_default()
        };
        Ok(select(library, source, &playlists, &smart_playlists, time))
    }

    /// The smart playlists named in [`OfflineSettings::auto_offline_rules`], by id or name.
    fn configured_rules(&self) -> Result<Vec<OfflineRule>> {
        let names = self.settings().auto_offline_rules;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let stored = self.shared().db().smart_playlists()?;
        Ok(stored
            .into_iter()
            .filter(|playlist| {
                names
                    .iter()
                    .any(|name| *name == playlist.name || *name == playlist.id.to_string())
            })
            .map(|playlist| OfflineRule {
                // Negative ids keep these apart from rules stored in the database.
                id: -playlist.id,
                name: playlist.name,
                source: OfflineSource::SmartPlaylist { id: playlist.id },
                max_tracks: None,
                quality: String::new(),
                enabled: true,
                created_at: playlist.created_at,
            })
            .collect())
    }

    /// Re-evaluates every offline rule: downloads newly matched tracks and removes
    /// copies that no rule keeps any more. Runs after each provider sync.
    ///
    /// Returns how many downloads were queued.
    ///
    /// # Errors
    ///
    /// Returns database and file system errors.
    pub fn apply_rules(&self) -> Result<usize> {
        let library = self.shared().db().library(AlbumGrouping::default())?;
        let mut rules = self.rules()?;
        rules.extend(self.configured_rules()?);
        let mut wanted: Vec<(TrackId, i64)> = Vec::new();
        let mut seen = HashSet::new();
        for rule in rules.iter().filter(|rule| rule.enabled) {
            let mut ids = self.resolve_source(&library, &rule.source)?;
            if let Some(max) = rule.max_tracks {
                ids.truncate(usize::try_from(max).unwrap_or(usize::MAX));
            }
            for id in ids {
                if seen.insert(id) {
                    wanted.push((id, rule.id));
                }
            }
        }
        let entries = self.entries()?;
        for entry in &entries {
            if entry.rule.is_some() && !seen.contains(&entry.track) {
                self.cancel(entry.track);
                self.discard(entry.track)?;
            }
        }
        let have: HashSet<TrackId> = entries
            .iter()
            .filter(|entry| entry.state != CacheState::Failed && !is_rolling(entry))
            .map(|entry| entry.track)
            .collect();
        let mut queued = 0;
        for (track, rule) in wanted.into_iter().filter(|(track, _)| !have.contains(track)) {
            queued += self.enqueue(&[track], Purpose::Pin(Some(rule)))?;
        }
        Ok(queued)
    }

    /// Notes that `track` started playing: refreshes its place in the rolling cache,
    /// or caches it when it is remote and not yet offline.
    ///
    /// # Errors
    ///
    /// Returns database errors and an I/O error when no worker thread can start.
    pub fn record_played(&self, track: TrackId) -> Result<()> {
        let existing = self.shared().db().offline_entry(track)?;
        match existing {
            Some(mut entry) if entry.state == CacheState::Cached => {
                if is_rolling(&entry) {
                    entry.cached_at = now();
                    self.shared().db().set_offline(&entry)?;
                }
                Ok(())
            }
            Some(_) => Ok(()),
            None => {
                if self.settings().rolling_cache_mb == 0 {
                    return Ok(());
                }
                self.enqueue(&[track], Purpose::Rolling).map(drop)
            }
        }
    }

    /// Caches the next tracks of the play queue ahead of time, up to
    /// [`OfflineSettings::precache_next`] of them.
    ///
    /// Returns how many downloads were queued.
    ///
    /// # Errors
    ///
    /// Returns database errors and an I/O error when no worker thread can start.
    pub fn precache(&self, upcoming: &[TrackId]) -> Result<usize> {
        let settings = self.settings();
        if settings.rolling_cache_mb == 0 {
            return Ok(0);
        }
        let count = usize::from(settings.precache_next());
        let mut queued = 0;
        for track in upcoming.iter().take(count) {
            if self.shared().db().offline_entry(*track)?.is_none() {
                queued += self.enqueue(&[*track], Purpose::Rolling)?;
            }
        }
        Ok(queued)
    }

    fn enqueue(&self, tracks: &[TrackId], purpose: Purpose) -> Result<usize> {
        let mut queued = 0;
        for &track in tracks {
            let Some(info) = self.shared().db().track(track)? else {
                continue;
            };
            if !info.is_remote() {
                continue;
            }
            let existing = self.shared().db().offline_entry(track)?;
            if let Some(entry) = &existing {
                let promote = matches!(purpose, Purpose::Pin(_)) && is_rolling(entry);
                if entry.state == CacheState::Cached && promote {
                    self.promote(entry.clone(), purpose)?;
                    continue;
                }
                if entry.state != CacheState::Failed && !promote {
                    continue;
                }
            }
            if lock(&self.inner.queue).iter().any(|job| job.track == track) {
                continue;
            }
            let settings = self.settings();
            let (_, quality) = download_kind(&settings);
            let rule = match purpose {
                Purpose::Pin(rule) => rule,
                Purpose::Rolling => None,
            };
            self.shared().db().set_offline(&OfflineEntry {
                track,
                cached_path: PathBuf::new(),
                size: 0,
                state: CacheState::Queued,
                quality: match purpose {
                    Purpose::Pin(_) => quality,
                    Purpose::Rolling => format!("{ROLLING}original"),
                },
                cached_at: now(),
                rule,
            })?;
            lock(&self.inner.queue).push_back(Job { track, purpose });
            self.shared().emit(ServiceEvent::DownloadQueued { track });
            queued += 1;
        }
        if queued > 0 {
            self.ensure_workers()?;
            self.inner.wake.notify_all();
        }
        Ok(queued)
    }

    /// Turns a rolling copy into a pinned one without downloading it again.
    fn promote(&self, mut entry: OfflineEntry, purpose: Purpose) -> Result<()> {
        let target = self.pinned_dir().join(
            entry
                .cached_path
                .file_name()
                .ok_or_else(|| Error::invalid("offline copy without a file name"))?,
        );
        fs::create_dir_all(self.pinned_dir())?;
        fs::rename(&entry.cached_path, &target)?;
        entry.cached_path = target;
        entry.quality = entry.quality.trim_start_matches(ROLLING).to_owned();
        entry.rule = match purpose {
            Purpose::Pin(rule) => rule,
            Purpose::Rolling => None,
        };
        self.shared().db().set_offline(&entry)?;
        Ok(())
    }

    fn pinned_dir(&self) -> PathBuf {
        self.storage_location().join("pinned")
    }

    fn rolling_dir(&self) -> PathBuf {
        self.storage_location().join("rolling")
    }

    fn discard(&self, track: TrackId) -> Result<()> {
        if let Some(entry) = self.shared().db().remove_offline(track)?
            && entry.cached_path.is_file()
        {
            fs::remove_file(&entry.cached_path)?;
        }
        Ok(())
    }

    fn ensure_workers(&self) -> Result<()> {
        let wanted = self.inner.concurrency.load(Ordering::Relaxed);
        while self.inner.workers.load(Ordering::Relaxed) < wanted {
            self.inner.workers.fetch_add(1, Ordering::Relaxed);
            let weak = Arc::downgrade(&self.inner);
            let spawned = thread::Builder::new()
                .name("offline download".into())
                .spawn(move || worker(&weak));
            if let Err(error) = spawned {
                self.inner.workers.fetch_sub(1, Ordering::Relaxed);
                return Err(error.into());
            }
        }
        Ok(())
    }

    /// Takes the next job unless downloads are held; `None` after waiting a while.
    fn next_job(&self) -> Option<Job> {
        let queue = lock(&self.inner.queue);
        let (mut queue, _) = self
            .inner
            .wake
            .wait_timeout_while(queue, WORKER_POLL, |queue| queue.is_empty() || self.held())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.held() {
            return None;
        }
        queue.pop_front()
    }

    fn run(&self, job: Job) {
        let token = CancelToken::new();
        lock(&self.inner.active).push((job.track, token.clone()));
        let outcome = self.download(job, &token);
        lock(&self.inner.active).retain(|(track, _)| *track != job.track);
        match outcome {
            Ok(size) => {
                self.shared().emit(ServiceEvent::DownloadFinished {
                    track: job.track,
                    size,
                });
                self.shared().emit(ServiceEvent::LibraryChanged);
                if let Err(error) = self.enforce_limits() {
                    self.shared().emit(ServiceEvent::DownloadFailed {
                        track: job.track,
                        error: error.to_string(),
                    });
                }
            }
            Err(error) if error.is_cancelled() => {
                drop(self.discard(job.track));
            }
            Err(error) => {
                if let Ok(Some(mut entry)) = self.shared().db().offline_entry(job.track) {
                    entry.state = CacheState::Failed;
                    drop(self.shared().db().set_offline(&entry));
                }
                self.shared().emit(ServiceEvent::DownloadFailed {
                    track: job.track,
                    error: error.to_string(),
                });
            }
        }
    }

    fn download(&self, job: Job, cancel: &CancelToken) -> Result<u64> {
        let track = self
            .shared()
            .db()
            .track(job.track)?
            .ok_or_else(|| Error::not_found(format!("track {}", job.track.0)))?;
        let mut entry = self
            .shared()
            .db()
            .offline_entry(job.track)?
            .ok_or_else(Error::cancelled)?;
        let (provider_entry, provider, remote) = self.inner.sync.owner(&track)?;
        let settings = self.settings();
        let (kind, extension) = match job.purpose {
            Purpose::Pin(_) => {
                let (kind, _) = download_kind(&settings);
                let extension = match &kind {
                    DownloadKind::Transcoded(options) => options.format.clone(),
                    DownloadKind::Original => None,
                };
                (kind, extension)
            }
            Purpose::Rolling => (DownloadKind::Original, None),
        };
        let extension = extension
            .or_else(|| Some(track.extension()))
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| {
                !e.is_empty() && e.len() <= 8 && e.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .unwrap_or_else(|| "audio".to_owned());
        let folder = match job.purpose {
            Purpose::Pin(_) => self.pinned_dir(),
            Purpose::Rolling => self.rolling_dir(),
        }
        .join(file_key(&provider_entry.id));
        fs::create_dir_all(&folder)?;
        let dest = folder.join(format!("{}.{extension}", file_key(&remote)));
        if let Some(size) = u64::try_from(track.size).ok().filter(|size| *size > 0) {
            self.make_room(size, job.purpose)?;
        }
        entry.state = CacheState::Downloading;
        entry.cached_path.clone_from(&dest);
        self.shared().db().set_offline(&entry)?;
        let mut reported = 0;
        let shared = &self.inner.shared;
        let size = provider.download(
            &remote,
            &kind,
            &dest,
            &mut |transfer: Transfer| {
                if transfer.bytes >= reported + PROGRESS_STEP
                    || transfer.total == Some(transfer.bytes)
                {
                    reported = transfer.bytes;
                    shared.emit(ServiceEvent::DownloadProgress {
                        track: job.track,
                        bytes: transfer.bytes,
                        total: transfer.total,
                    });
                }
            },
            cancel,
        )?;
        entry.state = CacheState::Cached;
        entry.size = size;
        entry.cached_at = now();
        self.shared().db().set_offline(&entry)?;
        Ok(size)
    }

    /// Evicts rolling copies so `size` more bytes fit; pinned downloads that cannot
    /// fit under [`OfflineSettings::max_size_mb`] are refused.
    fn make_room(&self, size: u64, purpose: Purpose) -> Result<()> {
        let settings = self.settings();
        let usage = self.usage()?;
        let rolling = self.rolling_entries()?;
        if settings.max_size_mb > 0 {
            let budget = settings.max_size_mb.saturating_mul(MIB);
            let used = usage.pinned_bytes + usage.rolling_bytes + size;
            if purpose != Purpose::Rolling && usage.pinned_bytes + size > budget {
                return Err(Error::invalid(format!(
                    "offline storage is full ({} MB limit)",
                    settings.max_size_mb
                )));
            }
            self.evict(evictions(rolling.clone(), used, budget))?;
        }
        if purpose == Purpose::Rolling {
            let budget = settings.rolling_cache_mb.saturating_mul(MIB);
            let rolling = self.rolling_entries()?;
            let used: u64 = rolling.iter().map(|e| e.size).sum::<u64>() + size;
            self.evict(evictions(rolling, used, budget))?;
        }
        Ok(())
    }

    fn rolling_entries(&self) -> Result<Vec<OfflineEntry>> {
        Ok(self
            .entries()?
            .into_iter()
            .filter(|entry| entry.state == CacheState::Cached && is_rolling(entry))
            .collect())
    }

    /// Brings the rolling cache and the total back under their limits.
    ///
    /// # Errors
    ///
    /// Returns database and file system errors.
    pub fn enforce_limits(&self) -> Result<()> {
        let settings = self.settings();
        let rolling = self.rolling_entries()?;
        let rolling_used: u64 = rolling.iter().map(|e| e.size).sum();
        let mut evicted = evictions(
            rolling.clone(),
            rolling_used,
            settings.rolling_cache_mb.saturating_mul(MIB),
        );
        if settings.max_size_mb > 0 {
            let usage = self.usage()?;
            let freed: u64 = evicted.iter().map(|e| e.size).sum();
            let used = (usage.pinned_bytes + usage.rolling_bytes).saturating_sub(freed);
            let left: Vec<OfflineEntry> = rolling
                .into_iter()
                .filter(|entry| !evicted.iter().any(|gone| gone.track == entry.track))
                .collect();
            evicted.extend(evictions(left, used, settings.max_size_mb.saturating_mul(MIB)));
        }
        self.evict(evicted)
    }

    fn evict(&self, entries: Vec<OfflineEntry>) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut tracks = Vec::with_capacity(entries.len());
        for entry in entries {
            self.discard(entry.track)?;
            tracks.push(entry.track);
        }
        self.shared().emit(ServiceEvent::OfflineEvicted { tracks });
        Ok(())
    }

    /// Waits until no download is queued or running, or `timeout` passes;
    /// returns whether everything finished. Meant for tools and tests.
    #[must_use]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if lock(&self.inner.queue).is_empty() && lock(&self.inner.active).is_empty() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// Stream options for provider `id` honoring its transcoding options.
    pub(crate) fn stream_options(&self, id: &str) -> StreamOptions {
        let entry = self.inner.sync.entry(id).ok();
        let option = |key: &str| entry.as_ref().and_then(|e| e.options.get(key)).cloned();
        StreamOptions {
            max_bitrate_kbps: option(provider_options::STREAM_MAX_BITRATE_KBPS)
                .and_then(|value| value.parse().ok())
                .filter(|kbps| *kbps > 0),
            format: option(provider_options::STREAM_FORMAT).filter(|f| !f.is_empty() && f != "original"),
            start_offset_ms: None,
        }
    }
}

fn worker(weak: &Weak<Inner>) {
    loop {
        let Some(inner) = weak.upgrade() else { return };
        let cache = OfflineCache { inner };
        let wanted = cache.inner.concurrency.load(Ordering::Relaxed);
        if cache.inner.workers.load(Ordering::Relaxed) > wanted {
            cache.inner.workers.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        if let Some(job) = cache.next_job() {
            cache.run(job);
        }
    }
}

/// Removes files under `folder` that `known` does not list; returns how many.
fn remove_unknown(folder: &Path, known: &HashSet<PathBuf>) -> Result<usize> {
    let Ok(children) = fs::read_dir(folder) else {
        return Ok(0);
    };
    let mut removed = 0;
    for child in children {
        let path = child?.path();
        if path.is_dir() {
            removed += remove_unknown(&path, known)?;
        } else if !known.contains(&path) {
            fs::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use overture_system::settings::TranscodeSettings;

    fn entry(track: i64, size: u64, cached_at: i64) -> OfflineEntry {
        OfflineEntry {
            track: TrackId(track),
            cached_path: PathBuf::new(),
            size,
            state: CacheState::Cached,
            quality: format!("{ROLLING}original"),
            cached_at,
            rule: None,
        }
    }

    #[test]
    fn evicts_least_recently_used_first() {
        let entries = vec![entry(1, 10, 30), entry(2, 10, 10), entry(3, 10, 20)];
        let chosen = evictions(entries.clone(), 30, 15);
        let ids: Vec<i64> = chosen.iter().map(|e| e.track.0).collect();
        assert_eq!(ids, vec![2, 3]);
        assert!(evictions(entries, 30, 30).is_empty());
        assert!(is_rolling(&entry(1, 1, 1)));
    }

    #[test]
    fn labels_download_quality() {
        let mut settings = OfflineSettings::default();
        assert_eq!(download_kind(&settings), (DownloadKind::Original, "original".into()));
        settings.transcode = TranscodeSettings {
            format: TranscodeFormat::Opus,
            bitrate_kbps: 128,
        };
        let (kind, label) = download_kind(&settings);
        assert_eq!(label, "opus 128");
        let DownloadKind::Transcoded(options) = kind else {
            panic!("expected a transcoded download");
        };
        assert_eq!(options.max_bitrate_kbps, Some(128));
    }

    #[test]
    fn selects_rule_sources() {
        let remote = |id: i64, title: &str| Track {
            id: TrackId(id),
            title: title.into(),
            artist: "A".into(),
            album_artist: "A".into(),
            album: "X".into(),
            provider_id: Some(1),
            remote_id: Some(title.into()),
            ..Track::default()
        };
        let mut first = remote(1, "one");
        first.favorite = true;
        first.play_count = 3;
        first.last_played = Some(1000);
        let mut second = remote(2, "two");
        second.play_count = 5;
        second.added_at = 1000;
        let local = Track {
            id: TrackId(3),
            favorite: true,
            ..Track::default()
        };
        let library = Library::new(vec![first, second, local]);
        let none = |_: i64| Vec::new();
        let pick = |source: OfflineSource| {
            let mut ids: Vec<i64> = select(&library, &source, &none, &none, 1000)
                .into_iter()
                .map(|t| t.0)
                .collect();
            if source != OfflineSource::MostPlayed {
                ids.sort_unstable();
            }
            ids
        };
        assert_eq!(pick(OfflineSource::Favorites), vec![1], "local tracks are never downloaded");
        assert_eq!(pick(OfflineSource::MostPlayed), vec![2, 1]);
        assert_eq!(pick(OfflineSource::RecentlyPlayed { days: 1 }), vec![1]);
        assert_eq!(pick(OfflineSource::RecentlyAdded { days: 0 }), vec![2]);
        assert_eq!(
            pick(OfflineSource::Album {
                artist: "A".into(),
                title: "X".into()
            }),
            vec![1, 2]
        );
        assert_eq!(pick(OfflineSource::Artist { name: "B".into() }), Vec::<i64>::new());
    }
}
