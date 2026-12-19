//! The Cover Art Archive: album covers by MusicBrainz release or release group id.

// Rust guideline compliant 2026-10-09

use crate::error::Error;
use crate::http::{Http, encode, join};
use crate::json::{flag, list, text};

/// The Cover Art Archive.
pub const API_URL: &str = "https://coverartarchive.org";

/// A front cover and its prescaled versions.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CoverArt {
    /// The original upload, which can be very large.
    pub image: String,
    /// The 1200 pixel version, when available.
    pub large: Option<String>,
    /// The 500 pixel version, when available.
    pub medium: Option<String>,
    /// The 250 pixel version, when available.
    pub small: Option<String>,
}

/// A Cover Art Archive client.
#[derive(Clone, Debug)]
pub struct CoverArtArchive {
    http: Http,
    base: String,
}

impl Default for CoverArtArchive {
    fn default() -> Self {
        Self::new()
    }
}

impl CoverArtArchive {
    /// Creates a client for the public archive.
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

    /// Returns the front cover of a release group (the album across all its editions).
    ///
    /// # Errors
    ///
    /// Fails when the archive cannot be reached; no cover is `Ok(None)`.
    pub fn release_group_front(&self, mbid: &str) -> Result<Option<CoverArt>, Error> {
        self.front("release-group", mbid)
    }

    /// Returns the front cover of one release (an edition).
    ///
    /// # Errors
    ///
    /// Fails when the archive cannot be reached; no cover is `Ok(None)`.
    pub fn release_front(&self, mbid: &str) -> Result<Option<CoverArt>, Error> {
        self.front("release", mbid)
    }

    /// Returns the address that redirects to a release group's front cover at `size`.
    ///
    /// `size` is 250, 500 or 1200; no request is made, so the cover may not exist.
    #[must_use]
    pub fn release_group_front_url(&self, mbid: &str, size: u32) -> String {
        join(
            &self.base,
            &format!("release-group/{}/front-{size}", encode(mbid)),
        )
    }

    fn front(&self, kind: &str, mbid: &str) -> Result<Option<CoverArt>, Error> {
        let url = join(&self.base, &format!("{kind}/{}", encode(mbid)));
        let answer = match self.http.get_json(&url, &[], &[]) {
            Ok(answer) => answer,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(error),
        };
        let images = list(answer.get("images"));
        let front = images
            .iter()
            .find(|image| flag(image.get("front")))
            .or_else(|| images.first());
        Ok(front.and_then(|image| {
            let thumbnails = image.get("thumbnails");
            let thumb = |keys: &[&str]| {
                keys.iter()
                    .find_map(|key| thumbnails.and_then(|t| text(t.get(*key))))
            };
            Some(CoverArt {
                image: text(image.get("image"))?,
                large: thumb(&["1200", "large"]),
                medium: thumb(&["500"]),
                small: thumb(&["250", "small"]),
            })
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    #[test]
    fn front_cover_fixture() {
        let body = r#"{"images":[
            {"front":false,"image":"http://ia/back.jpg","thumbnails":{}},
            {"front":true,"image":"http://ia/front.jpg","types":["Front"],
             "thumbnails":{"250":"http://ia/front-250.jpg","500":"http://ia/front-500.jpg","1200":"http://ia/front-1200.jpg","large":"http://ia/front-500.jpg","small":"http://ia/front-250.jpg"}}],
            "release":"https://musicbrainz.org/release/x"}"#;
        let server = MockServer::routes(vec![("/release-group/rg1", Reply::json(200, body))]);
        let archive = CoverArtArchive::new().with_base_url(server.base());
        let cover = archive.release_group_front("rg1").unwrap().unwrap();
        assert_eq!(cover.image, "http://ia/front.jpg");
        assert_eq!(cover.large.as_deref(), Some("http://ia/front-1200.jpg"));
        assert_eq!(cover.medium.as_deref(), Some("http://ia/front-500.jpg"));
        assert_eq!(archive.release_group_front("missing").unwrap(), None);
        assert_eq!(
            archive.release_group_front_url("rg1", 500),
            server.url("/release-group/rg1/front-500")
        );
    }
}
