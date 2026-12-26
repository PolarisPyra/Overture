//! Lyrics from LRCLIB and the LRC format.
//!
//! [`Lrclib`] fetches lyrics, preferring time-synced ones; [`lrc`] parses and writes LRC.

// Rust guideline compliant 2026-10-09

pub mod lrc;

use std::time::Duration;

use serde_json::Value;

use crate::error::Error;
use crate::http::{Http, join};
use crate::json::{flag, float, list, text, uint};
use crate::similar::normalize;
use lrc::Lrc;

/// The public LRCLIB server; it needs no key.
pub const API_URL: &str = "https://lrclib.net";

/// How far a search result's duration may be from the track's and still match.
///
/// LRCLIB itself uses a two second tolerance for `/api/get`.
pub const DURATION_TOLERANCE: Duration = Duration::from_secs(2);

/// What to look lyrics up for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LyricsQuery {
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

impl LyricsQuery {
    /// Creates a query from an artist and a title.
    #[must_use]
    pub fn new(artist: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            artist: artist.into(),
            title: title.into(),
            ..Self::default()
        }
    }

    /// Adds the album name, which helps LRCLIB pick the right recording.
    #[must_use]
    pub fn with_album(mut self, album: impl Into<String>) -> Self {
        self.album = Some(album.into());
        self
    }

    /// Adds the track length.
    #[must_use]
    pub fn with_duration(mut self, duration: Duration) -> Self {
        self.duration = Some(duration);
        self
    }
}

/// Lyrics found on LRCLIB.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LyricsResult {
    pub id: u64,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub duration: Option<Duration>,
    /// True when the track is known to have no lyrics.
    pub instrumental: bool,
    /// Unsynchronized lyrics.
    pub plain: Option<String>,
    /// Time-synced lyrics in LRC format.
    pub synced: Option<String>,
}

/// The best lyrics available, synced when possible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lyrics {
    /// Parsed time-synced lyrics.
    Synced(Lrc),
    /// Unsynchronized text.
    Plain(String),
    /// The track has no lyrics.
    Instrumental,
}

impl LyricsResult {
    /// Returns the best form of these lyrics, preferring synced ones.
    ///
    /// Synced text that turns out to hold no timed line falls back to plain text.
    #[must_use]
    pub fn best(&self) -> Option<Lyrics> {
        if let Some(synced) = &self.synced {
            let parsed = lrc::parse(synced);
            if parsed.is_synced() {
                return Some(Lyrics::Synced(parsed));
            }
        }
        if let Some(plain) = &self.plain
            && !plain.trim().is_empty()
        {
            return Some(Lyrics::Plain(plain.clone()));
        }
        self.instrumental.then_some(Lyrics::Instrumental)
    }

    fn from_json(value: &Value) -> Option<Self> {
        let non_empty = |key: &str| text(value.get(key)).filter(|s| !s.trim().is_empty());
        Some(Self {
            id: uint(value.get("id"))?,
            artist: text(value.get("artistName")).unwrap_or_default(),
            title: text(value.get("trackName")).unwrap_or_default(),
            album: non_empty("albumName"),
            duration: float(value.get("duration"))
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok()),
            instrumental: flag(value.get("instrumental")),
            plain: non_empty("plainLyrics"),
            synced: non_empty("syncedLyrics"),
        })
    }
}

/// An LRCLIB client.
#[derive(Clone, Debug)]
pub struct Lrclib {
    http: Http,
    base: String,
}

impl Default for Lrclib {
    fn default() -> Self {
        Self::new()
    }
}

impl Lrclib {
    /// Creates a client for the public server.
    #[must_use]
    pub fn new() -> Self {
        Self {
            http: Http::new(),
            base: API_URL.to_owned(),
        }
    }

    /// Points the client at another server.
    #[must_use]
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// Uses `http` for requests, sharing its connection pool.
    #[must_use]
    pub fn with_http(mut self, http: Http) -> Self {
        self.http = http;
        self
    }

    /// Finds lyrics for a track, or `None` when LRCLIB has none.
    ///
    /// The exact `/api/get` lookup is tried first when the duration is known (LRCLIB
    /// requires it); otherwise, or when it finds nothing, `/api/search` results are ranked
    /// by [`Self::pick`].
    ///
    /// # Errors
    ///
    /// Fails when LRCLIB cannot be reached or answers with something unexpected.
    pub fn get(&self, query: &LyricsQuery) -> Result<Option<LyricsResult>, Error> {
        if let Some(duration) = query.duration {
            let seconds = duration.as_secs().to_string();
            let mut params = vec![
                ("artist_name", query.artist.as_str()),
                ("track_name", query.title.as_str()),
                ("duration", seconds.as_str()),
            ];
            if let Some(album) = &query.album {
                params.push(("album_name", album.as_str()));
            }
            match self
                .http
                .get_json(&join(&self.base, "api/get"), &params, &[])
            {
                Ok(answer) => {
                    if let Some(found) = LyricsResult::from_json(&answer)
                        && found.best().is_some()
                    {
                        return Ok(Some(found));
                    }
                }
                Err(error) if error.is_not_found() => {}
                Err(error) => return Err(error),
            }
        }
        let results = self.search(&query.artist, &query.title)?;
        Ok(Self::pick(query, results))
    }

    /// Searches lyrics by artist and title.
    ///
    /// # Errors
    ///
    /// Fails when LRCLIB cannot be reached or answers with something unexpected.
    pub fn search(&self, artist: &str, title: &str) -> Result<Vec<LyricsResult>, Error> {
        let answer = self.http.get_json(
            &join(&self.base, "api/search"),
            &[("artist_name", artist), ("track_name", title)],
            &[],
        )?;
        if !answer.is_array() {
            return Err(Error::parse("LRCLIB search did not return a list"));
        }
        Ok(list(Some(&answer))
            .into_iter()
            .filter_map(LyricsResult::from_json)
            .collect())
    }

    /// Fetches one lyrics record by its LRCLIB id, or `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// Fails when LRCLIB cannot be reached or answers with something unexpected.
    pub fn by_id(&self, id: u64) -> Result<Option<LyricsResult>, Error> {
        match self
            .http
            .get_json(&join(&self.base, &format!("api/get/{id}")), &[], &[])
        {
            Ok(answer) => Ok(LyricsResult::from_json(&answer)),
            Err(error) if error.is_not_found() => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Picks the search result that best fits `query`.
    ///
    /// Results must match the artist and title once normalized, and the duration within
    /// [`DURATION_TOLERANCE`] when both are known. Synced lyrics win over plain ones, then
    /// a matching album, then the closest duration.
    #[must_use]
    pub fn pick(query: &LyricsQuery, results: Vec<LyricsResult>) -> Option<LyricsResult> {
        let artist = normalize(&query.artist);
        let title = normalize(&query.title);
        let album = query.album.as_deref().map(normalize);
        results
            .into_iter()
            .filter(|result| {
                normalize(&result.title) == title
                    && (normalize(&result.artist) == artist
                        || normalize(&result.artist).contains(&artist))
            })
            .filter(|result| match (query.duration, result.duration) {
                (Some(wanted), Some(found)) => wanted.abs_diff(found) <= DURATION_TOLERANCE,
                _ => true,
            })
            .filter(|result| result.best().is_some())
            .min_by_key(|result| {
                let unsynced = !matches!(result.best(), Some(Lyrics::Synced(_)));
                let other_album =
                    album.is_some() && result.album.as_deref().map(normalize) != album;
                let distance = match (query.duration, result.duration) {
                    (Some(wanted), Some(found)) => wanted.abs_diff(found),
                    _ => DURATION_TOLERANCE,
                };
                (unsynced, other_album, distance)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    const RECORD: &str = r#"{"id":3396226,"trackName":"I Want to Live","artistName":"Borislav Slavov","albumName":"Baldur's Gate 3 (Original Game Soundtrack)","duration":233,"instrumental":false,"plainLyrics":"I feel your breath\nUpon my neck","syncedLyrics":"[00:17.12] I feel your breath\n[00:47.18] Upon my neck"}"#;

    #[test]
    fn get_prefers_synced() {
        let server = MockServer::start(vec![Reply::json(200, RECORD)]);
        let client = Lrclib::new().with_base_url(server.base());
        let query = LyricsQuery::new("Borislav Slavov", "I Want to Live")
            .with_album("Baldur's Gate 3 (Original Game Soundtrack)")
            .with_duration(Duration::from_secs(233));
        let found = client.get(&query).unwrap().unwrap();
        assert_eq!(found.id, 3_396_226);
        assert_eq!(found.duration, Some(Duration::from_secs(233)));
        let Some(Lyrics::Synced(lrc)) = found.best() else {
            panic!("not synced")
        };
        assert_eq!(lrc.lines[1].text, "Upon my neck");
        assert_eq!(lrc.lines[1].time, Duration::from_millis(47_180));

        let request = &server.requests()[0];
        assert!(request.url.starts_with("/api/get?"));
        assert_eq!(
            request.form("artist_name").as_deref(),
            Some("Borislav Slavov")
        );
        assert_eq!(request.form("duration").as_deref(), Some("233"));
    }

    #[test]
    fn falls_back_to_search() {
        let search = r#"[
            {"id":1,"trackName":"Song","artistName":"Other","duration":200,"plainLyrics":"wrong artist","syncedLyrics":"[00:01.00]x"},
            {"id":2,"trackName":"Song","artistName":"Band","duration":200.4,"plainLyrics":"plain only"},
            {"id":3,"trackName":"Song (Remastered)","artistName":"Band","duration":250,"syncedLyrics":"[00:01.00]too long"},
            {"id":4,"trackName":"Song","artistName":"Band","duration":201,"plainLyrics":"a","syncedLyrics":"[00:01.00]a"}
        ]"#;
        let server = MockServer::routes(vec![
            (
                "/api/get",
                Reply::json(
                    404,
                    r#"{"code":404,"name":"TrackNotFound","message":"Failed to find specified track"}"#,
                ),
            ),
            ("/api/search", Reply::json(200, search)),
        ]);
        let client = Lrclib::new().with_base_url(server.base());
        let query = LyricsQuery::new("Band", "Song").with_duration(Duration::from_secs(200));
        assert_eq!(client.get(&query).unwrap().map(|r| r.id), Some(4));

        // Without a duration, /api/get is skipped and the first synced match wins, here the
        // remaster that the duration ruled out above.
        let before = server.requests().len();
        assert_eq!(
            client
                .get(&LyricsQuery::new("Band", "Song"))
                .unwrap()
                .map(|r| r.id),
            Some(3)
        );
        let requests = server.requests();
        assert_eq!(requests.len(), before + 1);
        assert!(requests[before].url.starts_with("/api/search?"));
    }

    #[test]
    fn instrumental_and_missing() {
        let instrumental = r#"{"id":9,"trackName":"Intro","artistName":"Band","duration":60,"instrumental":true,"plainLyrics":null,"syncedLyrics":null}"#;
        let result = LyricsResult::from_json(&serde_json::from_str(instrumental).unwrap()).unwrap();
        assert_eq!(result.best(), Some(Lyrics::Instrumental));

        let server = MockServer::routes(vec![("/api/search", Reply::json(200, "[]"))]);
        let client = Lrclib::new().with_base_url(server.base());
        assert_eq!(
            client.get(&LyricsQuery::new("Nobody", "Nothing")).unwrap(),
            None
        );
        assert_eq!(client.by_id(5).unwrap(), None);
    }
}
