//! Notifications sent by the services to the user interface.

// Rust guideline compliant 2026-10-09

use overture_library::TrackId;
use overture_providers::SyncPhase;
use overture_system::Config;

use crate::lyrics::ResolvedLyrics;

/// Something changed in the background.
///
/// Received from [`crate::Services::events`]; every service sends to the same channel.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum ServiceEvent {
    /// A provider sync started.
    SyncStarted {
        /// Provider id from the configuration.
        provider: String,
    },
    /// A running sync made progress.
    SyncProgress {
        /// Provider id from the configuration.
        provider: String,
        /// What is being fetched.
        phase: SyncPhase,
        /// Items fetched in this phase.
        done: u64,
        /// Items in this phase, when the server tells.
        total: Option<u64>,
    },
    /// A sync finished and the library was updated.
    SyncFinished {
        /// Provider id from the configuration.
        provider: String,
        /// What changed.
        report: SyncReport,
    },
    /// A sync failed or was cancelled; the library keeps its previous state.
    SyncFailed {
        /// Provider id from the configuration.
        provider: String,
        /// Why, for display.
        error: String,
    },
    /// Tracks, playlists or offline copies changed; reload the library.
    LibraryChanged,
    /// A track was queued for download.
    DownloadQueued {
        /// The track.
        track: TrackId,
    },
    /// A download made progress.
    DownloadProgress {
        /// The track.
        track: TrackId,
        /// Bytes written so far.
        bytes: u64,
        /// File size, when the server tells.
        total: Option<u64>,
    },
    /// A track is now available offline.
    DownloadFinished {
        /// The track.
        track: TrackId,
        /// Size of the copy in bytes.
        size: u64,
    },
    /// A download failed.
    DownloadFailed {
        /// The track.
        track: TrackId,
        /// Why, for display.
        error: String,
    },
    /// Offline copies were removed to respect the cache size.
    OfflineEvicted {
        /// The tracks whose copies were removed.
        tracks: Vec<TrackId>,
    },
    /// Artist information was stored; read it with `ArtistInfoFetcher::cached`.
    ArtistInfoReady {
        /// Artist name as requested.
        name: String,
    },
    /// Artist information could not be fetched.
    ArtistInfoFailed {
        /// Artist name as requested.
        name: String,
        /// Why, for display.
        error: String,
    },
    /// Lyrics requested with `LyricsResolver::request` are ready.
    LyricsReady {
        /// The track.
        track: TrackId,
        /// The lyrics, or `None` when no source has any.
        lyrics: Option<ResolvedLyrics>,
    },
    /// A change could not be sent to the provider that owns the item.
    WriteBackFailed {
        /// Provider id from the configuration.
        provider: String,
        /// What was sent, such as `"favorite"` or `"playlist"`.
        action: &'static str,
        /// Why, for display.
        error: String,
    },
    /// The services changed the configuration (a provider or account was added or
    /// edited); adopt this copy instead of the old one.
    ConfigChanged(Box<Config>),
}

/// What a finished sync changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SyncReport {
    /// Whether the whole catalog was fetched; only full syncs remove vanished tracks.
    pub full: bool,
    /// Tracks added or updated.
    pub tracks: usize,
    /// Tracks removed because the provider no longer has them.
    pub removed: usize,
    /// Playlists updated from the provider.
    pub playlists: usize,
    /// Playlists whose local edits were sent to the provider.
    pub playlists_pushed: usize,
    /// Files whose tags were read (not taken from the tag cache).
    pub tags_read: usize,
}
