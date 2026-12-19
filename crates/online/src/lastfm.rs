//! Last.fm: authentication, scrobbling, loves and metadata (bios, similar artists and tracks).
//!
//! Every call needs an API account (key and shared secret) created at
//! <https://www.last.fm/api/account/create>; the caller passes them in from its configuration,
//! nothing is built in. Write calls (now playing, scrobble, love) also need a session key,
//! obtained once with the desktop authentication flow:
//!
//! 1. [`LastFm::get_token`] requests an unauthorized token.
//! 2. The user opens [`LastFm::auth_url`] in a browser and grants access.
//! 3. [`LastFm::get_session`] exchanges the token for a [`Session`] whose key never expires;
//!    store it and pass it to the write calls.
//!
//! Requests are signed with [`sign`] as described at <https://www.last.fm/api/authspec>.

// Rust guideline compliant 2026-10-09

use std::fmt;

use md5::{Digest, Md5};
use serde_json::Value;

use crate::error::Error;
use crate::http::{Http, encode};
use crate::json::{flag, list, text, uint};
use crate::scrobble::{Scrobble, TrackMeta};

/// The Last.fm API endpoint.
pub const API_URL: &str = "https://ws.audioscrobbler.com/2.0/";

/// The page where users grant an application access to their account.
pub const AUTH_URL: &str = "https://www.last.fm/api/auth/";

/// The most scrobbles Last.fm accepts in one `track.scrobble` call.
pub const MAX_BATCH: usize = 50;

/// The hash of the grey star Last.fm serves in place of every artist picture since 2019.
///
/// Image URLs containing it are placeholders and are dropped.
const PLACEHOLDER_IMAGE: &str = "2a96cbd8b46e442fc41c2b86b821562f";

/// An API account: the key identifies the application, the secret signs requests.
#[derive(Clone)]
pub struct Credentials {
    api_key: String,
    api_secret: String,
}

impl Credentials {
    /// Creates credentials from an API key and its shared secret.
    #[must_use]
    pub fn new(api_key: impl Into<String>, api_secret: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            api_secret: api_secret.into(),
        }
    }

    /// Returns the API key.
    #[must_use]
    pub fn api_key(&self) -> &str {
        &self.api_key
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("api_key", &self.api_key)
            .field("api_secret", &"…")
            .finish()
    }
}

/// An authorized Last.fm session.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// The Last.fm user name.
    pub name: String,
    /// The session key; it does not expire unless the user revokes access.
    pub key: String,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("name", &self.name)
            .field("key", &"…")
            .finish()
    }
}

/// The result of a `track.scrobble` call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScrobbleOutcome {
    /// How many scrobbles were recorded.
    pub accepted: usize,
    /// For each submitted scrobble, in order, the Last.fm "ignored" code (0 means accepted).
    ///
    /// Ignored scrobbles were rejected for good (for example a timestamp too old or a filtered
    /// artist) and must not be resubmitted.
    pub ignored: Vec<u32>,
}

/// An artist as Last.fm describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArtistDetails {
    pub name: String,
    pub mbid: Option<String>,
    pub url: Option<String>,
    /// The short biography, with the trailing "Read more on Last.fm" link removed.
    pub summary: Option<String>,
    /// The full biography, cleaned the same way.
    pub content: Option<String>,
    /// The largest picture that is not Last.fm's placeholder star.
    pub image: Option<String>,
    pub tags: Vec<String>,
    pub similar: Vec<String>,
    pub listeners: Option<u64>,
    pub playcount: Option<u64>,
}

/// An album as Last.fm describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlbumDetails {
    pub name: String,
    pub artist: String,
    pub mbid: Option<String>,
    pub url: Option<String>,
    pub image: Option<String>,
    pub summary: Option<String>,
    pub content: Option<String>,
    pub tags: Vec<String>,
    /// Track titles in album order.
    pub tracks: Vec<String>,
}

/// A track similar to a given one.
#[derive(Clone, Debug, PartialEq)]
pub struct SimilarTrack {
    pub artist: String,
    pub title: String,
    pub mbid: Option<String>,
    /// Similarity between 0 and 1.
    pub score: f64,
}

/// An artist similar to a given one.
#[derive(Clone, Debug, PartialEq)]
pub struct SimilarArtist {
    pub name: String,
    pub mbid: Option<String>,
    /// Similarity between 0 and 1.
    pub score: f64,
}

/// A track from a user's listening history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentTrack {
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub mbid: Option<String>,
    /// When it was scrobbled, in Unix seconds; `None` while it is playing now.
    pub timestamp: Option<u64>,
    pub now_playing: bool,
    pub loved: bool,
}

/// One page of a user's listening history.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentTracks {
    pub tracks: Vec<RecentTrack>,
    pub page: u32,
    pub total_pages: u32,
    pub total: u64,
}

/// A Last.fm API client.
#[derive(Clone, Debug)]
pub struct LastFm {
    http: Http,
    credentials: Credentials,
    api_url: String,
    auth_url: String,
}

/// Computes the `api_sig` of a request.
///
/// Parameters are sorted by name and concatenated as `namevalue`, the shared secret is
/// appended and the result is MD5-hashed. `format` and `callback` are excluded as the API
/// specification requires.
#[must_use]
pub fn sign(params: &[(&str, &str)], secret: &str) -> String {
    let mut sorted: Vec<&(&str, &str)> = params
        .iter()
        .filter(|(key, _)| *key != "format" && *key != "callback")
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut hasher = Md5::new();
    for (key, value) in sorted {
        hasher.update(key.as_bytes());
        hasher.update(value.as_bytes());
    }
    hasher.update(secret.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl LastFm {
    /// Creates a client for the public Last.fm API.
    #[must_use]
    pub fn new(credentials: Credentials) -> Self {
        Self {
            http: Http::new(),
            credentials,
            api_url: API_URL.to_owned(),
            auth_url: AUTH_URL.to_owned(),
        }
    }

    /// Points the client at other endpoints, for Last.fm-compatible services or tests.
    #[must_use]
    pub fn with_endpoints(
        mut self,
        api_url: impl Into<String>,
        auth_url: impl Into<String>,
    ) -> Self {
        self.api_url = api_url.into();
        self.auth_url = auth_url.into();
        self
    }

    /// Uses `http` for requests, sharing its connection pool.
    #[must_use]
    pub fn with_http(mut self, http: Http) -> Self {
        self.http = http;
        self
    }

    /// Requests an unauthorized token for the desktop authentication flow.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or rejects the API key.
    pub fn get_token(&self) -> Result<String, Error> {
        let answer = self.call("auth.getToken", &[], true, false)?;
        text(answer.get("token")).ok_or_else(|| Error::parse("auth.getToken returned no token"))
    }

    /// Returns the page the user must open to authorize `token`.
    #[must_use]
    pub fn auth_url(&self, token: &str) -> String {
        format!(
            "{}?api_key={}&token={}",
            self.auth_url,
            encode(&self.credentials.api_key),
            encode(token)
        )
    }

    /// Exchanges an authorized token for a session.
    ///
    /// # Errors
    ///
    /// Fails with an [`Error::is_auth`] error (code 14) while the user has not authorized the
    /// token yet, so callers can poll; other failures are transport or API errors.
    pub fn get_session(&self, token: &str) -> Result<Session, Error> {
        let answer = self.call("auth.getSession", &[("token", token)], true, false)?;
        let session = answer
            .get("session")
            .ok_or_else(|| Error::parse("auth.getSession returned no session"))?;
        match (text(session.get("name")), text(session.get("key"))) {
            (Some(name), Some(key)) => Ok(Session { name, key }),
            _ => Err(Error::parse(
                "auth.getSession returned an incomplete session",
            )),
        }
    }

    /// Tells Last.fm what the user is listening to right now.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or rejects the session.
    pub fn update_now_playing(&self, session_key: &str, track: &TrackMeta) -> Result<(), Error> {
        let mut params = vec![("sk".to_owned(), session_key.to_owned())];
        push_track(&mut params, track, None);
        let borrowed: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.call("track.updateNowPlaying", &borrowed, true, true)?;
        Ok(())
    }

    /// Submits up to [`MAX_BATCH`] scrobbles in one call.
    ///
    /// # Errors
    ///
    /// Fails when `scrobbles` is empty or longer than [`MAX_BATCH`], when Last.fm cannot be
    /// reached, or when it rejects the whole batch. Individually ignored scrobbles are not
    /// errors; they are reported in [`ScrobbleOutcome::ignored`].
    pub fn scrobble(
        &self,
        session_key: &str,
        scrobbles: &[Scrobble],
    ) -> Result<ScrobbleOutcome, Error> {
        if scrobbles.is_empty() || scrobbles.len() > MAX_BATCH {
            return Err(Error::invalid(format!(
                "a scrobble batch holds 1 to {MAX_BATCH} entries, not {}",
                scrobbles.len()
            )));
        }
        let params = scrobble_params(session_key, scrobbles);
        let borrowed: Vec<(&str, &str)> = params
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let answer = self.call("track.scrobble", &borrowed, true, true)?;
        Ok(parse_scrobble_outcome(&answer, scrobbles.len()))
    }

    /// Marks a track as loved.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or rejects the session.
    pub fn love(&self, session_key: &str, artist: &str, title: &str) -> Result<(), Error> {
        let params = [("sk", session_key), ("artist", artist), ("track", title)];
        self.call("track.love", &params, true, true)?;
        Ok(())
    }

    /// Removes the loved mark from a track.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or rejects the session.
    pub fn unlove(&self, session_key: &str, artist: &str, title: &str) -> Result<(), Error> {
        let params = [("sk", session_key), ("artist", artist), ("track", title)];
        self.call("track.unlove", &params, true, true)?;
        Ok(())
    }

    /// Fetches an artist's biography, picture, tags and similar artists.
    ///
    /// `language` is an ISO 639 alpha-2 code for the biography (English when `None`).
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or does not know the artist (error 6).
    pub fn artist_info(
        &self,
        artist: &str,
        mbid: Option<&str>,
        language: Option<&str>,
    ) -> Result<ArtistDetails, Error> {
        let mut params = vec![("autocorrect", "1")];
        match mbid {
            Some(mbid) => params.push(("mbid", mbid)),
            None => params.push(("artist", artist)),
        }
        if let Some(language) = language {
            params.push(("lang", language));
        }
        let answer = self.call("artist.getInfo", &params, false, false)?;
        parse_artist(&answer)
    }

    /// Fetches an album's description, cover, tags and track list.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or does not know the album (error 6).
    pub fn album_info(
        &self,
        artist: &str,
        album: &str,
        language: Option<&str>,
    ) -> Result<AlbumDetails, Error> {
        let mut params = vec![("autocorrect", "1"), ("artist", artist), ("album", album)];
        if let Some(language) = language {
            params.push(("lang", language));
        }
        let answer = self.call("album.getInfo", &params, false, false)?;
        parse_album(&answer)
    }

    /// Lists tracks similar to a track, most similar first.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or does not know the track.
    pub fn similar_tracks(
        &self,
        artist: &str,
        title: &str,
        limit: u32,
    ) -> Result<Vec<SimilarTrack>, Error> {
        let limit = limit.to_string();
        let params = [
            ("autocorrect", "1"),
            ("artist", artist),
            ("track", title),
            ("limit", limit.as_str()),
        ];
        let answer = self.call("track.getSimilar", &params, false, false)?;
        Ok(parse_similar_tracks(&answer))
    }

    /// Lists artists similar to an artist, most similar first.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached or does not know the artist.
    pub fn similar_artists(&self, artist: &str, limit: u32) -> Result<Vec<SimilarArtist>, Error> {
        let limit = limit.to_string();
        let params = [
            ("autocorrect", "1"),
            ("artist", artist),
            ("limit", limit.as_str()),
        ];
        let answer = self.call("artist.getSimilar", &params, false, false)?;
        Ok(parse_similar_artists(&answer))
    }

    /// Fetches one page of a user's listening history, newest first.
    ///
    /// `page` starts at 1; `limit` is capped at 200 by Last.fm.
    ///
    /// # Errors
    ///
    /// Fails when Last.fm cannot be reached, the user does not exist or hides their history.
    pub fn recent_tracks(&self, user: &str, limit: u32, page: u32) -> Result<RecentTracks, Error> {
        let limit = limit.to_string();
        let page = page.to_string();
        let params = [
            ("user", user),
            ("limit", limit.as_str()),
            ("page", page.as_str()),
            ("extended", "1"),
        ];
        let answer = self.call("user.getRecentTracks", &params, false, false)?;
        Ok(parse_recent_tracks(&answer))
    }

    /// Calls an API method and returns its JSON answer, turning error documents into errors.
    fn call(
        &self,
        method: &str,
        params: &[(&str, &str)],
        signed: bool,
        post: bool,
    ) -> Result<Value, Error> {
        let mut all: Vec<(&str, &str)> = Vec::with_capacity(params.len() + 4);
        all.push(("method", method));
        all.push(("api_key", &self.credentials.api_key));
        all.extend_from_slice(params);
        let signature = signed.then(|| sign(&all, &self.credentials.api_secret));
        if let Some(signature) = &signature {
            all.push(("api_sig", signature));
        }
        all.push(("format", "json"));
        let result = if post || signed {
            self.http.post_form(&self.api_url, &all)
        } else {
            self.http.get(&self.api_url, &all, &[])
        };
        let reply = match result {
            Ok(reply) => reply,
            // Last.fm reports API errors with 4xx statuses and a JSON body; prefer that error.
            Err(error) => return Err(api_error_from_status(error)),
        };
        let answer = reply.json()?;
        if let Some(code) = answer.get("error").and_then(Value::as_i64) {
            let message = text(answer.get("message")).unwrap_or_default();
            return Err(Error::api(code, message));
        }
        Ok(answer)
    }
}

/// Re-reads an HTTP error body as a Last.fm error document when it is one.
fn api_error_from_status(error: Error) -> Error {
    let Some(body) = error.status_body() else {
        return error;
    };
    match serde_json::from_str::<Value>(body) {
        Ok(answer) => match answer.get("error").and_then(Value::as_i64) {
            Some(code) => Error::api(code, text(answer.get("message")).unwrap_or_default()),
            None => error,
        },
        Err(_) => error,
    }
}

/// Appends the parameters describing one track, with an `[index]` suffix for batches.
fn push_track(params: &mut Vec<(String, String)>, track: &TrackMeta, index: Option<usize>) {
    let key = |name: &str| match index {
        Some(i) => format!("{name}[{i}]"),
        None => name.to_owned(),
    };
    params.push((key("artist"), track.artist.clone()));
    params.push((key("track"), track.title.clone()));
    if let Some(album) = &track.album {
        params.push((key("album"), album.clone()));
    }
    if let Some(album_artist) = &track.album_artist {
        params.push((key("albumArtist"), album_artist.clone()));
    }
    if let Some(duration) = track.duration {
        params.push((key("duration"), duration.as_secs().to_string()));
    }
    if let Some(number) = track.track_number {
        params.push((key("trackNumber"), number.to_string()));
    }
    if let Some(mbid) = &track.recording_mbid {
        params.push((key("mbid"), mbid.clone()));
    }
}

/// Builds the unsigned `track.scrobble` parameters for a batch.
pub(crate) fn scrobble_params(session_key: &str, scrobbles: &[Scrobble]) -> Vec<(String, String)> {
    let mut params = vec![("sk".to_owned(), session_key.to_owned())];
    for (index, scrobble) in scrobbles.iter().enumerate() {
        push_track(&mut params, &scrobble.track, Some(index));
        params.push((
            format!("timestamp[{index}]"),
            scrobble.timestamp.to_string(),
        ));
    }
    params
}

fn parse_scrobble_outcome(answer: &Value, submitted: usize) -> ScrobbleOutcome {
    let scrobbles = answer.get("scrobbles");
    let attributes = scrobbles.and_then(|s| s.get("@attr"));
    let mut ignored: Vec<u32> = list(scrobbles.and_then(|s| s.get("scrobble")))
        .into_iter()
        .map(|item| {
            let code = item.get("ignoredMessage").and_then(|m| uint(m.get("code")));
            u32::try_from(code.unwrap_or(0)).unwrap_or(u32::MAX)
        })
        .collect();
    ignored.resize(submitted, 0);
    let accepted = attributes
        .and_then(|a| uint(a.get("accepted")))
        .map_or_else(
            || ignored.iter().filter(|c| **c == 0).count(),
            |n| usize::try_from(n).unwrap_or(usize::MAX),
        );
    ScrobbleOutcome { accepted, ignored }
}

/// Picks the largest image URL from a Last.fm `image` list, skipping placeholders.
fn best_image(value: Option<&Value>) -> Option<String> {
    list(value)
        .into_iter()
        .rev()
        .filter_map(|image| text(image.get("#text")))
        .find(|url| !url.contains(PLACEHOLDER_IMAGE))
}

/// Removes the HTML "Read more on Last.fm" link Last.fm appends to biographies.
fn clean_bio(value: Option<&Value>) -> Option<String> {
    let raw = text(value)?;
    let cut = raw
        .find("<a href=\"https://www.last.fm")
        .unwrap_or(raw.len());
    let cleaned = raw[..cut].trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn tag_names(value: Option<&Value>) -> Vec<String> {
    list(value.and_then(|tags| tags.get("tag")))
        .into_iter()
        .filter_map(|tag| text(tag.get("name")))
        .collect()
}

fn parse_artist(answer: &Value) -> Result<ArtistDetails, Error> {
    let artist = answer
        .get("artist")
        .ok_or_else(|| Error::parse("artist.getInfo returned no artist"))?;
    let bio = artist.get("bio");
    Ok(ArtistDetails {
        name: text(artist.get("name")).unwrap_or_default(),
        mbid: text(artist.get("mbid")),
        url: text(artist.get("url")),
        summary: clean_bio(bio.and_then(|b| b.get("summary"))),
        content: clean_bio(bio.and_then(|b| b.get("content"))),
        image: best_image(artist.get("image")),
        tags: tag_names(artist.get("tags")),
        similar: list(artist.get("similar").and_then(|s| s.get("artist")))
            .into_iter()
            .filter_map(|a| text(a.get("name")))
            .collect(),
        listeners: artist.get("stats").and_then(|s| uint(s.get("listeners"))),
        playcount: artist.get("stats").and_then(|s| uint(s.get("playcount"))),
    })
}

fn parse_album(answer: &Value) -> Result<AlbumDetails, Error> {
    let album = answer
        .get("album")
        .ok_or_else(|| Error::parse("album.getInfo returned no album"))?;
    let wiki = album.get("wiki");
    Ok(AlbumDetails {
        name: text(album.get("name")).unwrap_or_default(),
        artist: text(album.get("artist")).unwrap_or_default(),
        mbid: text(album.get("mbid")),
        url: text(album.get("url")),
        image: best_image(album.get("image")),
        summary: clean_bio(wiki.and_then(|w| w.get("summary"))),
        content: clean_bio(wiki.and_then(|w| w.get("content"))),
        tags: tag_names(album.get("tags")),
        tracks: list(album.get("tracks").and_then(|t| t.get("track")))
            .into_iter()
            .filter_map(|t| text(t.get("name")))
            .collect(),
    })
}

fn parse_similar_tracks(answer: &Value) -> Vec<SimilarTrack> {
    list(answer.get("similartracks").and_then(|s| s.get("track")))
        .into_iter()
        .filter_map(|track| {
            let artist = track
                .get("artist")
                .and_then(|a| text(a.get("name")).or_else(|| text(Some(a))))?;
            Some(SimilarTrack {
                artist,
                title: text(track.get("name"))?,
                mbid: text(track.get("mbid")),
                score: crate::json::float(track.get("match")).unwrap_or(0.0),
            })
        })
        .collect()
}

fn parse_similar_artists(answer: &Value) -> Vec<SimilarArtist> {
    list(answer.get("similarartists").and_then(|s| s.get("artist")))
        .into_iter()
        .filter_map(|artist| {
            Some(SimilarArtist {
                name: text(artist.get("name"))?,
                mbid: text(artist.get("mbid")),
                score: crate::json::float(artist.get("match")).unwrap_or(0.0),
            })
        })
        .collect()
}

fn parse_recent_tracks(answer: &Value) -> RecentTracks {
    let recent = answer.get("recenttracks");
    let attributes = recent.and_then(|r| r.get("@attr"));
    let tracks = list(recent.and_then(|r| r.get("track")))
        .into_iter()
        .filter_map(|track| {
            let artist = track
                .get("artist")
                .and_then(|a| text(a.get("name")).or_else(|| text(Some(a))))?;
            let now_playing = track
                .get("@attr")
                .is_some_and(|a| flag(a.get("nowplaying")));
            Some(RecentTrack {
                artist,
                title: text(track.get("name"))?,
                album: text(track.get("album")),
                mbid: text(track.get("mbid")),
                timestamp: track.get("date").and_then(|d| uint(d.get("uts"))),
                now_playing,
                loved: flag(track.get("loved")),
            })
        })
        .collect();
    let number = |key: &str| {
        attributes
            .and_then(|a| uint(a.get(key)))
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0)
    };
    RecentTracks {
        tracks,
        page: number("page"),
        total_pages: number("totalPages"),
        total: attributes.and_then(|a| uint(a.get("total"))).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::test_support::{MockServer, Reply};

    fn client(server: &MockServer) -> LastFm {
        LastFm::new(Credentials::new("key", "secret"))
            .with_endpoints(server.url("/2.0/"), server.url("/auth/"))
    }

    fn track() -> TrackMeta {
        TrackMeta {
            artist: "Nirvana".into(),
            title: "Lithium".into(),
            album: Some("Nevermind".into()),
            duration: Some(Duration::from_secs(257)),
            track_number: Some(5),
            ..TrackMeta::default()
        }
    }

    #[test]
    fn signature_matches_reference() {
        // md5("api_keyxxxxxxxxmethodauth.getSessiontokenyyyyyyilovecher"), computed
        // independently with md5sum, following the example in the authentication spec.
        let params = [
            ("method", "auth.getSession"),
            ("api_key", "xxxxxxxx"),
            ("token", "yyyyyy"),
            ("format", "json"),
        ];
        assert_eq!(
            sign(&params, "ilovecher"),
            "1333ebf6f7dec747486b6ce965cca66b"
        );
    }

    #[test]
    fn credentials_debug_hides_secret() {
        let rendered = format!("{:?}", Credentials::new("public", "very-secret"));
        assert!(rendered.contains("public"));
        assert!(!rendered.contains("very-secret"));
        let session = Session {
            name: "u".into(),
            key: "session-secret".into(),
        };
        assert!(!format!("{session:?}").contains("session-secret"));
    }

    #[test]
    fn batch_payload_is_indexed() {
        let scrobbles = [
            Scrobble {
                track: track(),
                timestamp: 100,
            },
            Scrobble {
                track: TrackMeta {
                    artist: "A".into(),
                    title: "B".into(),
                    ..TrackMeta::default()
                },
                timestamp: 200,
            },
        ];
        let params = scrobble_params("sk", &scrobbles);
        let get = |key: &str| {
            params
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("artist[0]"), Some("Nirvana"));
        assert_eq!(get("duration[0]"), Some("257"));
        assert_eq!(get("trackNumber[0]"), Some("5"));
        assert_eq!(get("timestamp[1]"), Some("200"));
        assert_eq!(get("album[1]"), None);
    }

    #[test]
    fn auth_flow() {
        let server = MockServer::start(vec![
            Reply::json(200, r#"{"token":"tok123"}"#),
            Reply::json(
                200,
                r#"{"session":{"name":"alice","key":"sk456","subscriber":0}}"#,
            ),
        ]);
        let lastfm = client(&server);
        let token = lastfm.get_token().unwrap();
        assert_eq!(token, "tok123");
        assert_eq!(
            lastfm.auth_url(&token),
            server.url("/auth/?api_key=key&token=tok123")
        );
        let session = lastfm.get_session(&token).unwrap();
        assert_eq!(
            session,
            Session {
                name: "alice".into(),
                key: "sk456".into()
            }
        );
        let requests = server.requests();
        let second = &requests[1];
        assert_eq!(second.method, "POST");
        assert_eq!(second.form("method").as_deref(), Some("auth.getSession"));
        let expected = sign(
            &[
                ("method", "auth.getSession"),
                ("api_key", "key"),
                ("token", "tok123"),
            ],
            "secret",
        );
        assert_eq!(second.form("api_sig"), Some(expected));
    }

    #[test]
    fn scrobble_reports_ignored() {
        let body = r##"{"scrobbles":{"@attr":{"accepted":1,"ignored":1},"scrobble":[
            {"ignoredMessage":{"code":"0","#text":""}},
            {"ignoredMessage":{"code":"3","#text":"Timestamp too old"}}]}}"##;
        let server = MockServer::start(vec![Reply::json(200, body)]);
        let scrobbles = [
            Scrobble {
                track: track(),
                timestamp: 1,
            },
            Scrobble {
                track: track(),
                timestamp: 2,
            },
        ];
        let outcome = client(&server).scrobble("sk", &scrobbles).unwrap();
        assert_eq!(
            outcome,
            ScrobbleOutcome {
                accepted: 1,
                ignored: vec![0, 3]
            }
        );
        assert!(client(&server).scrobble("sk", &[]).is_err());
    }

    #[test]
    fn api_errors_are_classified() {
        let server = MockServer::start(vec![
            Reply::json(403, r#"{"error":9,"message":"Invalid session key"}"#),
            Reply::json(200, r#"{"error":16,"message":"Temporarily unavailable"}"#),
        ]);
        let lastfm = client(&server);
        let error = lastfm.love("bad", "a", "b").unwrap_err();
        assert_eq!(error.api_code(), Some(9));
        assert!(error.is_auth());
        let error = lastfm.update_now_playing("sk", &track()).unwrap_err();
        assert!(error.is_retryable());
    }

    #[test]
    fn artist_info_parsing() {
        let body = r##"{"artist":{"name":"Cher","mbid":"bfcc6d75","url":"https://www.last.fm/music/Cher",
            "image":[{"#text":"https://x/2a96cbd8b46e442fc41c2b86b821562f.png","size":"small"}],
            "stats":{"listeners":"1000","playcount":"5000"},
            "similar":{"artist":[{"name":"Madonna"},{"name":"Kylie Minogue"}]},
            "tags":{"tag":{"name":"pop","url":""}},
            "bio":{"summary":"Cher is a singer. <a href=\"https://www.last.fm/music/Cher\">Read more on Last.fm</a>",
                   "content":"Long bio."}}}"##;
        let server = MockServer::start(vec![Reply::json(200, body)]);
        let artist = client(&server)
            .artist_info("Cher", None, Some("en"))
            .unwrap();
        assert_eq!(artist.name, "Cher");
        assert_eq!(artist.summary.as_deref(), Some("Cher is a singer."));
        assert_eq!(artist.image, None);
        assert_eq!(artist.tags, vec!["pop"]);
        assert_eq!(artist.similar, vec!["Madonna", "Kylie Minogue"]);
        assert_eq!(artist.listeners, Some(1000));
        let request = &server.requests()[0];
        assert_eq!(request.method, "GET");
        assert_eq!(request.form("artist").as_deref(), Some("Cher"));
        assert_eq!(request.form("api_sig"), None);
    }

    #[test]
    fn album_similar_and_recent_parsing() {
        let album = r##"{"album":{"name":"Believe","artist":"Cher","image":[{"#text":"s.png"},{"#text":"xl.png"}],
            "tracks":{"track":[{"name":"Believe"},{"name":"The Power"}]},"tags":{"tag":[]}}}"##;
        let similar = r#"{"similartracks":{"track":[{"name":"Vogue","artist":{"name":"Madonna"},"match":0.8}]}}"#;
        let artists = r#"{"similarartists":{"artist":[{"name":"Madonna","match":"0.9"}]}}"#;
        let recent = r##"{"recenttracks":{"@attr":{"page":"1","totalPages":"3","total":"42"},"track":[
            {"name":"Now","artist":{"name":"X"},"@attr":{"nowplaying":"true"}},
            {"name":"Then","artist":{"name":"Y"},"album":{"#text":"Z"},"date":{"uts":"1700000000"},"loved":"1"}]}}"##;
        let server = MockServer::start(vec![
            Reply::json(200, album),
            Reply::json(200, similar),
            Reply::json(200, artists),
            Reply::json(200, recent),
        ]);
        let lastfm = client(&server);
        let album = lastfm.album_info("Cher", "Believe", None).unwrap();
        assert_eq!(album.image.as_deref(), Some("xl.png"));
        assert_eq!(album.tracks, vec!["Believe", "The Power"]);
        let tracks = lastfm.similar_tracks("Cher", "Believe", 10).unwrap();
        assert_eq!(tracks[0].artist, "Madonna");
        assert!((tracks[0].score - 0.8).abs() < 1e-9);
        let artists = lastfm.similar_artists("Cher", 10).unwrap();
        assert_eq!(artists[0].name, "Madonna");
        let recent = lastfm.recent_tracks("alice", 50, 1).unwrap();
        assert_eq!(recent.total_pages, 3);
        assert_eq!(recent.total, 42);
        assert!(recent.tracks[0].now_playing);
        assert_eq!(recent.tracks[1].timestamp, Some(1_700_000_000));
        assert_eq!(recent.tracks[1].album.as_deref(), Some("Z"));
        assert!(recent.tracks[1].loved);
    }
}
