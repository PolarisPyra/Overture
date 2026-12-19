//! Artist information and album covers from open sources.
//!
//! [`Lookup`] combines the sources into one [`ArtistInfo`]:
//!
//! 1. The MusicBrainz id comes from the caller (tags often carry it) or from a MusicBrainz
//!    search accepting only a confident, same-name match.
//! 2. The MusicBrainz artist record gives tags and its Wikidata (or Wikipedia) link.
//! 3. The biography is the lead section of the Wikipedia article in the preferred language,
//!    found through the Wikidata sitelinks, falling back to English and then to Last.fm.
//! 4. The picture comes from Deezer, falling back to the Wikidata image (P18) on Commons.
//! 5. Similar artists come from Last.fm, falling back to ListenBrainz Labs.
//!
//! Sources that fail are skipped, so partial information is still returned; only when
//! nothing at all is found and a source failed is the error reported. MusicBrainz requests
//! are spaced one second apart by a [`crate::RateLimiter`]. With a [`crate::DiskCache`]
//! attached, results are cached by artist.

// Rust guideline compliant 2026-10-09

pub mod coverart;
pub mod deezer;
pub mod musicbrainz;
pub mod wikimedia;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::cache::DiskCache;
use crate::error::Error;
use crate::http::Http;
use crate::lastfm::LastFm;
use crate::listenbrainz::ListenBrainz;
use crate::similar::normalize;
use coverart::CoverArtArchive;
use deezer::Deezer;
use musicbrainz::MusicBrainz;
use wikimedia::Wikimedia;

/// The lowest MusicBrainz search score accepted as the same artist.
///
/// MusicBrainz scores exact name matches 100 and close variants in the 90s; below that the
/// results are usually other artists, whose biography would be wrong.
const MIN_SEARCH_SCORE: u8 = 90;

/// How wide Commons pictures are requested, in pixels; enough for a full-width header.
const IMAGE_WIDTH: u32 = 1200;

/// How many similar artists are requested from Last.fm.
const SIMILAR_LIMIT: u32 = 20;

/// How many tags are kept.
const TAG_LIMIT: usize = 10;

/// Everything known about an artist.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtistInfo {
    pub name: String,
    pub mbid: Option<String>,
    /// A plain-text biography.
    pub bio: Option<String>,
    /// Where the biography comes from, for attribution (a Wikipedia or Last.fm page).
    pub bio_source_url: Option<String>,
    pub image_url: Option<String>,
    /// Names of similar artists, most similar first.
    pub similar: Vec<String>,
    pub tags: Vec<String>,
}

impl ArtistInfo {
    fn is_empty(&self) -> bool {
        self.mbid.is_none()
            && self.bio.is_none()
            && self.image_url.is_none()
            && self.similar.is_empty()
    }
}

/// Gathers artist information and album covers from all sources.
#[derive(Clone, Debug)]
pub struct Lookup {
    http: Http,
    musicbrainz: MusicBrainz,
    wikimedia: Wikimedia,
    deezer: Deezer,
    coverart: CoverArtArchive,
    lastfm: Option<LastFm>,
    listenbrainz: Option<ListenBrainz>,
    language: String,
    cache: Option<DiskCache>,
}

impl Default for Lookup {
    fn default() -> Self {
        Self::new()
    }
}

/// Keeps the first error seen, so it can be reported if nothing is found.
fn note<T>(first: &mut Option<Error>, result: Result<T, Error>) -> Option<T> {
    match result {
        Ok(value) => Some(value),
        Err(error) => {
            first.get_or_insert(error);
            None
        }
    }
}

impl Lookup {
    /// Creates a lookup over the public servers, preferring English biographies.
    #[must_use]
    pub fn new() -> Self {
        Self {
            http: Http::new(),
            musicbrainz: MusicBrainz::new(),
            wikimedia: Wikimedia::new(),
            deezer: Deezer::new(),
            coverart: CoverArtArchive::new(),
            lastfm: None,
            listenbrainz: None,
            language: "en".to_owned(),
            cache: None,
        }
    }

    /// Prefers biographies in `language` (an ISO 639-1 code such as `fr`).
    #[must_use]
    pub fn with_language(mut self, language: impl Into<String>) -> Self {
        self.language = language.into();
        self
    }

    /// Replaces the MusicBrainz client, for example to share its rate limiter.
    #[must_use]
    pub fn with_musicbrainz(mut self, musicbrainz: MusicBrainz) -> Self {
        self.musicbrainz = musicbrainz;
        self
    }

    /// Replaces the Wikimedia client.
    #[must_use]
    pub fn with_wikimedia(mut self, wikimedia: Wikimedia) -> Self {
        self.wikimedia = wikimedia;
        self
    }

    /// Replaces the Deezer client.
    #[must_use]
    pub fn with_deezer(mut self, deezer: Deezer) -> Self {
        self.deezer = deezer;
        self
    }

    /// Replaces the Cover Art Archive client.
    #[must_use]
    pub fn with_cover_art(mut self, coverart: CoverArtArchive) -> Self {
        self.coverart = coverart;
        self
    }

    /// Adds Last.fm as a source of similar artists, tags and fallback biographies.
    #[must_use]
    pub fn with_lastfm(mut self, lastfm: LastFm) -> Self {
        self.lastfm = Some(lastfm);
        self
    }

    /// Adds ListenBrainz Labs as a fallback source of similar artists.
    #[must_use]
    pub fn with_listenbrainz(mut self, listenbrainz: ListenBrainz) -> Self {
        self.listenbrainz = Some(listenbrainz);
        self
    }

    /// Caches artist information in `cache`.
    #[must_use]
    pub fn with_cache(mut self, cache: DiskCache) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Gathers information about an artist; pass its MusicBrainz id when the tags have it.
    ///
    /// # Errors
    ///
    /// Fails only when nothing was found and at least one source failed (typically because
    /// the network is down). An artist unknown everywhere is `Ok` with empty fields.
    pub fn artist_info(&self, name: &str, mbid: Option<&str>) -> Result<ArtistInfo, Error> {
        let key = format!(
            "artist:{}:{}:{}",
            self.language,
            normalize(name),
            mbid.unwrap_or("")
        );
        if let Some(cached) = self
            .cache
            .as_ref()
            .and_then(|cache| cache.get_json::<ArtistInfo>(&key))
        {
            return Ok(cached);
        }
        let mut first_error = None;
        let mut info = ArtistInfo {
            name: name.to_owned(),
            ..ArtistInfo::default()
        };

        info.mbid = match mbid {
            Some(mbid) => Some(mbid.to_owned()),
            None => note(&mut first_error, self.find_artist_mbid(name)).flatten(),
        };
        let record = info
            .mbid
            .as_deref()
            .and_then(|mbid| note(&mut first_error, self.musicbrainz.artist(mbid)));
        if let Some(record) = &record {
            info.tags = record.tags.iter().take(TAG_LIMIT).cloned().collect();
        }

        let entity = record
            .as_ref()
            .and_then(|record| record.wikidata.as_deref())
            .and_then(|id| note(&mut first_error, self.wikimedia.entity(id)));
        self.wikipedia_bio(
            &mut info,
            record.as_ref(),
            entity.as_ref(),
            &mut first_error,
        );

        info.image_url = note(&mut first_error, self.deezer.artist_picture(name)).flatten();
        if info.image_url.is_none()
            && let Some(file) = entity.as_ref().and_then(|entity| entity.image.as_deref())
        {
            info.image_url = Some(self.wikimedia.commons_image_url(file, IMAGE_WIDTH));
        }

        self.lastfm_details(&mut info, &mut first_error);
        if info.similar.is_empty()
            && let (Some(listenbrainz), Some(mbid)) = (&self.listenbrainz, info.mbid.as_deref())
            && let Some(similar) = note(&mut first_error, listenbrainz.similar_artists(mbid, None))
        {
            info.similar = similar.into_iter().map(|artist| artist.name).collect();
        }

        if info.is_empty()
            && let Some(error) = first_error
        {
            return Err(error);
        }
        if let Some(cache) = &self.cache {
            // A failed cache write only costs a refetch next time.
            let _ = cache.put_json(&key, &info);
        }
        Ok(info)
    }

    /// Returns the MusicBrainz id of the confident same-name search match, if any.
    fn find_artist_mbid(&self, name: &str) -> Result<Option<String>, Error> {
        let wanted = normalize(name);
        Ok(self
            .musicbrainz
            .search_artist(name, 5)?
            .into_iter()
            .find(|artist| artist.score >= MIN_SEARCH_SCORE && normalize(&artist.name) == wanted)
            .map(|artist| artist.mbid))
    }

    fn wikipedia_bio(
        &self,
        info: &mut ArtistInfo,
        record: Option<&musicbrainz::ArtistRecord>,
        entity: Option<&wikimedia::Entity>,
        first_error: &mut Option<Error>,
    ) {
        let mut candidates: Vec<(String, String)> = Vec::new();
        if let Some(entity) = entity {
            for language in [self.language.as_str(), "en"] {
                if let Some(title) = entity.wikipedia_title(language) {
                    candidates.push((language.to_owned(), title.to_owned()));
                }
            }
        }
        if let Some(link) = record.and_then(|record| record.wikipedia.as_deref())
            && let Some(parsed) = wikimedia::parse_wikipedia_url(link)
        {
            candidates.push(parsed);
        }
        candidates.dedup();
        for (language, title) in candidates {
            if let Some(Some(summary)) =
                note(first_error, self.wikimedia.summary(&language, &title))
            {
                info.bio = Some(summary.extract);
                info.bio_source_url = summary.url;
                return;
            }
        }
    }

    fn lastfm_details(&self, info: &mut ArtistInfo, first_error: &mut Option<Error>) {
        let Some(lastfm) = &self.lastfm else {
            return;
        };
        let details = note(
            first_error,
            lastfm.artist_info(&info.name, info.mbid.as_deref(), Some(&self.language)),
        );
        if let Some(details) = &details {
            if info.bio.is_none() {
                info.bio = details.content.clone().or_else(|| details.summary.clone());
                if info.bio.is_some() {
                    info.bio_source_url = details.url.clone();
                }
            }
            if info.tags.is_empty() {
                info.tags = details.tags.iter().take(TAG_LIMIT).cloned().collect();
            }
            if info.mbid.is_none() {
                info.mbid = details.mbid.clone();
            }
            if info.image_url.is_none() {
                info.image_url = details.image.clone();
            }
        }
        info.similar = match note(
            first_error,
            lastfm.similar_artists(&info.name, SIMILAR_LIMIT),
        ) {
            Some(similar) if !similar.is_empty() => {
                similar.into_iter().map(|artist| artist.name).collect()
            }
            _ => details.map(|details| details.similar).unwrap_or_default(),
        };
    }

    /// Finds the front cover of an album, returning its 1200 pixel URL when available.
    ///
    /// The release group comes from `release_group_mbid` or a MusicBrainz search; the
    /// cover from the Cover Art Archive, falling back to Last.fm when configured.
    ///
    /// # Errors
    ///
    /// Fails when no cover was found and a source failed.
    pub fn album_cover(
        &self,
        artist: &str,
        album: &str,
        release_group_mbid: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let mut first_error = None;
        let mbid = match release_group_mbid {
            Some(mbid) => Some(mbid.to_owned()),
            None => {
                let wanted = normalize(album);
                note(
                    &mut first_error,
                    self.musicbrainz.search_release_group(artist, album, 5),
                )
                .and_then(|groups| {
                    groups
                        .into_iter()
                        .find(|group| {
                            group.score >= MIN_SEARCH_SCORE && normalize(&group.title) == wanted
                        })
                        .map(|group| group.mbid)
                })
            }
        };
        if let Some(mbid) = mbid
            && let Some(Some(cover)) =
                note(&mut first_error, self.coverart.release_group_front(&mbid))
        {
            return Ok(Some(cover.large.unwrap_or(cover.image)));
        }
        if let Some(lastfm) = &self.lastfm
            && let Some(details) = note(&mut first_error, lastfm.album_info(artist, album, None))
            && details.image.is_some()
        {
            return Ok(details.image);
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(None),
        }
    }

    /// Downloads an image (an artist picture or a cover) to `path`.
    ///
    /// # Errors
    ///
    /// Fails when the download fails or the file cannot be written.
    pub fn download(&self, url: &str, path: &Path) -> Result<u64, Error> {
        self.http.download(url, path)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::RateLimiter;
    use crate::lastfm::Credentials;
    use crate::test_support::{MockServer, Reply, temp_dir};

    fn lookup(server: &MockServer) -> Lookup {
        Lookup::new()
            .with_musicbrainz(
                MusicBrainz::new()
                    .with_base_url(server.url("/mb"))
                    .with_limiter(RateLimiter::new(Duration::from_millis(1))),
            )
            .with_wikimedia(Wikimedia::new().with_endpoints(
                server.url("/wd"),
                server.url("/wp/{lang}"),
                server.url("/fp"),
            ))
            .with_deezer(Deezer::new().with_base_url(server.url("/dz")))
            .with_cover_art(CoverArtArchive::new().with_base_url(server.url("/caa")))
    }

    #[test]
    fn combines_sources() {
        let server = MockServer::routes(vec![
            (
                "/mb/artist/?",
                Reply::json(
                    200,
                    r#"{"artists":[{"id":"mbid-1","name":"Björk","score":100}]}"#,
                ),
            ),
            (
                "/mb/artist/mbid-1",
                Reply::json(
                    200,
                    r#"{"id":"mbid-1","name":"Björk",
                "relations":[{"type":"wikidata","url":{"resource":"https://www.wikidata.org/wiki/Q42455"}}],
                "tags":[{"name":"electronic","count":3}]}"#,
                ),
            ),
            (
                "/wd/",
                Reply::json(
                    200,
                    r#"{"entities":{"Q42455":{"id":"Q42455",
                "sitelinks":{"enwiki":{"title":"Björk"}},
                "claims":{"P18":[{"mainsnak":{"datavalue":{"value":"Bjork.jpg"}}}]}}}}"#,
                ),
            ),
            (
                "/wp/en/",
                Reply::json(
                    200,
                    r#"{"type":"standard","title":"Björk","extract":"Björk is an Icelandic singer.",
                "content_urls":{"desktop":{"page":"https://en.wikipedia.org/wiki/Bj%C3%B6rk"}}}"#,
                ),
            ),
            ("/dz/", Reply::json(200, r#"{"data":[]}"#)),
            (
                "/lfm/",
                Reply::json(
                    200,
                    r#"{"similarartists":{"artist":[{"name":"Sugarcubes","match":"1"}]}}"#,
                ),
            ),
        ]);
        let lookup = lookup(&server).with_lastfm(
            LastFm::new(Credentials::new("k", "s"))
                .with_endpoints(server.url("/lfm/"), server.url("/a/")),
        );
        let info = lookup.artist_info("Bjork", None).unwrap();
        assert_eq!(info.mbid.as_deref(), Some("mbid-1"));
        assert_eq!(info.bio.as_deref(), Some("Björk is an Icelandic singer."));
        assert_eq!(
            info.bio_source_url.as_deref(),
            Some("https://en.wikipedia.org/wiki/Bj%C3%B6rk")
        );
        // Deezer had nothing, so the Wikidata image is used.
        assert_eq!(info.image_url, Some(server.url("/fp/Bjork.jpg?width=1200")));
        assert_eq!(info.tags, vec!["electronic"]);
        assert_eq!(info.similar, vec!["Sugarcubes"]);
    }

    #[test]
    fn caches_and_reports_offline() {
        let offline = Lookup::new()
            .with_musicbrainz(
                MusicBrainz::new()
                    .with_base_url("http://127.0.0.1:9")
                    .with_limiter(RateLimiter::new(Duration::from_millis(1))),
            )
            .with_deezer(Deezer::new().with_base_url("http://127.0.0.1:9"));
        let error = offline.artist_info("Anyone", None).unwrap_err();
        assert!(error.is_transport());

        let cache = DiskCache::new(temp_dir("artist-cache"), Duration::from_secs(60));
        let key = format!("artist:en:{}:", normalize("Anyone"));
        let stored = ArtistInfo {
            name: "Anyone".into(),
            bio: Some("cached".into()),
            ..ArtistInfo::default()
        };
        cache.put_json(&key, &stored).unwrap();
        let cached = offline
            .with_cache(cache)
            .artist_info("Anyone", None)
            .unwrap();
        assert_eq!(cached, stored);
    }

    #[test]
    fn album_cover_via_release_group() {
        let server = MockServer::routes(vec![
            (
                "/mb/release-group/",
                Reply::json(
                    200,
                    r#"{"release-groups":[{"id":"rg-9","title":"Homogenic","score":100}]}"#,
                ),
            ),
            (
                "/caa/release-group/rg-9",
                Reply::json(
                    200,
                    r#"{"images":[{"front":true,"image":"http://ia/f.jpg","thumbnails":{"1200":"http://ia/f-1200.jpg"}}]}"#,
                ),
            ),
            ("/img", Reply::bytes(200, "image/jpeg", vec![9; 10])),
        ]);
        let lookup = lookup(&server);
        let cover = lookup.album_cover("Björk", "Homogenic", None).unwrap();
        assert_eq!(cover.as_deref(), Some("http://ia/f-1200.jpg"));
        let path = temp_dir("cover").join("cover.jpg");
        assert_eq!(lookup.download(&server.url("/img"), &path).unwrap(), 10);
    }
}
