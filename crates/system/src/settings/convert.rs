//! The converter's last choices, offered again next time.

// Rust guideline compliant 2026-10-09

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// What the converter used last.
///
/// Codec and quality are stored as the identifiers the library's converter
/// defines (such as `mp3` and `vbr:0`), so unknown values from a newer
/// version fall back to that converter's defaults instead of failing to load.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ConvertSettings {
    /// Target codec identifier.
    pub codec: String,
    /// Target quality identifier for that codec.
    pub quality: String,
    /// Folder converted files are written to; `None` until one is chosen.
    pub folder: Option<PathBuf>,
    /// File name pattern below the folder.
    pub pattern: String,
    /// Highest sample rate written, in Hz, or `None` to keep the source rate.
    pub max_rate: Option<u32>,
    /// Highest bit depth of lossless output, or `None` to keep the source depth.
    pub max_bits: Option<u8>,
    /// Whether cover art is embedded.
    pub embed_art: bool,
    /// Whether existing files are replaced.
    pub overwrite: bool,
}

impl Default for ConvertSettings {
    fn default() -> Self {
        Self {
            codec: "mp3".to_owned(),
            quality: "vbr:0".to_owned(),
            folder: None,
            pattern: "{album_artist}/{album}/{track} {title}".to_owned(),
            max_rate: None,
            max_bits: None,
            embed_art: true,
            overwrite: false,
        }
    }
}
