//! The [`Provider`] trait implemented by every remote source.
//!
//! A provider is a blocking, thread-safe handle to one account on one server or storage
//! service. Calls perform network I/O on the calling thread, so the application runs them on
//! worker threads (or GPUI background executors) and forwards results through channels.
//!
//! Optional features (favorites, playlists, radio, ...) are advertised through
//! [`Capabilities`]. Calling an operation that a provider does not offer returns
//! [`ProviderError::NotSupported`]; the UI should consult [`Provider::capabilities`] first.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{ProviderError, Result};
use crate::model::{
    ArtistInfo, Capabilities, DownloadKind, ItemKind, Lyrics, PlaybackReport, ProviderKind,
    RadioStation, RemoteAlbum, RemoteArtist, RemoteGenre, RemotePlaylist, RemoteTrack,
    SearchResults, ServerInfo, StreamOptions, StreamSource, SyncEvent, SyncMode, SyncSummary,
    Transfer,
};

/// Shared flag used to cancel long running operations (sync, download).
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// Creates a token that is not cancelled.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation; every clone observes it.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Returns `true` once [`CancelToken::cancel`] was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// Returns [`ProviderError::Cancelled`] when cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Cancelled`] after [`CancelToken::cancel`] was called.
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(ProviderError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// A seekable byte stream over a remote file, usable by lofty and symphonia.
pub trait RemoteReader: Read + Seek + Send + fmt::Debug {
    /// Total length in bytes, when known.
    fn byte_len(&self) -> Option<u64>;

    /// Whether seeking is cheap (ranged requests or random access).
    fn is_seekable(&self) -> bool;
}

/// One account on a remote music source.
///
/// All methods block. Implementations are `Send + Sync`, so a provider can be shared through
/// an `Arc<dyn Provider>` between the sync worker, the player and the UI.
pub trait Provider: Send + Sync + fmt::Debug {
    /// Stable id of this account, as given in the configuration.
    fn id(&self) -> &str;

    /// Provider family.
    fn kind(&self) -> ProviderKind;

    /// User visible account name.
    fn name(&self) -> &str;

    /// What this provider supports; may change after [`Provider::test_connection`] detects
    /// server extensions.
    fn capabilities(&self) -> Capabilities;

    /// Authenticates and checks that the server answers.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Auth`] for rejected credentials and
    /// [`ProviderError::Network`] when the server is unreachable.
    fn test_connection(&self) -> Result<ServerInfo>;

    /// Fetches the catalog and emits it in batches through `sink`.
    ///
    /// With [`SyncMode::Since`], providers that support it only emit changed items and the
    /// summary has `complete == false`. Otherwise everything is emitted and `complete` is
    /// `true`, so the caller may delete local items that were not seen.
    ///
    /// # Errors
    ///
    /// Returns network, auth and protocol errors, or [`ProviderError::Cancelled`].
    fn sync(
        &self,
        mode: SyncMode,
        sink: &mut dyn FnMut(SyncEvent),
        cancel: &CancelToken,
    ) -> Result<SyncSummary>;

    /// Returns the URL and headers to stream a track over HTTP.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::NotSupported`] for sources without HTTP access (SMB; use
    /// [`Provider::open_stream`]) and network errors when a URL must be resolved remotely.
    fn stream(&self, track_id: &str, options: &StreamOptions) -> Result<StreamSource>;

    /// Opens a seekable reader over a track, for decoding or tag reading.
    ///
    /// # Errors
    ///
    /// Returns network and auth errors.
    fn open_stream(&self, track_id: &str, options: &StreamOptions)
    -> Result<Box<dyn RemoteReader>>;

    /// Downloads a track to `dest` with progress reporting and cancellation.
    ///
    /// The file is written to `dest.part` and renamed when complete.
    ///
    /// # Errors
    ///
    /// Returns network and I/O errors, or [`ProviderError::Cancelled`].
    fn download(
        &self,
        track_id: &str,
        kind: &DownloadKind,
        dest: &Path,
        progress: &mut dyn FnMut(Transfer),
        cancel: &CancelToken,
    ) -> Result<u64>;

    /// Returns the URL and headers of a cover image, scaled to about `size` pixels.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::NotSupported`] when covers are not reachable over HTTP.
    fn cover_art(&self, cover_id: &str, size: Option<u32>) -> Result<StreamSource>;

    /// Fetches cover image bytes.
    ///
    /// # Errors
    ///
    /// Returns network errors and [`ProviderError::NotFound`].
    fn cover_art_bytes(&self, cover_id: &str, size: Option<u32>) -> Result<Vec<u8>>;

    /// Fetches lyrics for a track; `Ok(None)` when the server has none.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        let _ = track;
        Err(ProviderError::unsupported(self.kind(), "lyrics"))
    }

    /// Marks or unmarks an item as favorite.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn set_favorite(&self, kind: ItemKind, id: &str, favorite: bool) -> Result<()> {
        let _ = (kind, id, favorite);
        Err(ProviderError::unsupported(self.kind(), "favorites"))
    }

    /// Sets a 1..=5 star rating, or clears it with `None`.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn set_rating(&self, kind: ItemKind, id: &str, rating: Option<u8>) -> Result<()> {
        let _ = (kind, id, rating);
        Err(ProviderError::unsupported(self.kind(), "ratings"))
    }

    /// Reports playback state (now playing, progress, stop, scrobble) to the server.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn report_playback(&self, report: &PlaybackReport) -> Result<()> {
        let _ = report;
        Err(ProviderError::unsupported(self.kind(), "playback reports"))
    }

    /// Fetches one playlist with its entries.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn playlist(&self, id: &str) -> Result<RemotePlaylist> {
        let _ = id;
        Err(ProviderError::unsupported(self.kind(), "playlists"))
    }

    /// Creates a playlist containing `track_ids`.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<RemotePlaylist> {
        let _ = (name, track_ids);
        Err(ProviderError::unsupported(self.kind(), "playlist editing"))
    }

    /// Renames a playlist.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn rename_playlist(&self, id: &str, name: &str) -> Result<()> {
        let _ = (id, name);
        Err(ProviderError::unsupported(self.kind(), "playlist editing"))
    }

    /// Appends tracks to a playlist.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn add_to_playlist(&self, id: &str, track_ids: &[String]) -> Result<()> {
        let _ = (id, track_ids);
        Err(ProviderError::unsupported(self.kind(), "playlist editing"))
    }

    /// Removes the entries at the given zero-based positions from a playlist.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn remove_from_playlist(&self, id: &str, positions: &[usize]) -> Result<()> {
        let _ = (id, positions);
        Err(ProviderError::unsupported(self.kind(), "playlist editing"))
    }

    /// Deletes a playlist.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn delete_playlist(&self, id: &str) -> Result<()> {
        let _ = id;
        Err(ProviderError::unsupported(self.kind(), "playlist editing"))
    }

    /// Searches the server for artists, albums and tracks.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn search(&self, query: &str, limit: usize) -> Result<SearchResults> {
        let _ = (query, limit);
        Err(ProviderError::unsupported(self.kind(), "search"))
    }

    /// Lists internet radio stations configured on the server.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn radio_stations(&self) -> Result<Vec<RadioStation>> {
        Err(ProviderError::unsupported(self.kind(), "internet radio"))
    }

    /// Fetches artist biography, image and similar artists.
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn artist_info(&self, artist_id: &str) -> Result<ArtistInfo> {
        let _ = artist_id;
        Err(ProviderError::unsupported(self.kind(), "artist info"))
    }

    /// Returns tracks similar to an item (instant mix, radio).
    ///
    /// # Errors
    ///
    /// Returns network errors or [`ProviderError::NotSupported`].
    fn similar_tracks(&self, kind: ItemKind, id: &str, limit: usize) -> Result<Vec<RemoteTrack>> {
        let _ = (kind, id, limit);
        Err(ProviderError::unsupported(self.kind(), "similar tracks"))
    }
}

/// A whole catalog collected in memory by [`collect_catalog`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Catalog {
    /// Artists.
    pub artists: Vec<RemoteArtist>,
    /// Albums.
    pub albums: Vec<RemoteAlbum>,
    /// Tracks.
    pub tracks: Vec<RemoteTrack>,
    /// Playlists with entries.
    pub playlists: Vec<RemotePlaylist>,
    /// Genres.
    pub genres: Vec<RemoteGenre>,
    /// Sync outcome.
    pub summary: SyncSummary,
}

/// Runs [`Provider::sync`] and gathers every batch into a [`Catalog`].
///
/// `progress` receives the progress events; data batches are accumulated.
///
/// # Errors
///
/// Propagates the errors of [`Provider::sync`].
pub fn collect_catalog(
    provider: &dyn Provider,
    mode: SyncMode,
    progress: &mut dyn FnMut(crate::model::SyncProgress),
    cancel: &CancelToken,
) -> Result<Catalog> {
    let mut catalog = Catalog::default();
    let summary = provider.sync(
        mode,
        &mut |event| match event {
            SyncEvent::Progress(update) => progress(update),
            SyncEvent::Artists(items) => catalog.artists.extend(items),
            SyncEvent::Albums(items) => catalog.albums.extend(items),
            SyncEvent::Tracks(items) => catalog.tracks.extend(items),
            SyncEvent::Playlists(items) => catalog.playlists.extend(items),
            SyncEvent::Genres(items) => catalog.genres.extend(items),
        },
        cancel,
    )?;
    catalog.summary = summary;
    Ok(catalog)
}

/// Counts emitted items while forwarding events to the caller's sink.
pub(crate) struct Emitter<'a> {
    sink: &'a mut dyn FnMut(SyncEvent),
    pub(crate) summary: SyncSummary,
}

impl<'a> Emitter<'a> {
    pub(crate) fn new(sink: &'a mut dyn FnMut(SyncEvent)) -> Self {
        Self {
            sink,
            summary: SyncSummary {
                started_at: crate::util::now_unix(),
                ..SyncSummary::default()
            },
        }
    }

    pub(crate) fn progress(
        &mut self,
        phase: crate::model::SyncPhase,
        done: u64,
        total: Option<u64>,
    ) {
        (self.sink)(SyncEvent::Progress(crate::model::SyncProgress {
            phase,
            done,
            total,
        }));
    }

    pub(crate) fn artists(&mut self, items: Vec<RemoteArtist>) {
        if !items.is_empty() {
            self.summary.artists += items.len() as u64;
            (self.sink)(SyncEvent::Artists(items));
        }
    }

    pub(crate) fn albums(&mut self, items: Vec<RemoteAlbum>) {
        if !items.is_empty() {
            self.summary.albums += items.len() as u64;
            (self.sink)(SyncEvent::Albums(items));
        }
    }

    pub(crate) fn tracks(&mut self, items: Vec<RemoteTrack>) {
        if !items.is_empty() {
            self.summary.tracks += items.len() as u64;
            (self.sink)(SyncEvent::Tracks(items));
        }
    }

    pub(crate) fn playlists(&mut self, items: Vec<RemotePlaylist>) {
        if !items.is_empty() {
            self.summary.playlists += items.len() as u64;
            (self.sink)(SyncEvent::Playlists(items));
        }
    }

    pub(crate) fn genres(&mut self, items: Vec<RemoteGenre>) {
        if !items.is_empty() {
            self.summary.genres += items.len() as u64;
            (self.sink)(SyncEvent::Genres(items));
        }
    }

    pub(crate) fn finish(mut self, complete: bool) -> SyncSummary {
        self.summary.complete = complete;
        self.summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_token_is_shared() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert!(token.check().is_ok());
        clone.cancel();
        assert!(token.is_cancelled());
        assert!(matches!(token.check(), Err(ProviderError::Cancelled)));
    }

    #[test]
    fn emitter_counts() {
        let mut events = Vec::new();
        let mut sink = |event| events.push(event);
        let mut emitter = Emitter::new(&mut sink);
        emitter.tracks(vec![RemoteTrack::default(), RemoteTrack::default()]);
        emitter.albums(Vec::new());
        let summary = emitter.finish(true);
        assert_eq!(summary.tracks, 2);
        assert_eq!(summary.albums, 0);
        assert!(summary.complete);
        assert_eq!(events.len(), 1);
    }
}
