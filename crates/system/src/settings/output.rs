//! Where audio goes: device choice and per-device options.

// Rust guideline compliant 2026-10-09

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

/// Options remembered for one output device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSettings {
    /// Whether Overture asks for exclusive access, bypassing the system mixer.
    pub exclusive: bool,
    /// Highest sample rate sent to the device, or `None` for no limit.
    pub max_sample_rate: Option<u32>,
    /// Sample rate everything is resampled to, or `None` to follow each track.
    pub preferred_sample_rate: Option<u32>,
    /// Device buffer length in milliseconds, from 20 to 2000.
    pub buffer_ms: u32,
    /// Whether the device follows each track's sample rate, even through the mixer.
    pub match_source_rate: bool,
    /// Device period in frames, or `None` for the engine's own choice.
    ///
    /// Shorter periods react faster; longer ones survive a busy system.
    pub buffer_frames: Option<u32>,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            exclusive: false,
            max_sample_rate: None,
            preferred_sample_rate: None,
            buffer_ms: 200,
            match_source_rate: false,
            buffer_frames: None,
        }
    }
}

impl DeviceSettings {
    /// The sample rate to open the device at for a track at `track_rate`.
    ///
    /// The preferred rate wins; otherwise the track's rate, capped at the maximum.
    #[must_use]
    pub fn output_rate(&self, track_rate: u32) -> u32 {
        let rate = self.preferred_sample_rate.unwrap_or(track_rate);
        self.max_sample_rate.map_or(rate, |max| rate.min(max))
    }

    /// The buffer length clamped to 20..=2000 ms.
    #[must_use]
    pub fn buffer_ms(&self) -> u32 {
        self.buffer_ms.clamp(20, 2000)
    }
}

/// Output device selection and options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputSettings {
    /// Identifier of the chosen device, or `None` for the system default.
    pub device: Option<String>,
    /// Whether playback moves to the new system default when it changes.
    pub follow_default: bool,
    /// Options per device identifier.
    pub devices: BTreeMap<String, DeviceSettings>,
    /// Path of the `ffmpeg` binary used for formats Overture cannot decode,
    /// or `None` to search `PATH`.
    pub ffmpeg_path: Option<PathBuf>,
    /// Whether DSD is sent as `DoP` (DSD over PCM) to capable DACs.
    pub dop: bool,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            device: None,
            follow_default: true,
            devices: BTreeMap::new(),
            ffmpeg_path: None,
            dop: false,
        }
    }
}

impl OutputSettings {
    /// Options of `device`, or the defaults when none are stored.
    #[must_use]
    pub fn device_settings(&self, device: &str) -> DeviceSettings {
        self.devices.get(device).copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_rate_prefers_then_caps() {
        let device = DeviceSettings {
            max_sample_rate: Some(96_000),
            ..DeviceSettings::default()
        };
        assert_eq!(device.output_rate(192_000), 96_000);
        assert_eq!(device.output_rate(44_100), 44_100);
        let fixed = DeviceSettings {
            preferred_sample_rate: Some(48_000),
            ..DeviceSettings::default()
        };
        assert_eq!(fixed.output_rate(44_100), 48_000);
    }

    #[test]
    fn unknown_device_gets_defaults() {
        let output = OutputSettings::default();
        assert_eq!(output.device_settings("hw:1"), DeviceSettings::default());
        assert_eq!(
            DeviceSettings {
                buffer_ms: 1,
                ..DeviceSettings::default()
            }
            .buffer_ms(),
            20
        );
    }
}
