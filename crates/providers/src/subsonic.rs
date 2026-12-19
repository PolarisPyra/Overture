//! Subsonic and OpenSubsonic servers (Navidrome, Gonic, Airsonic, Ampache, ...).
//!
//! Authentication uses the token scheme from API 1.13: every request carries `u`, a random
//! salt `s` and `t = md5(password + salt)`. Servers that cannot verify tokens (LDAP backed
//! ones answer error 41) are retried automatically with the legacy `p=enc:<hex>` scheme, which
//! can also be forced with [`SubsonicOptions::legacy_auth`]. When only a token is configured
//! the OpenSubsonic `apiKey` parameter is used.
//!
//! Catalog sync uses `getArtists`, paged `getAlbumList2`, `getGenres`, and paged `search3`
//! with an empty query for tracks (falling back to `getAlbum` per album on servers that reject
//! empty searches). Incremental sync asks `getIndexes?ifModifiedSince` whether anything changed
//! and then walks `getAlbumList2?type=newest` until it reaches already known albums.
//!
//! OpenSubsonic extensions are detected in [`Provider::test_connection`]; synced lyrics use
//! the `songLyrics` extension (`getLyricsBySongId`) with `getLyrics` as fallback.

// Rust guideline compliant 2026-10-09

use std::path::Path;
use std::sync::RwLock;

use serde_json::Value;

use crate::credentials::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::http::{Http, build_url};
use crate::json::{b, f, i32_, list, path, s, strings, u, u32_};
use crate::model::{
    ArtistInfo, Capabilities, DownloadKind, ItemKind, LyricLine, Lyrics, PlaybackReport,
    PlaybackState, PlaylistEntry, ProviderKind, RadioStation, RemoteAlbum, RemoteArtist,
    RemoteGenre, RemotePlaylist, RemoteTrack, SearchResults, ServerInfo, StreamOptions,
    StreamSource, SyncMode, SyncPhase, SyncSummary, Transfer,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{clamp_u32, hex, md5_hex, parse_rfc3339, random_hex};

/// Subsonic API version we speak. 1.16.1 is the last official version and the baseline of
/// OpenSubsonic; servers accept clients announcing an equal or older version.
pub const API_VERSION: &str = "1.16.1";

/// Page size for `getAlbumList2` and `search3`. 500 is the maximum most servers accept.
const PAGE_SIZE: usize = 500;

/// Subsonic error code: wrong user name or password.
const ERROR_WRONG_CREDENTIALS: i64 = 40;
/// Subsonic error code: token authentication not supported for LDAP users.
const ERROR_TOKEN_UNSUPPORTED: i64 = 41;
/// Subsonic error code: user is not authorized for the given operation.
const ERROR_NOT_AUTHORIZED: i64 = 50;
/// Subsonic error code: the requested data was not found.
const ERROR_NOT_FOUND: i64 = 70;

/// Computes the Subsonic authentication token `md5(password + salt)` as lowercase hex.
///
/// # Examples
///
/// ```
/// let token = overture_providers::subsonic::auth_token("sesame", "c19b2d");
/// assert_eq!(token, "26719a1196d2a940705a59634eb18eab");
/// ```
#[must_use]
pub fn auth_token(password: &str, salt: &str) -> String {
    md5_hex(format!("{password}{salt}").as_bytes())
}

/// Encodes a password for legacy authentication (`enc:` followed by hex).
#[must_use]
pub fn legacy_password(password: &str) -> String {
    format!("enc:{}", hex(password.as_bytes()))
}

/// Subsonic specific options.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct SubsonicOptions {
    /// Always use legacy (hex password) authentication.
    pub legacy_auth: bool,
}

#[derive(Debug, Default)]
struct State {
    legacy: bool,
    open_subsonic: bool,
    extensions: Vec<String>,
}

/// A Subsonic or OpenSubsonic server account.
#[derive(Debug)]
pub struct Subsonic {
    config: ProviderConfig,
    http: Http,
    state: RwLock<State>,
}

impl Subsonic {
    /// Creates a provider; no network traffic happens until the first call.
    #[must_use]
    pub fn new(config: ProviderConfig, options: SubsonicOptions) -> Self {
        let http = Http::new(&config.http);
        Self {
            config,
            http,
            state: RwLock::new(State {
                legacy: options.legacy_auth,
                ..State::default()
            }),
        }
    }

    /// Returns `true` when the server announced OpenSubsonic support.
    #[must_use]
    pub fn is_open_subsonic(&self) -> bool {
        self.state
            .read()
            .expect("subsonic state lock poisoned")
            .open_subsonic
    }

    /// Returns `true` when the server announced the given OpenSubsonic extension.
    #[must_use]
    pub fn has_extension(&self, name: &str) -> bool {
        self.state
            .read()
            .expect("subsonic state lock poisoned")
            .extensions
            .iter()
            .any(|ext| ext == name)
    }

    fn auth_params(&self) -> Result<Vec<(String, String)>> {
        let credentials = &self.config.credentials;
        let mut params = vec![
            ("v".to_owned(), API_VERSION.to_owned()),
            ("c".to_owned(), self.config.client.name.clone()),
            ("f".to_owned(), "json".to_owned()),
        ];
        if credentials.password.is_none()
            && let Some(key) = &credentials.token
        {
            params.push(("apiKey".into(), key.expose().to_owned()));
            return Ok(params);
        }
        params.push(("u".into(), credentials.username.clone()));
        let legacy = self
            .state
            .read()
            .expect("subsonic state lock poisoned")
            .legacy;
        if legacy {
            params.push(("p".into(), legacy_password(credentials.password_str())));
        } else {
            let salt = random_hex(6)?;
            params.push(("t".into(), auth_token(credentials.password_str(), &salt)));
            params.push(("s".into(), salt));
        }
        Ok(params)
    }

    fn endpoint(&self, method: &str) -> String {
        format!("{}/rest/{method}.view", self.config.credentials.base_url())
    }

    /// Builds an authenticated URL for binary endpoints (stream, download, cover art).
    fn url(&self, method: &str, params: &[(&str, String)]) -> Result<String> {
        let mut query = self.auth_params()?;
        query.extend(params.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
        build_url(&self.endpoint(method), &query)
    }

    /// Calls a JSON endpoint and returns the `subsonic-response` object.
    fn call(&self, method: &str, params: &[(&str, String)]) -> Result<Value> {
        match self.call_once(method, params) {
            Err(ProviderError::Server { code, .. }) if code == ERROR_TOKEN_UNSUPPORTED => {
                self.state
                    .write()
                    .expect("subsonic state lock poisoned")
                    .legacy = true;
                self.call_once(method, params)
            }
            other => other,
        }
    }

    fn call_once(&self, method: &str, params: &[(&str, String)]) -> Result<Value> {
        let mut query = self.auth_params()?;
        query.extend(params.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
        let body: Value = self
            .http
            .get(&self.endpoint(method))
            .query_pairs(&query)
            .json()?;
        parse_envelope(body)
    }

    fn fetch_playlist(&self, id: &str) -> Result<RemotePlaylist> {
        let response = self.call("getPlaylist", &[("id", id.to_owned())])?;
        let value = response
            .get("playlist")
            .ok_or_else(|| ProviderError::protocol("getPlaylist without playlist"))?;
        Ok(playlist_from(value, true))
    }

    fn albums_page(&self, kind: &str, offset: usize) -> Result<Vec<Value>> {
        let response = self.call(
            "getAlbumList2",
            &[
                ("type", kind.to_owned()),
                ("size", PAGE_SIZE.to_string()),
                ("offset", offset.to_string()),
            ],
        )?;
        Ok(path(&response, &["albumList2"])
            .map(|list_value| list(list_value, "album").into_iter().cloned().collect())
            .unwrap_or_default())
    }

    fn album_tracks(&self, album_id: &str) -> Result<Vec<RemoteTrack>> {
        let response = self.call("getAlbum", &[("id", album_id.to_owned())])?;
        Ok(response
            .get("album")
            .map(|album| list(album, "song").into_iter().map(track_from).collect())
            .unwrap_or_default())
    }

    fn sync_artists(&self, emitter: &mut Emitter<'_>) -> Result<()> {
        let response = self.call("getArtists", &[])?;
        let mut artists = Vec::new();
        if let Some(root) = response.get("artists") {
            for index in list(root, "index") {
                artists.extend(list(index, "artist").into_iter().map(artist_from));
            }
        }
        let count = artists.len() as u64;
        emitter.artists(artists);
        emitter.progress(SyncPhase::Artists, count, Some(count));
        Ok(())
    }

    fn sync_full(&self, emitter: &mut Emitter<'_>, cancel: &CancelToken) -> Result<()> {
        self.sync_artists(emitter)?;
        cancel.check()?;

        let mut album_ids = Vec::new();
        let mut expected_tracks = 0_u64;
        let mut offset = 0;
        loop {
            cancel.check()?;
            let page = self.albums_page("alphabeticalByName", offset)?;
            let len = page.len();
            let albums: Vec<RemoteAlbum> = page.iter().map(album_from).collect();
            for album in &albums {
                album_ids.push(album.id.clone());
                expected_tracks += u64::from(album.track_count.unwrap_or(0));
            }
            offset += len;
            emitter.albums(albums);
            emitter.progress(SyncPhase::Albums, offset as u64, None);
            if len < PAGE_SIZE {
                break;
            }
        }

        if let Ok(response) = self.call("getGenres", &[]) {
            let genres = response
                .get("genres")
                .map(|root| list(root, "genre").into_iter().map(genre_from).collect())
                .unwrap_or_default();
            emitter.genres(genres);
        }

        self.sync_tracks(emitter, cancel, &album_ids, expected_tracks)?;
        self.sync_playlists(emitter, cancel, None)
    }

    fn sync_tracks(
        &self,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
        album_ids: &[String],
        expected: u64,
    ) -> Result<()> {
        let total = (expected > 0).then_some(expected);
        let mut offset = 0_usize;
        loop {
            cancel.check()?;
            let page = self.call(
                "search3",
                &[
                    ("query", String::new()),
                    ("artistCount", "0".into()),
                    ("albumCount", "0".into()),
                    ("songCount", PAGE_SIZE.to_string()),
                    ("songOffset", offset.to_string()),
                ],
            );
            let songs: Vec<RemoteTrack> = match page {
                Ok(response) => response
                    .get("searchResult3")
                    .map(|root| list(root, "song").into_iter().map(track_from).collect())
                    .unwrap_or_default(),
                Err(ProviderError::Server { .. }) if offset == 0 => Vec::new(),
                Err(error) => return Err(error),
            };
            if offset == 0 && songs.is_empty() && !album_ids.is_empty() {
                // Servers that reject empty search queries: walk albums instead.
                return self.sync_tracks_by_album(emitter, cancel, album_ids, total);
            }
            let len = songs.len();
            offset += len;
            emitter.tracks(songs);
            emitter.progress(SyncPhase::Tracks, offset as u64, total);
            if len < PAGE_SIZE {
                return Ok(());
            }
        }
    }

    fn sync_tracks_by_album(
        &self,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
        album_ids: &[String],
        total: Option<u64>,
    ) -> Result<()> {
        let mut done = 0_u64;
        for album_id in album_ids {
            cancel.check()?;
            let tracks = self.album_tracks(album_id)?;
            done += tracks.len() as u64;
            emitter.tracks(tracks);
            emitter.progress(SyncPhase::Tracks, done, total);
        }
        Ok(())
    }

    fn sync_playlists(
        &self,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
        changed_since: Option<i64>,
    ) -> Result<()> {
        let response = self.call("getPlaylists", &[])?;
        let summaries: Vec<RemotePlaylist> = response
            .get("playlists")
            .map(|root| {
                list(root, "playlist")
                    .into_iter()
                    .map(|p| playlist_from(p, false))
                    .collect()
            })
            .unwrap_or_default();
        let total = summaries.len() as u64;
        let mut playlists = Vec::with_capacity(summaries.len());
        for (index, summary) in summaries.into_iter().enumerate() {
            cancel.check()?;
            let unchanged = changed_since
                .is_some_and(|since| summary.modified.is_some_and(|modified| modified <= since));
            if unchanged {
                continue;
            }
            playlists.push(self.fetch_playlist(&summary.id)?);
            emitter.progress(SyncPhase::Playlists, index as u64 + 1, Some(total));
        }
        emitter.playlists(playlists);
        Ok(())
    }

    fn sync_incremental(
        &self,
        since: i64,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let indexes = self.call(
            "getIndexes",
            &[("ifModifiedSince", (since * 1000).to_string())],
        )?;
        let last_modified = path(&indexes, &["indexes"])
            .and_then(|root| u(root, "lastModified"))
            .map(|ms| i64::try_from(ms / 1000).unwrap_or(i64::MAX));
        let library_changed = last_modified.is_none_or(|modified| modified > since);
        if library_changed {
            self.sync_artists(emitter)?;
            let mut offset = 0;
            'pages: loop {
                cancel.check()?;
                let page = self.albums_page("newest", offset)?;
                let len = page.len();
                for value in &page {
                    let album = album_from(value);
                    if album.created.is_some_and(|created| created <= since) {
                        break 'pages;
                    }
                    let tracks = self.album_tracks(&album.id)?;
                    emitter.albums(vec![album]);
                    emitter.tracks(tracks);
                }
                offset += len;
                emitter.progress(SyncPhase::Albums, offset as u64, None);
                if len < PAGE_SIZE {
                    break;
                }
            }
        }
        self.sync_playlists(emitter, cancel, Some(since))
    }

    fn stream_url(&self, track_id: &str, options: &StreamOptions) -> Result<StreamSource> {
        let mut params = vec![("id", track_id.to_owned())];
        if let Some(bitrate) = options.max_bitrate_kbps {
            params.push(("maxBitRate", bitrate.to_string()));
        }
        if let Some(format) = &options.format {
            params.push(("format", format.clone()));
        } else if options.max_bitrate_kbps.is_none() {
            // Explicitly ask for the original; some servers apply per-player transcoding
            // defaults otherwise.
            params.push(("format", "raw".into()));
        }
        if let Some(offset) = options.start_offset_ms {
            params.push(("timeOffset", (offset / 1000).to_string()));
        }
        if options.wants_transcode() {
            params.push(("estimateContentLength", "true".into()));
        }
        Ok(StreamSource {
            url: self.url("stream", &params)?,
            headers: Vec::new(),
            transcoded: options.wants_transcode(),
            format: options.format.clone(),
        })
    }

    fn lyrics_by_id(&self, track_id: &str) -> Result<Option<Lyrics>> {
        let response = self.call("getLyricsBySongId", &[("id", track_id.to_owned())])?;
        let candidates = path(&response, &["lyricsList"])
            .map(|root| list(root, "structuredLyrics"))
            .unwrap_or_default();
        let best = candidates
            .iter()
            .find(|candidate| b(candidate, "synced") == Some(true))
            .or_else(|| candidates.first());
        Ok(best
            .map(|value| structured_lyrics(value))
            .filter(|lyrics| !lyrics.is_empty()))
    }
}

/// Unwraps `subsonic-response` and maps failures to errors.
fn parse_envelope(body: Value) -> Result<Value> {
    let Some(response) = body.get("subsonic-response").cloned() else {
        return Err(ProviderError::protocol("missing subsonic-response"));
    };
    if s(&response, "status").as_deref() == Some("ok") {
        return Ok(response);
    }
    let error = response.get("error").cloned().unwrap_or(Value::Null);
    let code = crate::json::i(&error, "code").unwrap_or(0);
    let message = s(&error, "message").unwrap_or_else(|| "request failed".into());
    Err(match code {
        ERROR_WRONG_CREDENTIALS | ERROR_NOT_AUTHORIZED => ProviderError::Auth(message),
        ERROR_NOT_FOUND => ProviderError::NotFound(message),
        _ => ProviderError::Server { code, message },
    })
}

fn time(value: &Value, key: &str) -> Option<i64> {
    s(value, key).as_deref().and_then(parse_rfc3339)
}

fn rating(value: &Value) -> Option<u8> {
    u(value, "userRating")
        .and_then(|r| u8::try_from(r).ok())
        .filter(|r| (1..=5).contains(r))
}

fn genres_of(value: &Value) -> Vec<String> {
    let genres = strings(value, "genres");
    if genres.is_empty() {
        s(value, "genre").into_iter().collect()
    } else {
        genres
    }
}

fn track_from(value: &Value) -> RemoteTrack {
    let artists: Vec<String> = list(value, "artists")
        .into_iter()
        .filter_map(|a| s(a, "name"))
        .collect();
    let album_artist = s(value, "displayAlbumArtist").or_else(|| {
        list(value, "albumArtists")
            .first()
            .and_then(|a| s(a, "name"))
    });
    let album_artist_id = list(value, "albumArtists").first().and_then(|a| s(a, "id"));
    RemoteTrack {
        id: s(value, "id").unwrap_or_default(),
        title: s(value, "title").unwrap_or_default(),
        artist: s(value, "displayArtist").or_else(|| s(value, "artist")),
        artist_id: s(value, "artistId"),
        artists,
        album: s(value, "album"),
        album_id: s(value, "albumId").or_else(|| s(value, "parent")),
        album_artist,
        album_artist_id,
        genres: genres_of(value),
        year: i32_(value, "year").filter(|y| *y > 0),
        track_number: u32_(value, "track").filter(|n| *n > 0),
        disc_number: u32_(value, "discNumber").filter(|n| *n > 0),
        duration_ms: u(value, "duration").map(|secs| secs * 1000),
        bitrate_kbps: u32_(value, "bitRate").filter(|n| *n > 0),
        sample_rate: u32_(value, "samplingRate").filter(|n| *n > 0),
        bit_depth: u32_(value, "bitDepth").filter(|n| *n > 0),
        channels: u32_(value, "channelCount").filter(|n| *n > 0),
        format: s(value, "suffix").map(|suffix| suffix.to_ascii_lowercase()),
        content_type: s(value, "contentType"),
        size: u(value, "size"),
        path: s(value, "path"),
        cover_id: s(value, "coverArt"),
        rating: rating(value),
        favorite: s(value, "starred").is_some(),
        play_count: u32_(value, "playCount"),
        last_played: time(value, "played"),
        has_lyrics: None,
        lyrics_file: None,
        musicbrainz_id: s(value, "musicBrainzId"),
        bpm: u32_(value, "bpm").filter(|n| *n > 0),
        comment: s(value, "comment"),
        replay_gain_track_db: value
            .get("replayGain")
            .and_then(|g| f(g, "trackGain"))
            .map(|g| g as f32),
        replay_gain_album_db: value
            .get("replayGain")
            .and_then(|g| f(g, "albumGain"))
            .map(|g| g as f32),
        created: time(value, "created"),
        modified: None,
    }
}

fn album_from(value: &Value) -> RemoteAlbum {
    RemoteAlbum {
        id: s(value, "id").unwrap_or_default(),
        name: s(value, "name")
            .or_else(|| s(value, "album"))
            .or_else(|| s(value, "title"))
            .unwrap_or_default(),
        artist: s(value, "displayArtist").or_else(|| s(value, "artist")),
        artist_id: s(value, "artistId"),
        year: i32_(value, "year").filter(|y| *y > 0),
        genres: genres_of(value),
        track_count: u32_(value, "songCount"),
        duration_ms: u(value, "duration").map(|secs| secs * 1000),
        cover_id: s(value, "coverArt"),
        favorite: s(value, "starred").is_some(),
        rating: rating(value),
        play_count: u32_(value, "playCount"),
        musicbrainz_id: s(value, "musicBrainzId"),
        created: time(value, "created"),
        modified: None,
    }
}

fn artist_from(value: &Value) -> RemoteArtist {
    RemoteArtist {
        id: s(value, "id").unwrap_or_default(),
        name: s(value, "name").unwrap_or_default(),
        sort_name: s(value, "sortName"),
        album_count: u32_(value, "albumCount"),
        cover_id: s(value, "coverArt"),
        favorite: s(value, "starred").is_some(),
        rating: rating(value),
        musicbrainz_id: s(value, "musicBrainzId"),
        modified: None,
    }
}

fn genre_from(value: &Value) -> RemoteGenre {
    RemoteGenre {
        id: None,
        name: s(value, "value")
            .or_else(|| s(value, "name"))
            .unwrap_or_default(),
        track_count: u32_(value, "songCount"),
        album_count: u32_(value, "albumCount"),
    }
}

fn playlist_from(value: &Value, with_entries: bool) -> RemotePlaylist {
    let entries = if with_entries {
        list(value, "entry")
            .into_iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                Some(PlaylistEntry {
                    entry_id: index.to_string(),
                    track_id: s(entry, "id")?,
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    RemotePlaylist {
        id: s(value, "id").unwrap_or_default(),
        name: s(value, "name").unwrap_or_default(),
        comment: s(value, "comment"),
        owner: s(value, "owner"),
        public: b(value, "public").unwrap_or(false),
        editable: b(value, "readonly") != Some(true),
        track_count: u32_(value, "songCount"),
        duration_ms: u(value, "duration").map(|secs| secs * 1000),
        cover_id: s(value, "coverArt"),
        created: time(value, "created"),
        modified: time(value, "changed"),
        entries,
    }
}

fn structured_lyrics(value: &Value) -> Lyrics {
    let synced = b(value, "synced").unwrap_or(false);
    let offset = crate::json::i(value, "offset").unwrap_or(0);
    let lines = list(value, "line")
        .into_iter()
        .map(|line| LyricLine {
            start_ms: if synced {
                u(line, "start").map(|start| start.saturating_add_signed(offset))
            } else {
                None
            },
            text: s(line, "value").unwrap_or_default(),
        })
        .collect();
    Lyrics {
        synced,
        lines,
        language: s(value, "lang").filter(|lang| lang != "xxx" && lang != "und"),
    }
}

fn kind_param(kind: ItemKind) -> Result<&'static str> {
    match kind {
        ItemKind::Track => Ok("id"),
        ItemKind::Album => Ok("albumId"),
        ItemKind::Artist => Ok("artistId"),
        ItemKind::Playlist => Err(ProviderError::unsupported(
            ProviderKind::Subsonic,
            "starring playlists",
        )),
    }
}

impl Provider for Subsonic {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Subsonic
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            server_metadata: true,
            incremental_sync: true,
            http_stream: true,
            transcoding: true,
            favorites: true,
            ratings: true,
            playback_reports: true,
            playlists: true,
            playlist_editing: true,
            search: true,
            lyrics: true,
            radio: true,
            artist_info: true,
            similar_tracks: true,
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let response = self.call("ping", &[])?;
        let open = b(&response, "openSubsonic").unwrap_or(false);
        let extensions: Vec<String> = if open {
            self.call("getOpenSubsonicExtensions", &[])
                .map(|ext| {
                    list(&ext, "openSubsonicExtensions")
                        .into_iter()
                        .filter_map(|item| s(item, "name"))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        {
            let mut state = self.state.write().expect("subsonic state lock poisoned");
            state.open_subsonic = open;
            state.extensions.clone_from(&extensions);
        }
        Ok(ServerInfo {
            name: s(&response, "type").unwrap_or_else(|| "Subsonic".into()),
            version: s(&response, "serverVersion").or_else(|| s(&response, "version")),
            server_id: None,
            user_id: Some(self.config.credentials.username.clone()).filter(|u| !u.is_empty()),
            extensions,
        })
    }

    fn sync(
        &self,
        mode: SyncMode,
        sink: &mut dyn FnMut(crate::model::SyncEvent),
        cancel: &CancelToken,
    ) -> Result<SyncSummary> {
        let mut emitter = Emitter::new(sink);
        match mode {
            SyncMode::Full => {
                self.sync_full(&mut emitter, cancel)?;
                Ok(emitter.finish(true))
            }
            SyncMode::Since(since) => {
                self.sync_incremental(since, &mut emitter, cancel)?;
                Ok(emitter.finish(false))
            }
        }
    }

    fn stream(&self, track_id: &str, options: &StreamOptions) -> Result<StreamSource> {
        self.stream_url(track_id, options)
    }

    fn open_stream(
        &self,
        track_id: &str,
        options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        let source = self.stream_url(track_id, options)?;
        Ok(Box::new(RangeReader::with_http(self.http.clone(), source)?))
    }

    fn download(
        &self,
        track_id: &str,
        kind: &DownloadKind,
        dest: &Path,
        progress: &mut dyn FnMut(Transfer),
        cancel: &CancelToken,
    ) -> Result<u64> {
        let source = match kind {
            DownloadKind::Original => StreamSource {
                url: self.url("download", &[("id", track_id.to_owned())])?,
                ..StreamSource::default()
            },
            DownloadKind::Transcoded(options) => self.stream_url(track_id, options)?,
        };
        self.http.download(&source, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, size: Option<u32>) -> Result<StreamSource> {
        let mut params = vec![("id", cover_id.to_owned())];
        if let Some(size) = size {
            params.push(("size", size.to_string()));
        }
        Ok(StreamSource {
            url: self.url("getCoverArt", &params)?,
            ..StreamSource::default()
        })
    }

    fn cover_art_bytes(&self, cover_id: &str, size: Option<u32>) -> Result<Vec<u8>> {
        let source = self.cover_art(cover_id, size)?;
        let response = self.http.get(&source.url).send()?;
        // Subsonic reports errors as JSON with HTTP 200 even on binary endpoints.
        let is_json = response
            .header("content-type")
            .is_some_and(|ct| ct.contains("json"));
        let bytes = response.bytes()?;
        if is_json {
            parse_envelope(serde_json::from_slice(&bytes)?)?;
            return Err(ProviderError::NotFound(format!("cover {cover_id}")));
        }
        Ok(bytes)
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        if self.has_extension("songLyrics") {
            match self.lyrics_by_id(&track.id) {
                Ok(Some(lyrics)) => return Ok(Some(lyrics)),
                Ok(None) | Err(ProviderError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let mut params = vec![("title", track.title.clone())];
        if let Some(artist) = &track.artist {
            params.push(("artist", artist.clone()));
        }
        let response = match self.call("getLyrics", &params) {
            Err(ProviderError::NotFound(_)) => return Ok(None),
            other => other?,
        };
        Ok(response
            .get("lyrics")
            .and_then(|lyrics| s(lyrics, "value"))
            .map(|text| crate::lyrics::parse_lrc(&text))
            .filter(|lyrics| !lyrics.is_empty()))
    }

    fn set_favorite(&self, kind: ItemKind, id: &str, favorite: bool) -> Result<()> {
        let method = if favorite { "star" } else { "unstar" };
        self.call(method, &[(kind_param(kind)?, id.to_owned())])
            .map(drop)
    }

    fn set_rating(&self, kind: ItemKind, id: &str, rating: Option<u8>) -> Result<()> {
        if kind == ItemKind::Playlist {
            return Err(ProviderError::unsupported(
                ProviderKind::Subsonic,
                "rating playlists",
            ));
        }
        let value = rating.map_or(0, |stars| stars.clamp(1, 5));
        self.call(
            "setRating",
            &[("id", id.to_owned()), ("rating", value.to_string())],
        )
        .map(drop)
    }

    fn report_playback(&self, report: &PlaybackReport) -> Result<()> {
        let submission = match report.state {
            PlaybackState::Started => false,
            PlaybackState::Completed => true,
            // The Subsonic API only knows "now playing" and "played"; other states carry no
            // information the server can store.
            PlaybackState::Progress | PlaybackState::Paused | PlaybackState::Stopped => {
                return Ok(());
            }
        };
        self.call(
            "scrobble",
            &[
                ("id", report.track_id.clone()),
                ("time", (report.timestamp * 1000).to_string()),
                ("submission", submission.to_string()),
            ],
        )
        .map(drop)
    }

    fn playlist(&self, id: &str) -> Result<RemotePlaylist> {
        self.fetch_playlist(id)
    }

    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<RemotePlaylist> {
        let mut params = vec![("name", name.to_owned())];
        params.extend(track_ids.iter().map(|id| ("songId", id.clone())));
        let response = self.call("createPlaylist", &params)?;
        if let Some(playlist) = response.get("playlist") {
            return Ok(playlist_from(playlist, true));
        }
        // Servers older than API 1.14 return an empty body: find the playlist by name.
        let playlists = self.call("getPlaylists", &[])?;
        let created = playlists
            .get("playlists")
            .map(|root| list(root, "playlist"))
            .unwrap_or_default()
            .into_iter()
            .map(|p| playlist_from(p, false))
            .filter(|p| p.name == name)
            .max_by_key(|p| p.created.unwrap_or(0))
            .ok_or_else(|| ProviderError::protocol("created playlist not found"))?;
        self.fetch_playlist(&created.id)
    }

    fn rename_playlist(&self, id: &str, name: &str) -> Result<()> {
        self.call(
            "updatePlaylist",
            &[("playlistId", id.to_owned()), ("name", name.to_owned())],
        )
        .map(drop)
    }

    fn add_to_playlist(&self, id: &str, track_ids: &[String]) -> Result<()> {
        let mut params = vec![("playlistId", id.to_owned())];
        params.extend(track_ids.iter().map(|track| ("songIdToAdd", track.clone())));
        self.call("updatePlaylist", &params).map(drop)
    }

    fn remove_from_playlist(&self, id: &str, positions: &[usize]) -> Result<()> {
        let mut params = vec![("playlistId", id.to_owned())];
        params.extend(
            positions
                .iter()
                .map(|index| ("songIndexToRemove", index.to_string())),
        );
        self.call("updatePlaylist", &params).map(drop)
    }

    fn delete_playlist(&self, id: &str) -> Result<()> {
        self.call("deletePlaylist", &[("id", id.to_owned())])
            .map(drop)
    }

    fn search(&self, query: &str, limit: usize) -> Result<SearchResults> {
        let count = limit.to_string();
        let response = self.call(
            "search3",
            &[
                ("query", query.to_owned()),
                ("artistCount", count.clone()),
                ("albumCount", count.clone()),
                ("songCount", count),
            ],
        )?;
        let root = response
            .get("searchResult3")
            .cloned()
            .unwrap_or(Value::Null);
        Ok(SearchResults {
            artists: list(&root, "artist").into_iter().map(artist_from).collect(),
            albums: list(&root, "album").into_iter().map(album_from).collect(),
            tracks: list(&root, "song").into_iter().map(track_from).collect(),
        })
    }

    fn radio_stations(&self) -> Result<Vec<RadioStation>> {
        let response = self.call("getInternetRadioStations", &[])?;
        Ok(response
            .get("internetRadioStations")
            .map(|root| list(root, "internetRadioStation"))
            .unwrap_or_default()
            .into_iter()
            .map(|station| RadioStation {
                id: s(station, "id").unwrap_or_default(),
                name: s(station, "name").unwrap_or_default(),
                stream_url: s(station, "streamUrl").unwrap_or_default(),
                homepage_url: s(station, "homePageUrl").or_else(|| s(station, "homepageUrl")),
            })
            .collect())
    }

    fn artist_info(&self, artist_id: &str) -> Result<ArtistInfo> {
        let response = self.call(
            "getArtistInfo2",
            &[("id", artist_id.to_owned()), ("count", "20".into())],
        )?;
        let info = response.get("artistInfo2").cloned().unwrap_or(Value::Null);
        Ok(ArtistInfo {
            biography: s(&info, "biography"),
            image_url: s(&info, "largeImageUrl")
                .or_else(|| s(&info, "mediumImageUrl"))
                .or_else(|| s(&info, "smallImageUrl")),
            musicbrainz_id: s(&info, "musicBrainzId"),
            lastfm_url: s(&info, "lastFmUrl"),
            similar: list(&info, "similarArtist")
                .into_iter()
                .map(artist_from)
                .collect(),
        })
    }

    fn similar_tracks(&self, kind: ItemKind, id: &str, limit: usize) -> Result<Vec<RemoteTrack>> {
        let count = clamp_u32(limit as u64).to_string();
        let (method, key) = match kind {
            ItemKind::Artist => ("getSimilarSongs2", "similarSongs2"),
            ItemKind::Track | ItemKind::Album => ("getSimilarSongs", "similarSongs"),
            ItemKind::Playlist => {
                return Err(ProviderError::unsupported(
                    ProviderKind::Subsonic,
                    "playlist radio",
                ));
            }
        };
        let response = self.call(method, &[("id", id.to_owned()), ("count", count)])?;
        Ok(response
            .get(key)
            .map(|root| list(root, "song").into_iter().map(track_from).collect())
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn token_matches_reference() {
        // Reference values from the Subsonic API documentation.
        assert_eq!(
            auth_token("sesame", "c19b2d"),
            "26719a1196d2a940705a59634eb18eab"
        );
        assert_eq!(legacy_password("sesame"), "enc:736573616d65");
    }

    #[test]
    fn envelope_errors() {
        let failed = json!({"subsonic-response": {"status": "failed", "error": {"code": 40, "message": "Wrong username or password"}}});
        assert!(parse_envelope(failed).unwrap_err().is_auth());
        let not_found = json!({"subsonic-response": {"status": "failed", "error": {"code": 70, "message": "x"}}});
        assert!(matches!(
            parse_envelope(not_found),
            Err(ProviderError::NotFound(_))
        ));
        let other = json!({"subsonic-response": {"status": "failed", "error": {"code": 41, "message": "x"}}});
        assert!(matches!(
            parse_envelope(other),
            Err(ProviderError::Server { code: 41, .. })
        ));
        assert!(parse_envelope(json!({})).is_err());
    }

    #[test]
    fn parses_opensubsonic_song() {
        let song = json!({
            "id": "s1", "parent": "al1", "title": "Song", "album": "Album", "artist": "A & B",
            "track": 3, "year": 2001, "genre": "Rock", "coverArt": "al-1", "size": 1234,
            "contentType": "audio/flac", "suffix": "FLAC", "duration": 200, "bitRate": 900,
            "path": "A/Album/03.flac", "playCount": 4, "discNumber": 1,
            "created": "2024-02-29T12:34:56.000Z", "albumId": "al1", "artistId": "ar1",
            "starred": "2024-03-01T00:00:00Z", "userRating": 4, "bpm": 120,
            "musicBrainzId": "mbid", "genres": [{"name": "Rock"}, {"name": "Indie"}],
            "artists": [{"id": "ar1", "name": "A"}, {"id": "ar2", "name": "B"}],
            "albumArtists": [{"id": "ar1", "name": "A"}], "displayArtist": "A & B",
            "replayGain": {"trackGain": -6.5, "albumGain": -7.0},
            "samplingRate": 44100, "bitDepth": 16, "channelCount": 2
        });
        let track = track_from(&song);
        assert_eq!(track.id, "s1");
        assert_eq!(track.format.as_deref(), Some("flac"));
        assert_eq!(track.duration_ms, Some(200_000));
        assert_eq!(track.genres, vec!["Rock", "Indie"]);
        assert_eq!(track.artists, vec!["A", "B"]);
        assert_eq!(track.album_artist.as_deref(), Some("A"));
        assert!(track.favorite);
        assert_eq!(track.rating, Some(4));
        assert_eq!(track.created, Some(1_709_210_096));
        assert_eq!(track.replay_gain_track_db, Some(-6.5));
        assert_eq!(track.sample_rate, Some(44_100));
    }

    #[test]
    fn parses_legacy_song_with_numeric_ids() {
        let song = json!({"id": 17, "title": "T", "parent": 3, "genre": "Jazz", "track": 0});
        let track = track_from(&song);
        assert_eq!(track.id, "17");
        assert_eq!(track.album_id.as_deref(), Some("3"));
        assert_eq!(track.genres, vec!["Jazz"]);
        assert_eq!(track.track_number, None);
        assert!(!track.favorite);
    }

    #[test]
    fn parses_structured_lyrics() {
        let value = json!({"lang": "eng", "synced": true, "offset": -100,
            "line": [{"start": 1000, "value": "a"}, {"start": 2500, "value": "b"}]});
        let lyrics = structured_lyrics(&value);
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines[0].start_ms, Some(900));
        assert_eq!(lyrics.language.as_deref(), Some("eng"));
    }

    #[test]
    fn parses_playlist_entries() {
        let value = json!({"id": "p1", "name": "Mix", "songCount": 2, "public": true,
            "changed": "2024-02-29T12:34:56Z", "entry": [{"id": "a"}, {"id": "b"}]});
        let playlist = playlist_from(&value, true);
        assert_eq!(playlist.entries.len(), 2);
        assert_eq!(playlist.entries[1].entry_id, "1");
        assert_eq!(playlist.entries[1].track_id, "b");
        assert!(playlist.public);
        assert!(playlist.editable);
        assert_eq!(playlist.modified, Some(1_709_210_096));
    }
}
