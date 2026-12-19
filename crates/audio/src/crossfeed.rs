//! Headphone crossfeed after Bauer's stereophonic-to-binaural filter (bs2b).
//!
//! Each ear gets its own channel through a high-frequency boosting shelf plus
//! the other channel through a first-order low pass, which mimics how a
//! loudspeaker's sound reaches the far ear: later, quieter and duller. The
//! coefficients follow libbs2b, so the levels match other bs2b players.

// Rust guideline compliant 2026-10-09

use std::f64::consts::PI;

/// Crossfeed strength: the low-pass corner of the feed and its level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossfeed {
    /// Corner of the low pass on the fed-across signal, in Hz (300–2000).
    pub cutoff_hz: f64,
    /// How much quieter the fed-across signal is at low frequencies, in dB (1–15).
    pub feed_db: f64,
}

impl Crossfeed {
    /// Light crossfeed, bs2b's default preset (700 Hz, 4.5 dB).
    pub const LOW: Self = Self {
        cutoff_hz: 700.0,
        feed_db: 4.5,
    };
    /// Chu Moy's preset (700 Hz, 6 dB).
    pub const MEDIUM: Self = Self {
        cutoff_hz: 700.0,
        feed_db: 6.0,
    };
    /// Jan Meier's preset (650 Hz, 9.5 dB), the strongest stereo narrowing.
    pub const HIGH: Self = Self {
        cutoff_hz: 650.0,
        feed_db: 9.5,
    };
}

impl Default for Crossfeed {
    fn default() -> Self {
        Self::LOW
    }
}

/// The running bs2b filter for one stereo stream.
#[derive(Debug, Clone)]
pub(crate) struct Bs2b {
    settings: Option<(Crossfeed, u32)>,
    a0_lo: f64,
    b1_lo: f64,
    a0_hi: f64,
    a1_hi: f64,
    b1_hi: f64,
    gain: f64,
    /// Low-pass output, per channel.
    lo: [f64; 2],
    /// High-boost output, per channel.
    hi: [f64; 2],
    /// Previous input, per channel.
    last: [f64; 2],
}

impl Bs2b {
    /// A filter not yet configured.
    pub(crate) fn new() -> Self {
        Self {
            settings: None,
            a0_lo: 0.0,
            b1_lo: 0.0,
            a0_hi: 1.0,
            a1_hi: 0.0,
            b1_hi: 0.0,
            gain: 1.0,
            lo: [0.0; 2],
            hi: [0.0; 2],
            last: [0.0; 2],
        }
    }

    /// Designs the filter for `settings` at `rate` Hz; keeps its state when unchanged.
    pub(crate) fn configure(&mut self, settings: Crossfeed, rate: u32) {
        if self.settings == Some((settings, rate)) {
            return;
        }
        self.settings = Some((settings, rate));
        let rate = f64::from(rate);
        let cutoff = settings.cutoff_hz.clamp(300.0, 2_000.0);
        let feed = settings.feed_db.clamp(1.0, 15.0);
        let gb_lo = feed * -5.0 / 6.0 - 3.0;
        let gb_hi = feed / 6.0 - 3.0;
        let g_lo = 10.0_f64.powf(gb_lo / 20.0);
        let g_hi = 1.0 - 10.0_f64.powf(gb_hi / 20.0);
        let cutoff_hi = cutoff * 2.0_f64.powf((gb_lo - 20.0 * g_hi.log10()) / 12.0);
        let x = (-2.0 * PI * cutoff / rate).exp();
        self.b1_lo = x;
        self.a0_lo = g_lo * (1.0 - x);
        let x = (-2.0 * PI * cutoff_hi / rate).exp();
        self.b1_hi = x;
        self.a0_hi = 1.0 - g_hi * (1.0 - x);
        self.a1_hi = -x;
        self.gain = 1.0 / (1.0 - g_hi + g_lo);
    }

    /// Crossfeeds interleaved stereo `frames` in place.
    pub(crate) fn process(&mut self, frames: &mut [f64]) {
        for frame in frames.as_chunks_mut::<2>().0 {
            for channel in 0..2 {
                let input = frame[channel];
                self.lo[channel] = self.a0_lo * input + self.b1_lo * self.lo[channel];
                self.hi[channel] = self.a0_hi * input
                    + self.a1_hi * self.last[channel]
                    + self.b1_hi * self.hi[channel];
                self.last[channel] = input;
            }
            frame[0] = (self.hi[0] + self.lo[1]) * self.gain;
            frame[1] = (self.hi[1] + self.lo[0]) * self.gain;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steady_gain(filter: &mut Bs2b, hz: f64, left_only: bool) -> (f64, f64) {
        let rate = 48_000.0;
        let mut frames: Vec<f64> = (0..48_000)
            .flat_map(|n| {
                let value = (2.0 * PI * hz * f64::from(n) / rate).sin();
                [value, if left_only { 0.0 } else { value }]
            })
            .collect();
        filter.process(&mut frames);
        let tail = &frames[48_000..];
        let peak = |channel: usize| {
            tail.iter()
                .skip(channel)
                .step_by(2)
                .fold(0.0_f64, |m, s| m.max(s.abs()))
        };
        (peak(0), peak(1))
    }

    #[test]
    fn mono_bass_stays_at_unity() {
        let mut filter = Bs2b::new();
        filter.configure(Crossfeed::LOW, 48_000);
        let (left, right) = steady_gain(&mut filter, 50.0, false);
        assert!(
            (left - 1.0).abs() < 0.02 && (right - 1.0).abs() < 0.02,
            "{left} {right}"
        );
    }

    #[test]
    fn feed_level_matches_the_preset_at_low_frequencies() {
        for preset in [Crossfeed::LOW, Crossfeed::MEDIUM, Crossfeed::HIGH] {
            let mut filter = Bs2b::new();
            filter.configure(preset, 48_000);
            let (direct, fed) = steady_gain(&mut filter, 40.0, true);
            let difference = 20.0 * (direct / fed).log10();
            assert!(
                (difference - preset.feed_db).abs() < 0.5,
                "{preset:?}: {difference}"
            );
        }
    }

    #[test]
    fn treble_is_barely_fed_across() {
        let mut filter = Bs2b::new();
        filter.configure(Crossfeed::HIGH, 48_000);
        let (direct, fed) = steady_gain(&mut filter, 10_000.0, true);
        assert!(20.0 * (direct / fed).log10() > 20.0);
    }
}
