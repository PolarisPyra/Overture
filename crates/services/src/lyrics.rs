//! Lyrics from the file, the provider or LRCLIB, cached on disk.

// Rust guideline compliant 2026-10-09

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use overture_library::{LyricLine, Lyrics, Track, TrackId, lyrics_for};
use overture_online::lyrics::{self as online_lyrics, Lrclib, LyricsQuery};
use overture_providers::{Lyrics as RemoteLyrics, RemoteTrack};

use crate::error::Result;
use crate::events::ServiceEvent;
use crate::offline::OfflineCache;
use crate::shared::{Shared, file_key, lock, now};
use crate::sync::ProviderSync;

/// How long a lookup that found nothing is remembered before sources are asked again.
const MISS_TTL_SECS: i64 = 7 * 24 * 60 * 60;

/// Where lyrics came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LyricsSource {
    /// Embedded in the file's tags or an `.lrc` file next to it.
    File,
    /// The provider that owns the track.
    Provider,
    /// The LRCLIB online database.
    Lrclib,
}

impl LyricsSource {
    fn tag(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Provider => "provider",
            Self::Lrclib => "lrclib",
        }
    }
}

/// Lyrics and where they were found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLyrics {
    /// The lines.
    pub lyrics: Lyrics,
    /// Where they came from.
    pub source: LyricsSource,
}

/// Formats lyrics as LRC text: timed lines get a `[mm:ss.xx]` stamp.
fn to_lrc(lyrics: &Lyrics) -> String {
    let mut text = String::new();
    for line in &lyrics.lines {
        if let Some(time) = line.time {
            let centis = time.as_millis() / 10;
            let _ = write!(
                text,
                "[{:02}:{:02}.{:02}]",
                centis / 6000,
                centis / 100 % 60,
                centis % 100
            );
        }
        text.push_str(&line.text);
        text.push('\n');
    }
    text
}

/// Converts provider lyrics to library lyrics.
fn from_remote(remote: &RemoteLyrics) -> Lyrics {
    Lyrics {
        lines: remote
            .lines
            .iter()
            .map(|line| LyricLine {
                time: line
                    .start_ms
                    .filter(|_| remote.synced)
                    .map(Duration::from_millis),
                text: line.text.clone(),
            })
            .collect(),
    }
}

/// The minimal remote description providers need to look up lyrics.
fn remote_track(track: &Track, remote_id: String) -> RemoteTrack {
    let text = |value: &str| Some(value.to_owned()).filter(|v| !v.is_empty());
    RemoteTrack {
        id: remote_id,
        title: track.title.to_string(),
        artist: text(&track.artist),
        album: text(&track.album),
        album_artist: text(&track.album_artist),
        duration_ms: u64::try_from(track.duration.as_millis()).ok(),
        ..RemoteTrack::default()
    }
}

/// The cache key of a track: stable across rescans and syncs.
fn cache_key(track: &Track) -> String {
    match (track.provider_id, track.remote_id.as_deref()) {
        (Some(row), Some(remote)) => file_key(&format!("{row}:{remote}")),
        _ => file_key(&format!("{}#{}", track.path.display(), track.cue_no)),
    }
}

struct Inner {
    shared: Arc<Shared>,
    sync: ProviderSync,
    offline: OfflineCache,
    in_flight: Mutex<HashSet<TrackId>>,
}

/// Finds lyrics for a track.
///
/// Sources are tried in order: the file itself (embedded tags or a sidecar `.lrc`,
/// also for downloaded offline copies), the provider that owns a remote track, then
/// LRCLIB when `config.lyrics.fetch_online` is on. Provider and LRCLIB lyrics are
/// cached as LRC files in `Paths::lyrics_cache_dir`.
#[derive(Clone)]
pub struct LyricsResolver {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for LyricsResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LyricsResolver")
            .field("cache", &self.inner.shared.paths.lyrics_cache_dir)
            .finish_non_exhaustive()
    }
}

impl LyricsResolver {
    pub(crate) fn new(shared: Arc<Shared>, sync: ProviderSync, offline: OfflineCache) -> Self {
        Self {
            inner: Arc::new(Inner {
                shared,
                sync,
                offline,
                in_flight: Mutex::new(HashSet::new()),
            }),
        }
    }

    fn cache_path(&self, key: &str, tag: &str) -> PathBuf {
        self.inner
            .shared
            .paths
            .lyrics_cache_dir
            .join(format!("{key}.{tag}.lrc"))
    }

    /// Lyrics cached for `track`; `Some(None)` is a remembered miss.
    fn cached(&self, key: &str) -> Option<Option<ResolvedLyrics>> {
        for source in [LyricsSource::Provider, LyricsSource::Lrclib] {
            if let Ok(text) = fs::read_to_string(self.cache_path(key, source.tag())) {
                let lyrics = Lyrics::parse(&text);
                if !lyrics.lines.is_empty() {
                    return Some(Some(ResolvedLyrics { lyrics, source }));
                }
            }
        }
        let miss = fs::read_to_string(self.cache_path(key, "miss")).ok()?;
        let at = miss.trim().parse::<i64>().ok()?;
        (now() - at < MISS_TTL_SECS).then_some(None)
    }

    fn store(&self, key: &str, found: Option<&ResolvedLyrics>) -> Result<()> {
        fs::create_dir_all(&self.inner.shared.paths.lyrics_cache_dir)?;
        match found {
            Some(found) => {
                fs::write(self.cache_path(key, found.source.tag()), to_lrc(&found.lyrics))?;
                // A stale miss marker would otherwise outlive the found lyrics' removal.
                let _ = fs::remove_file(self.cache_path(key, "miss"));
            }
            None => fs::write(self.cache_path(key, "miss"), now().to_string())?,
        }
        Ok(())
    }

    /// Finds lyrics for `track` now, blocking on the network when needed.
    ///
    /// Returns `None` when no source has any.
    ///
    /// # Errors
    ///
    /// Returns cache storage errors; network failures of individual sources are skipped,
    /// except that a failed LRCLIB lookup is reported when nothing else was found so the
    /// caller can retry later.
    pub fn lyrics(&self, track: &Track) -> Result<Option<ResolvedLyrics>> {
        let file = if track.is_remote() {
            self.inner.offline.cached_path(track.id)
        } else {
            Some(track.path.clone())
        };
        if let Some(lyrics) = file.as_deref().and_then(lyrics_for)
            && !lyrics.lines.is_empty()
        {
            return Ok(Some(ResolvedLyrics {
                lyrics,
                source: LyricsSource::File,
            }));
        }
        let key = cache_key(track);
        if let Some(cached) = self.cached(&key) {
            return Ok(cached);
        }
        let found = match self.from_provider(track) {
            Some(found) => Some(found),
            None => self.from_lrclib(track)?,
        };
        self.store(&key, found.as_ref())?;
        Ok(found)
    }

    fn from_provider(&self, track: &Track) -> Option<ResolvedLyrics> {
        if !track.is_remote() || self.inner.offline.is_offline_mode() {
            return None;
        }
        let (_, provider, remote) = self.inner.sync.owner(track).ok()?;
        let lyrics = provider.lyrics(&remote_track(track, remote)).ok()??;
        let lyrics = from_remote(&lyrics);
        (!lyrics.lines.is_empty()).then_some(ResolvedLyrics {
            lyrics,
            source: LyricsSource::Provider,
        })
    }

    fn from_lrclib(&self, track: &Track) -> Result<Option<ResolvedLyrics>> {
        let enabled = self.inner.shared.with_config(|c| c.lyrics.fetch_online);
        if !enabled || self.inner.offline.is_offline_mode() || track.title.is_empty() {
            return Ok(None);
        }
        let mut client = Lrclib::new();
        if let Some(base) = &self.inner.shared.endpoints.lrclib {
            client = client.with_base_url(base.clone());
        }
        let mut query = LyricsQuery::new(track.artist.to_string(), track.title.to_string());
        if !track.album.is_empty() {
            query = query.with_album(track.album.to_string());
        }
        if !track.duration.is_zero() {
            query = query.with_duration(track.duration);
        }
        let lyrics = match client.get(&query)?.and_then(|found| found.best()) {
            Some(online_lyrics::Lyrics::Synced(lrc)) => Lyrics::parse(&lrc.to_lrc()),
            Some(online_lyrics::Lyrics::Plain(text)) => Lyrics::parse(&text),
            Some(online_lyrics::Lyrics::Instrumental) | None => return Ok(None),
        };
        Ok((!lyrics.lines.is_empty()).then_some(ResolvedLyrics {
            lyrics,
            source: LyricsSource::Lrclib,
        }))
    }

    /// Looks lyrics up on a worker and sends [`ServiceEvent::LyricsReady`].
    ///
    /// A request for a track already being looked up is ignored.
    pub fn request(&self, track: &Track) {
        if !lock(&self.inner.in_flight).insert(track.id) {
            return;
        }
        let this = self.clone();
        let track = track.clone();
        let spawned = thread::Builder::new()
            .name("overture-lyrics".to_owned())
            .spawn(move || {
                // A failed lookup is reported as "no lyrics"; the miss is not cached.
                let lyrics = this.lyrics(&track).ok().flatten();
                lock(&this.inner.in_flight).remove(&track.id);
                this.inner.shared.emit(ServiceEvent::LyricsReady {
                    track: track.id,
                    lyrics,
                });
            });
        if spawned.is_err() {
            lock(&self.inner.in_flight).remove(&track.id);
        }
    }

    /// Forgets cached lyrics of `track`, so the next lookup asks the sources again.
    ///
    /// # Errors
    ///
    /// Returns errors removing the cache files.
    pub fn forget(&self, track: &Track) -> Result<()> {
        let key = cache_key(track);
        for tag in ["provider", "lrclib", "miss"] {
            match fs::remove_file(self.cache_path(&key, tag)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error.into());
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use overture_providers::LyricLine as RemoteLine;

    #[test]
    fn lrc_round_trips() {
        let lyrics = Lyrics::parse("[00:01.50]One\n[01:02.03]Two\n");
        let text = to_lrc(&lyrics);
        assert_eq!(text, "[00:01.50]One\n[01:02.03]Two\n");
        assert_eq!(Lyrics::parse(&text), lyrics);
        let plain = Lyrics::parse("first\nsecond");
        assert_eq!(Lyrics::parse(&to_lrc(&plain)), plain);
    }

    #[test]
    fn converts_provider_lyrics() {
        let remote = RemoteLyrics {
            synced: true,
            lines: vec![
                RemoteLine {
                    start_ms: Some(1500),
                    text: "Hello".to_owned(),
                },
                RemoteLine {
                    start_ms: Some(3000),
                    text: "World".to_owned(),
                },
            ],
            language: None,
        };
        let lyrics = from_remote(&remote);
        assert!(lyrics.is_synced());
        assert_eq!(lyrics.lines[0].time, Some(Duration::from_millis(1500)));
        let unsynced = from_remote(&RemoteLyrics {
            synced: false,
            ..remote
        });
        assert!(!unsynced.is_synced());
    }

    #[test]
    fn cache_keys_separate_sources() {
        let local = Track {
            path: "/music/a.flac".into(),
            ..Track::default()
        };
        let remote = Track {
            provider_id: Some(1),
            remote_id: Some("a".into()),
            ..Track::default()
        };
        assert_ne!(cache_key(&local), cache_key(&remote));
        let segment = Track {
            cue_no: 2,
            ..local.clone()
        };
        assert_ne!(cache_key(&local), cache_key(&segment));
    }
}
