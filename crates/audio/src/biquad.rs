//! Second-order IIR sections designed with the RBJ Audio EQ Cookbook.
//!
//! Every filter of the equalizers is one [`Coefficients`] set run in direct
//! form II transposed on `f64` samples. [`FilterBank`] runs a list of them
//! on interleaved frames and crossfades to a new design when the settings
//! change, so a moving slider never clicks.

// Rust guideline compliant 2026-10-09

use std::f64::consts::PI;

use crate::eq::{EqFilter, FilterKind, Width};

/// Highest usable center frequency, as a fraction of the sample rate.
///
/// The cookbook formulas break down at Nyquist; above 49 % of the rate a
/// boost or cut cannot be represented and the filter is left out.
const MAX_FREQUENCY_RATIO: f64 = 0.49;

/// Normalized coefficients of one biquad (`a0` divided out).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Coefficients {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl Coefficients {
    /// A filter that passes everything unchanged.
    pub(crate) const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// Designs `filter` for a stream at `rate` Hz.
    ///
    /// Disabled filters and filters too close to Nyquist become the identity.
    pub(crate) fn design(filter: &EqFilter, rate: f64) -> Self {
        if !filter.enabled || !filter.frequency.is_finite() || filter.frequency <= 0.0 {
            return Self::IDENTITY;
        }
        let limit = rate * MAX_FREQUENCY_RATIO;
        let frequency = match filter.kind {
            // A high pass or a low shelf above Nyquist still acts on the band below.
            FilterKind::HighPass | FilterKind::LowShelf => filter.frequency.min(limit),
            _ if filter.frequency > limit => return Self::IDENTITY,
            _ => filter.frequency,
        };
        let a = 10.0_f64.powf(filter.gain_db / 40.0);
        let w0 = 2.0 * PI * frequency / rate;
        let (sin, cos) = w0.sin_cos();
        let is_shelf = matches!(filter.kind, FilterKind::LowShelf | FilterKind::HighShelf);
        let alpha = match filter.width {
            Width::Slope(slope) if is_shelf => {
                let slope = slope.clamp(0.01, 1.0);
                sin / 2.0 * ((a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0).max(0.0).sqrt()
            }
            Width::Slope(_) => sin / (2.0 * std::f64::consts::FRAC_1_SQRT_2),
            Width::Q(q) => sin / (2.0 * q.max(0.01)),
        };
        let root = 2.0 * a.sqrt() * alpha;
        let (b0, b1, b2, a0, a1, a2) = match filter.kind {
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => (
                a * ((a + 1.0) - (a - 1.0) * cos + root),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos),
                a * ((a + 1.0) - (a - 1.0) * cos - root),
                (a + 1.0) + (a - 1.0) * cos + root,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos),
                (a + 1.0) + (a - 1.0) * cos - root,
            ),
            FilterKind::HighShelf => (
                a * ((a + 1.0) + (a - 1.0) * cos + root),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos),
                a * ((a + 1.0) + (a - 1.0) * cos - root),
                (a + 1.0) - (a - 1.0) * cos + root,
                2.0 * ((a - 1.0) - (a + 1.0) * cos),
                (a + 1.0) - (a - 1.0) * cos - root,
            ),
            FilterKind::LowPass => (
                (1.0 - cos) / 2.0,
                1.0 - cos,
                (1.0 - cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::HighPass => (
                (1.0 + cos) / 2.0,
                -(1.0 + cos),
                (1.0 + cos) / 2.0,
                1.0 + alpha,
                -2.0 * cos,
                1.0 - alpha,
            ),
            FilterKind::Notch => (1.0, -2.0 * cos, 1.0, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
            FilterKind::BandPass => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cos, 1.0 - alpha),
        };
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        }
    }

    /// Gain of the filter at `frequency` Hz for a stream at `rate` Hz, in dB.
    pub(crate) fn magnitude_db(&self, frequency: f64, rate: f64) -> f64 {
        let w = 2.0 * PI * frequency / rate;
        // H(e^jw) = (b0 + b1 e^-jw + b2 e^-2jw) / (1 + a1 e^-jw + a2 e^-2jw)
        let (s1, c1) = (-w).sin_cos();
        let (s2, c2) = (-2.0 * w).sin_cos();
        let num_re = self.b0 + self.b1 * c1 + self.b2 * c2;
        let num_im = self.b1 * s1 + self.b2 * s2;
        let den_re = 1.0 + self.a1 * c1 + self.a2 * c2;
        let den_im = self.a1 * s1 + self.a2 * s2;
        let power = (num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im);
        10.0 * power.max(f64::MIN_POSITIVE).log10()
    }
}

/// One biquad with its running state.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Section {
    coefficients: Coefficients,
    s1: f64,
    s2: f64,
}

impl Section {
    /// A section with `coefficients` and silent history.
    pub(crate) fn new(coefficients: Coefficients) -> Self {
        Self {
            coefficients,
            s1: 0.0,
            s2: 0.0,
        }
    }

    /// Filters one sample.
    #[inline]
    pub(crate) fn process(&mut self, input: f64) -> f64 {
        let c = &self.coefficients;
        let output = c.b0 * input + self.s1;
        self.s1 = c.b1 * input - c.a1 * output + self.s2;
        self.s2 = c.b2 * input - c.a2 * output;
        output
    }
}

/// How long the old and new designs are crossfaded after a change, in seconds.
///
/// 30 ms is shorter than a beat yet long enough that the jump in filter
/// state between designs is smoothed into an inaudible glide.
const CHANGE_FADE_SECONDS: f64 = 0.03;

/// A list of filters run in series on every channel of interleaved frames.
#[derive(Debug, Clone, Default)]
pub(crate) struct FilterBank {
    channels: usize,
    rate: f64,
    designs: Vec<EqFilter>,
    /// Sections per channel, in filter order.
    current: Vec<Vec<Section>>,
    /// The sections before the last change, while they fade out.
    previous: Vec<Vec<Section>>,
    fade_left: usize,
    fade_len: usize,
    /// The latest filters asked for while a fade was still running.
    pending: Option<Vec<EqFilter>>,
}

impl FilterBank {
    /// Switches to `filters` for `channels` channels at `rate` Hz.
    ///
    /// Nothing happens when they match what is running. A change of rate or
    /// channel count restarts the filters; a change of filters crossfades.
    /// A change that comes during a crossfade waits for it to end, and only
    /// the last one is kept, so a dragged slider glides instead of jumping.
    pub(crate) fn configure(&mut self, filters: &[EqFilter], channels: usize, rate: u32) {
        let rate = f64::from(rate);
        let active: Vec<EqFilter> = filters.iter().copied().filter(|f| f.enabled).collect();
        let format_changed = channels != self.channels || (rate - self.rate).abs() >= 0.5;
        self.pending = None;
        if active == self.designs && !format_changed {
            return;
        }
        if self.fade_left > 0 && !format_changed {
            self.pending = Some(active);
            return;
        }
        self.switch(active, channels, rate);
    }

    /// Starts running `active`, crossfading from the current filters.
    fn switch(&mut self, active: Vec<EqFilter>, channels: usize, rate: f64) {
        let format_changed = channels != self.channels || (rate - self.rate).abs() >= 0.5;
        // Filters for the other speaker stay in the list as identities, so
        // every channel keeps the order of the designs.
        let mut next: Vec<Vec<Section>> = (0..channels)
            .map(|channel| {
                active
                    .iter()
                    .map(|filter| {
                        Section::new(if filter.speaker.covers(channel) {
                            Coefficients::design(filter, rate)
                        } else {
                            Coefficients::IDENTITY
                        })
                    })
                    .collect()
            })
            .collect();
        if format_changed || self.current.iter().all(Vec::is_empty) {
            self.previous.clear();
            self.fade_left = 0;
            if !format_changed && !next.iter().all(Vec::is_empty) {
                // Filters appear from nothing: fade them in over the dry signal.
                self.previous = vec![Vec::new(); channels];
                self.fade_len = fade_frames(rate);
                self.fade_left = self.fade_len;
            }
        } else {
            // Carry the history so the new design starts close to where the old one is.
            for (channel, sections) in next.iter_mut().enumerate() {
                for (index, section) in sections.iter_mut().enumerate() {
                    // Another filter's history would ring in this one, so a slot
                    // that changed its role starts silent under the crossfade.
                    let same_role = self.designs.get(index).is_some_and(|old| {
                        let new = &active[index];
                        old.kind == new.kind
                            && old.speaker == new.speaker
                            && (0.5..=2.0).contains(&(new.frequency / old.frequency))
                    });
                    if let Some(old) = self.current[channel].get(index).filter(|_| same_role) {
                        section.s1 = old.s1;
                        section.s2 = old.s2;
                    }
                }
            }
            self.previous = std::mem::take(&mut self.current);
            self.fade_len = fade_frames(rate);
            self.fade_left = self.fade_len;
        }
        self.current = next;
        self.designs = active;
        self.channels = channels;
        self.rate = rate;
    }

    /// Filters interleaved `frames` in place.
    pub(crate) fn process(&mut self, frames: &mut [f64]) {
        if self.channels == 0 {
            // Never configured: nothing to filter.
            return;
        }
        let channels = self.channels;
        for frame in frames.chunks_exact_mut(channels) {
            let mix = if self.fade_left > 0 {
                self.fade_left -= 1;
                Some(self.fade_left as f64 / self.fade_len as f64)
            } else {
                None
            };
            for (channel, sample) in frame.iter_mut().enumerate() {
                let input = *sample;
                let wet = self.current[channel]
                    .iter_mut()
                    .fold(input, |value, section| section.process(value));
                *sample = match mix {
                    Some(old_share) => {
                        let old = self.previous[channel]
                            .iter_mut()
                            .fold(input, |value, section| section.process(value));
                        wet * (1.0 - old_share) + old * old_share
                    }
                    None => wet,
                };
            }
            if self.fade_left == 0 && !self.previous.is_empty() {
                self.previous.clear();
                if let Some(filters) = self.pending.take() {
                    self.switch(filters, channels, self.rate);
                }
            }
        }
    }
}

fn fade_frames(rate: f64) -> usize {
    ((rate * CHANGE_FADE_SECONDS) as usize).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eq::Speaker;

    fn filter(kind: FilterKind, frequency: f64, gain_db: f64, width: Width) -> EqFilter {
        EqFilter {
            kind,
            frequency,
            gain_db,
            width,
            speaker: Speaker::Both,
            enabled: true,
        }
    }

    #[test]
    fn peaking_hits_its_gain_at_the_center() {
        for rate in [44_100.0, 48_000.0, 96_000.0] {
            for (frequency, gain) in [
                (31.0, 12.0),
                (1_000.0, -7.5),
                (8_000.0, 4.0),
                (16_000.0, -12.0),
            ] {
                let c = Coefficients::design(
                    &filter(FilterKind::Peaking, frequency, gain, Width::Q(1.41)),
                    rate,
                );
                let measured = c.magnitude_db(frequency, rate);
                assert!(
                    (measured - gain).abs() < 0.1,
                    "{rate} {frequency}: {measured}"
                );
            }
        }
    }

    #[test]
    fn shelves_reach_their_gain_and_half_at_the_corner() {
        let rate = 48_000.0;
        let low = Coefficients::design(
            &filter(FilterKind::LowShelf, 200.0, 6.0, Width::Q(0.707)),
            rate,
        );
        assert!((low.magnitude_db(10.0, rate) - 6.0).abs() < 0.1);
        assert!((low.magnitude_db(200.0, rate) - 3.0).abs() < 0.1);
        assert!(low.magnitude_db(10_000.0, rate).abs() < 0.1);
        let high = Coefficients::design(
            &filter(FilterKind::HighShelf, 4_000.0, -6.0, Width::Slope(1.0)),
            rate,
        );
        assert!((high.magnitude_db(20_000.0, rate) + 6.0).abs() < 0.2);
        assert!((high.magnitude_db(4_000.0, rate) + 3.0).abs() < 0.1);
        assert!(high.magnitude_db(50.0, rate).abs() < 0.1);
    }

    #[test]
    fn pass_filters_are_minus_three_db_at_the_corner() {
        let rate = 44_100.0;
        let low = Coefficients::design(
            &filter(
                FilterKind::LowPass,
                1_000.0,
                0.0,
                Width::Q(std::f64::consts::FRAC_1_SQRT_2),
            ),
            rate,
        );
        assert!((low.magnitude_db(1_000.0, rate) + 3.01).abs() < 0.1);
        assert!(low.magnitude_db(20.0, rate).abs() < 0.1);
        let high = Coefficients::design(
            &filter(
                FilterKind::HighPass,
                1_000.0,
                0.0,
                Width::Q(std::f64::consts::FRAC_1_SQRT_2),
            ),
            rate,
        );
        assert!((high.magnitude_db(1_000.0, rate) + 3.01).abs() < 0.1);
        assert!(high.magnitude_db(15_000.0, rate).abs() < 0.1);
    }

    #[test]
    fn notch_removes_and_band_pass_keeps_the_center() {
        let rate = 48_000.0;
        let notch =
            Coefficients::design(&filter(FilterKind::Notch, 50.0, 0.0, Width::Q(10.0)), rate);
        assert!(notch.magnitude_db(50.0, rate) < -60.0);
        assert!(notch.magnitude_db(1_000.0, rate).abs() < 0.1);
        let band = Coefficients::design(
            &filter(FilterKind::BandPass, 2_000.0, 0.0, Width::Q(2.0)),
            rate,
        );
        assert!(band.magnitude_db(2_000.0, rate).abs() < 0.1);
        assert!(band.magnitude_db(100.0, rate) < -20.0);
    }

    #[test]
    fn filters_above_nyquist_pass_through() {
        let c = Coefficients::design(
            &filter(FilterKind::Peaking, 30_000.0, 6.0, Width::Q(1.0)),
            44_100.0,
        );
        assert_eq!(c, Coefficients::IDENTITY);
    }

    #[test]
    fn one_speaker_filters_leave_the_other_alone() {
        let mut bank = FilterBank::default();
        let left = EqFilter {
            speaker: Speaker::Left,
            ..filter(FilterKind::Peaking, 1_000.0, 12.0, Width::Q(1.0))
        };
        bank.configure(&[left], 2, 48_000);
        let tone: Vec<f64> = (0..9_600)
            .flat_map(|n| {
                let sample = 0.1 * (2.0 * PI * 1_000.0 * f64::from(n) / 48_000.0).sin();
                [sample, sample]
            })
            .collect();
        let mut out = tone.clone();
        bank.process(&mut out);
        for (frame, dry) in out.as_chunks::<2>().0.iter().zip(tone.as_chunks::<2>().0) {
            assert!((frame[1] - dry[1]).abs() < 1e-12);
        }
        let peak = out[9_600..]
            .iter()
            .step_by(2)
            .fold(0.0_f64, |m, s| m.max(s.abs()));
        assert!((20.0 * (peak / 0.1).log10() - 12.0).abs() < 0.2);
    }

    #[test]
    fn dragging_a_band_never_jumps_and_ends_on_the_last_value() {
        let mut bank = FilterBank::default();
        let at = |gain| [filter(FilterKind::Peaking, 1_000.0, gain, Width::Q(1.0))];
        bank.configure(&at(-12.0), 1, 48_000);
        let mut out: Vec<f64> = (0..48_000)
            .map(|n| 0.25 * (2.0 * PI * 1_000.0 * f64::from(n) / 48_000.0).sin())
            .collect();
        // A new gain every 5 ms, far faster than one crossfade.
        for (step, block) in out.chunks_mut(240).enumerate() {
            if step <= 60 {
                bank.configure(&at(step as f64 * 0.2 - 12.0), 1, 48_000);
            }
            bank.process(block);
        }
        let largest_step = out
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f64::max);
        assert!(
            largest_step < 0.25 * 2.0 * PI * 1_000.0 / 48_000.0 * 1.1,
            "{largest_step}"
        );
        let tail = out[40_000..].iter().fold(0.0_f64, |m, s| m.max(s.abs()));
        assert!((20.0 * (tail / 0.25).log10()).abs() < 0.1, "{tail}");
    }

    #[test]
    fn bank_crossfades_to_a_new_design_without_jumps() {
        let mut bank = FilterBank::default();
        let first = [filter(FilterKind::Peaking, 1_000.0, 6.0, Width::Q(1.0))];
        let second = [filter(FilterKind::Peaking, 1_000.0, -6.0, Width::Q(1.0))];
        bank.configure(&first, 1, 48_000);
        let tone: Vec<f64> = (0..48_000)
            .map(|n| 0.25 * (2.0 * PI * 1_000.0 * f64::from(n) / 48_000.0).sin())
            .collect();
        let mut out = tone.clone();
        bank.process(&mut out[..24_000]);
        bank.configure(&second, 1, 48_000);
        bank.process(&mut out[24_000..]);
        let largest_step = out
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f64::max);
        // A 1 kHz sine at 48 kHz moves at most 2 pi f / fs of its amplitude per sample.
        assert!(
            largest_step < 0.5 * 2.0 * PI * 1_000.0 / 48_000.0 * 1.1,
            "{largest_step}"
        );
        let tail_peak = out[40_000..].iter().fold(0.0_f64, |m, s| m.max(s.abs()));
        assert!((20.0 * (tail_peak / 0.25).log10() + 6.0).abs() < 0.2);
    }
}
