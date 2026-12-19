//! Remote providers: configuration, catalog sync, two-way playlists and write-back.

// Rust guideline compliant 2026-10-09

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread;
use std::time::Duration;

use overture_library::{Playlist, Separators, Track, TrackId};
use overture_providers::cloud::CloudService;
use overture_providers::cloud::oauth::{AuthorizationRequest, OAuthClient};
use overture_providers::{
    CancelToken, Capabilities, ItemKind, PlaybackReport, PlaybackState, Provider, RemotePlaylist,
    RemoteTrack, ServerInfo, SyncMode, SyncProgress, collect_catalog,
};
use overture_system::settings::ProviderEntry;
use serde::{Deserialize, Serialize};

use crate::build::{self, provider_options};
use crate::error::{Error, Result};
use crate::events::{ServiceEvent, SyncReport};
use crate::shared::{Shared, file_key, lock, now};
use crate::tags::{TagCache, read_remote};

/// After this long, an automatic sync fetches the whole catalog again so tracks
/// deleted on the server disappear locally (incremental syncs cannot see deletions).
const FULL_SYNC_AFTER_SECS: i64 = 24 * 60 * 60;
/// How often the automatic sync checks whether a provider is due.
const AUTO_SYNC_TICK: Duration = Duration::from_secs(30);

/// Which slice of the catalog a sync fetches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SyncKind {
    /// Incremental when possible, full on the first sync and once a day.
    #[default]
    Auto,
    /// The whole catalog; tracks no longer on the server are removed.
    Full,
    /// Only what changed since the last sync (full when the provider cannot tell).
    Incremental,
}

/// What a sync remembers about one remote playlist, to tell local from remote edits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PlaylistSnapshot {
    name: String,
    entries: Vec<String>,
    local: Vec<i64>,
}

/// Per provider sync state, stored as JSON beside the database.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SyncState {
    last_sync: Option<i64>,
    last_full: Option<i64>,
    playlists: BTreeMap<String, PlaylistSnapshot>,
}

/// Lookups between local track ids and remote ids of one provider.
#[derive(Debug, Default)]
struct TrackMap {
    by_remote: HashMap<String, TrackId>,
    by_local: HashMap<TrackId, String>,
}

impl TrackMap {
    fn local(&self, remote: &[String]) -> Vec<TrackId> {
        remote
            .iter()
            .filter_map(|id| self.by_remote.get(id).copied())
            .collect()
    }

    fn remote(&self, local: &[TrackId]) -> Vec<String> {
        local
            .iter()
            .filter_map(|id| self.by_local.get(id).cloned())
            .collect()
    }
}

type SyncedHook = Box<dyn Fn(&str) + Send + Sync>;

struct Inner {
    shared: Arc<Shared>,
    clients: Mutex<HashMap<String, Arc<dyn Provider>>>,
    running: Mutex<HashMap<String, CancelToken>>,
    // Serializes syncs per provider id so two never write the same rows at once.
    sync_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    auto: Arc<(Mutex<bool>, Condvar)>,
    auto_running: Mutex<bool>,
    hooks: Mutex<Vec<SyncedHook>>,
}

/// Manages remote providers and keeps their catalogs in the library.
///
/// Built by [`crate::Services`]; cheap to clone. Provider entries live in
/// [`overture_system::Config::providers`], passwords and tokens in the secret store,
/// and every provider has a row in the library's providers table that its tracks
/// and playlists reference. Long running work happens on background threads and
/// reports through [`ServiceEvent`]s.
#[derive(Clone)]
pub struct ProviderSync {
    inner: Arc<Inner>,
}

impl fmt::Debug for ProviderSync {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let running: Vec<String> = lock(&self.inner.running).keys().cloned().collect();
        f.debug_struct("ProviderSync")
            .field("running", &running)
            .finish_non_exhaustive()
    }
}

/// A browser sign-in to a cloud drive, started with [`ProviderSync::cloud_sign_in`].
pub struct CloudSignIn {
    sync: ProviderSync,
    entry: ProviderEntry,
    request: AuthorizationRequest,
}

impl fmt::Debug for CloudSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudSignIn")
            .field("provider", &self.entry.id)
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

impl CloudSignIn {
    /// The page to open in the user's browser.
    #[must_use]
    pub fn url(&self) -> &str {
        self.request.url()
    }

    /// Waits for the browser to come back, then stores the tokens with the provider.
    ///
    /// Blocks for up to `timeout`; call it from a worker thread.
    ///
    /// # Errors
    ///
    /// Returns an auth error when the user denies access, a cancelled error on
    /// `cancel` or timeout, and network or storage errors.
    pub fn finish(self, timeout: Duration, cancel: &CancelToken) -> Result<()> {
        let http = overture_providers::HttpConfig::default();
        let tokens = self.request.finish(&http, timeout, cancel)?;
        let name = build::secret_ref(&self.entry);
        self.sync
            .inner
            .shared
            .secrets
            .set(&name, &build::encode_tokens(&tokens))?;
        lock(&self.sync.inner.clients).remove(&self.entry.id);
        Ok(())
    }
}

fn year(value: Option<i32>) -> Option<u16> {
    value.and_then(|year| u16::try_from(year).ok())
}

fn small(value: Option<u32>) -> Option<u8> {
    value.and_then(|value| u8::try_from(value).ok())
}

fn names(list: &[String]) -> Arc<[Arc<str>]> {
    list.iter().map(|name| Arc::from(name.as_str())).collect()
}

/// Maps a remote track into a library row (identity, tags and server user data).
pub(crate) fn to_track(remote: &RemoteTrack, synced_at: i64) -> Track {
    let artist = remote.artist.clone().unwrap_or_default();
    let album_artist = remote
        .album_artist
        .clone()
        .unwrap_or_else(|| artist.clone());
    let artists = if remote.artists.is_empty() {
        if artist.is_empty() {
            Vec::new()
        } else {
            vec![artist.clone()]
        }
    } else {
        remote.artists.clone()
    };
    let album_artists = if album_artist.is_empty() {
        Vec::new()
    } else {
        vec![album_artist.clone()]
    };
    Track {
        title: remote.title.as_str().into(),
        artist: artist.as_str().into(),
        album: remote.album.clone().unwrap_or_default().into(),
        album_artist: album_artist.as_str().into(),
        genre: remote.genres.join("; ").into(),
        year: year(remote.year),
        track_no: remote.track_number,
        disc_no: remote.disc_number,
        duration: Duration::from_millis(remote.duration_ms.unwrap_or_default()),
        sample_rate: remote.sample_rate,
        bit_depth: small(remote.bit_depth),
        bitrate: remote.bitrate_kbps,
        channels: small(remote.channels),
        gain_db: remote.replay_gain_track_db,
        album_gain_db: remote.replay_gain_album_db,
        added_at: remote.created.unwrap_or(synced_at),
        mtime: remote.modified.unwrap_or_default(),
        size: remote
            .size
            .and_then(|size| i64::try_from(size).ok())
            .unwrap_or_default(),
        play_count: remote.play_count.unwrap_or_default(),
        last_played: remote.last_played,
        favorite: remote.favorite,
        artists: names(&artists),
        album_artists: names(&album_artists),
        genres: names(&remote.genres),
        comment: remote.comment.clone().unwrap_or_default().into(),
        bpm: remote.bpm.map(|bpm| u16::try_from(bpm).map_or(f32::MAX, f32::from)),
        // Servers rate 1..=5 stars, the library 0..=10 half stars.
        rating: remote.rating.map(|stars| stars.min(5) * 2),
        has_lyrics: remote.has_lyrics.unwrap_or(false) || remote.lyrics_file.is_some(),
        musicbrainz: overture_library::MusicBrainz {
            recording: remote.musicbrainz_id.as_deref().map(Arc::from),
            ..overture_library::MusicBrainz::default()
        },
        remote_id: Some(remote.id.as_str().into()),
        remote_cover_id: remote.cover_id.as_deref().map(Arc::from),
        ..Track::default()
    }
}

/// Library rating (0..=10) to server stars (1..=5), `None` for unrated.
fn stars(rating: Option<u8>) -> Option<u8> {
    rating
        .filter(|rating| *rating > 0)
        .map(|rating| rating.min(10).div_ceil(2))
}

impl ProviderSync {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            inner: Arc::new(Inner {
                shared,
                clients: Mutex::new(HashMap::new()),
                running: Mutex::new(HashMap::new()),
                sync_locks: Mutex::new(HashMap::new()),
                auto: Arc::new((Mutex::new(false), Condvar::new())),
                auto_running: Mutex::new(false),
                hooks: Mutex::new(Vec::new()),
            }),
        }
    }

    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    /// Runs `hook` with the provider id after every successful sync.
    pub(crate) fn on_synced(&self, hook: SyncedHook) {
        lock(&self.inner.hooks).push(hook);
    }

    /// Forgets built clients, so the next use picks up changed settings or secrets.
    pub(crate) fn invalidate(&self) {
        lock(&self.inner.clients).clear();
    }

    /// The configured providers.
    #[must_use]
    pub fn entries(&self) -> Vec<ProviderEntry> {
        self.shared().with_config(|config| config.providers.clone())
    }

    /// The configured provider `id`.
    ///
    /// # Errors
    ///
    /// Returns a not-found error for unknown ids.
    pub fn entry(&self, id: &str) -> Result<ProviderEntry> {
        self.shared()
            .with_config(|config| config.providers.iter().find(|entry| entry.id == id).cloned())
            .ok_or_else(|| Error::not_found(format!("provider {id}")))
    }

    /// Adds a provider, storing `secret` (password, token or API key) in the secret store.
    ///
    /// The configuration is saved and a [`ServiceEvent::ConfigChanged`] is sent.
    ///
    /// # Errors
    ///
    /// Returns an invalid error when the id is taken or the kind has no implementation,
    /// and storage errors from the secret store, database or configuration file.
    pub fn add(&self, mut entry: ProviderEntry, secret: Option<&str>) -> Result<ProviderEntry> {
        if build::entry_provider_kind(&entry).is_none() {
            return Err(Error::unsupported(format!("{:?} sources", entry.kind)));
        }
        if entry.id.is_empty() || self.entry(&entry.id).is_ok() {
            return Err(Error::invalid(format!("provider id {:?} is taken", entry.id)));
        }
        let name = build::secret_ref(&entry);
        entry.secret = Some(name.clone());
        if let Some(secret) = secret {
            self.shared().secrets.set(&name, secret)?;
        }
        self.database_id(&entry)?;
        let stored = entry.clone();
        self.shared()
            .change_config(move |config| config.providers.push(stored))?;
        Ok(entry)
    }

    /// Replaces the settings of an existing provider; `Some(secret)` also replaces its secret.
    ///
    /// # Errors
    ///
    /// Returns a not-found error for unknown ids and storage errors.
    pub fn update(&self, mut entry: ProviderEntry, secret: Option<&str>) -> Result<()> {
        let old = self.entry(&entry.id)?;
        entry.secret = entry.secret.or(old.secret);
        if let Some(secret) = secret {
            self.shared().secrets.set(&build::secret_ref(&entry), secret)?;
        }
        self.database_id(&entry)?;
        lock(&self.inner.clients).remove(&entry.id);
        let stored = entry.clone();
        self.shared().change_config(move |config| {
            if let Some(slot) = config.providers.iter_mut().find(|e| e.id == stored.id) {
                *slot = stored;
            }
        })?;
        Ok(())
    }

    /// Removes a provider with its secrets, tracks, playlists and sync state.
    ///
    /// # Errors
    ///
    /// Returns a not-found error for unknown ids and storage errors.
    pub fn remove(&self, id: &str) -> Result<()> {
        let entry = self.entry(id)?;
        self.cancel(id);
        let shared = self.shared();
        let secrets = [build::secret_ref(&entry), build::client_secret_ref(id)];
        for name in &secrets {
            shared.secrets.delete(name)?;
        }
        if let Some(row) = self.find_row(id)? {
            let db = shared.db();
            // Linked playlists reference the provider row; drop them before the row.
            for summary in db.playlist_summaries()? {
                if summary.provider_id == Some(row) {
                    db.delete_playlist(summary.id)?;
                }
            }
            db.remove_provider(row)?;
        }
        for path in [self.state_path(id), self.tags_path(id)] {
            if path.exists() {
                fs::remove_file(path)?;
            }
        }
        lock(&self.inner.clients).remove(id);
        let id = id.to_owned();
        shared.change_config(move |config| config.providers.retain(|e| e.id != id))?;
        shared.emit(ServiceEvent::LibraryChanged);
        Ok(())
    }

    /// Connects to `entry` and returns what the server says about itself.
    ///
    /// `secret` overrides the stored one, so settings can be checked before saving.
    /// Blocks on the network.
    ///
    /// # Errors
    ///
    /// Returns auth, network and protocol errors from the provider.
    pub fn test(&self, entry: &ProviderEntry, secret: Option<&str>) -> Result<ServerInfo> {
        let secret = match secret {
            Some(secret) => Some(secret.to_owned()),
            None => self.shared().secret(entry.secret.as_ref())?,
        };
        let provider = build::build(entry, secret, Some(&self.shared().secrets))?;
        Ok(provider.test_connection()?)
    }

    /// Starts the browser sign-in of a cloud drive entry.
    ///
    /// The entry's [`provider_options::CLIENT_ID`] must hold the OAuth client id the user
    /// registered with the service; `client_secret`, when the service needs one, is stored
    /// for later token refreshes. Open [`CloudSignIn::url`], then call [`CloudSignIn::finish`].
    ///
    /// # Errors
    ///
    /// Returns an invalid error for non-cloud entries or a missing client id, and I/O
    /// errors when the loopback port cannot be bound.
    pub fn cloud_sign_in(
        &self,
        entry: &ProviderEntry,
        client_secret: Option<&str>,
    ) -> Result<CloudSignIn> {
        let kind = build::entry_provider_kind(entry);
        let service = CloudService::ALL
            .into_iter()
            .find(|service| Some(service.kind()) == kind)
            .ok_or_else(|| Error::invalid(format!("{} is not a cloud drive", entry.name)))?;
        let client_id = entry
            .options
            .get(provider_options::CLIENT_ID)
            .cloned()
            .unwrap_or_default();
        if let Some(secret) = client_secret {
            self.shared()
                .secrets
                .set(&build::client_secret_ref(&entry.id), secret)?;
        }
        let stored_secret = self
            .shared()
            .secret(Some(&build::client_secret_ref(&entry.id)))?;
        let client = OAuthClient {
            client_id,
            client_secret: stored_secret.map(overture_providers::Secret::new),
            redirect_port: entry
                .options
                .get(provider_options::REDIRECT_PORT)
                .and_then(|port| port.parse().ok()),
        };
        let request = overture_providers::cloud::CloudDrive::authorize(service, client)?;
        Ok(CloudSignIn {
            sync: self.clone(),
            entry: entry.clone(),
            request,
        })
    }

    /// The client of provider `id`, built on first use.
    ///
    /// # Errors
    ///
    /// Returns a not-found error for unknown ids, an unsupported error for kinds
    /// without an implementation and errors from reading the secret.
    pub fn client(&self, id: &str) -> Result<Arc<dyn Provider>> {
        if let Some(client) = lock(&self.inner.clients).get(id) {
            return Ok(Arc::clone(client));
        }
        let entry = self.entry(id)?;
        let secret = self.shared().secret(entry.secret.as_ref())?;
        let client = build::build(&entry, secret, Some(&self.shared().secrets))?;
        lock(&self.inner.clients).insert(id.to_owned(), Arc::clone(&client));
        Ok(client)
    }

    /// The provider entry, client and remote id behind a library track.
    pub(crate) fn owner(
        &self,
        track: &Track,
    ) -> Result<(ProviderEntry, Arc<dyn Provider>, String)> {
        let (Some(row), Some(remote)) = (track.provider_id, track.remote_id.as_deref()) else {
            return Err(Error::invalid("not a provider track"));
        };
        let id = self
            .config_id(row)?
            .ok_or_else(|| Error::not_found(format!("provider row {row}")))?;
        let entry = self.entry(&id)?;
        Ok((entry, self.client(&id)?, remote.to_owned()))
    }

    /// The configuration id of library provider row `row`.
    ///
    /// # Errors
    ///
    /// Returns database errors.
    pub fn config_id(&self, row: i64) -> Result<Option<String>> {
        let rows = self.shared().db().providers()?;
        Ok(rows
            .into_iter()
            .find(|provider| provider.id == row)
            .and_then(|provider| row_config_id(&provider.settings)))
    }

    fn find_row(&self, id: &str) -> Result<Option<i64>> {
        let rows = self.shared().db().providers()?;
        Ok(rows
            .into_iter()
            .find(|provider| row_config_id(&provider.settings).as_deref() == Some(id))
            .map(|provider| provider.id))
    }

    /// The library provider row of `entry`, created or refreshed as needed.
    fn database_id(&self, entry: &ProviderEntry) -> Result<i64> {
        let kind = build::entry_provider_kind(entry)
            .map_or("unknown", overture_providers::ProviderKind::as_str);
        let mut row = overture_library::Provider {
            id: 0,
            kind: kind.to_owned(),
            name: entry.name.clone(),
            base_url: entry.url.clone(),
            user: entry.username.clone(),
            settings: serde_json::json!({ "config_id": entry.id }).to_string(),
            enabled: entry.enabled,
        };
        let existing = self.find_row(&entry.id)?;
        let db = self.shared().db();
        match existing {
            Some(id) => {
                row.id = id;
                db.update_provider(&row)?;
                Ok(id)
            }
            None => Ok(db.add_provider(&row, now())?),
        }
    }

    fn state_path(&self, id: &str) -> PathBuf {
        self.shared()
            .paths
            .state_dir
            .join("sync")
            .join(format!("{}.json", file_key(id)))
    }

    fn tags_path(&self, id: &str) -> PathBuf {
        self.shared()
            .paths
            .state_dir
            .join("tags")
            .join(format!("{}.json", file_key(id)))
    }

    fn load_state(&self, id: &str) -> SyncState {
        fs::read(self.state_path(id))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save_state(&self, id: &str, state: &SyncState) -> Result<()> {
        let path = self.state_path(id);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec(state).map_err(std::io::Error::other)?;
        fs::write(path, bytes)?;
        Ok(())
    }

    /// Unix time of the last successful sync of provider `id`.
    #[must_use]
    pub fn last_sync(&self, id: &str) -> Option<i64> {
        self.load_state(id).last_sync
    }

    /// Whether provider `id` is syncing right now.
    #[must_use]
    pub fn is_syncing(&self, id: &str) -> bool {
        lock(&self.inner.running).contains_key(id)
    }

    /// Asks a running sync of provider `id` to stop; the library keeps its previous state.
    pub fn cancel(&self, id: &str) {
        if let Some(token) = lock(&self.inner.running).get(id) {
            token.cancel();
        }
    }

    /// Starts a background sync of provider `id`; does nothing when one is running.
    ///
    /// Progress and the outcome arrive as [`ServiceEvent::SyncProgress`],
    /// [`ServiceEvent::SyncFinished`] or [`ServiceEvent::SyncFailed`].
    ///
    /// # Errors
    ///
    /// Returns a not-found error for unknown ids and an I/O error when no thread can start.
    pub fn sync(&self, id: &str, kind: SyncKind) -> Result<()> {
        self.entry(id)?;
        if self.is_syncing(id) {
            return Ok(());
        }
        let this = self.clone();
        let id = id.to_owned();
        thread::Builder::new()
            .name(format!("sync {id}"))
            .spawn(move || {
                // The outcome is reported through events.
                drop(this.sync_now(&id, kind));
            })?;
        Ok(())
    }

    /// Starts a background sync of every enabled provider.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when no thread can start.
    pub fn sync_all(&self, kind: SyncKind) -> Result<()> {
        for entry in self.entries().into_iter().filter(|entry| entry.enabled) {
            self.sync(&entry.id, kind)?;
        }
        Ok(())
    }

    /// Syncs provider `id` on the calling thread and returns what changed.
    ///
    /// Sends the same events as [`ProviderSync::sync`].
    ///
    /// # Errors
    ///
    /// Returns provider, database and storage errors, or a cancelled error after [`ProviderSync::cancel`].
    pub fn sync_now(&self, id: &str, kind: SyncKind) -> Result<SyncReport> {
        let gate = Arc::clone(
            lock(&self.inner.sync_locks)
                .entry(id.to_owned())
                .or_default(),
        );
        let _serialized = lock(&gate);
        let cancel = CancelToken::new();
        lock(&self.inner.running).insert(id.to_owned(), cancel.clone());
        self.shared().emit(ServiceEvent::SyncStarted {
            provider: id.to_owned(),
        });
        let outcome = self.run_sync(id, kind, &cancel);
        lock(&self.inner.running).remove(id);
        match &outcome {
            Ok(report) => {
                self.shared().emit(ServiceEvent::SyncFinished {
                    provider: id.to_owned(),
                    report: *report,
                });
                self.shared().emit(ServiceEvent::LibraryChanged);
                for hook in lock(&self.inner.hooks).iter() {
                    hook(id);
                }
            }
            Err(error) => self.shared().emit(ServiceEvent::SyncFailed {
                provider: id.to_owned(),
                error: error.to_string(),
            }),
        }
        outcome
    }

    fn run_sync(&self, id: &str, kind: SyncKind, cancel: &CancelToken) -> Result<SyncReport> {
        let entry = self.entry(id)?;
        if !entry.enabled {
            return Err(Error::invalid(format!("{} is disabled", entry.name)));
        }
        let provider = self.client(id)?;
        let row = self.database_id(&entry)?;
        let mut state = self.load_state(id);
        let caps = provider.capabilities();
        let mode = choose_mode(kind, &state, caps, now());
        let shared = self.shared();
        let catalog = collect_catalog(
            &*provider,
            mode,
            &mut |progress: SyncProgress| {
                shared.emit(ServiceEvent::SyncProgress {
                    provider: id.to_owned(),
                    phase: progress.phase,
                    done: progress.done,
                    total: progress.total,
                });
            },
            cancel,
        )?;
        let started = catalog.summary.started_at;
        let complete = catalog.summary.complete;
        let mut report = SyncReport {
            full: complete,
            tracks: catalog.tracks.len(),
            ..SyncReport::default()
        };
        let mut tracks: Vec<Track> = catalog
            .tracks
            .iter()
            .map(|remote| to_track(remote, started))
            .collect();
        if !caps.server_metadata {
            report.tags_read = self.read_tags(id, &*provider, &catalog.tracks, &mut tracks, complete, cancel)?;
        }
        cancel.check()?;

        let before: HashSet<String> = self.track_map(row)?.by_remote.into_keys().collect();
        {
            let mut db = shared.db();
            if complete {
                db.apply_provider_tracks(row, &tracks)?;
            } else {
                db.upsert_provider_tracks(row, &tracks)?;
            }
        }
        if complete {
            let seen: HashSet<&str> = catalog.tracks.iter().map(|t| t.id.as_str()).collect();
            report.removed = before.iter().filter(|id| !seen.contains(id.as_str())).count();
        }
        self.apply_user_data(row, &catalog.tracks, caps)?;

        if caps.playlists {
            let map = self.track_map(row)?;
            let (pulled, pushed) = self.sync_playlists(
                &*provider,
                row,
                caps,
                &catalog.playlists,
                complete,
                &map,
                &mut state,
            )?;
            report.playlists = pulled;
            report.playlists_pushed = pushed;
        }
        state.last_sync = Some(started);
        if complete {
            state.last_full = Some(started);
        }
        self.save_state(id, &state)?;
        Ok(report)
    }

    /// Replaces server metadata by real file tags for file based providers.
    fn read_tags(
        &self,
        id: &str,
        provider: &dyn Provider,
        remote: &[RemoteTrack],
        tracks: &mut [Track],
        complete: bool,
        cancel: &CancelToken,
    ) -> Result<usize> {
        // The same splitting rules as local folder scans, so credits look alike.
        let separators = Separators::default();
        let mut cache = TagCache::load(&self.tags_path(id));
        let total = remote.len() as u64;
        let mut read = 0;
        for (done, (remote, track)) in remote.iter().zip(tracks.iter_mut()).enumerate() {
            cancel.check()?;
            let tags = if let Some(tags) = cache.get(remote) {
                Some(tags.clone())
            } else {
                let tags = read_remote(provider, remote, &separators);
                if let Some(tags) = &tags {
                    cache.put(remote, tags.clone());
                    read += 1;
                }
                tags
            };
            if let Some(tags) = tags {
                tags.apply(track);
            }
            self.shared().emit(ServiceEvent::SyncProgress {
                provider: id.to_owned(),
                phase: overture_providers::SyncPhase::Files,
                done: done as u64 + 1,
                total: Some(total),
            });
        }
        if complete {
            let seen: HashSet<&str> = remote.iter().map(|t| t.id.as_str()).collect();
            cache.retain(|id| seen.contains(id));
        }
        cache.save()?;
        Ok(read)
    }

    fn track_map(&self, row: i64) -> Result<TrackMap> {
        let tracks = self.shared().db().tracks()?;
        let mut map = TrackMap::default();
        for track in tracks.into_iter().filter(|t| t.provider_id == Some(row)) {
            if let Some(remote) = track.remote_id.as_deref() {
                map.by_remote.insert(remote.to_owned(), track.id);
                map.by_local.insert(track.id, remote.to_owned());
            }
        }
        Ok(map)
    }

    /// Copies server favorites and ratings, which the upsert leaves alone to protect
    /// local edits of local files.
    fn apply_user_data(&self, row: i64, remote: &[RemoteTrack], caps: Capabilities) -> Result<()> {
        let wanted: HashMap<&str, &RemoteTrack> =
            remote.iter().map(|track| (track.id.as_str(), track)).collect();
        let stored = self.shared().db().tracks()?;
        let db = self.shared().db();
        for track in stored.iter().filter(|t| t.provider_id == Some(row)) {
            let Some(remote) = track.remote_id.as_deref().and_then(|id| wanted.get(id)) else {
                continue;
            };
            if caps.favorites && track.favorite != remote.favorite {
                db.set_favorite(track.id, remote.favorite)?;
            }
            let rating = remote.rating.map(|stars| stars.min(5) * 2);
            if caps.ratings && stars(track.rating) != stars(rating) {
                db.set_rating(track.id, rating)?;
            }
        }
        Ok(())
    }

    #[expect(clippy::too_many_arguments, reason = "internal step of one sync run")]
    fn sync_playlists(
        &self,
        provider: &dyn Provider,
        row: i64,
        caps: Capabilities,
        remote: &[RemotePlaylist],
        complete: bool,
        map: &TrackMap,
        state: &mut SyncState,
    ) -> Result<(usize, usize)> {
        let linked = self.linked_playlists(row)?;
        let mut pulled = 0;
        let mut pushed = 0;
        let mut seen = HashSet::new();
        for playlist in remote {
            seen.insert(playlist.id.clone());
            let local = linked.get(&playlist.id).cloned();
            let snapshot = state.playlists.get(&playlist.id).cloned();
            let (next, was_pushed) =
                self.reconcile(provider, row, caps, playlist, local, snapshot.as_ref(), map)?;
            state.playlists.insert(playlist.id.clone(), next);
            if was_pushed {
                pushed += 1;
            } else {
                pulled += 1;
            }
        }
        for (remote_id, local) in linked {
            if seen.contains(&remote_id) {
                continue;
            }
            if complete {
                // Deleted on the server: the local copy goes too.
                self.shared().db().delete_playlist(local.id)?;
                state.playlists.remove(&remote_id);
                continue;
            }
            // Incremental syncs skip unchanged server playlists; local edits still go out.
            let snapshot = state.playlists.get(&remote_id).cloned();
            if snapshot.as_ref().is_some_and(|s| !locally_changed(&local, s)) {
                continue;
            }
            let playlist = provider.playlist(&remote_id)?;
            let (next, was_pushed) =
                self.reconcile(provider, row, caps, &playlist, Some(local), snapshot.as_ref(), map)?;
            state.playlists.insert(remote_id, next);
            if was_pushed {
                pushed += 1;
            } else {
                pulled += 1;
            }
        }
        Ok((pulled, pushed))
    }

    fn linked_playlists(&self, row: i64) -> Result<HashMap<String, Playlist>> {
        let db = self.shared().db();
        let mut linked = HashMap::new();
        for summary in db.playlist_summaries()? {
            if summary.provider_id != Some(row) {
                continue;
            }
            if let Some(playlist) = db.playlist(summary.id)?
                && let Some(remote) = playlist.remote_id.clone()
            {
                linked.insert(remote, playlist);
            }
        }
        Ok(linked)
    }

    /// Brings one playlist pair in line: local edits are pushed when the server copy did
    /// not change since the last sync, otherwise the server copy wins.
    #[expect(clippy::too_many_arguments, reason = "internal step of one sync run")]
    fn reconcile(
        &self,
        provider: &dyn Provider,
        row: i64,
        caps: Capabilities,
        remote: &RemotePlaylist,
        local: Option<Playlist>,
        snapshot: Option<&PlaylistSnapshot>,
        map: &TrackMap,
    ) -> Result<(PlaylistSnapshot, bool)> {
        let remote_entries: Vec<String> =
            remote.entries.iter().map(|e| e.track_id.clone()).collect();
        let stamp = now();
        if let Some(local) = &local
            && let Some(snapshot) = snapshot
        {
            let remote_changed = snapshot.entries != remote_entries || snapshot.name != remote.name;
            if locally_changed(local, snapshot)
                && !remote_changed
                && remote.editable
                && caps.playlist_editing
            {
                let wanted = map.remote(&local.tracks);
                if local.name != remote.name {
                    provider.rename_playlist(&remote.id, &local.name)?;
                }
                if wanted != remote_entries {
                    let positions: Vec<usize> = (0..remote.entries.len()).collect();
                    if !positions.is_empty() {
                        provider.remove_from_playlist(&remote.id, &positions)?;
                    }
                    if !wanted.is_empty() {
                        provider.add_to_playlist(&remote.id, &wanted)?;
                    }
                }
                return Ok((
                    PlaylistSnapshot {
                        name: local.name.clone(),
                        entries: wanted,
                        local: local.tracks.iter().map(|t| t.0).collect(),
                    },
                    true,
                ));
            }
        }
        let tracks = map.local(&remote_entries);
        let mut db = self.shared().db();
        let id = match &local {
            Some(local) => {
                if local.name != remote.name {
                    db.rename_playlist(local.id, &remote.name, stamp)?;
                }
                local.id
            }
            None => {
                let id = db.create_playlist(&remote.name, stamp)?;
                db.set_playlist_remote(id, Some((row, &remote.id)))?;
                id
            }
        };
        if let Some(comment) = remote.comment.as_deref().filter(|c| !c.is_empty()) {
            db.set_playlist_description(id, comment, stamp)?;
        }
        if local.as_ref().is_none_or(|local| local.tracks != tracks) {
            db.set_playlist_tracks(id, &tracks, stamp)?;
        }
        Ok((
            PlaylistSnapshot {
                name: remote.name.clone(),
                entries: remote_entries,
                local: tracks.iter().map(|t| t.0).collect(),
            },
            false,
        ))
    }

    /// Creates local playlist `playlist` on provider `id` and links the two.
    ///
    /// Only tracks of that provider are sent; later edits sync both ways.
    ///
    /// # Errors
    ///
    /// Returns a not-found error for unknown playlists or providers, an unsupported
    /// error when the provider cannot create playlists, and provider errors.
    pub fn link_playlist(&self, playlist: i64, id: &str) -> Result<()> {
        let provider = self.client(id)?;
        if !provider.capabilities().playlist_editing {
            return Err(Error::unsupported(format!("playlists on {}", provider.name())));
        }
        let row = self.database_id(&self.entry(id)?)?;
        let local = self
            .shared()
            .db()
            .playlist(playlist)?
            .ok_or_else(|| Error::not_found(format!("playlist {playlist}")))?;
        let map = self.track_map(row)?;
        let wanted = map.remote(&local.tracks);
        let created = provider.create_playlist(&local.name, &wanted)?;
        self.shared()
            .db()
            .set_playlist_remote(playlist, Some((row, &created.id)))?;
        let mut state = self.load_state(id);
        state.playlists.insert(
            created.id,
            PlaylistSnapshot {
                name: local.name,
                entries: wanted,
                local: local.tracks.iter().map(|t| t.0).collect(),
            },
        );
        self.save_state(id, &state)
    }

    /// Sends the local edits of a linked playlist to its provider now, in the background.
    ///
    /// Failures arrive as [`ServiceEvent::WriteBackFailed`].
    ///
    /// # Errors
    ///
    /// Returns a not-found error when the playlist does not exist or is not linked.
    pub fn push_playlist(&self, playlist: i64) -> Result<()> {
        let local = self
            .shared()
            .db()
            .playlist(playlist)?
            .ok_or_else(|| Error::not_found(format!("playlist {playlist}")))?;
        let (Some(row), Some(remote_id)) = (local.provider_id, local.remote_id.clone()) else {
            return Err(Error::not_found(format!("playlist {playlist} has no provider")));
        };
        let id = self
            .config_id(row)?
            .ok_or_else(|| Error::not_found(format!("provider row {row}")))?;
        let this = self.clone();
        self.background(id.clone(), "playlist", move || {
            let provider = this.client(&id)?;
            let gate = Arc::clone(lock(&this.inner.sync_locks).entry(id.clone()).or_default());
            let _serialized = lock(&gate);
            let remote = provider.playlist(&remote_id)?;
            let map = this.track_map(row)?;
            let mut state = this.load_state(&id);
            let snapshot = state.playlists.get(&remote_id).cloned();
            let (next, _) = this.reconcile(
                &*provider,
                row,
                provider.capabilities(),
                &remote,
                Some(local),
                snapshot.as_ref(),
                &map,
            )?;
            state.playlists.insert(remote_id, next);
            this.save_state(&id, &state)?;
            this.shared().emit(ServiceEvent::LibraryChanged);
            Ok(())
        })
    }

    /// Deletes a playlist locally and, when it is linked, on its provider too.
    ///
    /// # Errors
    ///
    /// Returns database errors; provider failures arrive as [`ServiceEvent::WriteBackFailed`].
    pub fn delete_playlist(&self, playlist: i64) -> Result<()> {
        let local = self.shared().db().playlist(playlist)?;
        self.shared().db().delete_playlist(playlist)?;
        self.shared().emit(ServiceEvent::LibraryChanged);
        let Some(local) = local else { return Ok(()) };
        let (Some(row), Some(remote_id)) = (local.provider_id, local.remote_id) else {
            return Ok(());
        };
        let Some(id) = self.config_id(row)? else { return Ok(()) };
        let this = self.clone();
        self.background(id.clone(), "playlist", move || {
            this.client(&id)?.delete_playlist(&remote_id)?;
            let mut state = this.load_state(&id);
            state.playlists.remove(&remote_id);
            this.save_state(&id, &state)
        })
    }

    /// Marks a track as favorite locally and on the provider that owns it.
    ///
    /// # Errors
    ///
    /// Returns database errors; provider failures arrive as [`ServiceEvent::WriteBackFailed`].
    pub fn set_favorite(&self, track: TrackId, favorite: bool) -> Result<()> {
        self.shared().db().set_favorite(track, favorite)?;
        self.write_back(track, "favorite", move |provider, remote| {
            if provider.capabilities().favorites {
                provider.set_favorite(ItemKind::Track, remote, favorite)?;
            }
            Ok(())
        })
    }

    /// Sets a track's rating (0..=10, `None` clears) locally and on its provider.
    ///
    /// # Errors
    ///
    /// Returns database errors; provider failures arrive as [`ServiceEvent::WriteBackFailed`].
    pub fn set_rating(&self, track: TrackId, rating: Option<u8>) -> Result<()> {
        self.shared().db().set_rating(track, rating)?;
        self.write_back(track, "rating", move |provider, remote| {
            if provider.capabilities().ratings {
                provider.set_rating(ItemKind::Track, remote, stars(rating))?;
            }
            Ok(())
        })
    }

    /// Reports playback of a provider track to its server (now playing, progress, scrobble).
    ///
    /// Local tracks are ignored.
    ///
    /// # Errors
    ///
    /// Returns database errors; provider failures arrive as [`ServiceEvent::WriteBackFailed`].
    pub fn report_playback(&self, track: TrackId, state: PlaybackState, position: Duration) -> Result<()> {
        let duration = self
            .shared()
            .db()
            .track(track)?
            .map(|t| u64::try_from(t.duration.as_millis()).unwrap_or(u64::MAX));
        let position_ms = u64::try_from(position.as_millis()).unwrap_or(u64::MAX);
        let timestamp = now();
        self.write_back(track, "playback", move |provider, remote| {
            if provider.capabilities().playback_reports {
                provider.report_playback(&PlaybackReport {
                    track_id: remote.to_owned(),
                    state,
                    position_ms,
                    duration_ms: duration.filter(|d| *d > 0),
                    timestamp,
                })?;
            }
            Ok(())
        })
    }

    fn write_back(
        &self,
        track: TrackId,
        action: &'static str,
        send: impl FnOnce(&dyn Provider, &str) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let Some(track) = self.shared().db().track(track)? else {
            return Err(Error::not_found(format!("track {}", track.0)));
        };
        if !track.is_remote() {
            return Ok(());
        }
        let Some(id) = track.provider_id.map(|row| self.config_id(row)).transpose()?.flatten()
        else {
            return Ok(());
        };
        let this = self.clone();
        self.background(id, action, move || {
            let (_, provider, remote) = this.owner(&track)?;
            send(&*provider, &remote)
        })
    }

    /// Runs `work` on a thread, reporting a failure as [`ServiceEvent::WriteBackFailed`].
    fn background(
        &self,
        provider: String,
        action: &'static str,
        work: impl FnOnce() -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let shared = Arc::clone(&self.inner.shared);
        thread::Builder::new()
            .name(format!("write-back {action}"))
            .spawn(move || {
                if let Err(error) = work() {
                    shared.emit(ServiceEvent::WriteBackFailed {
                        provider,
                        action,
                        error: error.to_string(),
                    });
                }
            })?;
        Ok(())
    }

    /// Starts syncing providers in the background at the interval of their
    /// [`provider_options::SYNC_INTERVAL_MINUTES`] option; calling it again does nothing.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when no thread can start.
    pub fn start_auto_sync(&self) -> Result<()> {
        let mut started = lock(&self.inner.auto_running);
        if *started {
            return Ok(());
        }
        *lock(&self.inner.auto.0) = false;
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let signal = Arc::clone(&self.inner.auto);
        thread::Builder::new()
            .name("auto sync".into())
            .spawn(move || auto_sync_loop(&weak, &signal))?;
        *started = true;
        Ok(())
    }

    /// Stops the automatic sync started with [`ProviderSync::start_auto_sync`].
    pub fn stop_auto_sync(&self) {
        let (stopped, wake) = &*self.inner.auto;
        *lock(stopped) = true;
        wake.notify_all();
        *lock(&self.inner.auto_running) = false;
    }

    /// The providers whose automatic sync is due at `time`.
    fn due(&self, time: i64) -> Vec<String> {
        self.entries()
            .into_iter()
            .filter(|entry| entry.enabled)
            .filter_map(|entry| {
                let minutes: i64 = entry
                    .options
                    .get(provider_options::SYNC_INTERVAL_MINUTES)?
                    .parse()
                    .ok()
                    .filter(|minutes| *minutes > 0)?;
                let last = self.last_sync(&entry.id).unwrap_or(i64::MIN / 2);
                (time - last >= minutes * 60).then_some(entry.id)
            })
            .collect()
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let (stopped, wake) = &*self.auto;
        *lock(stopped) = true;
        wake.notify_all();
    }
}

fn auto_sync_loop(weak: &Weak<Inner>, signal: &(Mutex<bool>, Condvar)) {
    let (stopped, wake) = signal;
    loop {
        {
            let guard = lock(stopped);
            let (guard, _) = wake
                .wait_timeout_while(guard, AUTO_SYNC_TICK, |stopped| !*stopped)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard {
                return;
            }
        }
        let Some(inner) = weak.upgrade() else { return };
        let sync = ProviderSync { inner };
        for id in sync.due(now()) {
            // A failed start is retried on the next tick.
            drop(sync.sync(&id, SyncKind::Auto));
        }
    }
}

fn row_config_id(settings: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(settings)
        .ok()?
        .get("config_id")?
        .as_str()
        .map(str::to_owned)
}

fn locally_changed(local: &Playlist, snapshot: &PlaylistSnapshot) -> bool {
    local.name != snapshot.name
        || local.tracks.iter().map(|t| t.0).collect::<Vec<_>>() != snapshot.local
}

fn choose_mode(kind: SyncKind, state: &SyncState, caps: Capabilities, time: i64) -> SyncMode {
    let since = match (kind, state.last_sync) {
        (SyncKind::Full, _) | (_, None) => return SyncMode::Full,
        (_, Some(last)) => last,
    };
    if !caps.incremental_sync {
        return SyncMode::Full;
    }
    let stale = state
        .last_full
        .is_none_or(|full| time - full >= FULL_SYNC_AFTER_SECS);
    if kind == SyncKind::Auto && stale {
        SyncMode::Full
    } else {
        SyncMode::Since(since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_sync_mode() {
        let incremental = Capabilities {
            incremental_sync: true,
            ..Capabilities::default()
        };
        let mut state = SyncState::default();
        assert_eq!(choose_mode(SyncKind::Incremental, &state, incremental, 100), SyncMode::Full);
        state.last_sync = Some(50);
        state.last_full = Some(50);
        assert_eq!(choose_mode(SyncKind::Auto, &state, incremental, 100), SyncMode::Since(50));
        assert_eq!(choose_mode(SyncKind::Full, &state, incremental, 100), SyncMode::Full);
        assert_eq!(
            choose_mode(SyncKind::Auto, &state, Capabilities::default(), 100),
            SyncMode::Full
        );
        let later = 50 + FULL_SYNC_AFTER_SECS;
        assert_eq!(choose_mode(SyncKind::Auto, &state, incremental, later), SyncMode::Full);
        assert_eq!(
            choose_mode(SyncKind::Incremental, &state, incremental, later),
            SyncMode::Since(50)
        );
    }

    #[test]
    fn maps_remote_tracks() {
        let remote = RemoteTrack {
            id: "so-1".into(),
            title: "Dogs".into(),
            artist: Some("Pink Floyd".into()),
            album: Some("Animals".into()),
            genres: vec!["Rock".into(), "Prog".into()],
            year: Some(1977),
            duration_ms: Some(1_024_000),
            rating: Some(4),
            favorite: true,
            bit_depth: Some(24),
            size: Some(10),
            created: Some(5),
            ..RemoteTrack::default()
        };
        let track = to_track(&remote, 99);
        assert_eq!(&*track.title, "Dogs");
        assert_eq!(&*track.album_artist, "Pink Floyd", "falls back to the artist");
        assert_eq!(&*track.genre, "Rock; Prog");
        assert_eq!(track.genres.len(), 2);
        assert_eq!(track.year, Some(1977));
        assert_eq!(track.duration, Duration::from_secs(1024));
        assert_eq!(track.rating, Some(8));
        assert!(track.favorite);
        assert_eq!(track.bit_depth, Some(24));
        assert_eq!(track.added_at, 5);
        assert_eq!(track.remote_id.as_deref(), Some("so-1"));
        assert_eq!(to_track(&RemoteTrack::default(), 99).added_at, 99);
    }

    #[test]
    fn converts_ratings_to_stars() {
        assert_eq!(stars(None), None);
        assert_eq!(stars(Some(0)), None);
        assert_eq!(stars(Some(1)), Some(1));
        assert_eq!(stars(Some(8)), Some(4));
        assert_eq!(stars(Some(9)), Some(5));
        assert_eq!(stars(Some(200)), Some(5));
    }

    #[test]
    fn detects_local_playlist_edits() {
        let local = Playlist {
            id: 1,
            name: "Mix".into(),
            description: String::new(),
            created_at: 0,
            updated_at: 0,
            cover_track: None,
            provider_id: Some(1),
            remote_id: Some("p".into()),
            tracks: vec![TrackId(1), TrackId(2)],
        };
        let mut snapshot = PlaylistSnapshot {
            name: "Mix".into(),
            entries: vec!["a".into(), "b".into()],
            local: vec![1, 2],
        };
        assert!(!locally_changed(&local, &snapshot));
        snapshot.local = vec![2, 1];
        assert!(locally_changed(&local, &snapshot));
        snapshot.local = vec![1, 2];
        snapshot.name = "Old".into();
        assert!(locally_changed(&local, &snapshot));
        assert_eq!(row_config_id(r#"{"config_id":"abc"}"#).as_deref(), Some("abc"));
        assert_eq!(row_config_id("{}"), None);
    }
}
