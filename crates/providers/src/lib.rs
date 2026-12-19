//! Remote music sources: media servers, network shares and cloud storage.
//!
//! Every source implements the blocking [`Provider`] trait. A provider is created from a
//! configuration holding the account credentials (secrets are passed in by the caller and
//! never logged), then used from worker threads to:
//!
//! - synchronize the remote catalog ([`Provider::sync`], full or incremental, batched and
//!   cancellable) into provider-neutral models ([`RemoteTrack`], [`RemoteAlbum`],
//!   [`RemoteArtist`], [`RemotePlaylist`], [`RemoteGenre`]);
//! - stream ([`Provider::stream`] returns a URL with headers, [`Provider::open_stream`] a
//!   seekable reader) and download tracks;
//! - fetch cover art and lyrics;
//! - write back favorites, ratings, playback reports and playlist edits.
//!
//! Sources:
//!
//! - [`subsonic::Subsonic`]: Subsonic and OpenSubsonic servers (Navidrome, Gonic, Airsonic...).
//! - [`jellyfin::Jellyfin`]: Jellyfin and Emby.
//! - [`plex::Plex`]: Plex Media Server, with the plex.tv PIN login in [`plex::PinLogin`].
//! - [`kodi::Kodi`]: Kodi's music library over JSON-RPC.
//! - [`webdav::WebDav`]: WebDAV shares.
//! - `smb::Smb`: SMB shares through libsmbclient (cargo feature `smb`).
//! - [`cloud::CloudDrive`]: Google Drive, OneDrive, Dropbox, Box and pCloud, with OAuth 2
//!   authorization code + PKCE login in [`cloud::oauth`].
//! - [`audiobookshelf::Audiobookshelf`]: Audiobookshelf libraries with progress sync.
//!
//! No async runtime is required: HTTP goes through blocking `ureq` with rustls.

// Rust guideline compliant 2026-10-09

mod credentials;
mod error;
mod files;
mod http;
mod json;
mod lyrics;
mod model;
mod provider;
mod range;
mod util;

pub mod audiobookshelf;
pub mod cloud;
pub mod jellyfin;
pub mod kodi;
pub mod plex;
#[cfg(all(feature = "smb", target_os = "linux"))]
pub mod smb;
pub mod subsonic;
pub mod webdav;

#[doc(inline)]
pub use credentials::{ClientInfo, Credentials, HttpConfig, ProviderConfig, Secret};
#[doc(inline)]
pub use error::{ProviderError, Result};
#[doc(inline)]
pub use lyrics::parse_lrc;
#[doc(inline)]
pub use model::{
    ArtistInfo, Capabilities, DownloadKind, ItemKind, LyricLine, Lyrics, PlaybackReport,
    PlaybackState, PlaylistEntry, ProviderKind, RadioStation, RemoteAlbum, RemoteArtist,
    RemoteGenre, RemotePlaylist, RemoteTrack, SearchResults, ServerInfo, StreamOptions,
    StreamSource, SyncEvent, SyncMode, SyncPhase, SyncProgress, SyncSummary, Transfer,
};
#[doc(inline)]
pub use provider::{CancelToken, Catalog, Provider, RemoteReader, collect_catalog};
#[doc(inline)]
pub use range::RangeReader;
#[doc(inline)]
pub use util::{
    AUDIO_EXTENSIONS, extension, is_audio_file, mime_for_extension, parse_http_date, parse_rfc3339,
};
