//! Equalizer profiles and other sound processing settings.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

use super::playback::clamp;

/// Center frequencies of the ten graphic equalizer bands, in Hz.
///
/// The ISO octave series from 31 Hz to 16 kHz, the layout of most hardware and
/// software graphic equalizers.
pub const GRAPHIC_BANDS_HZ: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
];

/// Largest boost or cut of an equalizer band, in dB.
const BAND_LIMIT_DB: f32 = 15.0;

/// Which part of a profile shapes the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqMode {
    /// The ten fixed bands, the default.
    #[default]
    Graphic,
    /// The free list of parametric filters.
    Parametric,
}

/// The response shape of a parametric filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    /// Bell boost or cut around the frequency, the default.
    #[default]
    Peak,
    /// Shelf boosting or cutting everything below the frequency.
    LowShelf,
    /// Shelf boosting or cutting everything above the frequency.
    HighShelf,
    /// Removes content above the frequency.
    LowPass,
    /// Removes content below the frequency.
    HighPass,
    /// Removes a narrow band around the frequency.
    Notch,
    /// Keeps only a band around the frequency.
    BandPass,
}

/// One biquad filter of a parametric profile.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParametricBand {
    /// Whether the filter is applied.
    pub enabled: bool,
    /// Response shape.
    pub kind: FilterKind,
    /// Center or corner frequency in Hz, from 10 to 22000.
    pub frequency_hz: f32,
    /// Gain in dB for peak and shelf filters, from -15 to 15.
    pub gain_db: f32,
    /// Quality factor, from 0.1 to 20.
    pub q: f32,
}

impl Default for ParametricBand {
    fn default() -> Self {
        Self {
            enabled: true,
            kind: FilterKind::Peak,
            frequency_hz: 1_000.0,
            gain_db: 0.0,
            q: std::f32::consts::FRAC_1_SQRT_2,
        }
    }
}

impl ParametricBand {
    /// Returns a copy with every number clamped into its documented range.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            frequency_hz: clamp(self.frequency_hz, 10.0, 22_000.0, 1_000.0),
            gain_db: clamp(self.gain_db, -BAND_LIMIT_DB, BAND_LIMIT_DB, 0.0),
            q: clamp(self.q, 0.1, 20.0, std::f32::consts::FRAC_1_SQRT_2),
            ..*self
        }
    }
}

/// A named equalizer setting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EqProfile {
    /// Name shown in the profile list; unique within [`DspSettings::profiles`].
    pub name: String,
    /// Whether the graphic bands or the parametric filters apply.
    pub mode: EqMode,
    /// Gain applied before the bands, in dB, from -15 to 15.
    pub preamp_db: f32,
    /// Gain of each band in [`GRAPHIC_BANDS_HZ`], in dB, from -15 to 15.
    pub graphic: [f32; 10],
    /// Filters of the parametric mode, applied in order.
    pub parametric: Vec<ParametricBand>,
}

impl Default for EqProfile {
    fn default() -> Self {
        Self::graphic("Flat", [0.0; 10])
    }
}

impl EqProfile {
    /// A graphic profile named `name` with the given band gains.
    #[must_use]
    pub fn graphic(name: &str, gains: [f32; 10]) -> Self {
        Self {
            name: name.to_owned(),
            mode: EqMode::Graphic,
            preamp_db: 0.0,
            graphic: gains,
            parametric: Vec::new(),
        }
    }

    /// The profiles Overture ships with.
    #[must_use]
    pub fn presets() -> Vec<Self> {
        vec![
            Self::graphic("Flat", [0.0; 10]),
            Self::graphic(
                "Bass boost",
                [6.0, 5.0, 4.0, 2.5, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            ),
            Self::graphic(
                "Treble boost",
                [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.5, 4.0, 5.0, 6.0],
            ),
            Self::graphic(
                "Vocal",
                [-2.0, -2.0, -1.0, 1.0, 3.0, 3.5, 3.0, 1.5, 0.0, -1.0],
            ),
            Self::graphic(
                "Loudness",
                [5.0, 4.0, 2.0, 0.0, -1.0, -1.0, 0.0, 1.5, 3.5, 4.5],
            ),
            Self::graphic("Rock", [4.5, 3.5, 2.0, 0.5, -1.0, -0.5, 1.0, 2.5, 3.5, 4.0]),
            Self::graphic(
                "Classical",
                [3.0, 2.0, 1.0, 0.0, 0.0, 0.0, -1.0, -1.0, 1.0, 2.0],
            ),
        ]
    }

    /// The highest total boost the profile applies at any band, in dB.
    ///
    /// Callers use it to lower the gain so a boosted signal does not clip. For
    /// parametric profiles it sums the positive gains of overlapping filters
    /// as a conservative bound.
    #[must_use]
    pub fn max_boost_db(&self) -> f32 {
        let bands = match self.mode {
            EqMode::Graphic => self.graphic.iter().copied().fold(0.0_f32, f32::max),
            EqMode::Parametric => self
                .parametric
                .iter()
                .filter(|band| band.enabled)
                .map(|band| band.normalized().gain_db.max(0.0))
                .sum(),
        };
        (bands + self.preamp_db).max(0.0)
    }

    /// Returns a copy with every number clamped into its documented range.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            name: self.name.clone(),
            mode: self.mode,
            preamp_db: clamp(self.preamp_db, -BAND_LIMIT_DB, BAND_LIMIT_DB, 0.0),
            graphic: self
                .graphic
                .map(|gain| clamp(gain, -BAND_LIMIT_DB, BAND_LIMIT_DB, 0.0)),
            parametric: self
                .parametric
                .iter()
                .map(ParametricBand::normalized)
                .collect(),
        }
    }
}

/// Headphone crossfeed, which blends a little of each channel into the other.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Crossfeed {
    /// Whether crossfeed is applied.
    pub enabled: bool,
    /// Blend strength from 0 (none) to 1 (strong).
    pub level: f32,
}

impl Default for Crossfeed {
    fn default() -> Self {
        Self {
            enabled: false,
            level: 0.3,
        }
    }
}

/// Equalizer and other processing applied to the output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DspSettings {
    /// Whether the equalizer is applied.
    pub eq_enabled: bool,
    /// Name of the profile in [`Self::profiles`] that is applied.
    pub active_profile: String,
    /// Built-in and user profiles.
    pub profiles: Vec<EqProfile>,
    /// Headphone crossfeed.
    pub crossfeed: Crossfeed,
    /// Left/right balance from -1 (left only) to 1 (right only).
    pub balance: f32,
    /// Whether both channels are mixed down to mono.
    pub mono: bool,
    /// Extra gain after everything else, in dB, from 0 to 12.
    pub volume_boost_db: f32,
}

impl Default for DspSettings {
    fn default() -> Self {
        Self {
            eq_enabled: false,
            active_profile: "Flat".to_owned(),
            profiles: EqProfile::presets(),
            crossfeed: Crossfeed::default(),
            balance: 0.0,
            mono: false,
            volume_boost_db: 0.0,
        }
    }
}

impl DspSettings {
    /// The active profile, or `None` when the equalizer is off or the name is unknown.
    #[must_use]
    pub fn active(&self) -> Option<&EqProfile> {
        if !self.eq_enabled {
            return None;
        }
        self.profile(&self.active_profile)
    }

    /// The profile named `name`.
    #[must_use]
    pub fn profile(&self, name: &str) -> Option<&EqProfile> {
        self.profiles.iter().find(|profile| profile.name == name)
    }

    /// Adds `profile`, replacing any profile with the same name.
    pub fn upsert_profile(&mut self, profile: EqProfile) {
        match self.profiles.iter_mut().find(|p| p.name == profile.name) {
            Some(existing) => *existing = profile,
            None => self.profiles.push(profile),
        }
    }

    /// Removes the profile named `name`; returns whether one was removed.
    ///
    /// Removing the active profile makes the first remaining profile active.
    pub fn remove_profile(&mut self, name: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|profile| profile.name != name);
        if self.active_profile == name {
            self.active_profile = self
                .profiles
                .first()
                .map(|profile| profile.name.clone())
                .unwrap_or_default();
        }
        before != self.profiles.len()
    }

    /// Linear gains of the left and right channels for [`Self::balance`].
    ///
    /// Both are 1.0 at center; moving the balance attenuates only the opposite
    /// side, linearly, so centered playback is never quieter than without balance.
    #[must_use]
    pub fn balance_gains(&self) -> (f32, f32) {
        let balance = clamp(self.balance, -1.0, 1.0, 0.0);
        if balance >= 0.0 {
            (1.0 - balance, 1.0)
        } else {
            (1.0, 1.0 + balance)
        }
    }

    /// Returns a copy with every number clamped into its documented range.
    #[must_use]
    pub fn normalized(&self) -> Self {
        Self {
            profiles: self.profiles.iter().map(EqProfile::normalized).collect(),
            crossfeed: Crossfeed {
                enabled: self.crossfeed.enabled,
                level: clamp(self.crossfeed.level, 0.0, 1.0, 0.3),
            },
            balance: clamp(self.balance, -1.0, 1.0, 0.0),
            volume_boost_db: clamp(self.volume_boost_db, 0.0, 12.0, 0.0),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_profile_requires_enabled_eq() {
        let mut dsp = DspSettings::default();
        assert!(dsp.active().is_none());
        dsp.eq_enabled = true;
        assert_eq!(dsp.active().map(|p| p.name.as_str()), Some("Flat"));
        dsp.active_profile = "Missing".to_owned();
        assert!(dsp.active().is_none());
    }

    #[test]
    fn upsert_and_remove_profiles() {
        let mut dsp = DspSettings::default();
        let count = dsp.profiles.len();
        dsp.upsert_profile(EqProfile::graphic("Mine", [1.0; 10]));
        dsp.upsert_profile(EqProfile::graphic("Mine", [2.0; 10]));
        assert_eq!(dsp.profiles.len(), count + 1);
        assert_eq!(dsp.profile("Mine").map(|p| p.graphic[0]), Some(2.0));
        dsp.active_profile = "Mine".to_owned();
        assert!(dsp.remove_profile("Mine"));
        assert_eq!(dsp.active_profile, "Flat");
        assert!(!dsp.remove_profile("Mine"));
    }

    #[test]
    fn max_boost_accounts_for_preamp_and_filters() {
        let mut profile =
            EqProfile::graphic("x", [0.0, 3.0, -2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        profile.preamp_db = -1.0;
        assert!((profile.max_boost_db() - 2.0).abs() < 1e-6);
        profile.mode = EqMode::Parametric;
        profile.parametric = vec![
            ParametricBand {
                gain_db: 4.0,
                ..ParametricBand::default()
            },
            ParametricBand {
                gain_db: 40.0,
                ..ParametricBand::default()
            },
            ParametricBand {
                gain_db: 9.0,
                enabled: false,
                ..ParametricBand::default()
            },
        ];
        // 4 + 15 (clamped) - 1
        assert!((profile.max_boost_db() - 18.0).abs() < 1e-6);
    }

    #[test]
    fn balance_attenuates_the_opposite_side() {
        let mut dsp = DspSettings::default();
        assert_eq!(dsp.balance_gains(), (1.0, 1.0));
        dsp.balance = 0.25;
        assert_eq!(dsp.balance_gains(), (0.75, 1.0));
        dsp.balance = -2.0;
        assert_eq!(dsp.balance_gains(), (1.0, 0.0));
    }

    #[test]
    fn normalized_clamps_bands() {
        let mut dsp = DspSettings::default();
        dsp.profiles[0].graphic[0] = 99.0;
        dsp.volume_boost_db = -3.0;
        let dsp = dsp.normalized();
        assert!((dsp.profiles[0].graphic[0] - 15.0).abs() < f32::EPSILON);
        assert!(dsp.volume_boost_db.abs() < f32::EPSILON);
    }
}
