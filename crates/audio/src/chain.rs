//! The DSP chain between the decoder and the device.
//!
//! Every stage works on interleaved `f64` frames in the device format.
//! Settings live in a shared [`DspHandle`] the application updates at any
//! time; the decoder thread picks changes up at the next block. When every
//! setting is neutral the chain is skipped entirely, so samples reach the
//! device unchanged.

// Rust guideline compliant 2026-10-09

use std::sync::{
    Arc, Mutex, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use crate::{
    biquad::FilterBank,
    crossfeed::{Bs2b, Crossfeed},
    eq::{EqFilter, EqProfile, GRAPHIC_LIMIT_DB, graphic_filters},
    limiter::Limiter,
    silence::{SilenceCutter, SilenceSkip},
    stretch::{MAX_PITCH_SEMITONES, MAX_SPEED, MIN_SPEED, Stretch},
};

/// Largest volume boost, in dB.
pub const MAX_BOOST_DB: f64 = 12.0;
/// Range of the preamp, in dB either way.
pub const PREAMP_RANGE_DB: f64 = 30.0;
/// Time over which gain and balance changes glide, in seconds.
const GLIDE_SECONDS: f64 = 0.03;

/// Every user-adjustable DSP setting.
///
/// The default is neutral: no stage runs and playback is bit-perfect.
/// Out-of-range values are clamped when applied.
#[derive(Debug, Clone, PartialEq)]
pub struct DspSettings {
    /// Gain before the equalizers, in dB (±30).
    pub preamp_db: f64,
    /// Extra volume beyond full scale, 0 to +12 dB; the limiter keeps peaks safe.
    pub boost_db: f64,
    /// Whether the true-peak limiter runs while the chain is active.
    pub limiter: bool,
    /// Gains of the ten graphic bands at [`crate::eq::GRAPHIC_BANDS`], ±12 dB.
    pub graphic: [f64; 10],
    /// A parametric profile, such as one parsed from an AutoEQ file.
    pub parametric: Option<EqProfile>,
    /// Headphone crossfeed, for stereo output.
    pub crossfeed: Option<Crossfeed>,
    /// Whether stereo is folded to mono on both speakers.
    pub mono: bool,
    /// Left/right balance from -1 (left only) to 1 (right only).
    pub balance: f64,
    /// Playback speed from 0.5 to 3.0, with pitch preserved.
    pub speed: f64,
    /// Pitch shift in semitones, ±12.
    pub pitch_semitones: f64,
    /// Skipping of silent passages.
    pub skip_silence: Option<SilenceSkip>,
    /// Bit-perfect bypass: every stage is off, the other settings are kept.
    pub bypass: bool,
}

impl Default for DspSettings {
    fn default() -> Self {
        Self {
            preamp_db: 0.0,
            boost_db: 0.0,
            limiter: true,
            graphic: [0.0; 10],
            parametric: None,
            crossfeed: None,
            mono: false,
            balance: 0.0,
            speed: 1.0,
            pitch_semitones: 0.0,
            skip_silence: None,
            bypass: false,
        }
    }
}

impl DspSettings {
    /// Whether no stage would change the audio.
    #[must_use]
    pub fn is_neutral(&self) -> bool {
        self.bypass
            || self.total_gain_db() == 0.0
                && self.filters().is_empty()
                && self.crossfeed.is_none()
                && !self.mono
                && self.balance == 0.0
                && self.speed == 1.0
                && self.pitch_semitones == 0.0
                && self.skip_silence.is_none()
    }

    /// Preamp, boost and profile preamp together, clamped.
    fn total_gain_db(&self) -> f64 {
        let profile = self
            .parametric
            .as_ref()
            .map_or(0.0, |profile| profile.preamp_db);
        let preamp = self.preamp_db.clamp(-PREAMP_RANGE_DB, PREAMP_RANGE_DB);
        let boost = self.boost_db.clamp(0.0, MAX_BOOST_DB);
        finite_or_zero(preamp + boost + profile)
    }

    /// The equalizer filters, or none when together they change nothing.
    ///
    /// Flat bands stay in the list next to others, so a band dragged through
    /// 0 dB keeps its place and its history.
    fn filters(&self) -> Vec<EqFilter> {
        let mut graphic = self.graphic;
        for gain in &mut graphic {
            *gain = finite_or_zero(gain.clamp(-GRAPHIC_LIMIT_DB, GRAPHIC_LIMIT_DB));
        }
        let mut filters = graphic_filters(&graphic);
        if let Some(profile) = &self.parametric {
            filters.extend(
                profile
                    .filters
                    .iter()
                    .filter(|filter| filter.enabled)
                    .copied(),
            );
        }
        if filters.iter().all(EqFilter::is_flat) {
            filters.clear();
        }
        filters
    }

    /// Mixing matrix `[left from left, left from right, right from left, right from right]`.
    fn matrix(&self) -> [f64; 4] {
        let balance = finite_or_zero(self.balance).clamp(-1.0, 1.0);
        let left = (1.0 - balance).min(1.0);
        let right = (1.0 + balance).min(1.0);
        if self.mono {
            [left * 0.5, left * 0.5, right * 0.5, right * 0.5]
        } else {
            [left, 0.0, 0.0, right]
        }
    }
}

fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

/// Shared, live-updatable DSP settings.
///
/// Cloning the handle shares the same settings.
#[derive(Debug, Clone, Default)]
pub struct DspHandle {
    inner: Arc<DspShared>,
}

#[derive(Debug, Default)]
struct DspShared {
    generation: AtomicU64,
    settings: Mutex<Arc<DspSettings>>,
}

impl DspHandle {
    /// Replaces the settings; playback picks them up within one block.
    pub fn set(&self, settings: DspSettings) {
        *self
            .inner
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(settings);
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// The current settings.
    #[must_use]
    pub fn get(&self) -> Arc<DspSettings> {
        Arc::clone(
            &self
                .inner
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Changes the settings in place with `change`.
    pub fn update(&self, change: impl FnOnce(&mut DspSettings)) {
        let mut guard = self
            .inner
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut settings = DspSettings::clone(&guard);
        change(&mut settings);
        *guard = Arc::new(settings);
        drop(guard);
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }
}

/// The running chain for one device format.
#[derive(Debug)]
pub(crate) struct Chain {
    channels: usize,
    rate: u32,
    generation: Option<u64>,
    settings: Arc<DspSettings>,
    active: bool,
    silence: Option<SilenceCutter>,
    gain: f64,
    target_gain: f64,
    filters: Vec<EqFilter>,
    equalizer: FilterBank,
    crossfeed: Option<Bs2b>,
    matrix: [f64; 4],
    target_matrix: [f64; 4],
    stretch: Stretch,
    limiter: Option<Limiter>,
    work: Vec<f64>,
    cut: Vec<f64>,
    stretched: Vec<f64>,
}

impl Chain {
    /// A chain for `channels` interleaved channels at `rate` Hz.
    pub(crate) fn new(channels: usize, rate: u32) -> Self {
        Self {
            channels,
            rate,
            generation: None,
            settings: Arc::new(DspSettings::default()),
            active: false,
            silence: None,
            gain: 1.0,
            target_gain: 1.0,
            filters: Vec::new(),
            equalizer: FilterBank::default(),
            crossfeed: None,
            matrix: [1.0, 0.0, 0.0, 1.0],
            target_matrix: [1.0, 0.0, 0.0, 1.0],
            stretch: Stretch::new(channels, rate),
            limiter: None,
            work: Vec::new(),
            cut: Vec::new(),
            stretched: Vec::new(),
        }
    }

    /// Whether the chain was built for this format.
    pub(crate) fn fits(&self, channels: usize, rate: u32) -> bool {
        self.channels == channels && self.rate == rate
    }

    /// Picks up new settings from `handle`; cheap when nothing changed.
    pub(crate) fn sync(&mut self, handle: &DspHandle) {
        let generation = handle.generation();
        if self.generation == Some(generation) {
            return;
        }
        self.generation = Some(generation);
        self.apply(handle.get());
    }

    fn apply(&mut self, settings: Arc<DspSettings>) {
        let was_active = self.active;
        self.active = !settings.is_neutral();
        self.target_gain = 10.0_f64.powf(settings.total_gain_db() / 20.0);
        let filters = settings.filters();
        if filters != self.filters {
            self.equalizer.configure(&filters, self.channels, self.rate);
            self.filters = filters;
        }
        self.crossfeed = match (settings.crossfeed, self.channels) {
            (Some(crossfeed), 2) => {
                let mut filter = self.crossfeed.take().unwrap_or_else(Bs2b::new);
                filter.configure(crossfeed, self.rate);
                Some(filter)
            }
            _ => None,
        };
        self.target_matrix = settings.matrix();
        self.stretch.set(settings.speed, settings.pitch_semitones);
        self.silence = settings.skip_silence.map(|skip| match self.silence.take() {
            Some(cutter) if cutter.matches(self.channels, self.rate, skip) => cutter,
            _ => SilenceCutter::new(self.channels, self.rate, skip),
        });
        self.limiter = if settings.limiter && self.active {
            self.limiter
                .take()
                .or_else(|| Some(Limiter::new(self.channels, self.rate)))
        } else {
            None
        };
        if !was_active && self.active {
            // Start from the settings instead of gliding in from unity.
            self.gain = self.target_gain;
            self.matrix = self.target_matrix;
        }
        self.settings = settings;
    }

    /// Whether audio currently passes through untouched.
    pub(crate) fn is_bypassed(&self) -> bool {
        !self.active
    }

    /// The current playback speed.
    pub(crate) fn speed(&self) -> f64 {
        if self.active {
            self.stretch.speed()
        } else {
            1.0
        }
    }

    /// Frames dropped by silence skipping since the last call.
    pub(crate) fn take_skipped(&mut self) -> u64 {
        self.silence.as_mut().map_or(0, SilenceCutter::take_skipped)
    }

    /// Processes `input`, appending the result to `out`.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if !self.active {
            out.extend_from_slice(input);
            return;
        }
        self.work.clear();
        self.work
            .extend(input.iter().map(|&sample| f64::from(sample)));
        self.run(out);
    }

    fn run(&mut self, out: &mut Vec<f32>) {
        let channels = self.channels;
        if let Some(silence) = &mut self.silence {
            self.cut.clear();
            silence.process(&self.work, &mut self.cut);
            std::mem::swap(&mut self.work, &mut self.cut);
        }
        let frames = self.work.len() / channels;
        let glide = (GLIDE_SECONDS * f64::from(self.rate)).max(1.0);
        let gain_step = (self.target_gain - self.gain) / glide;
        let matrix_step: [f64; 4] =
            std::array::from_fn(|index| (self.target_matrix[index] - self.matrix[index]) / glide);
        for frame in self.work.chunks_exact_mut(channels) {
            if (self.gain - self.target_gain).abs() > gain_step.abs() {
                self.gain += gain_step;
            } else {
                self.gain = self.target_gain;
            }
            for sample in frame.iter_mut() {
                *sample *= self.gain;
            }
        }
        self.equalizer.process(&mut self.work);
        if let Some(crossfeed) = &mut self.crossfeed {
            crossfeed.process(&mut self.work);
        }
        if channels == 2 {
            for frame in self.work.as_chunks_mut::<2>().0 {
                for index in 0..4 {
                    if (self.matrix[index] - self.target_matrix[index]).abs()
                        > matrix_step[index].abs()
                    {
                        self.matrix[index] += matrix_step[index];
                    } else {
                        self.matrix[index] = self.target_matrix[index];
                    }
                }
                let [ll, lr, rl, rr] = self.matrix;
                let (left, right) = (frame[0], frame[1]);
                frame[0] = ll * left + lr * right;
                frame[1] = rl * left + rr * right;
            }
        }
        debug_assert_eq!(self.work.len(), frames * channels);
        self.stretched.clear();
        self.stretch.process(&self.work, &mut self.stretched);
        if let Some(limiter) = &mut self.limiter {
            limiter.process(&mut self.stretched);
        }
        out.extend(self.stretched.iter().map(|&sample| sample as f32));
    }

    /// Pushes out audio the stages still hold, at the end of playback.
    pub(crate) fn finish(&mut self, out: &mut Vec<f32>) {
        if !self.active {
            return;
        }
        let silence = self.silence.take();
        let tail = self.limiter.as_ref().map_or(0, Limiter::latency)
            + silence.as_ref().map_or(0, SilenceCutter::latency);
        self.work.clear();
        self.work.resize(tail * self.channels, 0.0);
        self.run(out);
        self.stretched.clear();
        self.stretch.finish(&mut self.stretched);
        if let Some(limiter) = &mut self.limiter {
            limiter.process(&mut self.stretched);
        }
        out.extend(self.stretched.iter().map(|&sample| sample as f32));
        self.silence = silence;
        self.reset();
    }

    /// Drops buffered audio, as after a seek.
    pub(crate) fn reset(&mut self) {
        self.stretch.reset();
        if self.limiter.is_some() {
            self.limiter = Some(Limiter::new(self.channels, self.rate));
        }
        if let (Some(skip), Some(_)) = (self.settings.skip_silence, &self.silence) {
            self.silence = Some(SilenceCutter::new(self.channels, self.rate, skip));
        }
    }
}

/// The speed range [`DspSettings::speed`] is clamped to.
pub const SPEED_RANGE: std::ops::RangeInclusive<f64> = MIN_SPEED..=MAX_SPEED;
/// The pitch range [`DspSettings::pitch_semitones`] is clamped to.
pub const PITCH_RANGE: std::ops::RangeInclusive<f64> = -MAX_PITCH_SEMITONES..=MAX_PITCH_SEMITONES;

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let value = (n as f32 * 0.05).sin() * 0.5;
                [value, -value]
            })
            .collect()
    }

    #[test]
    fn neutral_chain_is_bit_perfect() {
        let handle = DspHandle::default();
        let mut chain = Chain::new(2, 48_000);
        chain.sync(&handle);
        let input = tone(4_096);
        let mut out = Vec::new();
        chain.process(&input, &mut out);
        assert!(chain.is_bypassed());
        assert_eq!(out, input);
    }

    #[test]
    fn settings_changes_are_picked_up() {
        let handle = DspHandle::default();
        let mut chain = Chain::new(2, 48_000);
        chain.sync(&handle);
        handle.update(|settings| {
            settings.preamp_db = -6.0;
            settings.limiter = false;
        });
        chain.sync(&handle);
        assert!(!chain.is_bypassed());
        let input = vec![0.5_f32; 2 * 4_800];
        let mut out = Vec::new();
        chain.process(&input, &mut out);
        let last = out[out.len() - 1];
        assert!(
            (last - 0.5 * 10.0_f32.powf(-6.0 / 20.0)).abs() < 1e-4,
            "{last}"
        );
    }

    #[test]
    fn boost_is_held_under_the_ceiling() {
        let handle = DspHandle::default();
        handle.update(|settings| settings.boost_db = 12.0);
        let mut chain = Chain::new(2, 48_000);
        chain.sync(&handle);
        let mut out = Vec::new();
        chain.process(&tone(48_000), &mut out);
        let peak = out
            .iter()
            .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
        assert!(f64::from(peak) <= crate::limiter::CEILING + 1e-6, "{peak}");
    }

    #[test]
    fn balance_and_mono_mix_the_channels() {
        let settings = DspSettings {
            balance: 1.0,
            ..DspSettings::default()
        };
        assert_eq!(settings.matrix(), [0.0, 0.0, 0.0, 1.0]);
        let settings = DspSettings {
            mono: true,
            ..DspSettings::default()
        };
        assert_eq!(settings.matrix(), [0.5, 0.5, 0.5, 0.5]);
        assert!(!settings.is_neutral());
        assert!(DspSettings::default().is_neutral());
    }

    #[test]
    fn speed_shortens_the_stream() {
        let handle = DspHandle::default();
        handle.update(|settings| {
            settings.speed = 2.0;
            settings.limiter = false;
        });
        let mut chain = Chain::new(2, 48_000);
        chain.sync(&handle);
        let mut out = Vec::new();
        for block in tone(96_000).chunks(4_096) {
            chain.process(block, &mut out);
        }
        chain.finish(&mut out);
        let frames = out.len() / 2;
        assert!((frames as i64 - 48_000).abs() < 3_000, "{frames}");
        assert!((chain.speed() - 2.0).abs() < f64::EPSILON);
    }
}
