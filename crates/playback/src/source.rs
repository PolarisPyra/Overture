//! Where a track's audio comes from, and who hears about playback.
//!
//! The app implements [`SourceResolver`] and [`PlaybackObserver`] on top
//! of its services (offline cache, providers, scrobblers); this crate
//! only defines the hooks.

// Rust guideline compliant 2026-10-09

use std::{
    fmt,
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use overture_audio::Input;
use overture_library::Track;

/// Where to read a track's audio from.
#[derive(Debug, Clone)]
pub enum Source {
    /// A file in the local library.
    LocalFile(PathBuf),
    /// A complete copy of a remote track in the offline cache.
    OfflineCached(PathBuf),
    /// A stream from a server, with the headers it needs.
    Remote {
        /// The address.
        url: String,
        /// Extra request headers, such as authorization.
        headers: Vec<(String, String)>,
    },
    /// A file still being downloaded, read as it grows.
    Growing {
        /// The file being written.
        path: PathBuf,
        /// Its final size, when known.
        expected_len: Option<u64>,
        /// Set by the writer once the file is complete.
        finished: Arc<AtomicBool>,
    },
}

impl Source {
    /// The engine input reading this source.
    #[must_use]
    pub fn input(&self) -> Input {
        match self {
            Self::LocalFile(path) | Self::OfflineCached(path) => Input::File(path.clone()),
            Self::Remote { url, headers } => Input::Url {
                url: url.clone(),
                headers: headers.clone(),
                cache: None,
            },
            Self::Growing {
                path,
                expected_len,
                finished,
            } => Input::Growing {
                path: path.clone(),
                expected_len: *expected_len,
                finished: Arc::clone(finished),
            },
        }
    }

    /// The local file holding the audio, when there is one.
    #[must_use]
    pub fn local_path(&self) -> Option<&PathBuf> {
        match self {
            Self::LocalFile(path) | Self::OfflineCached(path) => Some(path),
            Self::Remote { .. } | Self::Growing { .. } => None,
        }
    }
}

/// Why a track's audio cannot be found.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("cannot play {title}: {reason}")]
pub struct ResolveError {
    /// The track's title.
    pub title: String,
    /// What went wrong.
    pub reason: String,
}

impl ResolveError {
    /// An error for `track` because of `reason`.
    #[must_use]
    pub fn new(track: &Track, reason: impl Into<String>) -> Self {
        Self {
            title: track.title.to_string(),
            reason: reason.into(),
        }
    }
}

/// Finds where a track's audio comes from.
///
/// Called on the thread that drives the player whenever a track is loaded,
/// so it should answer quickly: no network round trips.
pub trait SourceResolver: fmt::Debug {
    /// The source of `track`.
    ///
    /// # Errors
    ///
    /// Returns a [`ResolveError`] when the track cannot be played now,
    /// such as a remote track while offline.
    fn resolve(&self, track: &Track) -> Result<Source, ResolveError>;
}

/// Plays local files from their path and remote tracks from their stream URL.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocalResolver;

impl SourceResolver for LocalResolver {
    fn resolve(&self, track: &Track) -> Result<Source, ResolveError> {
        if !track.is_remote() {
            return Ok(Source::LocalFile(track.path.clone()));
        }
        track
            .stream_url
            .as_ref()
            .map(|url| Source::Remote {
                url: url.to_string(),
                headers: Vec::new(),
            })
            .ok_or_else(|| ResolveError::new(track, "the server gave no stream address"))
    }
}

/// Hears about playback, for scrobbling and server play reports.
///
/// Every method has an empty default, so an observer implements only
/// what it needs. Calls come from the thread driving the player; long work
/// belongs on another thread.
pub trait PlaybackObserver: fmt::Debug {
    /// `track` started playing at `position`.
    fn started(&self, track: &Track, position: Duration) {
        let _ = (track, position);
    }

    /// `track` is playing at `position`; called every few seconds.
    fn progress(&self, track: &Track, position: Duration) {
        let _ = (track, position);
    }

    /// `track` was paused at `position`.
    fn paused(&self, track: &Track, position: Duration) {
        let _ = (track, position);
    }

    /// `track` was left after `listened`; `counted` says whether it counts as a play.
    fn ended(&self, track: &Track, listened: Duration, counted: bool) {
        let _ = (track, listened, counted);
    }

    /// `track` was skipped at `position` without counting as a play.
    fn skipped(&self, track: &Track, position: Duration) {
        let _ = (track, position);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn local_and_remote_tracks_resolve() {
        let local = Track {
            path: PathBuf::from("/music/a.flac"),
            ..Track::default()
        };
        assert!(matches!(
            LocalResolver.resolve(&local),
            Ok(Source::LocalFile(path)) if path == PathBuf::from("/music/a.flac")
        ));
        let remote = Track {
            provider_id: Some(3),
            stream_url: Some(Arc::from("https://example.org/stream/1")),
            ..Track::default()
        };
        let source = LocalResolver.resolve(&remote).expect("remote resolves");
        assert!(matches!(source.input(), Input::Url { url, .. } if url.ends_with("/1")));
        assert!(source.local_path().is_none());
        let unreachable = Track {
            provider_id: Some(3),
            ..Track::default()
        };
        assert!(LocalResolver.resolve(&unreachable).is_err());
    }
}
