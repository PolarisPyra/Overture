//! The music library: what is on disk, what it is tagged as, and how it is grouped.
//!
//! Files are read with Lofty in parallel and stored in SQLite, so the next
//! start loads the whole library in one query and only rescans files whose
//! size or modification time changed. On top of the stored library sit
//! playlists (plain and [smart](smart)), play history and [statistics](stats),
//! generated [mixes](mixes), [browsing views](browse), [CUE sheets](cue),
//! [playlist files](playlist_io) and ranked [search](search()).

// Rust guideline compliant 2026-10-09

mod artwork;
pub mod browse;
pub mod convert;
pub mod cue;
mod database;
pub mod health;
mod lyrics;
pub mod mixes;
mod models;
pub mod playlist_io;
mod rng;
mod scanner;
mod search;
pub mod smart;
mod split;
pub mod stats;
pub mod tag_edit;
mod tags;
mod text;
mod watcher;

pub use artwork::{
    Cover, cover_for, folder_cover, has_cover, invalidate_cover_cache, load_cover,
};
pub use database::{
    ArtistInfo, CacheState, Database, DatabaseError, OfflineEntry, OfflineRule, OfflineSource,
    PlayEnd, PlayId, PlayRecord, Playlist, PlaylistSummary, RadioStation, Repeat, ResumeKey,
    ResumePoint, SavedQueue, StoredSmartPlaylist, remote_locator,
};
pub use lyrics::{LyricLine, Lyrics, lyrics_for, lyrics_text_for};
pub use models::{
    Album, AlbumGrouping, AlbumId, Artist, Library, MusicBrainz, Provider, Track, TrackId,
    VARIOUS_ARTISTS,
};
pub use scanner::{ScanProgress, reread, scan, scan_with};
pub use search::{SearchResults, query_definition, search, search_tracks, search_with_playlists};
pub use split::Separators;
pub use tags::{AUDIO_EXTENSIONS, ScanOptions, read_from_reader};
pub use watcher::{Watcher, watch};
