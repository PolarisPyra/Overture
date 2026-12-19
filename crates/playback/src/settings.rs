//! Playback, DSP and output settings, and how they map onto the audio engine.
//!
//! The app's configuration crate depends on this one, so it converts its
//! own settings into [`Settings`] rather than this crate reading them.

// Rust guideline compliant 2026-10-09

use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use overture_audio::{
    Crossfeed, DeviceSettings, DspSettings, Ffmpeg, OutputConfig, SilenceSkip, Transition,
    eq::EqProfile,
};

use crate::{gain::GainSettings, resume::ResumeRules};

/// Crossfade length used when none is configured.
const DEFAULT_CROSSFADE: Duration = Duration::from_secs(6);

/// Key of the per-device settings used for the system default output.
pub const DEFAULT_DEVICE_KEY: &str = "default";

/// How consecutive tracks are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransitionMode {
    /// No gap and no overlap.
    #[default]
    Gapless,
    /// A fixed-length overlap.
    Crossfade,
    /// An overlap that follows the music, up to the crossfade length.
    Smart,
}

/// The equalizer in use.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Equalizer {
    /// No equalization.
    #[default]
    Off,
    /// Ten graphic bands.
    Graphic {
        /// Gain before the bands, in dB.
        preamp_db: f64,
        /// Band gains in dB, at `overture_audio::eq::GRAPHIC_BANDS`.
        bands: [f64; 10],
    },
    /// A parametric profile with its own preamp.
    Parametric(EqProfile),
}

/// Which output device plays, and how each device is driven.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OutputChoice {
    /// Device id from [`overture_audio::output_devices`]; `None` follows the default.
    pub device: Option<String>,
    /// Settings per device id; [`DEFAULT_DEVICE_KEY`] holds the default output's.
    pub devices: BTreeMap<String, DeviceSettings>,
}

impl OutputChoice {
    /// The engine output configuration for the chosen device.
    #[must_use]
    pub fn config(&self) -> OutputConfig {
        let key = self.device.as_deref().unwrap_or(DEFAULT_DEVICE_KEY);
        OutputConfig {
            device: self.device.clone(),
            settings: self.devices.get(key).copied().unwrap_or_default(),
        }
    }
}

/// Everything the player is configured with.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// How tracks are joined.
    pub transition: TransitionMode,
    /// Crossfade length, or the longest smart overlap.
    pub crossfade: Duration,
    /// Gain mode, preamp and clipping prevention.
    pub gain: GainSettings,
    /// Default playback speed for queues, 1.0 being normal.
    pub speed: f64,
    /// Pitch shift in semitones.
    pub pitch_semitones: f64,
    /// Whether silent passages are skipped.
    pub skip_silence: bool,
    /// Level below which audio counts as silence, in dBFS.
    pub silence_threshold_db: f64,
    /// Which tracks remember where they were left.
    pub resume: ResumeRules,
    /// How far into a track "previous" restarts it instead of going back.
    pub restart_after: Duration,
    /// Whether similar tracks are added when the queue runs out.
    pub smart_flow: bool,
    /// The equalizer.
    pub equalizer: Equalizer,
    /// Headphone crossfeed strength from 0 (light) to 1 (strong); `None` is off.
    pub crossfeed: Option<f64>,
    /// Left/right balance from -1 to 1.
    pub balance: f64,
    /// Whether stereo is folded to mono.
    pub mono: bool,
    /// Extra volume beyond full scale, in dB.
    pub boost_db: f64,
    /// The output device and its settings.
    pub output: OutputChoice,
    /// The ffmpeg executable; `None` looks it up on `PATH`.
    pub ffmpeg: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            transition: TransitionMode::Gapless,
            crossfade: DEFAULT_CROSSFADE,
            gain: GainSettings::default(),
            speed: 1.0,
            pitch_semitones: 0.0,
            skip_silence: false,
            silence_threshold_db: SilenceSkip::default().threshold_db,
            resume: ResumeRules::default(),
            restart_after: Duration::from_secs(3),
            smart_flow: false,
            equalizer: Equalizer::Off,
            crossfeed: None,
            balance: 0.0,
            mono: false,
            boost_db: 0.0,
            output: OutputChoice::default(),
            ffmpeg: None,
        }
    }
}

impl Settings {
    /// The engine transition for these settings.
    #[must_use]
    pub fn transition(&self) -> Transition {
        match self.transition {
            TransitionMode::Gapless => Transition::Gapless,
            TransitionMode::Crossfade => Transition::Crossfade(self.crossfade),
            TransitionMode::Smart => Transition::Smart {
                max: self.crossfade,
            },
        }
        .clamped()
    }

    /// The engine DSP settings, playing at `speed` and shifted by `pitch_semitones`.
    #[must_use]
    pub fn dsp(&self, speed: f64, pitch_semitones: f64) -> DspSettings {
        let (preamp_db, graphic, parametric) = match &self.equalizer {
            Equalizer::Off => (0.0, [0.0; 10], None),
            Equalizer::Graphic { preamp_db, bands } => (*preamp_db, *bands, None),
            Equalizer::Parametric(profile) => (0.0, [0.0; 10], Some(profile.clone())),
        };
        DspSettings {
            preamp_db,
            boost_db: self.boost_db,
            graphic,
            parametric,
            crossfeed: self.crossfeed.map(crossfeed),
            mono: self.mono,
            balance: self.balance,
            speed,
            pitch_semitones,
            skip_silence: self.skip_silence.then(|| SilenceSkip {
                threshold_db: self.silence_threshold_db,
                ..SilenceSkip::default()
            }),
            ..DspSettings::default()
        }
    }

    /// The engine's ffmpeg configuration; `None` when ffmpeg cannot be found.
    #[must_use]
    pub fn ffmpeg(&self) -> Option<Ffmpeg> {
        match &self.ffmpeg {
            Some(path) => Some(Ffmpeg::new(path.clone())),
            None => Ffmpeg::locate(),
        }
    }
}

/// Crossfeed for a strength from 0 to 1, between bs2b's light and strong presets.
#[must_use]
pub fn crossfeed(level: f64) -> Crossfeed {
    let level = if level.is_finite() {
        level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mix = |light: f64, strong: f64| light + (strong - light) * level;
    Crossfeed {
        cutoff_hz: mix(Crossfeed::LOW.cutoff_hz, Crossfeed::HIGH.cutoff_hz),
        feed_db: mix(Crossfeed::LOW.feed_db, Crossfeed::HIGH.feed_db),
    }
}

#[cfg(test)]
mod tests {
    use overture_audio::eq::EqFilter;

    use super::*;

    #[test]
    fn transitions_map_and_clamp() {
        let mut settings = Settings::default();
        assert_eq!(settings.transition(), Transition::Gapless);
        settings.transition = TransitionMode::Crossfade;
        settings.crossfade = Duration::from_secs(60);
        assert_eq!(
            settings.transition(),
            Transition::Crossfade(overture_audio::MAX_CROSSFADE)
        );
        settings.transition = TransitionMode::Smart;
        settings.crossfade = Duration::from_secs(4);
        assert_eq!(
            settings.transition(),
            Transition::Smart {
                max: Duration::from_secs(4)
            }
        );
    }

    #[test]
    fn default_settings_keep_the_chain_neutral() {
        assert!(Settings::default().dsp(1.0, 0.0).is_neutral());
    }

    #[test]
    fn dsp_carries_every_setting() {
        let profile = EqProfile {
            preamp_db: -3.0,
            filters: vec![EqFilter::peaking(1_000.0, 2.0, 1.0)],
        };
        let settings = Settings {
            equalizer: Equalizer::Parametric(profile.clone()),
            crossfeed: Some(1.0),
            balance: 0.25,
            mono: true,
            boost_db: 3.0,
            skip_silence: true,
            silence_threshold_db: -45.0,
            ..Settings::default()
        };
        let dsp = settings.dsp(1.5, 2.0);
        assert_eq!(dsp.parametric, Some(profile));
        assert_eq!(dsp.crossfeed, Some(Crossfeed::HIGH));
        assert!(dsp.mono);
        assert!((dsp.balance - 0.25).abs() < f64::EPSILON);
        assert!((dsp.boost_db - 3.0).abs() < f64::EPSILON);
        assert!((dsp.speed - 1.5).abs() < f64::EPSILON);
        assert!((dsp.pitch_semitones - 2.0).abs() < f64::EPSILON);
        assert_eq!(dsp.skip_silence.map(|skip| skip.threshold_db), Some(-45.0));

        let graphic = Settings {
            equalizer: Equalizer::Graphic {
                preamp_db: -2.0,
                bands: [1.0; 10],
            },
            ..Settings::default()
        }
        .dsp(1.0, 0.0);
        assert_eq!(graphic.graphic, [1.0; 10]);
        assert!((graphic.preamp_db + 2.0).abs() < f64::EPSILON);
        assert_eq!(graphic.parametric, None);
    }

    #[test]
    fn crossfeed_spans_the_presets() {
        assert_eq!(crossfeed(0.0), Crossfeed::LOW);
        assert_eq!(crossfeed(f64::NAN), Crossfeed::LOW);
        assert_eq!(crossfeed(2.0), Crossfeed::HIGH);
    }

    #[test]
    fn each_device_gets_its_own_settings() {
        let mut output = OutputChoice::default();
        let exclusive = DeviceSettings {
            exclusive: true,
            ..DeviceSettings::default()
        };
        output.devices.insert("alsa:dac".to_owned(), exclusive);
        assert_eq!(output.config().settings, DeviceSettings::default());
        output.device = Some("alsa:dac".to_owned());
        assert_eq!(output.config().settings, exclusive);
        assert_eq!(output.config().device.as_deref(), Some("alsa:dac"));
    }
}
