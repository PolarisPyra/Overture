//! Jellyfin and Emby media servers.
//!
//! Both servers share the "MediaBrowser" API. The provider logs in with
//! `/Users/AuthenticateByName` and keeps the access token in memory; read it back with
//! [`Jellyfin::session`] so the caller can store it and pass it as
//! [`crate::Credentials::token`] (plus [`crate::Credentials::user_id`]) next time instead of
//! the password. Every request carries an `X-Emby-Authorization` header describing the client
//! and device, which both servers use to list the session.
//!
//! The catalog is paged from `/Users/{id}/Items` (recursive, by item type), artists from
//! `/Artists`, genres from `/MusicGenres`. Incremental sync uses `MinDateLastSaved`.
//! Streaming goes through the universal audio endpoint, which direct streams when the original
//! container is acceptable and transcodes otherwise.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::path::Path;
use std::sync::RwLock;

use serde_json::{Value, json};

use crate::credentials::{ProviderConfig, Secret};
use crate::error::{ProviderError, Result};
use crate::http::{Http, Request, build_url};
use crate::json::{b, f, i, i32_, list, path, s, strings, u, u32_};
use crate::lyrics::parse_lrc;
use crate::model::{
    ArtistInfo, Capabilities, DownloadKind, ItemKind, LyricLine, Lyrics, PlaybackReport,
    PlaybackState, PlaylistEntry, ProviderKind, RemoteAlbum, RemoteArtist, RemoteGenre,
    RemotePlaylist, RemoteTrack, SearchResults, ServerInfo, StreamOptions, StreamSource, SyncEvent,
    SyncMode, SyncPhase, SyncSummary, Transfer,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{encode_segment, format_rfc3339, has_more_pages, parse_rfc3339};

/// Items per page when listing the library.
const PAGE_SIZE: usize = 500;

/// Server ticks per millisecond (one tick is 100 ns).
const TICKS_PER_MS: u64 = 10_000;

/// Extra fields requested for every item listing.
const FIELDS: &str = "Genres,DateCreated,DateLastSaved,MediaSources,ParentId,Path,SortName,ProviderIds,ChildCount,AudioInfo,Overview";

/// A logged-in Jellyfin or Emby session.
#[derive(Clone, PartialEq, Eq)]
pub struct JellyfinSession {
    /// Access token; store it with the other credentials.
    pub access_token: Secret,
    /// Id of the logged-in user.
    pub user_id: String,
    /// Id of the server, when reported.
    pub server_id: Option<String>,
}

impl fmt::Debug for JellyfinSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JellyfinSession")
            .field("access_token", &self.access_token)
            .field("user_id", &self.user_id)
            .field("server_id", &self.server_id)
            .finish()
    }
}

/// A Jellyfin or Emby server account.
#[derive(Debug)]
pub struct Jellyfin {
    config: ProviderConfig,
    kind: ProviderKind,
    http: Http,
    session: RwLock<Option<JellyfinSession>>,
}

impl Jellyfin {
    /// Creates a Jellyfin provider.
    ///
    /// When the credentials carry a token and a user id the session is restored without
    /// logging in; otherwise the first call logs in with the user name and password.
    #[must_use]
    pub fn new(config: ProviderConfig) -> Self {
        Self::with_kind(config, ProviderKind::Jellyfin)
    }

    /// Creates an Emby provider.
    #[must_use]
    pub fn emby(config: ProviderConfig) -> Self {
        Self::with_kind(config, ProviderKind::Emby)
    }

    fn with_kind(config: ProviderConfig, kind: ProviderKind) -> Self {
        let http = Http::new(&config.http);
        let session = match (&config.credentials.token, &config.credentials.user_id) {
            (Some(token), Some(user_id)) => Some(JellyfinSession {
                access_token: token.clone(),
                user_id: user_id.clone(),
                server_id: None,
            }),
            _ => None,
        };
        Self {
            config,
            kind,
            http,
            session: RwLock::new(session),
        }
    }

    /// Returns the current session, logging in first when needed.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Auth`] when the server rejects the credentials.
    pub fn session(&self) -> Result<JellyfinSession> {
        if let Some(session) = self
            .session
            .read()
            .expect("jellyfin session lock poisoned")
            .clone()
        {
            return Ok(session);
        }
        self.login()
    }

    fn authorization(&self, token: Option<&str>) -> String {
        let client = &self.config.client;
        let mut header = format!(
            "MediaBrowser Client=\"{}\", Device=\"{}\", DeviceId=\"{}\", Version=\"{}\"",
            quote_safe(&client.name),
            quote_safe(&client.device_name),
            quote_safe(&client.device_id),
            quote_safe(&client.version)
        );
        if let Some(token) = token {
            header.push_str(&format!(", Token=\"{token}\""));
        }
        header
    }

    fn login(&self) -> Result<JellyfinSession> {
        let credentials = &self.config.credentials;
        if credentials.username.is_empty() {
            return Err(ProviderError::Auth("user name required".into()));
        }
        let body = json!({"Username": credentials.username, "Pw": credentials.password_str()});
        let response: Value = self
            .http
            .post(&format!("{}/Users/AuthenticateByName", self.base()))
            .header("X-Emby-Authorization", self.authorization(None))
            .json_body(&body)
            .json()?;
        let token = s(&response, "AccessToken")
            .ok_or_else(|| ProviderError::protocol("login without AccessToken"))?;
        let user_id = path(&response, &["User"])
            .and_then(|user| s(user, "Id"))
            .ok_or_else(|| ProviderError::protocol("login without user id"))?;
        let session = JellyfinSession {
            access_token: Secret::new(token),
            user_id,
            server_id: s(&response, "ServerId"),
        };
        *self
            .session
            .write()
            .expect("jellyfin session lock poisoned") = Some(session.clone());
        Ok(session)
    }

    fn base(&self) -> &str {
        self.config.credentials.base_url()
    }

    fn authed<'a>(&'a self, request: Request<'a>, session: &JellyfinSession) -> Request<'a> {
        request
            .header(
                "X-Emby-Authorization",
                self.authorization(Some(session.access_token.expose())),
            )
            .header("X-Emby-Token", session.access_token.expose())
    }

    /// Sends a request; on an auth failure with a stored password, logs in again and retries.
    fn send(
        &self,
        method: &str,
        path_and_query: &str,
        build: &dyn Fn(Request<'_>) -> Request<'_>,
    ) -> Result<Vec<u8>> {
        let url = format!("{}{path_and_query}", self.base());
        let session = self.session()?;
        let first = build(self.authed(self.http.request(method, &url), &session)).bytes();
        match first {
            Err(error) if error.is_auth() && self.config.credentials.password.is_some() => {
                *self
                    .session
                    .write()
                    .expect("jellyfin session lock poisoned") = None;
                let session = self.login()?;
                build(self.authed(self.http.request(method, &url), &session)).bytes()
            }
            other => other,
        }
    }

    fn get_json(&self, path_and_query: &str, query: &[(String, String)]) -> Result<Value> {
        let bytes = self.send("GET", path_and_query, &|request| request.query_pairs(query))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn post_json(&self, path_and_query: &str, body: &Value) -> Result<Value> {
        let bytes = self.send("POST", path_and_query, &|request| request.json_body(body))?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }

    fn user_id(&self) -> Result<String> {
        Ok(self.session()?.user_id)
    }

    /// Pages through an item listing, calling `page` for every batch.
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
            params.push(("StartIndex".into(), fetched.to_string()));
            params.push(("Limit".into(), PAGE_SIZE.to_string()));
            let response = self.get_json(endpoint, &params)?;
            let items = list(&response, "Items");
            let total = u(&response, "TotalRecordCount");
            let values: Vec<Value> = items.into_iter().cloned().collect();
            fetched += values.len() as u64;
            page(&values, fetched, total);
            if !has_more_pages(fetched, values.len(), PAGE_SIZE, total) {
                return Ok(());
            }
        }
    }

    fn item_query(&self, types: &str, since: Option<i64>) -> Vec<(String, String)> {
        let mut query = vec![
            ("IncludeItemTypes".to_owned(), types.to_owned()),
            ("Recursive".to_owned(), "true".to_owned()),
            ("Fields".to_owned(), FIELDS.to_owned()),
            ("EnableUserData".to_owned(), "true".to_owned()),
            ("SortBy".to_owned(), "SortName".to_owned()),
            ("SortOrder".to_owned(), "Ascending".to_owned()),
        ];
        if let Some(since) = since {
            query.push(("MinDateLastSaved".into(), format_rfc3339(since)));
        }
        query
    }

    fn sync_into(
        &self,
        since: Option<i64>,
        emitter: &mut Emitter<'_>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let user_id = self.user_id()?;
        let items = format!("/Users/{}/Items", encode_segment(&user_id));

        let mut artist_query = vec![
            ("UserId".to_owned(), user_id.clone()),
            ("Fields".to_owned(), FIELDS.to_owned()),
            ("EnableUserData".to_owned(), "true".to_owned()),
        ];
        if let Some(since) = since {
            artist_query.push(("MinDateLastSaved".into(), format_rfc3339(since)));
        }
        self.paged(
            "/Artists",
            &artist_query,
            cancel,
            &mut |page, done, total| {
                emitter.artists(page.iter().map(artist_from).collect());
                emitter.progress(SyncPhase::Artists, done, total);
            },
        )?;

        self.paged(
            &items,
            &self.item_query("MusicAlbum", since),
            cancel,
            &mut |page, done, total| {
                emitter.albums(page.iter().map(album_from).collect());
                emitter.progress(SyncPhase::Albums, done, total);
            },
        )?;

        if since.is_none() {
            let genre_query = vec![("UserId".to_owned(), user_id.clone())];
            self.paged(
                "/MusicGenres",
                &genre_query,
                cancel,
                &mut |page, done, total| {
                    emitter.genres(page.iter().map(genre_from).collect());
                    emitter.progress(SyncPhase::Genres, done, total);
                },
            )?;
        }

        self.paged(
            &items,
            &self.item_query("Audio", since),
            cancel,
            &mut |page, done, total| {
                emitter.tracks(page.iter().map(track_from).collect());
                emitter.progress(SyncPhase::Tracks, done, total);
            },
        )?;

        let mut summaries = Vec::new();
        self.paged(
            &items,
            &self.item_query("Playlist", None),
            cancel,
            &mut |page, _, _| {
                summaries.extend(
                    page.iter()
                        .filter(|item| is_audio_playlist(item))
                        .map(playlist_from),
                );
            },
        )?;
        let total = summaries.len() as u64;
        let mut playlists = Vec::with_capacity(summaries.len());
        for (index, mut playlist) in summaries.into_iter().enumerate() {
            cancel.check()?;
            let unchanged =
                since.is_some_and(|since| playlist.modified.is_some_and(|m| m <= since));
            if unchanged {
                continue;
            }
            playlist.entries = self.playlist_entries(&playlist.id, cancel)?;
            playlists.push(playlist);
            emitter.progress(SyncPhase::Playlists, index as u64 + 1, Some(total));
        }
        emitter.playlists(playlists);
        Ok(())
    }

    fn playlist_entries(&self, id: &str, cancel: &CancelToken) -> Result<Vec<PlaylistEntry>> {
        let query = vec![
            ("UserId".to_owned(), self.user_id()?),
            ("Fields".to_owned(), "ParentId".to_owned()),
        ];
        let mut entries = Vec::new();
        self.paged(
            &format!("/Playlists/{}/Items", encode_segment(id)),
            &query,
            cancel,
            &mut |page, _, _| {
                entries.extend(page.iter().filter_map(|item| {
                    let track_id = s(item, "Id")?;
                    Some(PlaylistEntry {
                        entry_id: s(item, "PlaylistItemId").unwrap_or_else(|| track_id.clone()),
                        track_id,
                    })
                }));
            },
        )?;
        Ok(entries)
    }

    fn item(&self, id: &str) -> Result<Value> {
        let user_id = self.user_id()?;
        self.get_json(
            &format!(
                "/Users/{}/Items/{}",
                encode_segment(&user_id),
                encode_segment(id)
            ),
            &[("Fields".into(), FIELDS.into())],
        )
    }

    /// Requests playback information (media sources and streams) for an item.
    ///
    /// # Errors
    ///
    /// Network, authentication or protocol errors.
    pub fn playback_info(&self, item_id: &str) -> Result<Value> {
        let user_id = self.user_id()?;
        let body = json!({"UserId": user_id});
        self.post_json(
            &format!(
                "/Items/{}/PlaybackInfo?UserId={}",
                encode_segment(item_id),
                encode_segment(&user_id)
            ),
            &body,
        )
    }

    fn stream_source(&self, track_id: &str, options: &StreamOptions) -> Result<StreamSource> {
        let session = self.session()?;
        let token = session.access_token.expose().to_owned();
        let id = encode_segment(track_id);
        let mut query: Vec<(String, String)> = vec![
            ("UserId".into(), session.user_id.clone()),
            ("DeviceId".into(), self.config.client.device_id.clone()),
            ("api_key".into(), token.clone()),
        ];
        let url = if options.wants_transcode() {
            let format = options.format.clone().unwrap_or_else(|| "mp3".into());
            let bitrate = options
                .max_bitrate_kbps
                .map_or(320_000, |kbps| u64::from(kbps) * 1000);
            query.extend([
                ("Container".into(), format.clone()),
                ("TranscodingContainer".into(), format.clone()),
                ("AudioCodec".into(), format),
                ("TranscodingProtocol".into(), "http".into()),
                ("MaxStreamingBitrate".into(), bitrate.to_string()),
                ("AudioBitRate".into(), bitrate.to_string()),
            ]);
            if let Some(offset) = options.start_offset_ms {
                query.push(("StartTimeTicks".into(), (offset * TICKS_PER_MS).to_string()));
            }
            build_url(&format!("{}/Audio/{id}/universal", self.base()), &query)?
        } else {
            // The static stream serves the original file and honors Range requests.
            query.push(("static".into(), "true".into()));
            build_url(&format!("{}/Audio/{id}/stream", self.base()), &query)?
        };
        Ok(StreamSource {
            url,
            headers: vec![("X-Emby-Token".into(), token)],
            transcoded: options.wants_transcode(),
            format: options.format.clone(),
        })
    }

    fn jellyfin_lyrics(&self, track_id: &str) -> Result<Option<Lyrics>> {
        let value = match self.get_json(&format!("/Audio/{}/Lyrics", encode_segment(track_id)), &[])
        {
            Ok(value) => value,
            Err(ProviderError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(lyrics_from(&value)).filter(|lyrics| !lyrics.is_empty()))
    }

    /// Emby exposes embedded and sidecar lyrics as subtitle streams.
    fn subtitle_lyrics(&self, track_id: &str) -> Result<Option<Lyrics>> {
        let info = self.playback_info(track_id)?;
        for source in list(&info, "MediaSources") {
            let Some(source_id) = s(source, "Id") else {
                continue;
            };
            let stream = list(source, "MediaStreams")
                .into_iter()
                .find(|stream| matches!(s(stream, "Type").as_deref(), Some("Subtitle" | "Lyric")));
            if let Some(index) = stream.and_then(|stream| i(stream, "Index")) {
                let bytes = self.send(
                    "GET",
                    &format!(
                        "/Items/{}/{}/Subtitles/{index}/Stream.lrc",
                        encode_segment(track_id),
                        encode_segment(&source_id)
                    ),
                    &|request| request,
                )?;
                let lyrics = parse_lrc(&String::from_utf8_lossy(&bytes));
                return Ok(Some(lyrics).filter(|lyrics| !lyrics.is_empty()));
            }
        }
        Ok(None)
    }

    fn report(
        &self,
        endpoint: &str,
        report: &PlaybackReport,
        paused: bool,
        event: Option<&str>,
    ) -> Result<()> {
        let mut body = json!({
            "ItemId": report.track_id,
            "PositionTicks": report.position_ms * TICKS_PER_MS,
            "IsPaused": paused,
            "CanSeek": true,
            "PlayMethod": "DirectStream",
        });
        if let Some(event) = event {
            body["EventName"] = Value::from(event);
        }
        self.post_json(endpoint, &body).map(drop)
    }

    fn rename_via_item(&self, id: &str, name: &str) -> Result<()> {
        let mut item = self.item(id)?;
        item["Name"] = Value::from(name);
        self.post_json(&format!("/Items/{}", encode_segment(id)), &item)
            .map(drop)
    }
}

fn quote_safe(value: &str) -> String {
    value.replace(['"', ','], "_")
}

fn ticks_to_ms(value: &Value, key: &str) -> Option<u64> {
    u(value, key).map(|ticks| ticks / TICKS_PER_MS)
}

fn time(value: &Value, key: &str) -> Option<i64> {
    s(value, key).as_deref().and_then(parse_rfc3339)
}

fn user_data(value: &Value) -> (bool, Option<u32>, Option<i64>) {
    let data = value.get("UserData").cloned().unwrap_or(Value::Null);
    (
        b(&data, "IsFavorite").unwrap_or(false),
        u32_(&data, "PlayCount"),
        time(&data, "LastPlayedDate"),
    )
}

fn provider_id(value: &Value, key: &str) -> Option<String> {
    value.get("ProviderIds").and_then(|ids| s(ids, key))
}

fn primary_image(value: &Value) -> Option<String> {
    value
        .get("ImageTags")
        .and_then(|tags| tags.get("Primary"))
        .and_then(|_| s(value, "Id"))
}

fn first_named(value: &Value, key: &str) -> (Option<String>, Option<String>) {
    list(value, key)
        .first()
        .map_or((None, None), |item| (s(item, "Name"), s(item, "Id")))
}

fn track_from(value: &Value) -> RemoteTrack {
    let (favorite, play_count, last_played) = user_data(value);
    let source = list(value, "MediaSources")
        .first()
        .map(|v| (*v).clone())
        .unwrap_or(Value::Null);
    let audio = list(&source, "MediaStreams")
        .into_iter()
        .find(|stream| s(stream, "Type").as_deref() == Some("Audio"))
        .cloned()
        .unwrap_or(Value::Null);
    let (album_artist_name, album_artist_id) = first_named(value, "AlbumArtists");
    let (_, artist_id) = first_named(value, "ArtistItems");
    let artists = strings(value, "Artists");
    let cover_id = primary_image(value)
        .or_else(|| s(value, "AlbumPrimaryImageTag").and_then(|_| s(value, "AlbumId")));
    RemoteTrack {
        id: s(value, "Id").unwrap_or_default(),
        title: s(value, "Name").unwrap_or_default(),
        artist: (!artists.is_empty())
            .then(|| artists.join(", "))
            .or_else(|| s(value, "AlbumArtist")),
        artist_id,
        artists,
        album: s(value, "Album"),
        album_id: s(value, "AlbumId"),
        album_artist: s(value, "AlbumArtist").or(album_artist_name),
        album_artist_id,
        genres: strings(value, "Genres"),
        year: i32_(value, "ProductionYear").filter(|y| *y > 0),
        track_number: u32_(value, "IndexNumber").filter(|n| *n > 0),
        disc_number: u32_(value, "ParentIndexNumber").filter(|n| *n > 0),
        duration_ms: ticks_to_ms(value, "RunTimeTicks"),
        bitrate_kbps: u(&source, "Bitrate")
            .or_else(|| u(&audio, "BitRate"))
            .map(|bps| crate::util::clamp_u32(bps / 1000)),
        sample_rate: u32_(&audio, "SampleRate"),
        bit_depth: u32_(&audio, "BitDepth"),
        channels: u32_(&audio, "Channels"),
        format: s(&source, "Container")
            .or_else(|| s(value, "Container"))
            .map(|c| c.to_ascii_lowercase()),
        content_type: None,
        size: u(&source, "Size"),
        path: s(value, "Path").or_else(|| s(&source, "Path")),
        cover_id,
        rating: None,
        favorite,
        play_count,
        last_played,
        has_lyrics: b(value, "HasLyrics"),
        lyrics_file: None,
        musicbrainz_id: provider_id(value, "MusicBrainzTrack"),
        bpm: None,
        comment: s(value, "Overview"),
        replay_gain_track_db: f(value, "NormalizationGain").map(|gain| gain as f32),
        replay_gain_album_db: None,
        created: time(value, "DateCreated"),
        modified: time(value, "DateLastSaved"),
    }
}

fn album_from(value: &Value) -> RemoteAlbum {
    let (favorite, play_count, _) = user_data(value);
    let (artist_name, artist_id) = first_named(value, "AlbumArtists");
    RemoteAlbum {
        id: s(value, "Id").unwrap_or_default(),
        name: s(value, "Name").unwrap_or_default(),
        artist: s(value, "AlbumArtist").or(artist_name),
        artist_id,
        year: i32_(value, "ProductionYear").filter(|y| *y > 0),
        genres: strings(value, "Genres"),
        track_count: u32_(value, "ChildCount").or_else(|| u32_(value, "SongCount")),
        duration_ms: ticks_to_ms(value, "RunTimeTicks"),
        cover_id: primary_image(value),
        favorite,
        rating: None,
        play_count,
        musicbrainz_id: provider_id(value, "MusicBrainzAlbum"),
        created: time(value, "DateCreated"),
        modified: time(value, "DateLastSaved"),
    }
}

fn artist_from(value: &Value) -> RemoteArtist {
    let (favorite, _, _) = user_data(value);
    RemoteArtist {
        id: s(value, "Id").unwrap_or_default(),
        name: s(value, "Name").unwrap_or_default(),
        sort_name: s(value, "SortName"),
        album_count: u32_(value, "AlbumCount"),
        cover_id: primary_image(value),
        favorite,
        rating: None,
        musicbrainz_id: provider_id(value, "MusicBrainzArtist"),
        modified: time(value, "DateLastSaved"),
    }
}

fn genre_from(value: &Value) -> RemoteGenre {
    RemoteGenre {
        id: s(value, "Id"),
        name: s(value, "Name").unwrap_or_default(),
        track_count: u32_(value, "SongCount"),
        album_count: u32_(value, "AlbumCount"),
    }
}

fn is_audio_playlist(value: &Value) -> bool {
    s(value, "MediaType").is_none_or(|media| media == "Audio" || media == "Unknown")
}

fn playlist_from(value: &Value) -> RemotePlaylist {
    RemotePlaylist {
        id: s(value, "Id").unwrap_or_default(),
        name: s(value, "Name").unwrap_or_default(),
        comment: s(value, "Overview"),
        owner: None,
        public: false,
        editable: true,
        track_count: u32_(value, "ChildCount"),
        duration_ms: ticks_to_ms(value, "RunTimeTicks"),
        cover_id: primary_image(value),
        created: time(value, "DateCreated"),
        modified: time(value, "DateLastSaved"),
        entries: Vec::new(),
    }
}

fn lyrics_from(value: &Value) -> Lyrics {
    let metadata = value.get("Metadata").cloned().unwrap_or(Value::Null);
    let offset_ms = i(&metadata, "Offset").map_or(0, |ticks| ticks / 10_000);
    let lines: Vec<LyricLine> = list(value, "Lyrics")
        .into_iter()
        .map(|line| LyricLine {
            start_ms: u(line, "Start")
                .map(|ticks| (ticks / TICKS_PER_MS).saturating_add_signed(offset_ms)),
            text: s(line, "Text").unwrap_or_default(),
        })
        .collect();
    let synced = b(&metadata, "IsSynced")
        .unwrap_or_else(|| lines.iter().any(|line| line.start_ms.is_some()));
    let lines = if synced {
        lines
    } else {
        lines
            .into_iter()
            .map(|line| LyricLine {
                start_ms: None,
                ..line
            })
            .collect()
    };
    Lyrics {
        synced,
        lines,
        language: s(&metadata, "Language"),
    }
}

impl Provider for Jellyfin {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        self.kind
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
            ratings: false,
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
        let public: Value = self
            .http
            .get(&format!("{}/System/Info/Public", self.base()))
            .json()?;
        let session = self.session()?;
        // Verifies the token (a restored session may have been revoked).
        self.get_json(&format!("/Users/{}", encode_segment(&session.user_id)), &[])?;
        Ok(ServerInfo {
            name: s(&public, "ServerName")
                .or_else(|| s(&public, "ProductName"))
                .unwrap_or_else(|| self.kind.display_name().into()),
            version: s(&public, "Version"),
            server_id: s(&public, "Id").or(session.server_id),
            user_id: Some(session.user_id),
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
        self.stream_source(track_id, options)
    }

    fn open_stream(
        &self,
        track_id: &str,
        options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        let source = self.stream_source(track_id, options)?;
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
                let session = self.session()?;
                StreamSource {
                    url: format!(
                        "{}/Items/{}/Download",
                        self.base(),
                        encode_segment(track_id)
                    ),
                    headers: vec![
                        (
                            "X-Emby-Token".into(),
                            session.access_token.expose().to_owned(),
                        ),
                        (
                            "X-Emby-Authorization".into(),
                            self.authorization(Some(session.access_token.expose())),
                        ),
                    ],
                    ..StreamSource::default()
                }
            }
            DownloadKind::Transcoded(options) => self.stream_source(track_id, options)?,
        };
        self.http.download(&source, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, size: Option<u32>) -> Result<StreamSource> {
        let mut query = vec![("quality".to_owned(), "90".to_owned())];
        if let Some(size) = size {
            query.push(("maxWidth".into(), size.to_string()));
            query.push(("maxHeight".into(), size.to_string()));
        }
        Ok(StreamSource {
            url: build_url(
                &format!(
                    "{}/Items/{}/Images/Primary",
                    self.base(),
                    encode_segment(cover_id)
                ),
                &query,
            )?,
            ..StreamSource::default()
        })
    }

    fn cover_art_bytes(&self, cover_id: &str, size: Option<u32>) -> Result<Vec<u8>> {
        let source = self.cover_art(cover_id, size)?;
        self.http.fetch(&source)
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        if track.has_lyrics == Some(false) {
            return Ok(None);
        }
        match self.kind {
            ProviderKind::Emby => self.subtitle_lyrics(&track.id),
            _ => match self.jellyfin_lyrics(&track.id)? {
                Some(lyrics) => Ok(Some(lyrics)),
                // Jellyfin before 10.9 has no lyrics endpoint but may expose LRC subtitles.
                None => self.subtitle_lyrics(&track.id).or(Ok(None)),
            },
        }
    }

    fn set_favorite(&self, _kind: ItemKind, id: &str, favorite: bool) -> Result<()> {
        let user_id = self.user_id()?;
        let endpoint = format!(
            "/Users/{}/FavoriteItems/{}",
            encode_segment(&user_id),
            encode_segment(id)
        );
        let method = if favorite { "POST" } else { "DELETE" };
        self.send(method, &endpoint, &|request| request).map(drop)
    }

    fn report_playback(&self, report: &PlaybackReport) -> Result<()> {
        match report.state {
            PlaybackState::Started => self.report("/Sessions/Playing", report, false, None),
            PlaybackState::Progress => self.report(
                "/Sessions/Playing/Progress",
                report,
                false,
                Some("TimeUpdate"),
            ),
            PlaybackState::Paused => {
                self.report("/Sessions/Playing/Progress", report, true, Some("Pause"))
            }
            PlaybackState::Stopped => self.report("/Sessions/Playing/Stopped", report, false, None),
            PlaybackState::Completed => {
                // The server counts a play when playback stops near the end of the item.
                let position = report
                    .duration_ms
                    .unwrap_or(report.position_ms)
                    .max(report.position_ms);
                let finished = PlaybackReport {
                    position_ms: position,
                    ..report.clone()
                };
                self.report("/Sessions/Playing/Stopped", &finished, false, None)
            }
        }
    }

    fn playlist(&self, id: &str) -> Result<RemotePlaylist> {
        let mut playlist = playlist_from(&self.item(id)?);
        playlist.entries = self.playlist_entries(id, &CancelToken::new())?;
        Ok(playlist)
    }

    fn create_playlist(&self, name: &str, track_ids: &[String]) -> Result<RemotePlaylist> {
        let body = json!({
            "Name": name,
            "Ids": track_ids,
            "UserId": self.user_id()?,
            "MediaType": "Audio",
        });
        let created = self.post_json("/Playlists", &body)?;
        let id = s(&created, "Id")
            .ok_or_else(|| ProviderError::protocol("created playlist without id"))?;
        self.playlist(&id)
    }

    fn rename_playlist(&self, id: &str, name: &str) -> Result<()> {
        if self.kind == ProviderKind::Jellyfin {
            match self.post_json(
                &format!("/Playlists/{}", encode_segment(id)),
                &json!({"Name": name}),
            ) {
                Ok(_) => return Ok(()),
                // Jellyfin before 10.9 has no playlist update endpoint.
                Err(ProviderError::NotFound(_) | ProviderError::Http { status: 405, .. }) => {}
                Err(error) => return Err(error),
            }
        }
        self.rename_via_item(id, name)
    }

    fn add_to_playlist(&self, id: &str, track_ids: &[String]) -> Result<()> {
        let query = vec![
            ("Ids".to_owned(), track_ids.join(",")),
            ("UserId".to_owned(), self.user_id()?),
        ];
        self.send(
            "POST",
            &format!("/Playlists/{}/Items", encode_segment(id)),
            &|request| request.query_pairs(&query),
        )
        .map(drop)
    }

    fn remove_from_playlist(&self, id: &str, positions: &[usize]) -> Result<()> {
        let entries = self.playlist_entries(id, &CancelToken::new())?;
        let entry_ids: Vec<&str> = positions
            .iter()
            .map(|&index| {
                entries
                    .get(index)
                    .map(|entry| entry.entry_id.as_str())
                    .ok_or_else(|| ProviderError::NotFound(format!("playlist position {index}")))
            })
            .collect::<Result<_>>()?;
        let query = vec![("EntryIds".to_owned(), entry_ids.join(","))];
        self.send(
            "DELETE",
            &format!("/Playlists/{}/Items", encode_segment(id)),
            &|request| request.query_pairs(&query),
        )
        .map(drop)
    }

    fn delete_playlist(&self, id: &str) -> Result<()> {
        self.send(
            "DELETE",
            &format!("/Items/{}", encode_segment(id)),
            &|request| request,
        )
        .map(drop)
    }

    fn search(&self, query: &str, limit: usize) -> Result<SearchResults> {
        let user_id = self.user_id()?;
        let items = format!("/Users/{}/Items", encode_segment(&user_id));
        let run = |types: &str| -> Result<Vec<Value>> {
            let mut params = self.item_query(types, None);
            params.push(("SearchTerm".into(), query.to_owned()));
            params.push(("Limit".into(), limit.to_string()));
            let response = self.get_json(&items, &params)?;
            Ok(list(&response, "Items").into_iter().cloned().collect())
        };
        let artists = self.get_json(
            "/Artists",
            &[
                ("UserId".into(), user_id.clone()),
                ("SearchTerm".into(), query.to_owned()),
                ("Limit".into(), limit.to_string()),
            ],
        )?;
        Ok(SearchResults {
            artists: list(&artists, "Items")
                .into_iter()
                .map(artist_from)
                .collect(),
            albums: run("MusicAlbum")?.iter().map(album_from).collect(),
            tracks: run("Audio")?.iter().map(track_from).collect(),
        })
    }

    fn artist_info(&self, artist_id: &str) -> Result<ArtistInfo> {
        let item = self.item(artist_id)?;
        let similar = self.get_json(
            &format!("/Artists/{}/Similar", encode_segment(artist_id)),
            &[
                ("UserId".into(), self.user_id()?),
                ("Limit".into(), "20".into()),
            ],
        );
        let similar = match similar {
            Ok(value) => value,
            // Older servers only have the generic endpoint.
            Err(ProviderError::NotFound(_)) => self.get_json(
                &format!("/Items/{}/Similar", encode_segment(artist_id)),
                &[
                    ("UserId".into(), self.user_id()?),
                    ("Limit".into(), "20".into()),
                ],
            )?,
            Err(error) => return Err(error),
        };
        Ok(ArtistInfo {
            biography: s(&item, "Overview"),
            image_url: primary_image(&item).map(|id| {
                format!(
                    "{}/Items/{}/Images/Primary",
                    self.base(),
                    encode_segment(&id)
                )
            }),
            musicbrainz_id: provider_id(&item, "MusicBrainzArtist"),
            lastfm_url: None,
            similar: list(&similar, "Items")
                .into_iter()
                .map(artist_from)
                .collect(),
        })
    }

    fn similar_tracks(&self, _kind: ItemKind, id: &str, limit: usize) -> Result<Vec<RemoteTrack>> {
        let response = self.get_json(
            &format!("/Items/{}/InstantMix", encode_segment(id)),
            &[
                ("UserId".into(), self.user_id()?),
                ("Limit".into(), limit.to_string()),
                ("Fields".into(), FIELDS.into()),
            ],
        )?;
        Ok(list(&response, "Items")
            .into_iter()
            .map(track_from)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::Credentials;

    fn provider() -> Jellyfin {
        Jellyfin::new(ProviderConfig::new(
            "j",
            "Jelly",
            Credentials::new("http://h", "u", "p"),
        ))
    }

    #[test]
    fn authorization_header_includes_device_and_token() {
        let header = provider().authorization(Some("abc"));
        assert!(header.starts_with("MediaBrowser Client=\"Overture\""));
        assert!(header.contains("DeviceId="));
        assert!(header.ends_with("Token=\"abc\""));
        assert!(!provider().authorization(None).contains("Token"));
    }

    #[test]
    fn session_debug_hides_token() {
        let session = JellyfinSession {
            access_token: Secret::new("topsecret"),
            user_id: "u".into(),
            server_id: None,
        };
        assert!(!format!("{session:?}").contains("topsecret"));
    }

    #[test]
    fn parses_lyrics_with_ticks() {
        let value = json!({"Metadata": {"IsSynced": true, "Offset": 0},
            "Lyrics": [{"Text": "one", "Start": 12_340_000}, {"Text": "two", "Start": 20_000_000}]});
        let lyrics = lyrics_from(&value);
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines[0].start_ms, Some(1234));
        assert_eq!(lyrics.lines[1].text, "two");
    }
}
