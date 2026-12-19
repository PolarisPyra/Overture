//! Deezer's public search API, used for artist pictures.

// Rust guideline compliant 2026-10-09

use serde_json::Value;

use crate::error::Error;
use crate::http::{Http, join};
use crate::json::{list, text, uint};
use crate::similar::normalize;

/// The Deezer public API; it needs no key.
pub const API_URL: &str = "https://api.deezer.com";

/// An artist found on Deezer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeezerArtist {
    pub id: u64,
    pub name: String,
    /// The largest real picture; `None` when Deezer only has its placeholder silhouette.
    pub picture: Option<String>,
    pub link: Option<String>,
    pub fans: u64,
}

/// A Deezer API client.
#[derive(Clone, Debug)]
pub struct Deezer {
    http: Http,
    base: String,
}

impl Default for Deezer {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns true for Deezer's "no picture" URLs, which have an empty image hash.
fn is_placeholder(url: &str) -> bool {
    url.contains("/images/artist//")
}

impl Deezer {
    /// Creates a client for the public API.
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

    /// Searches artists by name, in Deezer's relevance order.
    ///
    /// # Errors
    ///
    /// Fails when Deezer cannot be reached or answers with an error document (for example
    /// its quota error, code 4).
    pub fn search_artist(&self, name: &str, limit: u32) -> Result<Vec<DeezerArtist>, Error> {
        let url = join(&self.base, "search/artist");
        let limit = limit.to_string();
        let answer = self
            .http
            .get_json(&url, &[("q", name), ("limit", &limit)], &[])?;
        if let Some(error) = answer.get("error") {
            let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
            return Err(Error::api(
                code,
                text(error.get("message")).unwrap_or_default(),
            ));
        }
        Ok(list(answer.get("data"))
            .into_iter()
            .filter_map(|artist| {
                let picture = ["picture_xl", "picture_big", "picture_medium"]
                    .iter()
                    .find_map(|key| text(artist.get(*key)))
                    .filter(|url| !is_placeholder(url));
                Some(DeezerArtist {
                    id: uint(artist.get("id"))?,
                    name: text(artist.get("name"))?,
                    picture,
                    link: text(artist.get("link")),
                    fans: uint(artist.get("nb_fan")).unwrap_or(0),
                })
            })
            .collect())
    }

    /// Returns the picture of the artist whose name matches `name`, if Deezer has one.
    ///
    /// Only an exact match (ignoring case, accents or punctuation and a leading "The") is
    /// accepted, so a different artist's picture is never shown; among several namesakes
    /// the one with the most fans wins.
    ///
    /// # Errors
    ///
    /// Fails when Deezer cannot be reached.
    pub fn artist_picture(&self, name: &str) -> Result<Option<String>, Error> {
        let wanted = normalize(name);
        let mut matches: Vec<DeezerArtist> = self
            .search_artist(name, 10)?
            .into_iter()
            .filter(|artist| artist.picture.is_some() && normalize(&artist.name) == wanted)
            .collect();
        matches.sort_by_key(|artist| std::cmp::Reverse(artist.fans));
        Ok(matches.into_iter().next().and_then(|artist| artist.picture))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    const SEARCH: &str = r#"{"data":[
        {"id":27,"name":"Daft Punk","link":"https://www.deezer.com/artist/27","nb_fan":4000000,
         "picture_xl":"https://e-cdns-images.dzcdn.net/images/artist/f2bc007e/1000x1000-000000-80-0-0.jpg","type":"artist"},
        {"id":28,"name":"Daft Punk","nb_fan":10,
         "picture_xl":"https://e-cdns-images.dzcdn.net/images/artist//1000x1000-000000-80-0-0.jpg"},
        {"id":29,"name":"Daft Punk Tribute","nb_fan":99999999,
         "picture_xl":"https://e-cdns-images.dzcdn.net/images/artist/abc/1000x1000.jpg"}],"total":3}"#;

    #[test]
    fn picks_exact_match_with_real_picture() {
        let server = MockServer::start(vec![
            Reply::json(200, SEARCH),
            Reply::json(200, SEARCH),
            Reply::json(
                200,
                r#"{"error":{"type":"Exception","message":"Quota limit exceeded","code":4}}"#,
            ),
        ]);
        let deezer = Deezer::new().with_base_url(server.base());
        let artists = deezer.search_artist("daft punk", 10).unwrap();
        assert_eq!(artists.len(), 3);
        assert_eq!(artists[1].picture, None);
        let picture = deezer.artist_picture("Daft Punk").unwrap().unwrap();
        assert!(picture.contains("f2bc007e"));
        assert_eq!(deezer.artist_picture("x").unwrap_err().api_code(), Some(4));
        assert_eq!(server.requests()[0].form("q").as_deref(), Some("daft punk"));
    }
}
