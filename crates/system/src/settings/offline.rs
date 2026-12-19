//! Offline copies and the streaming cache of remote tracks.

// Rust guideline compliant 2026-10-09

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Audio format offline copies are converted to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscodeFormat {
    /// Keep the source file as it is, the default.
    #[default]
    Original,
    /// Opus.
    Opus,
    /// MP3.
    Mp3,
    /// AAC in an MP4 container.
    Aac,
    /// FLAC, lossless.
    Flac,
}

/// Conversion applied to downloads and casts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscodeSettings {
    /// Target format.
    pub format: TranscodeFormat,
    /// Target bitrate in kbit/s for lossy formats, from 32 to 320.
    pub bitrate_kbps: u16,
}

impl Default for TranscodeSettings {
    fn default() -> Self {
        Self {
            format: TranscodeFormat::Original,
            bitrate_kbps: 192,
        }
    }
}

impl TranscodeSettings {
    /// The bitrate clamped to 32..=320 kbit/s.
    #[must_use]
    pub fn bitrate_kbps(&self) -> u16 {
        self.bitrate_kbps.clamp(32, 320)
    }

    /// Whether files are converted at all.
    #[must_use]
    pub fn converts(&self) -> bool {
        self.format != TranscodeFormat::Original
    }
}

/// Offline copies and the cache of streamed tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OfflineSettings {
    /// Folder offline copies are kept in, or `None` for [`crate::offline_cache_dir`].
    pub cache_dir: Option<PathBuf>,
    /// Most space offline copies may use, in MiB; zero means no limit.
    pub max_size_mb: u64,
    /// Space of the rolling cache of streamed tracks, in MiB; zero disables it.
    pub rolling_cache_mb: u64,
    /// Whether downloads and pre-caching run on a metered connection.
    pub allow_metered: bool,
    /// Conversion applied to offline copies.
    pub transcode: TranscodeSettings,
    /// Identifiers of smart rules whose matching tracks are kept offline.
    pub auto_offline_rules: Vec<String>,
    /// Upcoming queue tracks fetched ahead of time, from 0 to 20.
    pub precache_next: u8,
}

impl Default for OfflineSettings {
    fn default() -> Self {
        Self {
            cache_dir: None,
            max_size_mb: 0,
            rolling_cache_mb: 2_048,
            allow_metered: false,
            transcode: TranscodeSettings::default(),
            auto_offline_rules: Vec::new(),
            precache_next: 2,
        }
    }
}

impl OfflineSettings {
    /// The folder offline copies go to.
    #[must_use]
    pub fn cache_dir(&self) -> PathBuf {
        self.cache_dir
            .clone()
            .unwrap_or_else(crate::paths::offline_cache_dir)
    }

    /// Pre-cache count clamped to 0..=20.
    #[must_use]
    pub fn precache_next(&self) -> u8 {
        self.precache_next.min(20)
    }

    /// Whether `used_bytes` exceeds the offline size limit.
    #[must_use]
    pub fn over_limit(&self, used_bytes: u64) -> bool {
        self.max_size_mb != 0 && used_bytes > self.max_size_mb.saturating_mul(1024 * 1024)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_limit() {
        let offline = OfflineSettings {
            max_size_mb: 1,
            ..OfflineSettings::default()
        };
        assert!(!offline.over_limit(1024 * 1024));
        assert!(offline.over_limit(1024 * 1024 + 1));
        assert!(!OfflineSettings::default().over_limit(u64::MAX));
    }

    #[test]
    fn transcode_clamps() {
        let transcode = TranscodeSettings {
            format: TranscodeFormat::Opus,
            bitrate_kbps: 4000,
        };
        assert_eq!(transcode.bitrate_kbps(), 320);
        assert!(transcode.converts());
        assert!(!TranscodeSettings::default().converts());
    }
}
