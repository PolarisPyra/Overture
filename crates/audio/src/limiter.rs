//! A look-ahead soft limiter that keeps true peaks under a ceiling.
//!
//! The signal is delayed by a short look-ahead. Each incoming frame's true
//! peak is estimated (the sample itself and three points interpolated
//! between it and the previous sample, a 4x oversampled view) and turned
//! into the gain that would bring it to the ceiling. A running minimum over
//! the look-ahead window followed by a moving average of the same length
//! makes the gain glide down so it reaches the required reduction exactly
//! when the peak leaves the delay line, then it recovers exponentially. A
//! final clamp catches the rare interpolation miss.

// Rust guideline compliant 2026-10-09

use std::collections::VecDeque;

/// Highest true peak the limiter lets through: -1 dBTP, the EBU R128 ceiling.
///
/// Leaves room for the inter-sample overshoot of lossy encoders and of DAC
/// reconstruction filters.
pub(crate) const CEILING: f64 = 0.891_250_938_133_745_5;

/// Look-ahead, in seconds: long enough for a smooth attack on transients.
const LOOKAHEAD_SECONDS: f64 = 0.0015;

/// Time constant of the gain recovery, in seconds.
const RELEASE_SECONDS: f64 = 0.08;

/// The limiter's running state for one stream.
#[derive(Debug, Clone)]
pub(crate) struct Limiter {
    channels: usize,
    window: usize,
    release: f64,
    /// Delayed frames, interleaved.
    delay: VecDeque<f64>,
    /// Gains required by recent frames, as (frame index, gain), increasing gains.
    minimum: VecDeque<(u64, f64)>,
    /// The last `window` held minimums and their sum.
    average: VecDeque<f64>,
    sum: f64,
    envelope: f64,
    index: u64,
    /// Last three samples per channel, for the true-peak interpolation.
    history: Vec<[f64; 3]>,
}

impl Limiter {
    /// A limiter for `channels` channels at `rate` Hz.
    pub(crate) fn new(channels: usize, rate: u32) -> Self {
        let window = ((f64::from(rate) * LOOKAHEAD_SECONDS) as usize).max(4);
        Self {
            channels,
            window,
            release: 1.0 - (-1.0 / (RELEASE_SECONDS * f64::from(rate))).exp(),
            delay: VecDeque::from(vec![0.0; window * channels]),
            minimum: VecDeque::new(),
            average: VecDeque::from(vec![1.0; window]),
            sum: window as f64,
            envelope: 1.0,
            index: 0,
            history: vec![[0.0; 3]; channels],
        }
    }

    /// Frames of delay the limiter adds.
    pub(crate) fn latency(&self) -> usize {
        self.window
    }

    /// Limits interleaved `frames` in place (delayed by [`Limiter::latency`]).
    pub(crate) fn process(&mut self, frames: &mut [f64]) {
        let channels = self.channels;
        for frame in frames.chunks_exact_mut(channels) {
            let mut peak = 0.0_f64;
            for (channel, &sample) in frame.iter().enumerate() {
                let [a, b, c] = self.history[channel];
                peak = peak.max(true_peak(a, b, c, sample));
                self.history[channel] = [b, c, sample];
            }
            let required = if peak > CEILING { CEILING / peak } else { 1.0 };
            // Running minimum over the last window + 1 frames.
            while self
                .minimum
                .back()
                .is_some_and(|&(_, gain)| gain >= required)
            {
                self.minimum.pop_back();
            }
            self.minimum.push_back((self.index, required));
            let oldest = self.index.saturating_sub(self.window as u64);
            while self.minimum.front().is_some_and(|&(at, _)| at < oldest) {
                self.minimum.pop_front();
            }
            let held = self.minimum.front().map_or(1.0, |&(_, gain)| gain);
            self.index += 1;
            // Moving average over the window smooths the step into a ramp.
            self.sum += held - self.average.pop_front().unwrap_or(1.0);
            self.average.push_back(held);
            if self.index.is_multiple_of(65_536) {
                // Drift of the running sum is reset now and then.
                self.sum = self.average.iter().sum();
            }
            let smoothed = self.sum / self.window as f64;
            self.envelope = if smoothed < self.envelope {
                smoothed
            } else {
                self.envelope + (smoothed - self.envelope) * self.release
            };
            for sample in frame.iter_mut() {
                let delayed = self.delay.pop_front().unwrap_or(0.0);
                self.delay.push_back(*sample);
                *sample = (delayed * self.envelope).clamp(-CEILING, CEILING);
            }
        }
    }
}

/// The largest magnitude between `b` and `c` (and `d`), sampled at 4x.
///
/// Interpolates the interval from `b` to `c` with a Catmull-Rom spline
/// through `a`, `b`, `c`, `d`; the newest sample `d` itself counts too.
fn true_peak(a: f64, b: f64, c: f64, d: f64) -> f64 {
    let mut peak = d.abs().max(c.abs());
    for t in [0.25, 0.5, 0.75] {
        let c1 = 0.5 * (c - a);
        let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
        let c3 = 0.5 * (d - a) + 1.5 * (b - c);
        let value = ((c3 * t + c2) * t + c1) * t + b;
        peak = peak.max(value.abs());
    }
    peak
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::*;

    #[test]
    fn quiet_audio_passes_unchanged_after_the_delay() {
        let mut limiter = Limiter::new(2, 48_000);
        let input: Vec<f64> = (0..9_600)
            .map(|n| 0.5 * (f64::from(n) * 0.01).sin())
            .collect();
        let mut output = input.clone();
        limiter.process(&mut output);
        let delay = limiter.latency() * 2;
        for (out, original) in output[delay..].iter().zip(&input) {
            assert!((out - original).abs() < 1e-12);
        }
    }

    #[test]
    fn boosted_audio_never_exceeds_the_ceiling() {
        let rate = 48_000;
        let mut limiter = Limiter::new(1, rate);
        // A sine boosted 12 dB above full scale, with inter-sample peaks.
        let mut samples: Vec<f64> = (0..48_000)
            .map(|n| 4.0 * (2.0 * PI * 11_025.0 * f64::from(n) / f64::from(rate) + 0.3).sin())
            .collect();
        limiter.process(&mut samples);
        let peak = samples.iter().fold(0.0_f64, |m, s| m.max(s.abs()));
        assert!(peak <= CEILING + 1e-12);
        // And it is limited, not muted.
        assert!(peak > CEILING * 0.7, "{peak}");
    }

    #[test]
    fn a_single_spike_is_attenuated_smoothly() {
        let mut limiter = Limiter::new(1, 48_000);
        let mut samples = vec![0.1; 4_000];
        samples[2_000] = 3.0;
        limiter.process(&mut samples);
        let peak = samples.iter().fold(0.0_f64, |m, s| m.max(s.abs()));
        assert!(peak <= CEILING + 1e-12);
        // The gain ramps down before the spike instead of jumping.
        let latency = limiter.latency();
        let before = &samples[2_000 + latency - 20..2_000 + latency];
        for pair in before.windows(2) {
            assert!(pair[1] <= pair[0] + 1e-12);
        }
    }
}
