//! Equalizer profiles and other sound processing settings.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

use super::playback::clamp;

/// Center frequencies of the ten bands of [`EqMode::Graphic`], in Hz.
///
/// The ISO octave series from 31 Hz to 16 kHz. Profiles saved by earlier
/// versions use it; new ones start from [`STANDARD_BANDS`].
pub const GRAPHIC_BANDS_HZ: [f32; 10] = [
    31.0, 62.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
];

/// Frequency in Hz and quality of the bands a profile starts with.
///
/// The "Equalizer Default" configuration of Peace, the Equalizer APO front end.
const STANDARD_BANDS: [(f32, f32); 13] = [
    (10.0, 1.41),
    (21.0, 1.41),
    (42.0, 1.41),
    (83.0, 1.41),
    (166.0, 1.41),
    (333.0, 1.41),
    (577.0, 1.64),
    (1_000.0, 1.41),
    (2_000.0, 1.41),
    (4_000.0, 1.41),
    (8_000.0, 1.41),
    (16_000.0, 1.41),
    (20_000.0, 2.99),
];

/// Largest boost or cut of a graphic band, in dB.
const GRAPHIC_LIMIT_DB: f32 = 15.0;
/// Largest boost or cut of a parametric band and of the preamp, in dB.
pub const BAND_LIMIT_DB: f32 = 30.0;
/// Quality of graphic and newly added bands, about one octave wide.
const GRAPHIC_Q: f32 = 1.41;
/// Narrowest gap, in octaves, that a new band still goes into next to the chosen one.
const ROOMY_GAP_OCTAVES: f32 = 0.9;
/// Most bands one speaker choice can be given, one per third of an octave.
pub const MAX_BANDS: usize = 31;

/// Which part of a profile shapes the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqMode {
    /// The ten fixed bands of profiles from earlier versions.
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

impl FilterKind {
    /// Whether the filter's gain does anything.
    ///
    /// Pass and notch filters only have a frequency and a quality.
    #[must_use]
    pub fn has_gain(self) -> bool {
        matches!(self, Self::Peak | Self::LowShelf | Self::HighShelf)
    }
}

/// Which speaker a parametric filter acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    /// Both speakers, the default.
    #[default]
    Both,
    /// Only the left speaker.
    Left,
    /// Only the right speaker.
    Right,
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
    /// Gain in dB for peak and shelf filters, from -30 to 30.
    pub gain_db: f32,
    /// Quality factor, from 0.01 to 100.
    pub q: f32,
    /// Speaker the filter acts on.
    pub speaker: Speaker,
}

impl Default for ParametricBand {
    fn default() -> Self {
        Self {
            enabled: true,
            kind: FilterKind::Peak,
            frequency_hz: 1_000.0,
            gain_db: 0.0,
            q: std::f32::consts::FRAC_1_SQRT_2,
            speaker: Speaker::Both,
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
            q: clamp(self.q, 0.01, 100.0, std::f32::consts::FRAC_1_SQRT_2),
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
    /// Gain applied before the bands, in dB, from -30 to 30.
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

    /// A profile named `name` with the given gains at the standard bands.
    #[must_use]
    pub fn standard(name: &str, gains: [f32; 13]) -> Self {
        Self {
            name: name.to_owned(),
            mode: EqMode::Parametric,
            preamp_db: 0.0,
            graphic: [0.0; 10],
            parametric: Self::standard_bands(Speaker::Both, gains).collect(),
        }
    }

    /// A profile named `name` that changes nothing until its bands are moved.
    #[must_use]
    pub fn flat(name: &str) -> Self {
        Self::standard(name, [0.0; 13])
    }

    /// The profiles Overture ships with.
    #[must_use]
    pub fn presets() -> Vec<Self> {
        vec![
            Self::flat("Flat"),
            Self::standard(
                "Bass boost",
                [
                    0.0, 5.5, 5.0, 4.5, 3.5, 2.0, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
                ],
            ),
            Self::standard(
                "Treble boost",
                [
                    0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 2.5, 4.0, 5.0, 6.0, 0.0,
                ],
            ),
            Self::standard(
                "Vocal",
                [
                    0.0, -1.5, -2.0, -1.5, 0.0, 2.0, 2.5, 3.5, 3.0, 1.5, 0.0, -1.0, 0.0,
                ],
            ),
            Self::standard(
                "Loudness",
                [
                    0.0, 4.5, 4.5, 3.0, 1.0, -0.5, -1.0, -1.0, 0.0, 1.5, 3.5, 4.5, 0.0,
                ],
            ),
            Self::standard(
                "Rock",
                [
                    0.0, 4.0, 3.5, 3.0, 1.5, 0.0, -1.0, -0.5, 1.0, 2.5, 3.5, 4.0, 0.0,
                ],
            ),
            Self::standard(
                "Classical",
                [
                    0.0, 2.5, 2.5, 1.5, 0.5, 0.0, 0.0, 0.0, -1.0, -1.0, 1.0, 2.0, 0.0,
                ],
            ),
        ]
    }

    /// The presets of versions that had ten octave bands.
    ///
    /// "Flat" is missing, as any profile with those bands left flat is replaced.
    fn octave_presets() -> [Self; 6] {
        [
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

    /// Moves an untouched profile of an earlier version to the standard bands.
    ///
    /// That is a preset as it shipped, or any profile whose ten octave bands
    /// are all flat. Profiles the user shaped keep their bands and sound.
    fn upgraded(self) -> Self {
        if self
            .bands()
            .into_iter()
            .eq(Self::octave_bands(Speaker::Both, [0.0; 10]))
        {
            return Self {
                preamp_db: self.preamp_db,
                ..Self::flat(&self.name)
            };
        }
        if Self::octave_presets().contains(&self)
            && let Some(preset) = Self::presets().into_iter().find(|p| p.name == self.name)
        {
            return preset;
        }
        self
    }

    /// Whether `name` belongs to one of the profiles Overture ships with.
    #[must_use]
    pub fn is_preset_name(name: &str) -> bool {
        Self::presets().iter().any(|preset| preset.name == name)
    }

    /// The standard bands for `speaker`, with the given gains.
    fn standard_bands(speaker: Speaker, gains: [f32; 13]) -> impl Iterator<Item = ParametricBand> {
        STANDARD_BANDS
            .into_iter()
            .zip(gains)
            .map(move |((frequency_hz, q), gain_db)| ParametricBand {
                frequency_hz,
                gain_db,
                q,
                speaker,
                ..ParametricBand::default()
            })
    }

    /// The ten graphic bands for `speaker`, with the given gains.
    fn octave_bands(speaker: Speaker, gains: [f32; 10]) -> impl Iterator<Item = ParametricBand> {
        GRAPHIC_BANDS_HZ
            .into_iter()
            .zip(gains)
            .map(move |(frequency_hz, gain_db)| ParametricBand {
                frequency_hz,
                gain_db,
                q: GRAPHIC_Q,
                speaker,
                ..ParametricBand::default()
            })
    }

    /// The bands as parametric filters, whichever mode the profile is in.
    #[must_use]
    pub fn bands(&self) -> Vec<ParametricBand> {
        match self.mode {
            EqMode::Graphic => Self::octave_bands(Speaker::Both, self.graphic).collect(),
            EqMode::Parametric => self.parametric.clone(),
        }
    }

    /// The bands of `speaker`, free to be changed.
    ///
    /// A graphic profile becomes a parametric one that sounds the same.
    pub fn bands_mut(&mut self, speaker: Speaker) -> impl Iterator<Item = &mut ParametricBand> {
        self.make_parametric();
        self.parametric
            .iter_mut()
            .filter(move |band| band.speaker == speaker)
    }

    fn make_parametric(&mut self) {
        if self.mode == EqMode::Graphic {
            self.parametric = self.bands();
            self.graphic = [0.0; 10];
            self.mode = EqMode::Parametric;
        }
    }

    /// Adds a flat band for `speaker` after its band at `position`.
    ///
    /// The new band sits halfway to the next one. After the last band, or where
    /// the bands already sit close, it fills the widest gap instead, so adding
    /// several spreads them out. A speaker without bands gets the standard
    /// ones. Returns the new band's position, or `None` when the speaker
    /// already has [`MAX_BANDS`].
    pub fn add_band(&mut self, speaker: Speaker, position: usize) -> Option<usize> {
        self.make_parametric();
        let slots: Vec<usize> = self.slots(speaker);
        if slots.is_empty() {
            self.parametric
                .extend(Self::standard_bands(speaker, [0.0; 13]));
            return Some(0);
        }
        if slots.len() >= MAX_BANDS {
            return None;
        }
        let frequency = |position: usize| self.parametric[slots[position]].frequency_hz;
        let octaves =
            |position: usize| (frequency(position + 1) / frequency(position)).log2().abs();
        let gaps = slots.len() - 1;
        let position = if position < gaps && octaves(position) >= ROOMY_GAP_OCTAVES {
            position
        } else {
            // The lowest of equally wide gaps; without any, after the only band.
            (0..gaps)
                .rev()
                .max_by(|&a, &b| octaves(a).total_cmp(&octaves(b)))
                .unwrap_or(0)
        };
        let frequency_hz = if gaps == 0 {
            frequency(0) * 2.0
        } else {
            (frequency(position) * frequency(position + 1)).sqrt()
        };
        let band = ParametricBand {
            frequency_hz: frequency_hz.round(),
            q: GRAPHIC_Q,
            speaker,
            ..ParametricBand::default()
        };
        self.parametric
            .insert(slots[position] + 1, band.normalized());
        Some(position + 1)
    }

    /// Removes the band of `speaker` at `position`, if there is one.
    pub fn remove_band(&mut self, speaker: Speaker, position: usize) {
        self.make_parametric();
        if let Some(&slot) = self.slots(speaker).get(position) {
            self.parametric.remove(slot);
        }
    }

    /// Multiplies every gain of `speaker`, steepening or flattening the curve.
    pub fn scale_gains(&mut self, speaker: Speaker, ratio: f32) {
        for band in self.bands_mut(speaker) {
            band.gain_db = hundredths(band.gain_db * ratio);
        }
    }

    /// Raises every gain of `speaker` by `amount_db`, or lowers it when negative.
    pub fn offset_gains(&mut self, speaker: Speaker, amount_db: f32) {
        for band in self.bands_mut(speaker) {
            band.gain_db = hundredths(band.gain_db + amount_db);
        }
    }

    /// Hands every gain of `speaker` to the next band, or to the one before.
    ///
    /// Frequencies stay; the band at the end the gains move away from keeps its own.
    pub fn shift_gains(&mut self, speaker: Speaker, up: bool) {
        let mut bands: Vec<&mut ParametricBand> = self.bands_mut(speaker).collect();
        let gains: Vec<f32> = bands.iter().map(|band| band.gain_db).collect();
        for (index, band) in bands.iter_mut().enumerate() {
            let from = if up {
                index.saturating_sub(1)
            } else {
                (index + 1).min(gains.len() - 1)
            };
            band.gain_db = gains[from];
        }
    }

    /// Indexes in [`Self::parametric`] of the bands of `speaker`.
    fn slots(&self, speaker: Speaker) -> Vec<usize> {
        self.parametric
            .iter()
            .enumerate()
            .filter(|(_, band)| band.speaker == speaker)
            .map(|(index, _)| index)
            .collect()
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
                .map(|gain| clamp(gain, -GRAPHIC_LIMIT_DB, GRAPHIC_LIMIT_DB, 0.0)),
            parametric: self
                .parametric
                .iter()
                .map(ParametricBand::normalized)
                .collect(),
        }
    }
}

/// `value` rounded to hundredths and kept within the gain limits.
fn hundredths(value: f32) -> f32 {
    ((value * 100.0).round() / 100.0).clamp(-BAND_LIMIT_DB, BAND_LIMIT_DB)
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
    /// Whether the preamp is lowered as far as boosted bands would clip.
    pub eq_prevent_clipping: bool,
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
            eq_prevent_clipping: false,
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
    /// Moves every untouched profile of an earlier version to the standard bands.
    #[must_use]
    pub(crate) fn upgraded(mut self) -> Self {
        self.profiles = self.profiles.into_iter().map(EqProfile::upgraded).collect();
        self
    }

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

    /// Renames the profile `from`, keeping it active if it was.
    ///
    /// Returns `false`, changing nothing, when `from` does not exist or
    /// another profile already has the name `to`.
    pub fn rename_profile(&mut self, from: &str, to: &str) -> bool {
        if from != to && self.profile(to).is_some() {
            return false;
        }
        let Some(profile) = self.profiles.iter_mut().find(|p| p.name == from) else {
            return false;
        };
        to.clone_into(&mut profile.name);
        if self.active_profile == from {
            to.clone_into(&mut self.active_profile);
        }
        true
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
        // 4 + 30 (clamped) - 1
        assert!((profile.max_boost_db() - 33.0).abs() < 1e-6);
    }

    fn gains(profile: &EqProfile, speaker: Speaker) -> Vec<f32> {
        profile
            .bands()
            .iter()
            .filter(|band| band.speaker == speaker)
            .map(|band| band.gain_db)
            .collect()
    }

    #[test]
    fn band_tools_change_only_their_speaker() {
        let mut profile =
            EqProfile::graphic("x", [4.0, -2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 28.0]);
        assert_eq!(profile.add_band(Speaker::Left, 0), Some(0));
        profile.scale_gains(Speaker::Both, 1.25);
        assert_eq!(profile.mode, EqMode::Parametric);
        let both = gains(&profile, Speaker::Both);
        assert_eq!((both[0], both[1], both[9]), (5.0, -2.5, 30.0));
        profile.offset_gains(Speaker::Both, -0.5);
        assert_eq!(gains(&profile, Speaker::Both)[..3], [4.5, -3.0, -0.5]);
        assert_eq!(gains(&profile, Speaker::Left), [0.0; 13]);
        assert!(gains(&profile, Speaker::Right).is_empty());
    }

    #[test]
    fn shifting_moves_gains_but_not_frequencies() {
        let start = [1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 9.0];
        let mut up = EqProfile::graphic("x", start);
        up.shift_gains(Speaker::Both, true);
        assert_eq!(
            gains(&up, Speaker::Both),
            [1.0, 1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]
        );
        assert!((up.bands()[1].frequency_hz - 62.0).abs() < f32::EPSILON);
        let mut down = EqProfile::graphic("x", start);
        down.shift_gains(Speaker::Both, false);
        assert_eq!(
            gains(&down, Speaker::Both),
            [2.0, 3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 9.0, 9.0]
        );
        // Nothing to move is fine too.
        down.shift_gains(Speaker::Right, true);
    }

    #[test]
    fn bands_are_added_between_neighbors_and_removed() {
        let mut profile = EqProfile::graphic("x", [0.0; 10]);
        assert_eq!(profile.add_band(Speaker::Both, 4), Some(5));
        assert!((profile.bands()[5].frequency_hz - 707.0).abs() < 1.0);
        profile.remove_band(Speaker::Both, 5);
        profile.remove_band(Speaker::Both, 99);
        assert_eq!(profile.bands().len(), 10);
        let mut selected = 9;
        while let Some(added) = profile.add_band(Speaker::Both, selected) {
            selected = added;
        }
        let bands = profile.bands();
        assert_eq!(bands.len(), MAX_BANDS);
        // Always adding after the newest band still spreads them out.
        for pair in bands.windows(2) {
            assert!(pair[1].frequency_hz / pair[0].frequency_hz > 1.15);
        }

        let mut single = EqProfile::graphic("y", [0.0; 10]);
        for _ in 0..9 {
            single.remove_band(Speaker::Both, 1);
        }
        assert_eq!(single.add_band(Speaker::Both, 0), Some(1));
        assert!((single.bands()[1].frequency_hz - 62.0).abs() < 1.0);
    }

    #[test]
    fn renaming_keeps_the_profile_active_and_names_unique() {
        let mut dsp = DspSettings::default();
        dsp.upsert_profile(EqProfile::graphic("Mine", [1.0; 10]));
        dsp.active_profile = "Mine".to_owned();
        assert!(!dsp.rename_profile("Mine", "Flat"));
        assert!(!dsp.rename_profile("Missing", "Other"));
        assert!(dsp.rename_profile("Mine", "Yours"));
        assert_eq!(dsp.active_profile, "Yours");
        assert!(dsp.profile("Mine").is_none());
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
        dsp.profiles[0] = EqProfile::graphic("Mine", [99.0; 10]);
        dsp.volume_boost_db = -3.0;
        let dsp = dsp.normalized();
        assert!((dsp.profiles[0].graphic[0] - 15.0).abs() < f32::EPSILON);
        assert!(dsp.volume_boost_db.abs() < f32::EPSILON);
    }

    #[test]
    fn untouched_octave_profiles_move_to_the_standard_bands() {
        let mut dsp = DspSettings::default();
        assert_eq!(dsp.normalized(), dsp);
        assert_eq!(dsp.clone().upgraded(), dsp);
        let mut custom = EqProfile::graphic("Custom", [0.0; 10]);
        custom.preamp_db = -3.0;
        custom.make_parametric();
        let mut shaped = EqProfile::graphic("Rock", [1.0; 10]);
        shaped.make_parametric();
        dsp.profiles = vec![EqProfile::graphic("Flat", [0.0; 10])];
        dsp.profiles.extend(EqProfile::octave_presets());
        let presets = dsp.profiles.len();
        dsp.profiles.extend([custom, shaped.clone()]);
        let dsp = dsp.upgraded();
        assert_eq!(dsp.profiles[..presets], EqProfile::presets());
        assert_eq!(dsp.profiles[presets].bands(), EqProfile::flat("x").bands());
        assert!((dsp.profiles[presets].preamp_db + 3.0).abs() < f32::EPSILON);
        assert_eq!(dsp.profiles[presets + 1], shaped);
    }
}
