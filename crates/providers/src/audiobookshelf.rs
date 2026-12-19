//! Audiobookshelf: audiobook and podcast libraries with listening progress sync.
//!
//! Each library item (book or podcast) becomes a [`RemoteAlbum`], each of its audio files
//! (book parts) or episodes a [`RemoteTrack`], and authors become [`RemoteArtist`]s.
//! Track ids have the form `<item id>:<ino>` for book files and
//! `<item id>:<ino>:<episode id>` for podcast episodes.
//!
//! Playback reports update the server's listening progress (position within the whole book),
//! and [`Audiobookshelf::progress`] reads it back for resuming on another device.
//!
//! Authentication uses `POST /login` with the user name and password, or an API token passed
//! as [`crate::Credentials::token`].

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, RwLock};

use serde_json::{Value, json};

use crate::credentials::{ProviderConfig, Secret};
use crate::error::{ProviderError, Result};
use crate::http::Http;
use crate::json::{b, f, i, list, path, s, strings, u};
use crate::model::{
    ArtistInfo, Capabilities, DownloadKind, PlaybackReport, PlaybackState, ProviderKind,
    RemoteAlbum, RemoteArtist, RemoteGenre, RemoteTrack, SearchResults, ServerInfo, StreamOptions,
    StreamSource, SyncEvent, SyncMode, SyncPhase, SyncSummary, Transfer,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{extension, has_more_pages, mime_for_extension};

/// Library items per page.
const PAGE: usize = 100;

/// Listening progress of one book or podcast episode.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MediaProgress {
    /// Library item id.
    pub item_id: String,
    /// Podcast episode id.
    pub episode_id: Option<String>,
    /// Position within the whole book or episode, in milliseconds.
    pub position_ms: u64,
    /// Total duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Fraction listened, 0.0..=1.0.
    pub progress: f64,
    /// Whether the user finished it.
    pub finished: bool,
    /// Unix time of the last update.
    pub updated: Option<i64>,
}

/// Parsed track id.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackRef {
    item: String,
    ino: String,
    episode: Option<String>,
}

impl TrackRef {
    fn parse(id: &str) -> Result<Self> {
        let mut parts = id.splitn(3, ':');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(item), Some(ino), episode) if !item.is_empty() && !ino.is_empty() => Ok(Self {
                item: item.to_owned(),
                ino: ino.to_owned(),
                episode: episode.filter(|e| !e.is_empty()).map(str::to_owned),
            }),
            _ => Err(ProviderError::NotFound(format!(
                "invalid Audiobookshelf track id {id}"
            ))),
        }
    }
}

/// One audio file of a book, with its start offset inside the book.
#[derive(Debug, Clone, PartialEq)]
struct BookFile {
    ino: String,
    start_secs: f64,
    duration_secs: f64,
}

/// An Audiobookshelf server.
#[derive(Debug)]
pub struct Audiobookshelf {
    config: ProviderConfig,
    http: Http,
    token: RwLock<Option<Secret>>,
    /// Book layouts by item id, used to turn file positions into book positions.
    layouts: Mutex<HashMap<String, Vec<BookFile>>>,
}

impl Audiobookshelf {
    /// Creates the provider; the login happens on first use.
    #[must_use]
    pub fn new(config: ProviderConfig) -> Self {
        let token = config
            .credentials
            .token
            .clone()
            .filter(|token| !token.is_empty());
        Self {
            http: Http::new(&config.http),
            config,
            token: RwLock::new(token),
            layouts: Mutex::new(HashMap::new()),
        }
    }

    fn base(&self) -> &str {
        self.config.credentials.base_url()
    }

    /// Logs in with the user name and password and returns the API token.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Auth`] for rejected credentials.
    pub fn login(&self) -> Result<Secret> {
        let credentials = &self.config.credentials;
        if credentials.password.is_none() {
            return Err(ProviderError::Auth(
                "Audiobookshelf needs a password or an API token".into(),
            ));
        }
        let body =
            json!({"username": credentials.username, "password": credentials.password_str()});
        let response: Value = self
            .http
            .post(&format!("{}/login", self.base()))
            .json_body(&body)
            .json()?;
        // Servers since 2.26 return short-lived access tokens; older ones a permanent token.
        let token = path(&response, &["user", "accessToken"])
            .or_else(|| path(&response, &["user", "token"]))
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| ProviderError::Auth("login response without token".into()))?;
        let token = Secret::new(token);
        *self.token.write().expect("token lock poisoned") = Some(token.clone());
        Ok(token)
    }

    fn token(&self) -> Result<Secret> {
        if let Some(token) = self.token.read().expect("token lock poisoned").clone() {
            return Ok(token);
        }
        self.login()
    }

    fn auth_headers(&self) -> Result<Vec<(String, String)>> {
        Ok(vec![(
            "Authorization".to_owned(),
            format!("Bearer {}", self.token()?.expose()),
        )])
    }

    /// Sends an API request; logs in again once when the token was rejected.
    fn call(
        &self,
        method: &str,
        endpoint: &str,
        query: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let url = format!("{}{endpoint}", self.base());
        let mut retried = false;
        loop {
            let mut request = self
                .http
                .request(method, &url)
                .query_pairs(query)
                .headers(&self.auth_headers()?);
            if let Some(body) = body {
                request = request.json_body(body);
            }
            match request.bytes() {
                Err(error)
                    if error.is_auth()
                        && !retried
                        && self.config.credentials.password.is_some() =>
                {
                    retried = true;
                    self.login()?;
                }
                Err(error) => return Err(error),
                Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => return Ok(Value::Null),
                // Some endpoints answer plain "OK".
                Ok(bytes) => return Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null)),
            }
        }
    }

    fn get(&self, endpoint: &str, query: &[(String, String)]) -> Result<Value> {
        self.call("GET", endpoint, query, None)
    }

    fn libraries(&self) -> Result<Vec<Value>> {
        let response = self.get("/api/libraries", &[])?;
        Ok(list(&response, "libraries").into_iter().cloned().collect())
    }

    /// Fetches the expanded item (with audio files and episodes).
    fn item(&self, item_id: &str) -> Result<Value> {
        self.get(
            &format!("/api/items/{}", crate::util::encode_segment(item_id)),
            &[("expanded".into(), "1".into())],
        )
    }

    fn layout(&self, item_id: &str) -> Result<Vec<BookFile>> {
        if let Some(layout) = self
            .layouts
            .lock()
            .expect("layout lock poisoned")
            .get(item_id)
        {
            return Ok(layout.clone());
        }
        let item = self.item(item_id)?;
        let layout = book_layout(&item);
        self.layouts
            .lock()
            .expect("layout lock poisoned")
            .insert(item_id.to_owned(), layout.clone());
        Ok(layout)
    }

    /// Reads the listening progress of a book, or of a podcast episode.
    ///
    /// # Errors
    ///
    /// Network and auth errors; `Ok(None)` when nothing was listened to yet.
    pub fn progress(
        &self,
        item_id: &str,
        episode_id: Option<&str>,
    ) -> Result<Option<MediaProgress>> {
        let mut endpoint = format!("/api/me/progress/{}", crate::util::encode_segment(item_id));
        if let Some(episode) = episode_id {
            endpoint.push('/');
            endpoint.push_str(&crate::util::encode_segment(episode));
        }
        match self.get(&endpoint, &[]) {
            Ok(value) if value.is_object() => Ok(Some(parse_progress(&value))),
            Ok(_) | Err(ProviderError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Reads the listening progress of every item the user started.
    ///
    /// # Errors
    ///
    /// Network and auth errors.
    pub fn all_progress(&self) -> Result<Vec<MediaProgress>> {
        let me = self.get("/api/me", &[])?;
        Ok(list(&me, "mediaProgress")
            .into_iter()
            .map(parse_progress)
            .collect())
    }

    /// Converts a track position into the book (or episode) position in seconds.
    fn book_position(
        &self,
        track: &TrackRef,
        position_ms: u64,
    ) -> Result<(f64, Option<f64>, bool)> {
        let position = position_ms as f64 / 1000.0;
        if track.episode.is_some() {
            return Ok((position, None, true));
        }
        let layout = self.layout(&track.item)?;
        let total: f64 = layout.iter().map(|file| file.duration_secs).sum();
        let Some(index) = layout.iter().position(|file| file.ino == track.ino) else {
            return Ok((position, (total > 0.0).then_some(total), true));
        };
        let is_last = index + 1 == layout.len();
        Ok((
            layout[index].start_secs + position,
            (total > 0.0).then_some(total),
            is_last,
        ))
    }

    fn file_url(&self, track: &TrackRef, download: bool) -> String {
        let mut url = format!(
            "{}/api/items/{}/file/{}",
            self.base(),
            crate::util::encode_segment(&track.item),
            crate::util::encode_segment(&track.ino)
        );
        if download {
            url.push_str("/download");
        }
        url
    }

    fn source(&self, track_id: &str, download: bool) -> Result<StreamSource> {
        let track = TrackRef::parse(track_id)?;
        Ok(StreamSource {
            url: self.file_url(&track, download),
            headers: self.auth_headers()?,
            transcoded: false,
            format: None,
        })
    }

    fn sync_library(
        &self,
        library: &Value,
        since: Option<i64>,
        emitter: &mut Emitter<'_>,
        authors: &mut HashMap<String, RemoteArtist>,
        genres: &mut HashMap<String, u32>,
        cancel: &CancelToken,
    ) -> Result<()> {
        let Some(library_id) = s(library, "id") else {
            return Ok(());
        };
        let mut fetched = 0_u64;
        let mut page = 0_u64;
        loop {
            cancel.check()?;
            let mut query = vec![
                ("limit".to_owned(), PAGE.to_string()),
                ("page".to_owned(), page.to_string()),
                ("minified".to_owned(), "0".to_owned()),
            ];
            if since.is_some() {
                query.push(("sort".into(), "updatedAt".into()));
                query.push(("desc".into(), "1".into()));
            }
            let response = self.get(
                &format!(
                    "/api/libraries/{}/items",
                    crate::util::encode_segment(&library_id)
                ),
                &query,
            )?;
            let results = list(&response, "results");
            let mut albums = Vec::new();
            let mut tracks = Vec::new();
            let mut reached_old = false;
            for summary in &results {
                let updated = i(summary, "updatedAt").map(|ms| ms / 1000);
                if let (Some(since), Some(updated)) = (since, updated)
                    && updated <= since
                {
                    reached_old = true;
                    break;
                }
                // Item listings can omit audio files on some server versions; fall back to the
                // expanded item then.
                let has_media = path(summary, &["media", "audioFiles"]).is_some()
                    || path(summary, &["media", "episodes"]).is_some();
                let item = if has_media {
                    (*summary).clone()
                } else {
                    let Some(id) = s(summary, "id") else { continue };
                    self.item(&id)?
                };
                let parsed = parse_item(&item);
                for author in parsed.authors {
                    authors.entry(author.id.clone()).or_insert(author);
                }
                for genre in &parsed.album.genres {
                    *genres.entry(genre.clone()).or_default() += 1;
                }
                if let Some(id) = s(&item, "id") {
                    self.layouts
                        .lock()
                        .expect("layout lock poisoned")
                        .insert(id, book_layout(&item));
                }
                tracks.extend(parsed.tracks);
                albums.push(parsed.album);
            }
            fetched += results.len() as u64;
            emitter.albums(albums);
            emitter.tracks(tracks);
            let total = u(&response, "total");
            emitter.progress(SyncPhase::Albums, fetched, total);
            page += 1;
            if reached_old || !has_more_pages(fetched, results.len(), PAGE, total) {
                return Ok(());
            }
        }
    }
}

/// The pieces of one library item.
#[derive(Debug, Default)]
struct ParsedItem {
    album: RemoteAlbum,
    tracks: Vec<RemoteTrack>,
    authors: Vec<RemoteArtist>,
}

fn ms(secs: Option<f64>) -> Option<u64> {
    secs.filter(|s| s.is_finite() && *s >= 0.0)
        .map(|s| (s * 1000.0).round() as u64)
}

fn audio_track(file: &Value, base: RemoteTrack) -> RemoteTrack {
    let metadata = file.get("metadata").cloned().unwrap_or_default();
    let filename = s(&metadata, "filename").unwrap_or_default();
    let format = s(&metadata, "ext")
        .map(|ext| ext.trim_start_matches('.').to_lowercase())
        .or_else(|| extension(&filename));
    RemoteTrack {
        duration_ms: ms(f(file, "duration")),
        bitrate_kbps: u(file, "bitRate").map(|bps| crate::util::clamp_u32(bps / 1000)),
        channels: crate::json::u32_(file, "channels"),
        content_type: s(file, "mimeType").or_else(|| {
            format
                .as_deref()
                .and_then(mime_for_extension)
                .map(str::to_owned)
        }),
        format,
        size: u(&metadata, "size"),
        path: s(&metadata, "relPath").or_else(|| s(&metadata, "path")),
        ..base
    }
}

/// Converts an expanded (or full) library item.
fn parse_item(item: &Value) -> ParsedItem {
    let id = s(item, "id").unwrap_or_default();
    let media = item.get("media").cloned().unwrap_or_default();
    let metadata = media.get("metadata").cloned().unwrap_or_default();
    let title = s(&metadata, "title").unwrap_or_else(|| id.clone());
    let authors: Vec<RemoteArtist> = list(&metadata, "authors")
        .into_iter()
        .filter_map(|author| {
            Some(RemoteArtist {
                id: s(author, "id")?,
                name: s(author, "name")?,
                cover_id: s(author, "id").map(|id| format!("author:{id}")),
                ..RemoteArtist::default()
            })
        })
        .collect();
    let artist = s(&metadata, "authorName")
        .or_else(|| s(&metadata, "author"))
        .or_else(|| {
            (!authors.is_empty()).then(|| {
                authors
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
        });
    let artist_id = authors.first().map(|author| author.id.clone());
    let genres = strings(&metadata, "genres");
    let year = s(&metadata, "publishedYear")
        .or_else(|| s(&metadata, "releaseDate").map(|date| date.chars().take(4).collect()))
        .and_then(|year| year.parse().ok());
    let created = i(item, "addedAt").map(|ms| ms / 1000);
    let modified = i(item, "updatedAt").map(|ms| ms / 1000);
    let base = RemoteTrack {
        album: Some(title.clone()),
        album_id: Some(id.clone()),
        artist: artist.clone(),
        artist_id: artist_id.clone(),
        album_artist: artist.clone(),
        album_artist_id: artist_id.clone(),
        genres: genres.clone(),
        year,
        cover_id: Some(id.clone()),
        created,
        modified,
        ..RemoteTrack::default()
    };
    let mut tracks = Vec::new();
    let mut files: Vec<&Value> = list(&media, "audioFiles")
        .into_iter()
        .filter(|file| b(file, "exclude") != Some(true) && b(file, "invalid") != Some(true))
        .collect();
    files.sort_by_key(|file| u(file, "index").unwrap_or(u64::MAX));
    let single = files.len() == 1;
    for (position, file) in files.iter().enumerate() {
        let Some(ino) = s(file, "ino") else { continue };
        let metadata = file.get("metadata").cloned().unwrap_or_default();
        let file_title = path(file, &["metaTags", "tagTitle"])
            .and_then(Value::as_str)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                s(&metadata, "filename").map(|name| crate::util::file_stem(&name).to_owned())
            });
        let track = RemoteTrack {
            id: format!("{id}:{ino}"),
            title: if single {
                title.clone()
            } else {
                file_title.unwrap_or_else(|| format!("{title} {}", position + 1))
            },
            track_number: crate::util::clamp_u32(position as u64 + 1).into(),
            disc_number: crate::json::u32_(file, "discNumFromMeta"),
            ..base.clone()
        };
        tracks.push(audio_track(file, track));
    }
    let mut episodes = list(&media, "episodes");
    episodes.sort_by_key(|episode| i(episode, "publishedAt").unwrap_or(0));
    for episode in episodes {
        let (Some(episode_id), Some(file)) = (s(episode, "id"), episode.get("audioFile")) else {
            continue;
        };
        let Some(ino) = s(file, "ino") else { continue };
        let track = RemoteTrack {
            id: format!("{id}:{ino}:{episode_id}"),
            title: s(episode, "title").unwrap_or_else(|| episode_id.clone()),
            track_number: crate::json::u32_(episode, "episode")
                .or_else(|| crate::json::u32_(episode, "index")),
            comment: s(episode, "subtitle"),
            created: i(episode, "publishedAt").map(|ms| ms / 1000).or(created),
            ..base.clone()
        };
        tracks.push(audio_track(file, track));
    }
    let album = RemoteAlbum {
        id: id.clone(),
        name: title,
        artist,
        artist_id,
        year,
        genres,
        track_count: Some(crate::util::clamp_u32(tracks.len() as u64)),
        duration_ms: ms(f(&media, "duration"))
            .or_else(|| Some(tracks.iter().filter_map(|t| t.duration_ms).sum())),
        cover_id: Some(id),
        created,
        modified,
        ..RemoteAlbum::default()
    };
    ParsedItem {
        album,
        tracks,
        authors,
    }
}

/// Start offsets of the audio files of a book, in playback order.
fn book_layout(item: &Value) -> Vec<BookFile> {
    let media = item.get("media").cloned().unwrap_or_default();
    let mut files: Vec<&Value> = list(&media, "audioFiles")
        .into_iter()
        .filter(|file| b(file, "exclude") != Some(true) && b(file, "invalid") != Some(true))
        .collect();
    files.sort_by_key(|file| u(file, "index").unwrap_or(u64::MAX));
    let mut start = 0.0;
    files
        .into_iter()
        .filter_map(|file| {
            let duration = f(file, "duration").unwrap_or(0.0);
            let entry = BookFile {
                ino: s(file, "ino")?,
                start_secs: start,
                duration_secs: duration,
            };
            start += duration;
            Some(entry)
        })
        .collect()
}

fn parse_progress(value: &Value) -> MediaProgress {
    MediaProgress {
        item_id: s(value, "libraryItemId").unwrap_or_default(),
        episode_id: s(value, "episodeId"),
        position_ms: ms(f(value, "currentTime")).unwrap_or(0),
        duration_ms: ms(f(value, "duration")).filter(|d| *d > 0),
        progress: f(value, "progress").unwrap_or(0.0).clamp(0.0, 1.0),
        finished: b(value, "isFinished").unwrap_or(false),
        updated: i(value, "lastUpdate").map(|ms| ms / 1000),
    }
}

impl Provider for Audiobookshelf {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Audiobookshelf
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            server_metadata: true,
            incremental_sync: true,
            http_stream: true,
            playback_reports: true,
            search: true,
            artist_info: true,
            ..Capabilities::default()
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let status: Value = self.http.get(&format!("{}/status", self.base())).json()?;
        let me = self.get("/api/me", &[])?;
        Ok(ServerInfo {
            name: "Audiobookshelf".into(),
            version: s(&status, "serverVersion"),
            server_id: None,
            user_id: s(&me, "id"),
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
        let mut authors = HashMap::new();
        let mut genres = HashMap::new();
        for library in self.libraries()? {
            self.sync_library(
                &library,
                since,
                &mut emitter,
                &mut authors,
                &mut genres,
                cancel,
            )?;
        }
        let mut authors: Vec<RemoteArtist> = authors.into_values().collect();
        authors.sort_by(|a, b| a.name.cmp(&b.name));
        emitter.artists(authors);
        if since.is_none() {
            let mut genres: Vec<RemoteGenre> = genres
                .into_iter()
                .map(|(name, count)| RemoteGenre {
                    name,
                    album_count: Some(count),
                    ..RemoteGenre::default()
                })
                .collect();
            genres.sort_by(|a, b| a.name.cmp(&b.name));
            emitter.genres(genres);
        }
        Ok(emitter.finish(since.is_none()))
    }

    fn stream(&self, track_id: &str, _options: &StreamOptions) -> Result<StreamSource> {
        self.source(track_id, false)
    }

    fn open_stream(
        &self,
        track_id: &str,
        _options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        Ok(Box::new(RangeReader::with_http(
            self.http.clone(),
            self.source(track_id, false)?,
        )?))
    }

    fn download(
        &self,
        track_id: &str,
        _kind: &DownloadKind,
        dest: &Path,
        progress: &mut dyn FnMut(Transfer),
        cancel: &CancelToken,
    ) -> Result<u64> {
        // Audiobookshelf only transcodes inside HLS play sessions; downloads are originals.
        self.http
            .download(&self.source(track_id, true)?, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, size: Option<u32>) -> Result<StreamSource> {
        let (kind, id) = cover_id
            .strip_prefix("author:")
            .map_or(("items", cover_id), |id| ("authors", id));
        let endpoint = if kind == "authors" { "image" } else { "cover" };
        let mut url = format!(
            "{}/api/{kind}/{}/{endpoint}",
            self.base(),
            crate::util::encode_segment(id)
        );
        if let Some(size) = size {
            url.push_str(&format!("?width={size}&format=jpeg"));
        }
        Ok(StreamSource {
            url,
            headers: self.auth_headers()?,
            transcoded: false,
            format: None,
        })
    }

    fn cover_art_bytes(&self, cover_id: &str, size: Option<u32>) -> Result<Vec<u8>> {
        self.http.fetch(&self.cover_art(cover_id, size)?)
    }

    fn report_playback(&self, report: &PlaybackReport) -> Result<()> {
        let track = TrackRef::parse(&report.track_id)?;
        let (current, duration, is_last) = self.book_position(&track, report.position_ms)?;
        let duration = duration.or_else(|| report.duration_ms.map(|ms| ms as f64 / 1000.0));
        let finished = report.state == PlaybackState::Completed && is_last;
        let mut body = json!({"currentTime": current, "isFinished": finished});
        if let Some(duration) = duration.filter(|d| *d > 0.0) {
            body["duration"] = json!(duration);
            body["progress"] = json!(if finished {
                1.0
            } else {
                (current / duration).clamp(0.0, 1.0)
            });
        }
        let mut endpoint = format!(
            "/api/me/progress/{}",
            crate::util::encode_segment(&track.item)
        );
        if let Some(episode) = &track.episode {
            endpoint.push('/');
            endpoint.push_str(&crate::util::encode_segment(episode));
        }
        self.call("PATCH", &endpoint, &[], Some(&body)).map(drop)
    }

    fn search(&self, query: &str, limit: usize) -> Result<SearchResults> {
        let mut results = SearchResults::default();
        for library in self.libraries()? {
            let Some(library_id) = s(&library, "id") else {
                continue;
            };
            let params = [
                ("q".to_owned(), query.to_owned()),
                ("limit".to_owned(), limit.to_string()),
            ];
            let found = self.get(
                &format!(
                    "/api/libraries/{}/search",
                    crate::util::encode_segment(&library_id)
                ),
                &params,
            )?;
            for hit in list(&found, "book")
                .into_iter()
                .chain(list(&found, "podcast"))
            {
                let Some(item) = hit.get("libraryItem") else {
                    continue;
                };
                let parsed = parse_item(item);
                results.tracks.extend(parsed.tracks);
                results.albums.push(parsed.album);
            }
            for author in list(&found, "authors") {
                if let (Some(id), Some(name)) = (s(author, "id"), s(author, "name")) {
                    results.artists.push(RemoteArtist {
                        cover_id: Some(format!("author:{id}")),
                        id,
                        name,
                        ..RemoteArtist::default()
                    });
                }
            }
        }
        results.tracks.truncate(limit);
        results.albums.truncate(limit);
        results.artists.truncate(limit);
        Ok(results)
    }

    fn artist_info(&self, artist_id: &str) -> Result<ArtistInfo> {
        let author = self.get(
            &format!("/api/authors/{}", crate::util::encode_segment(artist_id)),
            &[],
        )?;
        let has_image = s(&author, "imagePath").is_some();
        Ok(ArtistInfo {
            biography: s(&author, "description"),
            image_url: has_image.then(|| {
                format!(
                    "{}/api/authors/{}/image",
                    self.base(),
                    crate::util::encode_segment(artist_id)
                )
            }),
            ..ArtistInfo::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Value {
        json!({
            "id": "li_1", "addedAt": 1_700_000_000_000_i64, "updatedAt": 1_700_000_500_000_i64,
            "media": {
                "duration": 7200.5,
                "metadata": {"title": "Dune", "authorName": "Frank Herbert", "authors": [{"id": "au_1", "name": "Frank Herbert"}],
                              "genres": ["Sci-Fi"], "publishedYear": "1965"},
                "audioFiles": [
                    {"index": 2, "ino": "22", "duration": 3600.25, "bitRate": 64000, "metadata": {"filename": "Dune 02.m4b", "ext": ".m4b", "size": 100}},
                    {"index": 1, "ino": "11", "duration": 3600.25, "metadata": {"filename": "Dune 01.mp3", "ext": ".mp3", "size": 90}},
                    {"index": 3, "ino": "33", "duration": 5.0, "exclude": true, "metadata": {"filename": "x.mp3"}}
                ]
            }
        })
    }

    #[test]
    fn parses_book() {
        let parsed = parse_item(&book());
        assert_eq!(parsed.album.name, "Dune");
        assert_eq!(parsed.album.year, Some(1965));
        assert_eq!(parsed.album.duration_ms, Some(7_200_500));
        assert_eq!(parsed.authors[0].id, "au_1");
        let ids: Vec<&str> = parsed.tracks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["li_1:11", "li_1:22"]);
        assert_eq!(parsed.tracks[0].title, "Dune 01");
        assert_eq!(parsed.tracks[0].format.as_deref(), Some("mp3"));
        assert_eq!(parsed.tracks[1].bitrate_kbps, Some(64));
        assert_eq!(parsed.tracks[1].track_number, Some(2));
        let layout = book_layout(&book());
        assert_eq!(layout.len(), 2);
        assert!((layout[1].start_secs - 3600.25).abs() < 1e-9);
    }

    #[test]
    fn parses_podcast_and_progress() {
        let podcast = json!({"id": "li_p", "media": {"metadata": {"title": "Show"}, "episodes": [
            {"id": "ep_2", "title": "Two", "publishedAt": 2000, "audioFile": {"ino": "9", "duration": 60.0, "metadata": {"filename": "2.mp3"}}},
            {"id": "ep_1", "title": "One", "publishedAt": 1000, "audioFile": {"ino": "8", "duration": 30.0, "metadata": {"filename": "1.mp3"}}}
        ]}});
        let parsed = parse_item(&podcast);
        assert_eq!(parsed.tracks[0].id, "li_p:8:ep_1");
        let track = TrackRef::parse(&parsed.tracks[0].id).unwrap();
        assert_eq!(track.episode.as_deref(), Some("ep_1"));
        assert!(TrackRef::parse("nocolon").is_err());

        let progress = parse_progress(
            &json!({"libraryItemId": "li_1", "currentTime": 12.5, "duration": 100, "progress": 0.125, "isFinished": false, "lastUpdate": 1_700_000_000_000_i64}),
        );
        assert_eq!(progress.position_ms, 12_500);
        assert_eq!(progress.duration_ms, Some(100_000));
        assert_eq!(progress.updated, Some(1_700_000_000));
    }
}
