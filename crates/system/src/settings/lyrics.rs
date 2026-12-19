//! How lyrics are found and shown.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

use super::playback::clamp;

/// Horizontal alignment of lyric lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsAlignment {
    /// Flush left, the default.
    #[default]
    Left,
    /// Centered.
    Center,
    /// Flush right.
    Right,
}

/// How translated lyric lines are shown when a file carries them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationDisplay {
    /// Only the original lines.
    Hidden,
    /// The translation under each original line, the default.
    #[default]
    Below,
    /// The translation instead of the original line.
    Replace,
}

/// Lyrics display and lookup.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LyricsSettings {
    /// Whether time-synced lyrics highlight the current line.
    pub show_synced: bool,
    /// Text size in points, from 10 to 48.
    pub font_size: f32,
    /// Line alignment.
    pub alignment: LyricsAlignment,
    /// Whether the view follows the current line.
    pub auto_scroll: bool,
    /// Whether lyrics missing locally are looked up on LRCLIB.
    pub fetch_online: bool,
    /// Whether synced lyrics win over plain lyrics when both exist.
    pub prefer_synced: bool,
    /// How translations are shown.
    pub translation: TranslationDisplay,
}

impl Default for LyricsSettings {
    fn default() -> Self {
        Self {
            show_synced: true,
            font_size: 20.0,
            alignment: LyricsAlignment::Left,
            auto_scroll: true,
            fetch_online: true,
            prefer_synced: true,
            translation: TranslationDisplay::Below,
        }
    }
}

impl LyricsSettings {
    /// The font size clamped to 10..=48 points.
    #[must_use]
    pub fn font_size(&self) -> f32 {
        clamp(self.font_size, 10.0, 48.0, 20.0)
    }
}
