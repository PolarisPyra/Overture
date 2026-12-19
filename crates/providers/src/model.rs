//! Provider-neutral data model for remote catalogs.
//!
//! Every provider maps its server's objects into these plain structs. Identifiers are the
//! server's own ids, kept as strings, so the integration layer can store them next to the
//! provider id and call back into the provider later (streaming, rating, playlists).
//!
//! Timestamps are Unix seconds (UTC). Durations are milliseconds. Ratings use a 1..=5 star
//! scale; providers that use other scales convert on the way in and out.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::str::FromStr;

use crate::error::ProviderError;

/// The family of server or storage a provider talks to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum ProviderKind {
    /// Subsonic API servers, including OpenSubsonic ones such as Navidrome.
    Subsonic,
    /// Jellyfin media server.
    Jellyfin,
    /// Emby media server.
    Emby,
    /// Plex Media Server.
    Plex,
    /// Kodi media center through JSON-RPC.
    Kodi,
    /// WebDAV file shares.
    WebDav,
    /// SMB v2/v3 network shares.
    Smb,
    /// Google Drive.
    GoogleDrive,
    /// Microsoft OneDrive.
    OneDrive,
    /// Dropbox.
    Dropbox,
    /// Box.
    Box,
    /// pCloud.
    PCloud,
    /// Audiobookshelf.
    Audiobookshelf,
}

impl ProviderKind {
    /// All provider kinds, in a stable order suitable for menus.
    pub const ALL: [Self; 13] = [
        Self::Subsonic,
        Self::Jellyfin,
        Self::Emby,
        Self::Plex,
        Self::Kodi,
        Self::WebDav,
        Self::Smb,
        Self::GoogleDrive,
        Self::OneDrive,
        Self::Dropbox,
        Self::Box,
        Self::PCloud,
        Self::Audiobookshelf,
    ];

    /// Returns the stable machine identifier used in settings files.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subsonic => "subsonic",
            Self::Jellyfin => "jellyfin",
            Self::Emby => "emby",
            Self::Plex => "plex",
            Self::Kodi => "kodi",
            Self::WebDav => "webdav",
            Self::Smb => "smb",
            Self::GoogleDrive => "google_drive",
            Self::OneDrive => "onedrive",
            Self::Dropbox => "dropbox",
            Self::Box => "box",
            Self::PCloud => "pcloud",
            Self::Audiobookshelf => "audiobookshelf",
        }
    }

    /// Returns the human readable product name.
    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Subsonic => "Subsonic",
            Self::Jellyfin => "Jellyfin",
            Self::Emby => "Emby",
            Self::Plex => "Plex",
            Self::Kodi => "Kodi",
            Self::WebDav => "WebDAV",
            Self::Smb => "SMB",
            Self::GoogleDrive => "Google Drive",
            Self::OneDrive => "OneDrive",
            Self::Dropbox => "Dropbox",
            Self::Box => "Box",
            Self::PCloud => "pCloud",
            Self::Audiobookshelf => "Audiobookshelf",
        }
    }

    /// Returns `true` for file based sources whose tags must be read by the client.
    #[must_use]
    pub fn is_file_based(self) -> bool {
        matches!(
            self,
            Self::WebDav
                | Self::Smb
                | Self::GoogleDrive
                | Self::OneDrive
                | Self::Dropbox
                | Self::Box
                | Self::PCloud
        )
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

impl FromStr for ProviderKind {
    type Err = ProviderError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| ProviderError::protocol(format!("unknown provider kind '{s}'")))
    }
}

/// Feature flags describing what a provider can do, so the UI can hide unsupported actions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Capabilities {
    /// The server supplies tags; when `false` the client reads tags from the files.
    pub server_metadata: bool,
    /// [`crate::SyncMode::Since`] only returns changed items.
    pub incremental_sync: bool,
    /// Tracks can be streamed over HTTP with [`crate::Provider::stream`].
    pub http_stream: bool,
    /// The server can transcode (max bitrate and format options are honored).
    pub transcoding: bool,
    /// Favorites (stars, hearts) can be set.
    pub favorites: bool,
    /// Ratings can be set.
    pub ratings: bool,
    /// Plays can be reported (now playing, progress, scrobbles).
    pub playback_reports: bool,
    /// Server playlists are synchronized.
    pub playlists: bool,
    /// Server playlists can be created, edited and deleted.
    pub playlist_editing: bool,
    /// Server side search is available.
    pub search: bool,
    /// Lyrics can be fetched.
    pub lyrics: bool,
    /// Internet radio stations can be listed.
    pub radio: bool,
    /// Artist biographies and similar artists are available.
    pub artist_info: bool,
    /// Similar tracks or instant mixes are available.
    pub similar_tracks: bool,
}

/// What [`crate::Provider::test_connection`] learned about the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerInfo {
    /// Server product or display name.
    pub name: String,
    /// Server version, when reported.
    pub version: Option<String>,
    /// Stable server identifier, when reported.
    pub server_id: Option<String>,
    /// Authenticated user id, when the server has one.
    pub user_id: Option<String>,
    /// Protocol extensions announced by the server (OpenSubsonic extensions).
    pub extensions: Vec<String>,
}

/// A track (song, audiobook chapter or file) on a remote source.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteTrack {
    /// Server id used for streaming and every follow-up call.
    pub id: String,
    /// Track title. File based providers use the file name without extension.
    pub title: String,
    /// Display artist.
    pub artist: Option<String>,
    /// Server id of the primary artist.
    pub artist_id: Option<String>,
    /// All performing artists when the server lists them separately.
    pub artists: Vec<String>,
    /// Album title.
    pub album: Option<String>,
    /// Server id of the album.
    pub album_id: Option<String>,
    /// Album artist.
    pub album_artist: Option<String>,
    /// Server id of the album artist.
    pub album_artist_id: Option<String>,
    /// Genres, in server order.
    pub genres: Vec<String>,
    /// Release year.
    pub year: Option<i32>,
    /// Track number on its disc.
    pub track_number: Option<u32>,
    /// Disc number.
    pub disc_number: Option<u32>,
    /// Duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Bit rate of the original file in kbit/s.
    pub bitrate_kbps: Option<u32>,
    /// Sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Bits per sample.
    pub bit_depth: Option<u32>,
    /// Number of audio channels.
    pub channels: Option<u32>,
    /// Container or codec suffix, lowercase (`flac`, `mp3`, ...).
    pub format: Option<String>,
    /// MIME type of the original file.
    pub content_type: Option<String>,
    /// Size of the original file in bytes.
    pub size: Option<u64>,
    /// Path of the file on the server, when exposed.
    pub path: Option<String>,
    /// Id to pass to [`crate::Provider::cover_art`].
    pub cover_id: Option<String>,
    /// User rating, 1..=5.
    pub rating: Option<u8>,
    /// Whether the user marked the track as favorite.
    pub favorite: bool,
    /// Number of plays recorded by the server.
    pub play_count: Option<u32>,
    /// Last time the server recorded a play.
    pub last_played: Option<i64>,
    /// Whether the server says lyrics exist (`None` when unknown).
    pub has_lyrics: Option<bool>,
    /// Id of a sidecar `.lrc` file for file based providers.
    pub lyrics_file: Option<String>,
    /// MusicBrainz recording id.
    pub musicbrainz_id: Option<String>,
    /// Beats per minute.
    pub bpm: Option<u32>,
    /// Comment tag.
    pub comment: Option<String>,
    /// `ReplayGain` track gain in dB.
    pub replay_gain_track_db: Option<f32>,
    /// `ReplayGain` album gain in dB.
    pub replay_gain_album_db: Option<f32>,
    /// Time the item was added to the server.
    pub created: Option<i64>,
    /// Time the item last changed on the server.
    pub modified: Option<i64>,
}

/// An album on a remote server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteAlbum {
    /// Server id.
    pub id: String,
    /// Album title.
    pub name: String,
    /// Album artist.
    pub artist: Option<String>,
    /// Server id of the album artist.
    pub artist_id: Option<String>,
    /// Release year.
    pub year: Option<i32>,
    /// Genres.
    pub genres: Vec<String>,
    /// Number of tracks.
    pub track_count: Option<u32>,
    /// Total duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Id to pass to [`crate::Provider::cover_art`].
    pub cover_id: Option<String>,
    /// Whether the user marked the album as favorite.
    pub favorite: bool,
    /// User rating, 1..=5.
    pub rating: Option<u8>,
    /// Number of plays.
    pub play_count: Option<u32>,
    /// MusicBrainz release id.
    pub musicbrainz_id: Option<String>,
    /// Time the item was added to the server.
    pub created: Option<i64>,
    /// Time the item last changed on the server.
    pub modified: Option<i64>,
}

/// An artist on a remote server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteArtist {
    /// Server id.
    pub id: String,
    /// Artist name.
    pub name: String,
    /// Sort name, when the server provides one.
    pub sort_name: Option<String>,
    /// Number of albums.
    pub album_count: Option<u32>,
    /// Id to pass to [`crate::Provider::cover_art`].
    pub cover_id: Option<String>,
    /// Whether the user marked the artist as favorite.
    pub favorite: bool,
    /// User rating, 1..=5.
    pub rating: Option<u8>,
    /// MusicBrainz artist id.
    pub musicbrainz_id: Option<String>,
    /// Time the item last changed on the server.
    pub modified: Option<i64>,
}

/// One slot of a playlist.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PlaylistEntry {
    /// Server id of the slot itself (Jellyfin and Plex address entries, not tracks).
    pub entry_id: String,
    /// Server id of the track in that slot.
    pub track_id: String,
}

/// A playlist on a remote server, with its ordered entries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemotePlaylist {
    /// Server id.
    pub id: String,
    /// Playlist name.
    pub name: String,
    /// Description or comment.
    pub comment: Option<String>,
    /// Owner user name.
    pub owner: Option<String>,
    /// Whether other users can see it.
    pub public: bool,
    /// Whether the current user can edit it (`false` for smart or file playlists).
    pub editable: bool,
    /// Number of entries reported by the server.
    pub track_count: Option<u32>,
    /// Total duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Id to pass to [`crate::Provider::cover_art`].
    pub cover_id: Option<String>,
    /// Time the playlist was created.
    pub created: Option<i64>,
    /// Time the playlist last changed.
    pub modified: Option<i64>,
    /// Ordered entries.
    pub entries: Vec<PlaylistEntry>,
}

/// A genre as reported by the server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RemoteGenre {
    /// Server id, when genres are addressable.
    pub id: Option<String>,
    /// Genre name.
    pub name: String,
    /// Number of tracks.
    pub track_count: Option<u32>,
    /// Number of albums.
    pub album_count: Option<u32>,
}

/// An internet radio station.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct RadioStation {
    /// Server id.
    pub id: String,
    /// Station name.
    pub name: String,
    /// Stream URL.
    pub stream_url: String,
    /// Station home page.
    pub homepage_url: Option<String>,
}

/// Artist biography and related artists.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArtistInfo {
    /// Biography text (may contain HTML from Last.fm).
    pub biography: Option<String>,
    /// Large artist image URL.
    pub image_url: Option<String>,
    /// MusicBrainz artist id.
    pub musicbrainz_id: Option<String>,
    /// Last.fm page.
    pub lastfm_url: Option<String>,
    /// Similar artists.
    pub similar: Vec<RemoteArtist>,
}

/// Server side search results.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResults {
    /// Matching artists.
    pub artists: Vec<RemoteArtist>,
    /// Matching albums.
    pub albums: Vec<RemoteAlbum>,
    /// Matching tracks.
    pub tracks: Vec<RemoteTrack>,
}

/// One line of lyrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LyricLine {
    /// Start time in milliseconds for synced lyrics.
    pub start_ms: Option<u64>,
    /// Line text.
    pub text: String,
}

/// Lyrics for a track, synced when timestamps are present.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lyrics {
    /// Whether every line carries a timestamp.
    pub synced: bool,
    /// Lines in display order.
    pub lines: Vec<LyricLine>,
    /// ISO 639 language code, when known.
    pub language: Option<String>,
}

impl Lyrics {
    /// Builds unsynced lyrics from plain text, one line per text line.
    #[must_use]
    pub fn from_plain(text: &str) -> Self {
        Self {
            synced: false,
            lines: text
                .lines()
                .map(|line| LyricLine {
                    start_ms: None,
                    text: line.trim_end().to_owned(),
                })
                .collect(),
            language: None,
        }
    }

    /// Returns the lyrics as plain text without timestamps.
    #[must_use]
    pub fn plain_text(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Returns `true` when there is no text at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|line| line.text.trim().is_empty())
    }
}

/// The kind of item a favorite, rating or similarity request refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemKind {
    /// A track.
    Track,
    /// An album.
    Album,
    /// An artist.
    Artist,
    /// A playlist.
    Playlist,
}

/// Transcoding and seeking options for a stream request.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct StreamOptions {
    /// Maximum bit rate in kbit/s; `None` keeps the original.
    pub max_bitrate_kbps: Option<u32>,
    /// Target format (`mp3`, `opus`, `aac`, ...); `None` keeps the original.
    pub format: Option<String>,
    /// Start offset in milliseconds, honored by servers that transcode.
    pub start_offset_ms: Option<u64>,
}

impl StreamOptions {
    /// Returns options that request the original file.
    #[must_use]
    pub fn original() -> Self {
        Self::default()
    }

    /// Returns `true` when transcoding parameters are set.
    #[must_use]
    pub fn wants_transcode(&self) -> bool {
        self.max_bitrate_kbps.is_some() || self.format.is_some()
    }
}

/// An HTTP resource ready to be fetched: URL plus the headers it requires.
///
/// Headers can contain access tokens, so [`fmt::Debug`] redacts their values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct StreamSource {
    /// Absolute URL. May embed a token in its query (Subsonic, Plex).
    pub url: String,
    /// Headers that must accompany the request (authorization and similar).
    pub headers: Vec<(String, String)>,
    /// Whether the server transcodes this stream.
    pub transcoded: bool,
    /// Format of the delivered bytes, when known.
    pub format: Option<String>,
}

impl fmt::Debug for StreamSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = self.url.split('?').next().unwrap_or_default();
        let headers: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("StreamSource")
            .field("url", &url)
            .field("headers", &headers)
            .field("transcoded", &self.transcoded)
            .field("format", &self.format)
            .finish()
    }
}

/// What a playback report describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlaybackState {
    /// Playback of the track started (now playing).
    Started,
    /// Periodic position update while playing.
    Progress,
    /// Playback paused.
    Paused,
    /// Playback stopped before the end.
    Stopped,
    /// The track was played far enough to count as a play (scrobble).
    Completed,
}

/// A playback event sent back to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaybackReport {
    /// Server id of the track.
    pub track_id: String,
    /// Event kind.
    pub state: PlaybackState,
    /// Current position in milliseconds.
    pub position_ms: u64,
    /// Track duration in milliseconds, when known.
    pub duration_ms: Option<u64>,
    /// Unix time the event happened (scrobble time for [`PlaybackState::Completed`]).
    pub timestamp: i64,
}

/// Which slice of the catalog a sync should fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncMode {
    /// Fetch everything.
    Full,
    /// Fetch items changed since the given Unix time (falls back to full when unsupported).
    Since(i64),
}

/// Phase reported in sync progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncPhase {
    /// Fetching artists.
    Artists,
    /// Fetching albums.
    Albums,
    /// Fetching tracks.
    Tracks,
    /// Fetching playlists.
    Playlists,
    /// Fetching genres.
    Genres,
    /// Crawling folders of a file based source.
    Files,
}

/// Progress of a running sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SyncProgress {
    /// Current phase.
    pub phase: SyncPhase,
    /// Items processed in this phase.
    pub done: u64,
    /// Total items in this phase, when the server tells.
    pub total: Option<u64>,
}

/// Data and progress emitted while a sync runs, in batches.
#[derive(Debug, Clone, PartialEq)]
pub enum SyncEvent {
    /// Progress update.
    Progress(SyncProgress),
    /// A batch of artists.
    Artists(Vec<RemoteArtist>),
    /// A batch of albums.
    Albums(Vec<RemoteAlbum>),
    /// A batch of tracks.
    Tracks(Vec<RemoteTrack>),
    /// A batch of playlists, with entries.
    Playlists(Vec<RemotePlaylist>),
    /// A batch of genres.
    Genres(Vec<RemoteGenre>),
}

/// Outcome of a finished sync.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct SyncSummary {
    /// `true` when everything was emitted, so items not seen can be deleted locally.
    pub complete: bool,
    /// Number of artists emitted.
    pub artists: u64,
    /// Number of albums emitted.
    pub albums: u64,
    /// Number of tracks emitted.
    pub tracks: u64,
    /// Number of playlists emitted.
    pub playlists: u64,
    /// Number of genres emitted.
    pub genres: u64,
    /// Unix time to pass to the next [`SyncMode::Since`].
    pub started_at: i64,
}

/// Progress of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Transfer {
    /// Bytes written so far.
    pub bytes: u64,
    /// Total bytes, when the server tells.
    pub total: Option<u64>,
}

/// Whether a download keeps the original file or asks the server to transcode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum DownloadKind {
    /// The original file, byte for byte.
    #[default]
    Original,
    /// A transcoded copy with the given options.
    Transcoded(StreamOptions),
}

/// Converts a 0..=10 or 0..=100 scale to 1..=5 stars, `None` for unrated.
pub(crate) fn stars_from_scale(value: f64, max: f64) -> Option<u8> {
    if value <= 0.0 || max <= 0.0 {
        return None;
    }
    let stars = (value / max * 5.0).round().clamp(1.0, 5.0);
    // Clamped to 1..=5 above, so the cast is lossless.
    Some(stars as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_round_trips_through_str() {
        for kind in ProviderKind::ALL {
            assert_eq!(kind.as_str().parse::<ProviderKind>().unwrap(), kind);
        }
        assert!("nope".parse::<ProviderKind>().is_err());
        assert!(ProviderKind::Dropbox.is_file_based());
        assert!(!ProviderKind::Plex.is_file_based());
    }

    #[test]
    fn stream_source_debug_hides_secrets() {
        let source = StreamSource {
            url: "https://h/rest/stream?t=secret-token".into(),
            headers: vec![("Authorization".into(), "Bearer abc123".into())],
            transcoded: false,
            format: None,
        };
        let rendered = format!("{source:?}");
        assert!(!rendered.contains("secret-token"));
        assert!(!rendered.contains("abc123"));
        assert!(rendered.contains("Authorization"));
    }

    #[test]
    fn plain_lyrics() {
        let lyrics = Lyrics::from_plain("a\nb  \n");
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.plain_text(), "a\nb");
        assert!(!lyrics.synced);
        assert!(Lyrics::from_plain("  \n").is_empty());
    }

    #[test]
    fn star_conversion() {
        assert_eq!(stars_from_scale(10.0, 10.0), Some(5));
        assert_eq!(stars_from_scale(6.0, 10.0), Some(3));
        assert_eq!(stars_from_scale(0.0, 10.0), None);
        assert_eq!(stars_from_scale(20.0, 100.0), Some(1));
        assert_eq!(stars_from_scale(1.0, 100.0), Some(1));
    }
}
