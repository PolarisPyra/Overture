//! Metadata and images fetched from online services.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

use crate::secrets::SecretRef;

/// A place artwork and artist images come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSource {
    /// Pictures embedded in the audio files.
    Embedded,
    /// `cover.jpg`, `folder.png` and similar files next to the tracks.
    Folder,
    /// The media server a remote track comes from.
    Provider,
    /// Cover Art Archive, through `MusicBrainz`.
    CoverArtArchive,
    /// Deezer's public API.
    Deezer,
    /// Last.fm.
    LastFm,
    /// fanart.tv (needs an API key).
    FanartTv,
    /// `TheAudioDB`.
    TheAudioDb,
}

/// Online metadata lookups.
///
/// API keys are not part of Overture; the user enters their own and they are
/// kept in the keyring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnlineSettings {
    /// Whether artist biographies, similar artists and images are fetched.
    pub artist_info: bool,
    /// Whether album descriptions are fetched.
    pub album_info: bool,
    /// Whether missing album artwork is fetched.
    pub fetch_artwork: bool,
    /// Keyring entry holding the Last.fm API key.
    pub lastfm_api_key: Option<SecretRef>,
    /// Keyring entry holding the Last.fm API shared secret.
    pub lastfm_api_secret: Option<SecretRef>,
    /// Keyring entry holding the fanart.tv API key.
    pub fanart_api_key: Option<SecretRef>,
    /// Album artwork sources, tried in order.
    pub artwork_sources: Vec<ImageSource>,
    /// Artist image sources, tried in order.
    pub artist_image_sources: Vec<ImageSource>,
    /// Whether lookups run on a metered connection.
    pub allow_metered: bool,
}

impl Default for OnlineSettings {
    fn default() -> Self {
        Self {
            artist_info: false,
            album_info: false,
            fetch_artwork: false,
            lastfm_api_key: None,
            lastfm_api_secret: None,
            fanart_api_key: None,
            artwork_sources: vec![
                ImageSource::Embedded,
                ImageSource::Folder,
                ImageSource::Provider,
                ImageSource::CoverArtArchive,
                ImageSource::Deezer,
            ],
            artist_image_sources: vec![
                ImageSource::Folder,
                ImageSource::Provider,
                ImageSource::Deezer,
                ImageSource::FanartTv,
                ImageSource::TheAudioDb,
            ],
            allow_metered: true,
        }
    }
}
