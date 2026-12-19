//! Kodi media center through its JSON-RPC API.
//!
//! The Kodi web server must be enabled (Settings, Services, Control, "Allow remote control via
//! HTTP"). Requests go to `{url}/jsonrpc` with HTTP basic authentication. Files stream through
//! the web server's `/vfs/` handler and artwork through `/image/`.
//!
//! Kodi's library has no change feed, so [`SyncMode::Since`] runs a full sync. Music
//! playlists are the `.m3u`/`.xsp` files in `special://profile/playlists/music`; they are
//! synchronized read-only.

// Rust guideline compliant 2026-10-09

use std::path::Path;

use serde_json::{Value, json};

use crate::credentials::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::http::Http;
use crate::json::{f, i, i32_, list, path, s, strings, u, u32_};
use crate::lyrics::parse_lrc;
use crate::model::{
    Capabilities, DownloadKind, ItemKind, Lyrics, PlaybackReport, PlaybackState, PlaylistEntry,
    ProviderKind, RemoteAlbum, RemoteArtist, RemoteGenre, RemotePlaylist, RemoteTrack,
    SearchResults, ServerInfo, StreamOptions, StreamSource, SyncEvent, SyncMode, SyncPhase,
    SyncSummary, Transfer, stars_from_scale,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{encode_segment, has_more_pages, now_unix};

/// Items per JSON-RPC page.
const PAGE_SIZE: usize = 1000;

/// Directory holding the user's music playlists.
const PLAYLIST_DIR: &str = "special://profile/playlists/music";

const SONG_PROPERTIES: &[&str] = &[
    "title",
    "artist",
    "artistid",
    "albumartist",
    "albumartistid",
    "album",
    "albumid",
    "track",
    "disc",
    "duration",
    "year",
    "genre",
    "file",
    "thumbnail",
    "userrating",
    "playcount",
    "lastplayed",
    "dateadded",
    "musicbrainztrackid",
    "comment",
];

const ALBUM_PROPERTIES: &[&str] = &[
    "title",
    "artist",
    "artistid",
    "year",
    "genre",
    "thumbnail",
    "userrating",
    "playcount",
    "dateadded",
    "musicbrainzalbumid",
    "displayartist",
];

const ARTIST_PROPERTIES: &[&str] = &[
    "thumbnail",
    "musicbrainzartistid",
    "description",
    "sortname",
];

/// A Kodi instance.
#[derive(Debug)]
pub struct Kodi {
    config: ProviderConfig,
    http: Http,
}

impl Kodi {
    /// Creates a provider for the Kodi web server at the credentials URL.
    #[must_use]
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            http: Http::new(&config.http),
            config,
        }
    }

    fn auth_headers(&self) -> Vec<(String, String)> {
        let credentials = &self.config.credentials;
        if credentials.username.is_empty() {
            return Vec::new();
        }
        use base64::Engine as _;
        let raw = format!("{}:{}", credentials.username, credentials.password_str());
        vec![(
            "Authorization".into(),
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(raw)
            ),
        )]
    }

    /// Calls a JSON-RPC method and returns its `result`.
    fn rpc(&self, method: &str, params: Value) -> Result<Value> {
        let body = json!({"jsonrpc": "2.0", "method": method, "params": params, "id": 1});
        let response: Value = self
            .http
            .post(&format!("{}/jsonrpc", self.config.credentials.base_url()))
            .headers(&self.auth_headers())
            .json_body(&body)
            .json()?;
        if let Some(error) = response.get("error") {
            return Err(ProviderError::Server {
                code: i(error, "code").unwrap_or(0),
                message: s(error, "message").unwrap_or_else(|| "JSON-RPC error".into()),
            });
        }
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    fn paged(
        &self,
        method: &str,
        key: &str,
        params: &Value,
        cancel: &CancelToken,
        page: &mut crate::json::PageSink<'_>,
    ) -> Result<()> {
        let mut fetched = 0_u64;
        loop {
            cancel.check()?;
            let mut params = params.clone();
            params["limits"] = json!({"start": fetched, "end": fetched + PAGE_SIZE as u64});
            let result = self.rpc(method, params)?;
            let items: Vec<Value> = list(&result, key).into_iter().cloned().collect();
            let total = path(&result, &["limits"]).and_then(|limits| u(limits, "total"));
            fetched += items.len() as u64;
            page(&items, fetched, total);
            if !has_more_pages(fetched, items.len(), PAGE_SIZE, total) {
                return Ok(());
            }
        }
    }

    fn file_url(&self, file: &str) -> String {
        format!(
            "{}/vfs/{}",
            self.config.credentials.base_url(),
            encode_segment(file)
        )
    }

    fn song(&self, track_id: &str, properties: &[&str]) -> Result<Value> {
        let result = self.rpc(
            "AudioLibrary.GetSongDetails",
            json!({"songid": parse_id(track_id)?, "properties": properties}),
        )?;
        result
            .get("songdetails")
            .cloned()
            .ok_or_else(|| ProviderError::NotFound(format!("song {track_id}")))
    }

    fn stream_source(&self, track_id: &str) -> Result<StreamSource> {
        let song = self.song(track_id, &["file"])?;
        let file = s(&song, "file").ok_or_else(|| ProviderError::protocol("song without file"))?;
        Ok(StreamSource {
            url: self.file_url(&file),
            headers: self.auth_headers(),
            transcoded: false,
            format: crate::util::extension(&file),
        })
    }

    fn sync_playlists(&self, emitter: &mut Emitter<'_>, cancel: &CancelToken) -> Result<()> {
        let result = self.rpc(
            "Files.GetDirectory",
            json!({"directory": PLAYLIST_DIR, "media": "music"}),
        );
        let files = match result {
            Ok(result) => list(&result, "files")
                .into_iter()
                .cloned()
                .collect::<Vec<_>>(),
            // A missing playlist directory is reported as an invalid parameter.
            Err(ProviderError::Server { .. }) => Vec::new(),
            Err(error) => return Err(error),
        };
        let mut playlists = Vec::new();
        for file in files {
            cancel.check()?;
            let Some(path) = s(&file, "file") else {
                continue;
            };
            playlists.push(self.read_playlist(&path, s(&file, "label"))?);
        }
        emitter.playlists(playlists);
        Ok(())
    }

    fn read_playlist(&self, path: &str, label: Option<String>) -> Result<RemotePlaylist> {
        let result = self.rpc(
            "Files.GetDirectory",
            json!({"directory": path, "media": "music"}),
        )?;
        let entries: Vec<PlaylistEntry> = list(&result, "files")
            .into_iter()
            .filter(|item| s(item, "type").as_deref() == Some("song"))
            .filter_map(|item| s(item, "id"))
            .enumerate()
            .map(|(index, track_id)| PlaylistEntry {
                entry_id: index.to_string(),
                track_id,
            })
            .collect();
        let name = label.unwrap_or_else(|| {
            crate::util::file_stem(path.rsplit('/').next().unwrap_or(path)).to_owned()
        });
        Ok(RemotePlaylist {
            id: path.to_owned(),
            name,
            editable: false,
            track_count: u32::try_from(entries.len()).ok(),
            entries,
            ..RemotePlaylist::default()
        })
    }
}

fn parse_id(id: &str) -> Result<i64> {
    id.parse()
        .map_err(|_| ProviderError::NotFound(format!("invalid Kodi id {id}")))
}

/// Parses Kodi's `YYYY-MM-DD HH:MM:SS` local time stamps (treated as UTC).
fn kodi_time(value: &Value, key: &str) -> Option<i64> {
    s(value, key)
        .filter(|text| !text.is_empty())
        .and_then(|text| crate::util::parse_rfc3339(&text))
}

fn joined(value: &Value, key: &str) -> Option<String> {
    let parts = strings(value, key);
    (!parts.is_empty()).then(|| parts.join(", "))
}

fn first_id(value: &Value, key: &str) -> Option<String> {
    list(value, key)
        .first()
        .and_then(|id| id.as_i64())
        .map(|id| id.to_string())
}

fn rating(value: &Value) -> Option<u8> {
    f(value, "userrating").and_then(|r| stars_from_scale(r, 10.0))
}

fn track_from(value: &Value) -> RemoteTrack {
    let file = s(value, "file");
    RemoteTrack {
        id: s(value, "songid").unwrap_or_default(),
        title: s(value, "title")
            .or_else(|| s(value, "label"))
            .unwrap_or_default(),
        artist: joined(value, "artist"),
        artist_id: first_id(value, "artistid"),
        artists: strings(value, "artist"),
        album: s(value, "album").filter(|a| !a.is_empty()),
        album_id: s(value, "albumid").filter(|id| id != "0" && id != "-1"),
        album_artist: joined(value, "albumartist"),
        album_artist_id: first_id(value, "albumartistid"),
        genres: strings(value, "genre"),
        year: i32_(value, "year").filter(|y| *y > 0),
        track_number: u32_(value, "track").filter(|n| *n > 0),
        disc_number: u32_(value, "disc").filter(|n| *n > 0),
        duration_ms: u(value, "duration").map(|secs| secs * 1000),
        format: file.as_deref().and_then(crate::util::extension),
        content_type: None,
        path: file,
        cover_id: s(value, "thumbnail").filter(|t| !t.is_empty()),
        rating: rating(value),
        play_count: u32_(value, "playcount"),
        last_played: kodi_time(value, "lastplayed"),
        musicbrainz_id: s(value, "musicbrainztrackid").filter(|m| !m.is_empty()),
        comment: s(value, "comment").filter(|c| !c.is_empty()),
        created: kodi_time(value, "dateadded"),
        ..RemoteTrack::default()
    }
}

fn album_from(value: &Value) -> RemoteAlbum {
    RemoteAlbum {
        id: s(value, "albumid").unwrap_or_default(),
        name: s(value, "title")
            .or_else(|| s(value, "label"))
            .unwrap_or_default(),
        artist: s(value, "displayartist").or_else(|| joined(value, "artist")),
        artist_id: first_id(value, "artistid"),
        year: i32_(value, "year").filter(|y| *y > 0),
        genres: strings(value, "genre"),
        cover_id: s(value, "thumbnail").filter(|t| !t.is_empty()),
        rating: rating(value),
        play_count: u32_(value, "playcount"),
        musicbrainz_id: s(value, "musicbrainzalbumid").filter(|m| !m.is_empty()),
        created: kodi_time(value, "dateadded"),
        ..RemoteAlbum::default()
    }
}

fn artist_from(value: &Value) -> RemoteArtist {
    RemoteArtist {
        id: s(value, "artistid").unwrap_or_default(),
        name: s(value, "artist")
            .or_else(|| s(value, "label"))
            .unwrap_or_default(),
        sort_name: s(value, "sortname").filter(|n| !n.is_empty()),
        cover_id: s(value, "thumbnail").filter(|t| !t.is_empty()),
        musicbrainz_id: strings(value, "musicbrainzartistid").into_iter().next(),
        ..RemoteArtist::default()
    }
}

impl Provider for Kodi {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Kodi
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            server_metadata: true,
            http_stream: true,
            ratings: true,
            playback_reports: true,
            playlists: true,
            search: true,
            lyrics: true,
            ..Capabilities::default()
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let version = self.rpc("JSONRPC.Version", json!({}))?;
        let app = self.rpc(
            "Application.GetProperties",
            json!({"properties": ["name", "version"]}),
        )?;
        let app_version = app.get("version").map(|v| {
            format!(
                "{}.{}{}",
                u(v, "major").unwrap_or(0),
                u(v, "minor").unwrap_or(0),
                s(v, "tag")
                    .filter(|t| t != "stable")
                    .map(|t| format!("-{t}"))
                    .unwrap_or_default()
            )
        });
        let api = version.get("version").map(|v| {
            format!(
                "JSON-RPC {}.{}",
                u(v, "major").unwrap_or(0),
                u(v, "minor").unwrap_or(0)
            )
        });
        Ok(ServerInfo {
            name: s(&app, "name").unwrap_or_else(|| "Kodi".into()),
            version: app_version,
            server_id: None,
            user_id: None,
            extensions: api.into_iter().collect(),
        })
    }

    fn sync(
        &self,
        _mode: SyncMode,
        sink: &mut dyn FnMut(SyncEvent),
        cancel: &CancelToken,
    ) -> Result<SyncSummary> {
        let mut emitter = Emitter::new(sink);
        self.paged(
            "AudioLibrary.GetArtists",
            "artists",
            &json!({"properties": ARTIST_PROPERTIES, "albumartistsonly": false}),
            cancel,
            &mut |page, done, total| {
                emitter.artists(page.iter().map(artist_from).collect());
                emitter.progress(SyncPhase::Artists, done, total);
            },
        )?;
        self.paged(
            "AudioLibrary.GetAlbums",
            "albums",
            &json!({"properties": ALBUM_PROPERTIES}),
            cancel,
            &mut |page, done, total| {
                emitter.albums(page.iter().map(album_from).collect());
                emitter.progress(SyncPhase::Albums, done, total);
            },
        )?;
        let genres = self.rpc("AudioLibrary.GetGenres", json!({}))?;
        emitter.genres(
            list(&genres, "genres")
                .into_iter()
                .map(|genre| RemoteGenre {
                    id: s(genre, "genreid"),
                    name: s(genre, "label").unwrap_or_default(),
                    track_count: None,
                    album_count: None,
                })
                .collect(),
        );
        self.paged(
            "AudioLibrary.GetSongs",
            "songs",
            &json!({"properties": SONG_PROPERTIES}),
            cancel,
            &mut |page, done, total| {
                emitter.tracks(page.iter().map(track_from).collect());
                emitter.progress(SyncPhase::Tracks, done, total);
            },
        )?;
        self.sync_playlists(&mut emitter, cancel)?;
        Ok(emitter.finish(true))
    }

    fn stream(&self, track_id: &str, _options: &StreamOptions) -> Result<StreamSource> {
        self.stream_source(track_id)
    }

    fn open_stream(
        &self,
        track_id: &str,
        _options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        Ok(Box::new(RangeReader::with_http(
            self.http.clone(),
            self.stream_source(track_id)?,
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
        // Kodi cannot transcode; transcoded downloads receive the original file.
        self.http
            .download(&self.stream_source(track_id)?, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, _size: Option<u32>) -> Result<StreamSource> {
        Ok(StreamSource {
            url: format!(
                "{}/image/{}",
                self.config.credentials.base_url(),
                encode_segment(cover_id)
            ),
            headers: self.auth_headers(),
            ..StreamSource::default()
        })
    }

    fn cover_art_bytes(&self, cover_id: &str, size: Option<u32>) -> Result<Vec<u8>> {
        self.http.fetch(&self.cover_art(cover_id, size)?)
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        let song = self.song(&track.id, &["lyrics"])?;
        Ok(s(&song, "lyrics")
            .map(|text| parse_lrc(&text))
            .filter(|lyrics| !lyrics.is_empty()))
    }

    fn set_rating(&self, kind: ItemKind, id: &str, rating: Option<u8>) -> Result<()> {
        let value = rating.map_or(0, |stars| i64::from(stars.clamp(1, 5)) * 2);
        let (method, key) = match kind {
            ItemKind::Track => ("AudioLibrary.SetSongDetails", "songid"),
            ItemKind::Album => ("AudioLibrary.SetAlbumDetails", "albumid"),
            ItemKind::Artist | ItemKind::Playlist => {
                return Err(ProviderError::unsupported(
                    ProviderKind::Kodi,
                    "rating artists or playlists",
                ));
            }
        };
        self.rpc(method, json!({key: parse_id(id)?, "userrating": value}))
            .map(drop)
    }

    fn report_playback(&self, report: &PlaybackReport) -> Result<()> {
        if report.state != PlaybackState::Completed {
            // Kodi only stores play counts; other playback events have no library effect.
            return Ok(());
        }
        let song = self.song(&report.track_id, &["playcount"])?;
        let count = u(&song, "playcount").unwrap_or(0) + 1;
        let timestamp = if report.timestamp > 0 {
            report.timestamp
        } else {
            now_unix()
        };
        let played = crate::util::format_rfc3339(timestamp)
            .replace('T', " ")
            .replace('Z', "");
        self.rpc(
            "AudioLibrary.SetSongDetails",
            json!({"songid": parse_id(&report.track_id)?, "playcount": count, "lastplayed": played}),
        )
        .map(drop)
    }

    fn playlist(&self, id: &str) -> Result<RemotePlaylist> {
        self.read_playlist(id, None)
    }

    fn search(&self, query: &str, limit: usize) -> Result<SearchResults> {
        let limits = json!({"start": 0, "end": limit});
        let filter = |field: &str| json!({"field": field, "operator": "contains", "value": query});
        let artists = self.rpc(
            "AudioLibrary.GetArtists",
            json!({"properties": ARTIST_PROPERTIES, "filter": filter("artist"), "limits": limits}),
        )?;
        let albums = self.rpc(
            "AudioLibrary.GetAlbums",
            json!({"properties": ALBUM_PROPERTIES, "filter": filter("album"), "limits": limits}),
        )?;
        let songs = self.rpc(
            "AudioLibrary.GetSongs",
            json!({"properties": SONG_PROPERTIES, "filter": filter("title"), "limits": limits}),
        )?;
        Ok(SearchResults {
            artists: list(&artists, "artists")
                .into_iter()
                .map(artist_from)
                .collect(),
            albums: list(&albums, "albums")
                .into_iter()
                .map(album_from)
                .collect(),
            tracks: list(&songs, "songs").into_iter().map(track_from).collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_song() {
        let value = json!({"songid": 12, "title": "T", "artist": ["A", "B"], "artistid": [3, 4],
            "albumartist": ["A"], "albumid": 5, "album": "LP", "track": 1, "disc": 0, "duration": 61,
            "year": 2010, "genre": ["Pop"], "file": "/music/a.flac", "userrating": 6, "playcount": 2,
            "lastplayed": "2024-01-02 03:04:05", "thumbnail": "image://x/"});
        let track = track_from(&value);
        assert_eq!(track.id, "12");
        assert_eq!(track.artist.as_deref(), Some("A, B"));
        assert_eq!(track.artist_id.as_deref(), Some("3"));
        assert_eq!(track.disc_number, None);
        assert_eq!(track.duration_ms, Some(61_000));
        assert_eq!(track.format.as_deref(), Some("flac"));
        assert_eq!(track.rating, Some(3));
        assert_eq!(track.last_played, Some(1_704_164_645));
    }

    #[test]
    fn rejects_non_numeric_ids() {
        assert!(parse_id("abc").is_err());
        assert_eq!(parse_id("7").unwrap(), 7);
    }
}
