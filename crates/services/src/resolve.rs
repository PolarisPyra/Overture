//! Turning a library track into something the player can open.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use overture_library::Track;
use overture_providers::RemoteReader;

use crate::error::{Error, Result};
use crate::offline::OfflineCache;
use crate::sync::ProviderSync;

/// Where the audio of a track comes from.
pub enum PlayableSource {
    /// A local file; for a CUE segment, only `start`..`end` of it.
    LocalFile {
        /// The file.
        path: PathBuf,
        /// Where playback starts; zero except for CUE segments.
        start: Duration,
        /// Where playback stops; `None` plays to the end.
        end: Option<Duration>,
    },
    /// A downloaded copy of a remote track.
    OfflineCached(PathBuf),
    /// An HTTP stream; send `headers` with every request, including range requests.
    Remote {
        /// The stream URL; may embed an access token, so do not log it.
        url: String,
        /// Headers the server requires, such as authorization.
        headers: Vec<(String, String)>,
    },
    /// A seekable reader, for sources without HTTP access such as SMB shares.
    Reader(Box<dyn RemoteReader>),
}

impl fmt::Debug for PlayableSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalFile { path, start, end } => f
                .debug_struct("LocalFile")
                .field("path", path)
                .field("start", start)
                .field("end", end)
                .finish(),
            Self::OfflineCached(path) => f.debug_tuple("OfflineCached").field(path).finish(),
            Self::Remote { url, headers } => {
                // Query strings and header values can carry credentials.
                let url = url.split('?').next().unwrap_or_default();
                let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
                f.debug_struct("Remote")
                    .field("url", &url)
                    .field("headers", &names)
                    .finish()
            }
            Self::Reader(reader) => f.debug_tuple("Reader").field(reader).finish(),
        }
    }
}

/// Picks the best source for a track: the local file, an offline copy, then the network.
#[derive(Debug, Clone)]
pub struct StreamResolver {
    sync: ProviderSync,
    offline: OfflineCache,
}

impl StreamResolver {
    pub(crate) fn new(sync: ProviderSync, offline: OfflineCache) -> Self {
        Self { sync, offline }
    }

    /// Resolves `track` for playback.
    ///
    /// Offline copies win over streaming. Streams honor the provider's
    /// [`crate::provider_options::STREAM_MAX_BITRATE_KBPS`] and
    /// [`crate::provider_options::STREAM_FORMAT`] options. Playing a remote track also
    /// feeds the rolling offline cache. Opening a reader may block on the network.
    ///
    /// # Errors
    ///
    /// Returns an invalid error for remote tracks in offline mode without a copy,
    /// and provider errors when the stream cannot be resolved.
    pub fn resolve(&self, track: &Track) -> Result<PlayableSource> {
        if !track.is_remote() {
            return Ok(PlayableSource::LocalFile {
                path: track.path.clone(),
                start: track.start,
                end: track.end,
            });
        }
        if let Some(path) = self.offline.cached_path(track.id) {
            // Keeps it at the fresh end of the rolling cache; failing that is harmless.
            drop(self.offline.record_played(track.id));
            return Ok(PlayableSource::OfflineCached(path));
        }
        if self.offline.is_offline_mode() {
            return Err(Error::invalid(format!(
                "{} is not available offline",
                track.title
            )));
        }
        let (entry, provider, remote) = self.sync.owner(track)?;
        let options = self.offline.stream_options(&entry.id);
        drop(self.offline.record_played(track.id));
        if provider.capabilities().http_stream {
            let source = provider.stream(&remote, &options)?;
            return Ok(PlayableSource::Remote {
                url: source.url,
                headers: source.headers,
            });
        }
        Ok(PlayableSource::Reader(provider.open_stream(&remote, &options)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_credentials() {
        let source = PlayableSource::Remote {
            url: "https://h/rest/stream.view?u=me&t=secret".into(),
            headers: vec![("Authorization".into(), "Bearer secret".into())],
        };
        let text = format!("{source:?}");
        assert!(!text.contains("secret"));
        assert!(text.contains("Authorization"));
    }
}
