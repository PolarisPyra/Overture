//! MusicBrainz: artist and release group search, artist lookups with links and tags.

// Rust guideline compliant 2026-10-09

use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::error::Error;
use crate::http::{Http, join};
use crate::json::{list, text, uint};
use crate::ratelimit::RateLimiter;

/// The MusicBrainz web service.
pub const API_URL: &str = "https://musicbrainz.org/ws/2";

/// The spacing MusicBrainz requires between requests from one client.
///
/// Clients exceeding one request per second on average get HTTP 503 answers and, if they
/// persist, are blocked (<https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting>).
pub const RATE_INTERVAL: Duration = Duration::from_secs(1);

/// An artist found by a search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtistMatch {
    pub mbid: String,
    pub name: String,
    /// How well the artist matches the query, from 0 to 100.
    pub score: u8,
    pub disambiguation: Option<String>,
    pub country: Option<String>,
    /// "Person", "Group", "Orchestra"...
    pub kind: Option<String>,
}

/// An artist with its links and tags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ArtistRecord {
    pub mbid: String,
    pub name: String,
    pub disambiguation: Option<String>,
    pub country: Option<String>,
    pub kind: Option<String>,
    /// Genres, then the most voted folksonomy tags.
    pub tags: Vec<String>,
    /// The Wikidata item id (for example `Q11649`), from the `wikidata` link.
    pub wikidata: Option<String>,
    /// A direct Wikipedia article link, which some older entries have instead of Wikidata.
    pub wikipedia: Option<String>,
    /// Every URL relation as (relation type, URL).
    pub links: Vec<(String, String)>,
}

/// A release group (an album across its editions) found by a search.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseGroupMatch {
    pub mbid: String,
    pub title: String,
    pub artist: String,
    pub score: u8,
    /// "Album", "Single", "EP"...
    pub primary_type: Option<String>,
}

/// A MusicBrainz client that respects the service's rate limit.
///
/// Clones share the limiter; to share it with other clients too, pass the same
/// [`RateLimiter`] to [`MusicBrainz::with_limiter`].
#[derive(Clone, Debug)]
pub struct MusicBrainz {
    http: Http,
    base: String,
    limiter: RateLimiter,
}

impl Default for MusicBrainz {
    fn default() -> Self {
        Self::new()
    }
}

/// Quotes `text` as a Lucene phrase for MusicBrainz search queries.
#[must_use]
pub fn quote(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn score(value: Option<&Value>) -> u8 {
    uint(value).map_or(0, |score| u8::try_from(score.min(100)).unwrap_or(100))
}

impl MusicBrainz {
    /// Creates a client for the public server with its own one-per-second limiter.
    #[must_use]
    pub fn new() -> Self {
        Self {
            http: Http::new(),
            base: API_URL.to_owned(),
            limiter: RateLimiter::new(RATE_INTERVAL),
        }
    }

    /// Points the client at a mirror or a test server.
    #[must_use]
    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    /// Uses a shared limiter.
    #[must_use]
    pub fn with_limiter(mut self, limiter: RateLimiter) -> Self {
        self.limiter = limiter;
        self
    }

    /// Uses `http` for requests, sharing its connection pool.
    #[must_use]
    pub fn with_http(mut self, http: Http) -> Self {
        self.http = http;
        self
    }

    /// Returns the limiter, to share it with another client.
    #[must_use]
    pub fn limiter(&self) -> &RateLimiter {
        &self.limiter
    }

    fn request(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, Error> {
        let url = join(&self.base, path);
        let mut all = query.to_vec();
        all.push(("fmt", "json"));
        let headers = [("Accept", "application/json")];
        self.limiter.acquire();
        match self.http.get_json(&url, &all, &headers) {
            // 503 is MusicBrainz's "slow down"; one spaced retry usually gets through.
            Err(error) if error.http_status() == Some(503) => {
                thread::sleep(self.limiter.interval());
                self.limiter.acquire();
                self.http.get_json(&url, &all, &headers)
            }
            other => other,
        }
    }

    /// Searches artists by name, best match first.
    ///
    /// # Errors
    ///
    /// Fails when MusicBrainz cannot be reached.
    pub fn search_artist(&self, name: &str, limit: u32) -> Result<Vec<ArtistMatch>, Error> {
        let query = format!("artist:{}", quote(name));
        let limit = limit.to_string();
        let answer = self.request("artist/", &[("query", &query), ("limit", &limit)])?;
        Ok(list(answer.get("artists"))
            .into_iter()
            .filter_map(|artist| {
                Some(ArtistMatch {
                    mbid: text(artist.get("id"))?,
                    name: text(artist.get("name"))?,
                    score: score(artist.get("score")),
                    disambiguation: text(artist.get("disambiguation")),
                    country: text(artist.get("country")),
                    kind: text(artist.get("type")),
                })
            })
            .collect())
    }

    /// Looks up an artist with its URL relations, genres and tags.
    ///
    /// # Errors
    ///
    /// Fails when MusicBrainz cannot be reached or the id is unknown (HTTP 404).
    pub fn artist(&self, mbid: &str) -> Result<ArtistRecord, Error> {
        let path = format!("artist/{}", crate::http::encode(mbid));
        let answer = self.request(&path, &[("inc", "url-rels+tags+genres")])?;
        parse_artist(&answer)
    }

    /// Searches release groups by artist and title, best match first.
    ///
    /// # Errors
    ///
    /// Fails when MusicBrainz cannot be reached.
    pub fn search_release_group(
        &self,
        artist: &str,
        title: &str,
        limit: u32,
    ) -> Result<Vec<ReleaseGroupMatch>, Error> {
        let query = format!("releasegroup:{} AND artist:{}", quote(title), quote(artist));
        let limit = limit.to_string();
        let answer = self.request("release-group/", &[("query", &query), ("limit", &limit)])?;
        Ok(list(answer.get("release-groups"))
            .into_iter()
            .filter_map(|group| {
                let artist = list(group.get("artist-credit"))
                    .into_iter()
                    .map(|credit| {
                        let name = text(credit.get("name")).unwrap_or_default();
                        let join = credit
                            .get("joinphrase")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        format!("{name}{join}")
                    })
                    .collect::<String>();
                Some(ReleaseGroupMatch {
                    mbid: text(group.get("id"))?,
                    title: text(group.get("title"))?,
                    artist,
                    score: score(group.get("score")),
                    primary_type: text(group.get("primary-type")),
                })
            })
            .collect())
    }
}

fn parse_artist(answer: &Value) -> Result<ArtistRecord, Error> {
    let mbid =
        text(answer.get("id")).ok_or_else(|| Error::parse("artist lookup returned no id"))?;
    let links: Vec<(String, String)> = list(answer.get("relations"))
        .into_iter()
        .filter_map(|relation| {
            let kind = text(relation.get("type"))?;
            let url = relation
                .get("url")
                .and_then(|url| text(url.get("resource")))?;
            Some((kind, url))
        })
        .collect();
    let wikidata = links
        .iter()
        .find(|(kind, _)| kind == "wikidata")
        .and_then(|(_, url)| url.rsplit('/').next())
        .filter(|id| id.starts_with('Q'))
        .map(str::to_owned);
    let wikipedia = links
        .iter()
        .find(|(kind, _)| kind == "wikipedia")
        .map(|(_, url)| url.clone());
    let mut tags: Vec<String> = Vec::new();
    for key in ["genres", "tags"] {
        let mut items: Vec<(u64, String)> = list(answer.get(key))
            .into_iter()
            .filter_map(|tag| Some((uint(tag.get("count")).unwrap_or(0), text(tag.get("name"))?)))
            .collect();
        items.sort_by_key(|item| std::cmp::Reverse(item.0));
        for (_, name) in items {
            if !tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&name))
            {
                tags.push(name);
            }
        }
    }
    Ok(ArtistRecord {
        mbid,
        name: text(answer.get("name")).unwrap_or_default(),
        disambiguation: text(answer.get("disambiguation")),
        country: text(answer.get("country")),
        kind: text(answer.get("type")),
        tags,
        wikidata,
        wikipedia,
        links,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    #[test]
    fn quoting() {
        assert_eq!(quote(r#"Say "Hi" \o/"#), r#""Say \"Hi\" \\o/""#);
    }

    #[test]
    fn search_and_lookup_fixtures() {
        let search = r#"{"created":"x","count":2,"offset":0,"artists":[
            {"id":"5b11f4ce-a62d-471e-81fc-a69a8278c7da","type":"Group","score":100,"name":"Nirvana","country":"US","disambiguation":"90s US grunge band"},
            {"id":"9282c8b4","score":"88","name":"Nirvana","country":"GB"}]}"#;
        let lookup = r#"{"id":"5b11f4ce-a62d-471e-81fc-a69a8278c7da","name":"Nirvana","type":"Group",
            "relations":[
              {"type":"wikidata","url":{"resource":"https://www.wikidata.org/wiki/Q11649"}},
              {"type":"official homepage","url":{"resource":"https://www.nirvana.com/"}}],
            "genres":[{"name":"grunge","count":20},{"name":"rock","count":30}],
            "tags":[{"name":"Grunge","count":40},{"name":"seattle","count":5}]}"#;
        let groups = r#"{"release-groups":[{"id":"rg1","title":"Nevermind","score":100,"primary-type":"Album",
            "artist-credit":[{"name":"Nirvana","joinphrase":""}]}]}"#;
        let server = MockServer::start(vec![
            Reply::json(200, search),
            Reply::json(200, lookup),
            Reply::json(200, groups),
        ]);
        let mb = MusicBrainz::new()
            .with_base_url(server.base())
            .with_limiter(RateLimiter::new(Duration::from_millis(1)));
        let artists = mb.search_artist("Nirvana", 5).unwrap();
        assert_eq!(artists.len(), 2);
        assert_eq!(artists[0].score, 100);
        assert_eq!(artists[1].score, 88);
        assert_eq!(artists[0].kind.as_deref(), Some("Group"));
        let record = mb.artist(&artists[0].mbid).unwrap();
        assert_eq!(record.wikidata.as_deref(), Some("Q11649"));
        assert_eq!(record.tags, vec!["rock", "grunge", "seattle"]);
        assert_eq!(record.links.len(), 2);
        let groups = mb.search_release_group("Nirvana", "Nevermind", 3).unwrap();
        assert_eq!(groups[0].mbid, "rg1");
        assert_eq!(groups[0].artist, "Nirvana");

        let requests = server.requests();
        assert!(requests[0].url.starts_with("/artist/?"));
        assert_eq!(
            requests[0].form("query").as_deref(),
            Some("artist:\"Nirvana\"")
        );
        assert_eq!(requests[0].form("fmt").as_deref(), Some("json"));
        assert_eq!(
            requests[1].form("inc").as_deref(),
            Some("url-rels+tags+genres")
        );
    }

    #[test]
    fn retries_once_when_throttled() {
        let server = MockServer::start(vec![
            Reply::json(503, "{}"),
            Reply::json(200, r#"{"artists":[]}"#),
        ]);
        let mb = MusicBrainz::new()
            .with_base_url(server.base())
            .with_limiter(RateLimiter::new(Duration::from_millis(5)));
        assert!(mb.search_artist("x", 1).unwrap().is_empty());
        assert_eq!(server.requests().len(), 2);
    }
}
