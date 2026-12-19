//! Plex Media Server.
//!
//! A Plex account token is required. Obtain one interactively with [`PinLogin`] (the user
//! approves the PIN on plex.tv in a browser), or with [`sign_in`] from a user name and
//! password, then list the account's servers with [`servers`] and store the server's
//! connection URL and `access_token` as the provider credentials
//! ([`crate::Credentials::with_token`]).
//!
//! Every request carries the `X-Plex-*` client headers. The catalog is read from the music
//! (`artist` type) library sections, paged with `X-Plex-Container-Start/Size`. Original files
//! stream from their part keys; transcoding uses the universal music transcoder.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::path::Path;
use std::sync::RwLock;

use serde_json::Value;

use crate::credentials::{ClientInfo, HttpConfig, ProviderConfig, Secret};
use crate::error::{ProviderError, Result};
use crate::http::{Http, Request, build_url};
use crate::json::{b, i, i32_, list, path, s, u, u32_};
use crate::lyrics::parse_lrc;
use crate::model::{
    ArtistInfo, Capabilities, DownloadKind, ItemKind, Lyrics, PlaybackReport, PlaybackState,
    PlaylistEntry, ProviderKind, RemoteAlbum, RemoteArtist, RemoteGenre, RemotePlaylist,
    RemoteTrack, SearchResults, ServerInfo, StreamOptions, StreamSource, SyncEvent, SyncMode,
    SyncPhase, SyncSummary, Transfer, stars_from_scale,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{encode_segment, has_more_pages, random_hex};

/// plex.tv API root.
const PLEX_TV: &str = "https://plex.tv";

/// Items per page when listing sections.
const PAGE_SIZE: usize = 500;

/// Plex metadata type numbers.
const TYPE_ARTIST: u8 = 8;
const TYPE_ALBUM: u8 = 9;
const TYPE_TRACK: u8 = 10;

/// Library identifier used by rating and scrobble endpoints.
const LIBRARY_IDENTIFIER: &str = "com.plexapp.plugins.library";

fn client_headers(client: &ClientInfo) -> Vec<(String, String)> {
    vec![
        ("Accept".into(), "application/json".into()),
        ("X-Plex-Client-Identifier".into(), client.device_id.clone()),
        ("X-Plex-Product".into(), client.name.clone()),
        ("X-Plex-Version".into(), client.version.clone()),
        ("X-Plex-Device-Name".into(), client.device_name.clone()),
        ("X-Plex-Platform".into(), std::env::consts::OS.into()),
        ("X-Plex-Device".into(), "Desktop".into()),
        ("X-Plex-Provides".into(), "player".into()),
    ]
}

/// An interactive plex.tv PIN login.
///
/// Call [`PinLogin::start`], open [`PinLogin::auth_url`] in the user's browser, then call
/// [`PinLogin::poll`] every second or two until it returns a token or the PIN expires.
#[derive(Debug)]
pub struct PinLogin {
    http: Http,
    client: ClientInfo,
    id: u64,
    code: String,
    base: String,
}

impl PinLogin {
    /// Requests a new PIN from plex.tv.
    ///
    /// # Errors
    ///
    /// Network or protocol errors.
    pub fn start(client: &ClientInfo, http: &HttpConfig) -> Result<Self> {
        Self::start_at(PLEX_TV, client, http)
    }

    /// Like [`PinLogin::start`] against another plex.tv compatible root (used by tests).
    ///
    /// # Errors
    ///
    /// Network or protocol errors.
    pub fn start_at(base: &str, client: &ClientInfo, http: &HttpConfig) -> Result<Self> {
        let http = Http::new(http);
        let response: Value = http
            .post(&format!("{base}/api/v2/pins"))
            .headers(&client_headers(client))
            .query("strong", "true")
            .json()?;
        Ok(Self {
            id: u(&response, "id").ok_or_else(|| ProviderError::protocol("PIN without id"))?,
            code: s(&response, "code")
                .ok_or_else(|| ProviderError::protocol("PIN without code"))?,
            http,
            client: client.clone(),
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// Returns the PIN code.
    #[must_use]
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Returns the URL the user opens to approve the login.
    #[must_use]
    pub fn auth_url(&self) -> String {
        let query = [
            ("clientID".to_owned(), self.client.device_id.clone()),
            ("code".to_owned(), self.code.clone()),
            (
                "context[device][product]".to_owned(),
                self.client.name.clone(),
            ),
        ];
        let encoded = build_url("https://x/", &query).unwrap_or_default();
        let params = encoded.split_once('?').map_or("", |(_, query)| query);
        format!("https://app.plex.tv/auth#?{params}")
    }

    /// Checks whether the user approved the PIN; returns the account token when they did.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NotFound`] once the PIN expired, otherwise network errors.
    pub fn poll(&self) -> Result<Option<Secret>> {
        let response: Value = self
            .http
            .get(&format!("{}/api/v2/pins/{}", self.base, self.id))
            .headers(&client_headers(&self.client))
            .json()?;
        Ok(s(&response, "authToken")
            .filter(|token| !token.is_empty())
            .map(Secret::new))
    }
}

/// Signs in to plex.tv with a user name (or email) and password; returns the account token.
///
/// # Errors
///
/// [`ProviderError::Auth`] for wrong credentials (or accounts with two-factor auth, which
/// must use [`PinLogin`]).
pub fn sign_in(
    username: &str,
    password: &Secret,
    client: &ClientInfo,
    http: &HttpConfig,
) -> Result<Secret> {
    let http = Http::new(http);
    let basic = base64_basic(username, password.expose());
    let response: Value = http
        .post(&format!("{PLEX_TV}/users/sign_in.json"))
        .headers(&client_headers(client))
        .header("Authorization", basic)
        .json()?;
    path(&response, &["user"])
        .and_then(|user| s(user, "authToken"))
        .map(Secret::new)
        .ok_or_else(|| ProviderError::protocol("sign in without token"))
}

fn base64_basic(user: &str, password: &str) -> String {
    use base64::Engine as _;
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

/// A Plex Media Server the account can access.
#[derive(Clone, PartialEq, Eq)]
pub struct PlexServer {
    /// Server name.
    pub name: String,
    /// Server machine identifier.
    pub machine_id: String,
    /// Token to use with this server (differs from the account token for shared servers).
    pub access_token: Secret,
    /// Connection URLs, local ones first.
    pub connections: Vec<String>,
    /// Whether the account owns the server.
    pub owned: bool,
}

impl fmt::Debug for PlexServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlexServer")
            .field("name", &self.name)
            .field("machine_id", &self.machine_id)
            .field("access_token", &self.access_token)
            .field("connections", &self.connections)
            .field("owned", &self.owned)
            .finish()
    }
}

/// Lists the media servers available to a plex.tv account.
///
/// # Errors
///
/// Network or authentication errors.
pub fn servers(
    account_token: &Secret,
    client: &ClientInfo,
    http: &HttpConfig,
) -> Result<Vec<PlexServer>> {
    let http = Http::new(http);
    let response: Value = http
        .get(&format!("{PLEX_TV}/api/v2/resources"))
        .headers(&client_headers(client))
        .header("X-Plex-Token", account_token.expose())
        .query("includeHttps", "1")
        .query("includeRelay", "1")
        .json()?;
    Ok(parse_resources(&response))
}

fn parse_resources(response: &Value) -> Vec<PlexServer> {
    let items: &[Value] = response.as_array().map_or(&[], Vec::as_slice);
    items
        .iter()
        .filter(|item| s(item, "provides").is_some_and(|p| p.split(',').any(|p| p == "server")))
        .map(|item| {
            let mut connections: Vec<(bool, String)> = list(item, "connections")
                .into_iter()
                .filter_map(|c| Some((!b(c, "local").unwrap_or(false), s(c, "uri")?)))
                .collect();
            connections.sort_by_key(|(remote, _)| *remote);
            PlexServer {
                name: s(item, "name").unwrap_or_default(),
                machine_id: s(item, "clientIdentifier").unwrap_or_default(),
                access_token: Secret::new(s(item, "accessToken").unwrap_or_default()),
                connections: connections.into_iter().map(|(_, uri)| uri).collect(),
                owned: b(item, "owned").unwrap_or(false),
            }
        })
        .collect()
}

/// A Plex Media Server account.
#[derive(Debug)]
pub struct Plex {
    config: ProviderConfig,
    http: Http,
    machine_id: RwLock<Option<String>>,
    session_id: String,
}

impl Plex {
    /// Creates a provider for one server; the credentials must carry the server token.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Auth`] when no token is configured.
    pub fn new(config: ProviderConfig) -> Result<Self> {
        if config
            .credentials
            .token
            .as_ref()
            .is_none_or(Secret::is_empty)
        {
            return Err(ProviderError::Auth(
                "Plex needs a server token (see plex::PinLogin)".into(),
            ));
        }
        Ok(Self {
            http: Http::new(&config.http),
            config,
            machine_id: RwLock::new(None),
            session_id: random_hex(8)?,
        })
    }

    fn token(&self) -> &str {
        self.config
            .credentials
            .token
            .as_ref()
            .map_or("", Secret::expose)
    }

    fn base(&self) -> &str {
        self.config.credentials.base_url()
    }

    fn headers(&self) -> Vec<(String, String)> {
        let mut headers = client_headers(&self.config.client);
        headers.push(("X-Plex-Token".into(), self.token().to_owned()));
        headers
    }

    fn request(&self, method: &str, endpoint: &str) -> Request<'_> {
        self.http
            .request(method, &format!("{}{endpoint}", self.base()))
            .headers(&self.headers())
    }

    fn get(&self, endpoint: &str, query: &[(String, String)]) -> Result<Value> {
        let response: Value = self.request("GET", endpoint).query_pairs(query).json()?;
        Ok(response
            .get("MediaContainer")
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn call(&self, method: &str, endpoint: &str, query: &[(String, String)]) -> Result<Value> {
        let bytes = self.request(method, endpoint).query_pairs(query).bytes()?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        // Some write endpoints answer with XML or plain text even when JSON was requested.
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Ok(value.get("MediaContainer").cloned().unwrap_or(Value::Null))
    }

    fn machine_id(&self) -> Result<String> {
        if let Some(id) = self.machine_id.read().expect("plex lock poisoned").clone() {
            return Ok(id);
        }
        let root = self.get("/", &[])?;
        let id = s(&root, "machineIdentifier")
            .ok_or_else(|| ProviderError::protocol("server without machineIdentifier"))?;
        *self.machine_id.write().expect("plex lock poisoned") = Some(id.clone());
        Ok(id)
    }

    fn music_sections(&self) -> Result<Vec<String>> {
        let sections = self.get("/library/sections", &[])?;
        Ok(list(&sections, "Directory")
            .into_iter()
            .filter(|dir| s(dir, "type").as_deref() == Some("artist"))
            .filter_map(|dir| s(dir, "key"))
            .collect())
    }

    fn paged(
        &self,
        endpoint: &str,
        query: &[(String, String)],
        cancel: &CancelToken,
        page: &mut crate::json::PageSink<'_>,
    ) -> Result<()> {
        let mut fetched = 0_u64;
        loop {
            cancel.check()?;
            let mut params = query.to_vec();
            params.push(("X-Plex-Container-Start".into(), fetched.to_string()));
            params.push(("X-Plex-Container-Size".into(), PAGE_SIZE.to_string()));
            let container = self.get(endpoint, &params)?;
            let items: Vec<Value> = list(&container, "Metadata").into_iter().cloned().collect();
            let total = u(&container, "totalSize");
            fetched += items.len() as u64;
            page(&items, fetched, total);
            if !has_more_pages(fetched, items.len(), PAGE_SIZE, total) {
                return Ok(());
            }
        }
    }

    fn metadata(&self, id: &str) -> Result<Value> {
        let container = self.get(&format!("/library/metadata/{}", encode_segment(id)), &[])?;
        list(&container, "Metadata")
            .first()
            .map(|item| (*item).clone())
            .ok_or_else(|| ProviderError::NotFound(format!("item {id}")))
    }

    fn sync_into(
        &self,
        since: Option<i64>,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let sections = self.music_sections()?;
        for section in &sections {
            let endpoint = format!("/library/sections/{}/all", encode_segment(section));
            let query = |kind: u8| {
                let mut query = vec![
                    ("type".to_owned(), kind.to_string()),
                    ("includeGuids".to_owned(), "1".to_owned()),
                ];
                if let Some(since) = since {
                    query.push(("updatedAt>>".into(), since.to_string()));
                }
                query
            };
            self.paged(
                &endpoint,
                &query(TYPE_ARTIST),
                cancel,
                &mut |page, done, total| {
                    emitter.artists(page.iter().map(artist_from).collect());
                    emitter.progress(SyncPhase::Artists, done, total);
                },
            )?;
            self.paged(
                &endpoint,
                &query(TYPE_ALBUM),
                cancel,
                &mut |page, done, total| {
                    emitter.albums(page.iter().map(album_from).collect());
                    emitter.progress(SyncPhase::Albums, done, total);
                },
            )?;
            if since.is_none() {
                let genres = self.get(
                    &format!("/library/sections/{}/genre", encode_segment(section)),
                    &[("type".into(), TYPE_TRACK.to_string())],
                )?;
                emitter.genres(
                    list(&genres, "Directory")
                        .into_iter()
                        .map(|dir| RemoteGenre {
                            id: s(dir, "key"),
                            name: s(dir, "title").unwrap_or_default(),
                            track_count: None,
                            album_count: None,
                        })
                        .collect(),
                );
            }
            self.paged(
                &endpoint,
                &query(TYPE_TRACK),
                cancel,
                &mut |page, done, total| {
                    emitter.tracks(page.iter().map(track_from).collect());
                    emitter.progress(SyncPhase::Tracks, done, total);
                },
            )?;
        }

        let playlists = self.get("/playlists", &[("playlistType".into(), "audio".into())])?;
        let summaries: Vec<RemotePlaylist> = list(&playlists, "Metadata")
            .into_iter()
            .map(playlist_from)
            .collect();
        let total = summaries.len() as u64;
        let mut out = Vec::with_capacity(summaries.len());
        for (index, mut playlist) in summaries.into_iter().enumerate() {
            cancel.check()?;
            if since.is_some_and(|since| playlist.modified.is_some_and(|m| m <= since)) {
                continue;
            }
            playlist.entries = self.playlist_entries(&playlist.id, cancel)?;
            out.push(playlist);
            emitter.progress(SyncPhase::Playlists, index as u64 + 1, Some(total));
        }
        emitter.playlists(out);
        Ok(())
    }

    fn playlist_entries(&self, id: &str, cancel: &CancelToken) -> Result<Vec<PlaylistEntry>> {
        let mut entries = Vec::new();
        self.paged(
            &format!("/playlists/{}/items", encode_segment(id)),
            &[],
            cancel,
            &mut |page, _, _| {
                entries.extend(page.iter().filter_map(|item| {
                    let track_id = s(item, "ratingKey")?;
                    Some(PlaylistEntry {
                        entry_id: s(item, "playlistItemID").unwrap_or_else(|| track_id.clone()),
                        track_id,
                    })
                }));
            },
        )?;
        Ok(entries)
    }

    fn part(&self, track_id: &str) -> Result<Value> {
        let item = self.metadata(track_id)?;
        list(&item, "Media")
            .first()
            .and_then(|media| list(media, "Part").first().map(|p| (*p).clone()))
            .ok_or_else(|| ProviderError::NotFound(format!("media part of {track_id}")))
    }

    fn library_uri(&self, ids: &[String]) -> Result<String> {
        Ok(format!(
            "server://{}/{LIBRARY_IDENTIFIER}/library/metadata/{}",
            self.machine_id()?,
            ids.join(",")
        ))
    }

    fn stream_source(
        &self,
        track_id: &str,
        options: &StreamOptions,
        download: bool,
    ) -> Result<StreamSource> {
        if !options.wants_transcode() {
            let part = self.part(track_id)?;
            let key = s(&part, "key").ok_or_else(|| ProviderError::protocol("part without key"))?;
            let mut query = vec![("X-Plex-Token".to_owned(), self.token().to_owned())];
            if download {
                query.push(("download".into(), "1".into()));
            }
            return Ok(StreamSource {
                url: build_url(&format!("{}{key}", self.base()), &query)?,
                headers: Vec::new(),
                transcoded: false,
                format: s(&part, "container"),
            });
        }
        let format = options.format.clone().unwrap_or_else(|| "mp3".into());
        let bitrate = options.max_bitrate_kbps.unwrap_or(320);
        let profile = format!(
            "add-transcode-target(type=musicProfile&context=streaming&protocol=http&container={format}&audioCodec={format})+add-limitation(scope=musicCodec&scopeName=*&type=upperBound&name=audio.bitrate&value={bitrate})"
        );
        let mut query = vec![
            ("path".to_owned(), format!("/library/metadata/{track_id}")),
            ("mediaIndex".to_owned(), "0".to_owned()),
            ("partIndex".to_owned(), "0".to_owned()),
            ("protocol".to_owned(), "http".to_owned()),
            ("directPlay".to_owned(), "0".to_owned()),
            ("directStream".to_owned(), "0".to_owned()),
            ("hasMDE".to_owned(), "1".to_owned()),
            ("musicBitrate".to_owned(), bitrate.to_string()),
            ("maxAudioBitrate".to_owned(), bitrate.to_string()),
            ("session".to_owned(), self.session_id.clone()),
            (
                "X-Plex-Session-Identifier".to_owned(),
                self.session_id.clone(),
            ),
            (
                "X-Plex-Client-Identifier".to_owned(),
                self.config.client.device_id.clone(),
            ),
            ("X-Plex-Product".to_owned(), self.config.client.name.clone()),
            ("X-Plex-Platform".to_owned(), "Generic".to_owned()),
            ("X-Plex-Client-Profile-Extra".to_owned(), profile),
            ("X-Plex-Token".to_owned(), self.token().to_owned()),
        ];
        if let Some(offset) = options.start_offset_ms {
            query.push(("offset".into(), (offset / 1000).to_string()));
        }
        Ok(StreamSource {
            url: build_url(
                &format!("{}/music/:/transcode/universal/start.{format}", self.base()),
                &query,
            )?,
            headers: Vec::new(),
            transcoded: true,
            format: Some(format),
        })
    }

    fn timeline(&self, report: &PlaybackReport, state: &str) -> Result<()> {
        let mut query = vec![
            ("ratingKey".to_owned(), report.track_id.clone()),
            (
                "key".to_owned(),
                format!("/library/metadata/{}", report.track_id),
            ),
            ("identifier".to_owned(), LIBRARY_IDENTIFIER.to_owned()),
            ("state".to_owned(), state.to_owned()),
            ("time".to_owned(), report.position_ms.to_string()),
            (
                "X-Plex-Session-Identifier".to_owned(),
                self.session_id.clone(),
            ),
        ];
        if let Some(duration) = report.duration_ms {
            query.push(("duration".into(), duration.to_string()));
        }
        self.call("GET", "/:/timeline", &query).map(drop)
    }
}

fn plex_time(value: &Value, key: &str) -> Option<i64> {
    i(value, key).filter(|t| *t > 0)
}

fn rating(value: &Value) -> Option<u8> {
    crate::json::f(value, "userRating").and_then(|r| stars_from_scale(r, 10.0))
}

fn musicbrainz(value: &Value) -> Option<String> {
    list(value, "Guid")
        .into_iter()
        .filter_map(|guid| s(guid, "id"))
        .find_map(|id| id.strip_prefix("mbid://").map(str::to_owned))
}

fn tags(value: &Value, key: &str) -> Vec<String> {
    list(value, key)
        .into_iter()
        .filter_map(|tag| s(tag, "tag"))
        .collect()
}

fn track_from(value: &Value) -> RemoteTrack {
    let media = list(value, "Media")
        .first()
        .map(|m| (*m).clone())
        .unwrap_or(Value::Null);
    let part = list(&media, "Part")
        .first()
        .map(|p| (*p).clone())
        .unwrap_or(Value::Null);
    let audio = list(&part, "Stream")
        .into_iter()
        .find(|stream| u(stream, "streamType") == Some(2))
        .cloned()
        .unwrap_or(Value::Null);
    let has_lyrics = list(&part, "Stream")
        .into_iter()
        .any(|stream| u(stream, "streamType") == Some(4));
    let album_artist = s(value, "grandparentTitle");
    let artist = s(value, "originalTitle").or_else(|| album_artist.clone());
    RemoteTrack {
        id: s(value, "ratingKey").unwrap_or_default(),
        title: s(value, "title").unwrap_or_default(),
        artist,
        artist_id: s(value, "grandparentRatingKey"),
        artists: Vec::new(),
        album: s(value, "parentTitle"),
        album_id: s(value, "parentRatingKey"),
        album_artist,
        album_artist_id: s(value, "grandparentRatingKey"),
        genres: tags(value, "Genre"),
        year: i32_(value, "parentYear")
            .or_else(|| i32_(value, "year"))
            .filter(|y| *y > 0),
        track_number: u32_(value, "index").filter(|n| *n > 0),
        disc_number: u32_(value, "parentIndex").filter(|n| *n > 0),
        duration_ms: u(value, "duration"),
        bitrate_kbps: u32_(&media, "bitrate"),
        sample_rate: u32_(&audio, "samplingRate"),
        bit_depth: u32_(&audio, "bitDepth"),
        channels: u32_(&media, "audioChannels"),
        format: s(&part, "container").or_else(|| s(&media, "container")),
        content_type: None,
        size: u(&part, "size"),
        path: s(&part, "file"),
        cover_id: s(value, "thumb").or_else(|| s(value, "parentThumb")),
        rating: rating(value),
        favorite: false,
        play_count: u32_(value, "viewCount"),
        last_played: plex_time(value, "lastViewedAt"),
        has_lyrics: Some(has_lyrics),
        lyrics_file: None,
        musicbrainz_id: musicbrainz(value),
        bpm: None,
        comment: s(value, "summary").filter(|text| !text.is_empty()),
        replay_gain_track_db: crate::json::f(&audio, "gain").map(|g| g as f32),
        replay_gain_album_db: crate::json::f(&audio, "albumGain").map(|g| g as f32),
        created: plex_time(value, "addedAt"),
        modified: plex_time(value, "updatedAt"),
    }
}

fn album_from(value: &Value) -> RemoteAlbum {
    RemoteAlbum {
        id: s(value, "ratingKey").unwrap_or_default(),
        name: s(value, "title").unwrap_or_default(),
        artist: s(value, "parentTitle"),
        artist_id: s(value, "parentRatingKey"),
        year: i32_(value, "year").filter(|y| *y > 0),
        genres: tags(value, "Genre"),
        track_count: u32_(value, "leafCount"),
        duration_ms: u(value, "duration"),
        cover_id: s(value, "thumb"),
        favorite: false,
        rating: rating(value),
        play_count: u32_(value, "viewCount"),
        musicbrainz_id: musicbrainz(value),
        created: plex_time(value, "addedAt"),
        modified: plex_time(value, "updatedAt"),
    }
}

fn artist_from(value: &Value) -> RemoteArtist {
    RemoteArtist {
        id: s(value, "ratingKey").unwrap_or_default(),
        name: s(value, "title").unwrap_or_default(),
        sort_name: s(value, "titleSort"),
        album_count: u32_(value, "childCount"),
        cover_id: s(value, "thumb"),
        favorite: false,
        rating: rating(value),
        musicbrainz_id: musicbrainz(value),
        modified: plex_time(value, "updatedAt"),
    }
}

fn playlist_from(value: &Value) -> RemotePlaylist {
    RemotePlaylist {
        id: s(value, "ratingKey").unwrap_or_default(),
        name: s(value, "title").unwrap_or_default(),
        comment: s(value, "summary").filter(|text| !text.is_empty()),
        owner: None,
        public: false,
        editable: !b(value, "smart").unwrap_or(false),
        track_count: u32_(value, "leafCount"),
        duration_ms: u(value, "duration"),
        cover_id: s(value, "composite").or_else(|| s(value, "thumb")),
        created: plex_time(value, "addedAt"),
        modified: plex_time(value, "updatedAt"),
        entries: Vec::new(),
    }
}

impl Provider for Plex {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Plex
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
            favorites: false,
            ratings: true,
            playback_reports: true,
            playlists: true,
            playlist_editing: true,
            search: true,
            lyrics: true,
            radio: false,
            artist_info: true,
            similar_tracks: true,
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let root = self.get("/", &[])?;
        let machine_id = s(&root, "machineIdentifier");
        if let Some(id) = &machine_id {
            *self.machine_id.write().expect("plex lock poisoned") = Some(id.clone());
        }
        // The root answers without auth on local networks; sections always require a token.
        self.music_sections()?;
        Ok(ServerInfo {
            name: s(&root, "friendlyName").unwrap_or_else(|| "Plex".into()),
            version: s(&root, "version"),
            server_id: machine_id,
            user_id: None,
            extensions: Vec::new(),
        })
    }

    fn sync(
        &self,
        mode: SyncMode,
        sink: &mut dyn FnMut(SyncEvent),
        cancel: &CancelToken,
    ) -> Result<SyncSummary> {
        let mut emitter = Emitter::new(sink);
        let since = match mode {
            SyncMode::Full => None,
            SyncMode::Since(since) => Some(since),
        };
        self.sync_into(since, &mut emitter, cancel)?;
        Ok(emitter.finish(since.is_none()))
    }

    fn stream(&self, track_id: &str, options: &StreamOptions) -> Result<StreamSource> {
        self.stream_source(track_id, options, false)
    }

    fn open_stream(
        &self,
        track_id: &str,
        options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        let source = self.stream_source(track_id, options, false)?;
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
            DownloadKind::Original => {
                self.stream_source(track_id, &StreamOptions::original(), true)?
            }
            DownloadKind::Transcoded(options) => self.stream_source(track_id, options, false)?,
        };
        self.http.download(&source, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, size: Option<u32>) -> Result<StreamSource> {
        let size = size.unwrap_or(1000).to_string();
        let query = vec![
            ("width".to_owned(), size.clone()),
            ("height".to_owned(), size),
            ("minSize".to_owned(), "1".to_owned()),
            ("upscale".to_owned(), "1".to_owned()),
            ("url".to_owned(), cover_id.to_owned()),
            ("X-Plex-Token".to_owned(), self.token().to_owned()),
        ];
        Ok(StreamSource {
            url: build_url(&format!("{}/photo/:/transcode", self.base()), &query)?,
            ..StreamSource::default()
        })
    }

    fn cover_art_bytes(&self, cover_id: &str, size: Option<u32>) -> Result<Vec<u8>> {
        self.http.fetch(&self.cover_art(cover_id, size)?)
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        if track.has_lyrics == Some(false) {
            return Ok(None);
        }
        let part = self.part(&track.id)?;
        let Some(stream) = list(&part, "Stream")
            .into_iter()
            .find(|stream| u(stream, "streamType") == Some(4))
        else {
            return Ok(None);
        };
        let key =
            s(stream, "key").ok_or_else(|| ProviderError::protocol("lyrics stream without key"))?;
        let text = self.request("GET", &key).text()?;
        let lyrics = parse_lrc(&text);
        Ok((!lyrics.is_empty()).then_some(lyrics))
    }

    fn set_rating(&self, _kind: ItemKind, id: &str, rating: Option<u8>) -> Result<()> {
        let value = rating.map_or(-1, |stars| i32::from(stars.clamp(1, 5)) * 2);
        self.call(
            "PUT",
            "/:/rate",
            &[
                ("key".into(), id.to_owned()),
                ("identifier".into(), LIBRARY_IDENTIFIER.into()),
                ("rating".into(), value.to_string()),
            ],
        )
        .map(drop)
    }

    fn report_playback(&self, report: &PlaybackReport) -> Result<()> {
        match report.state {
            PlaybackState::Started | PlaybackState::Progress => self.timeline(report, "playing"),
            PlaybackState::Paused => self.timeline(report, "paused"),
            PlaybackState::Stopped => self.timeline(report, "stopped"),
            PlaybackState::Completed => {
                self.timeline(report, "stopped")?;
                self.call(
                    "GET",
                    "/:/scrobble",
                    &[
                        ("key".into(), report.track_id.clone()),
                        ("identifier".into(), LIBRARY_IDENTIFIER.into()),
                    ],
                )
                .map(drop)
            }
        }
    }

    fn playlist(&self, id: &str) -> Result<RemotePlaylist> {
        let container = self.get(&format!("/playlists/{}", encode_segment(id)), &[])?;
        let mut playlist = list(&container, "Metadata")
            .first()
            .map(|item| playlist_from(item))
            .ok_or_else(|| ProviderError::NotFound(format!("playlist {id}")))?;
        playlist.entries = self.playlist_entries(id, &CancelToken::new())?;
        Ok(playlist)
    }

    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<RemotePlaylist> {
        let mut query = vec![
            ("type".to_owned(), "audio".to_owned()),
            ("title".to_owned(), name.to_owned()),
            ("smart".to_owned(), "0".to_owned()),
        ];
        if !track_ids.is_empty() {
            query.push(("uri".into(), self.library_uri(track_ids)?));
        }
        let container = self.call("POST", "/playlists", &query)?;
        let id = list(&container, "Metadata")
            .first()
            .and_then(|item| s(item, "ratingKey"))
            .ok_or_else(|| ProviderError::protocol("created playlist without id"))?;
        self.playlist(&id)
    }

    fn rename_playlist(&self, id: &str, name: &str) -> Result<()> {
        self.call(
            "PUT",
            &format!("/playlists/{}", encode_segment(id)),
            &[("title".into(), name.to_owned())],
        )
        .map(drop)
    }

    fn add_to_playlist(&self, id: &str, track_ids: &[String]) -> Result<()> {
        let uri = self.library_uri(track_ids)?;
        self.call(
            "PUT",
            &format!("/playlists/{}/items", encode_segment(id)),
            &[("uri".into(), uri)],
        )
        .map(drop)
    }

    fn remove_from_playlist(&self, id: &str, positions: &[usize]) -> Result<()> {
        let entries = self.playlist_entries(id, &CancelToken::new())?;
        for &index in positions {
            let entry = entries
                .get(index)
                .ok_or_else(|| ProviderError::NotFound(format!("playlist position {index}")))?;
            self.call(
                "DELETE",
                &format!(
                    "/playlists/{}/items/{}",
                    encode_segment(id),
                    encode_segment(&entry.entry_id)
                ),
                &[],
            )?;
        }
        Ok(())
    }

    fn delete_playlist(&self, id: &str) -> Result<()> {
        self.call("DELETE", &format!("/playlists/{}", encode_segment(id)), &[])
            .map(drop)
    }

    fn search(&self, query: &str, limit: usize) -> Result<SearchResults> {
        let container = self.get(
            "/hubs/search",
            &[
                ("query".into(), query.to_owned()),
                ("limit".into(), limit.to_string()),
            ],
        )?;
        let mut results = SearchResults::default();
        for hub in list(&container, "Hub") {
            let items = list(hub, "Metadata");
            match s(hub, "type").as_deref() {
                Some("artist") => results.artists.extend(items.into_iter().map(artist_from)),
                Some("album") => results.albums.extend(items.into_iter().map(album_from)),
                Some("track") => results.tracks.extend(items.into_iter().map(track_from)),
                _ => {}
            }
        }
        Ok(results)
    }

    fn artist_info(&self, artist_id: &str) -> Result<ArtistInfo> {
        let item = self.metadata(artist_id)?;
        let similar = self
            .get(
                &format!("/library/metadata/{}/similar", encode_segment(artist_id)),
                &[],
            )
            .map(|container| {
                list(&container, "Metadata")
                    .into_iter()
                    .map(artist_from)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let similar = if similar.is_empty() {
            // Older servers only list similar artist names as tags.
            tags(&item, "Similar")
                .into_iter()
                .map(|name| RemoteArtist {
                    name,
                    ..RemoteArtist::default()
                })
                .collect()
        } else {
            similar
        };
        Ok(ArtistInfo {
            biography: s(&item, "summary").filter(|text| !text.is_empty()),
            image_url: s(&item, "thumb")
                .and_then(|thumb| self.cover_art(&thumb, None).ok())
                .map(|src| src.url),
            musicbrainz_id: musicbrainz(&item),
            lastfm_url: None,
            similar,
        })
    }

    fn similar_tracks(&self, kind: ItemKind, id: &str, limit: usize) -> Result<Vec<RemoteTrack>> {
        let seed = match kind {
            ItemKind::Track => id.to_owned(),
            ItemKind::Album | ItemKind::Artist | ItemKind::Playlist => {
                let leaves = match kind {
                    ItemKind::Playlist => format!("/playlists/{}/items", encode_segment(id)),
                    _ => format!("/library/metadata/{}/allLeaves", encode_segment(id)),
                };
                let container = self.get(
                    &leaves,
                    &[
                        ("X-Plex-Container-Size".into(), "1".into()),
                        ("X-Plex-Container-Start".into(), "0".into()),
                    ],
                )?;
                list(&container, "Metadata")
                    .first()
                    .and_then(|item| s(item, "ratingKey"))
                    .ok_or_else(|| ProviderError::NotFound(format!("tracks of {id}")))?
            }
        };
        // Sonically similar tracks (requires sonic analysis on the server).
        let container = self.get(
            &format!("/library/metadata/{}/nearest", encode_segment(&seed)),
            &[
                ("limit".into(), limit.to_string()),
                ("maxDistance".into(), "0.25".into()),
            ],
        )?;
        Ok(list(&container, "Metadata")
            .into_iter()
            .map(track_from)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_track_metadata() {
        let value = json!({
            "ratingKey": "42", "title": "Song", "grandparentTitle": "Band", "originalTitle": "Guest",
            "grandparentRatingKey": "7", "parentTitle": "LP", "parentRatingKey": "9", "index": 2,
            "parentIndex": 1, "parentYear": 1999, "duration": 180_000, "userRating": 8.0,
            "viewCount": 3, "addedAt": 1_600_000_000, "thumb": "/library/metadata/9/thumb/1",
            "Genre": [{"tag": "Rock"}], "Guid": [{"id": "mbid://abc"}],
            "Media": [{"bitrate": 320, "audioChannels": 2, "container": "mp3",
                "Part": [{"key": "/library/parts/1/file.mp3", "size": 1000, "file": "/m/a.mp3", "container": "mp3",
                    "Stream": [{"streamType": 2, "samplingRate": 44100}, {"streamType": 4, "key": "/library/streams/5"}]}]}]
        });
        let track = track_from(&value);
        assert_eq!(track.id, "42");
        assert_eq!(track.artist.as_deref(), Some("Guest"));
        assert_eq!(track.album_artist.as_deref(), Some("Band"));
        assert_eq!(track.rating, Some(4));
        assert_eq!(track.musicbrainz_id.as_deref(), Some("abc"));
        assert_eq!(track.sample_rate, Some(44_100));
        assert_eq!(track.has_lyrics, Some(true));
        assert_eq!(track.genres, vec!["Rock"]);
    }

    #[test]
    fn parses_resources_local_first() {
        let value = json!([
            {"name": "Home", "clientIdentifier": "m1", "provides": "server", "accessToken": "t", "owned": true,
             "connections": [{"uri": "https://remote", "local": false}, {"uri": "http://192.168.1.2:32400", "local": true}]},
            {"name": "Phone", "provides": "player"}
        ]);
        let servers = parse_resources(&value);
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].connections[0], "http://192.168.1.2:32400");
        assert!(!format!("{:?}", servers[0]).contains("\"t\""));
    }

    #[test]
    fn requires_token() {
        let config =
            ProviderConfig::new("p", "Plex", crate::Credentials::new("http://h", "u", "p"));
        assert!(Plex::new(config).unwrap_err().is_auth());
    }
}
