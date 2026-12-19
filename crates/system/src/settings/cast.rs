//! Playing on other devices (Chromecast, `UPnP` renderers, Kodi).

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

use super::offline::TranscodeSettings;

/// Cast and "play on" options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CastSettings {
    /// Identifier of the last device played on, offered first next time.
    pub last_target: Option<String>,
    /// Whether the network is searched for devices.
    pub discovery: bool,
    /// Whether tracks are converted for devices that cannot play the source format.
    pub transcode: bool,
    /// Conversion used when [`Self::transcode`] is on.
    pub transcode_settings: TranscodeSettings,
    /// Whether playback reconnects to [`Self::last_target`] when Overture starts.
    pub reconnect_on_start: bool,
}

impl Default for CastSettings {
    fn default() -> Self {
        Self {
            last_target: None,
            discovery: true,
            transcode: true,
            transcode_settings: TranscodeSettings {
                format: super::offline::TranscodeFormat::Mp3,
                bitrate_kbps: 320,
            },
            reconnect_on_start: false,
        }
    }
}
