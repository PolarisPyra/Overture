//! Skipping silent stretches of the stream.
//!
//! Frames whose every channel stays under the threshold count as silent.
//! After a run of silent frames has lasted the minimum duration, further
//! silent frames are dropped until sound returns. The output runs through a
//! short delay line so the last frames before a skip can be faded out, and
//! the first frames after it are faded in, so cutting never clicks.

// Rust guideline compliant 2026-10-09

use std::{collections::VecDeque, time::Duration};

/// Settings of silence skipping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceSkip {
    /// Level under which a frame is silent, in dBFS (for example -50).
    pub threshold_db: f64,
    /// How long silence must last before the rest of it is skipped.
    pub min_duration: Duration,
}

impl Default for SilenceSkip {
    fn default() -> Self {
        Self {
            threshold_db: -50.0,
            min_duration: Duration::from_millis(500),
        }
    }
}

/// Length of the fades around a skip, in seconds.
const FADE_SECONDS: f64 = 0.005;

/// The running silence detector and cutter.
#[derive(Debug, Clone)]
pub(crate) struct SilenceCutter {
    channels: usize,
    fade: usize,
    threshold: f64,
    min_frames: u64,
    /// Delayed frames, interleaved; holds `fade` frames once primed.
    delay: VecDeque<f64>,
    silent_run: u64,
    skipping: bool,
    /// Frames of fade-in still to apply after a skip.
    fade_in_left: usize,
    /// Frames dropped since the last call to [`SilenceCutter::take_skipped`].
    skipped: u64,
}

impl SilenceCutter {
    /// A cutter for `channels` channels at `rate` Hz with `settings`.
    pub(crate) fn new(channels: usize, rate: u32, settings: SilenceSkip) -> Self {
        let fade = ((f64::from(rate) * FADE_SECONDS) as usize).max(1);
        Self {
            channels,
            fade,
            threshold: 10.0_f64.powf(settings.threshold_db / 20.0),
            min_frames: (settings.min_duration.as_secs_f64() * f64::from(rate)) as u64,
            delay: VecDeque::with_capacity((fade + 1) * channels),
            silent_run: 0,
            skipping: false,
            fade_in_left: 0,
            skipped: 0,
        }
    }

    /// Whether the cutter was built for these settings.
    pub(crate) fn matches(&self, channels: usize, rate: u32, settings: SilenceSkip) -> bool {
        let other = Self::new(channels, rate, settings);
        self.channels == other.channels
            && self.fade == other.fade
            && (self.threshold - other.threshold).abs() < 1e-12
            && self.min_frames == other.min_frames
    }

    /// Frames of delay the cutter adds.
    pub(crate) fn latency(&self) -> usize {
        self.fade
    }

    /// Frames dropped since the last call.
    pub(crate) fn take_skipped(&mut self) -> u64 {
        std::mem::take(&mut self.skipped)
    }

    /// Cuts silence from `input`, appending what remains to `out`.
    pub(crate) fn process(&mut self, input: &[f64], out: &mut Vec<f64>) {
        let channels = self.channels;
        for frame in input.chunks_exact(channels) {
            let silent = frame.iter().all(|sample| sample.abs() < self.threshold);
            if silent {
                self.silent_run += 1;
            } else {
                self.silent_run = 0;
            }
            if self.skipping {
                if silent {
                    self.skipped += 1;
                    continue;
                }
                self.skipping = false;
                self.fade_in_left = self.fade;
            }
            if silent && self.silent_run > self.min_frames {
                // Fade out what is still in the delay line and drop from here on.
                let held = self.delay.len() / channels;
                for (index, sample) in self.delay.drain(..).enumerate() {
                    let position = index / channels;
                    let gain = 1.0 - (position + 1) as f64 / (held + 1) as f64;
                    out.push(sample * gain);
                }
                self.skipping = true;
                self.skipped += 1;
                continue;
            }
            let gain = if self.fade_in_left > 0 {
                self.fade_in_left -= 1;
                1.0 - self.fade_in_left as f64 / self.fade as f64
            } else {
                1.0
            };
            self.delay.extend(frame.iter().map(|sample| sample * gain));
            if self.delay.len() > self.fade * channels {
                out.extend(self.delay.drain(..channels));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_silence_is_cut_to_the_minimum() {
        let rate = 1_000;
        let settings = SilenceSkip {
            threshold_db: -40.0,
            min_duration: Duration::from_millis(100),
        };
        let mut cutter = SilenceCutter::new(1, rate, settings);
        let mut input = vec![0.5; 200];
        input.extend(vec![0.0; 1_000]);
        input.extend(vec![0.5; 200]);
        let mut out = Vec::new();
        cutter.process(&input, &mut out);
        let skipped = cutter.take_skipped();
        assert_eq!(skipped, 900);
        // Everything not skipped comes out, minus what is still in the delay line.
        assert_eq!(out.len() as u64 + skipped + cutter.latency() as u64, 1_400);
        // The sound after the gap fades in instead of jumping.
        let resume = out.iter().rposition(|s| *s == 0.0).unwrap() + 1;
        assert!(out[resume] < 0.5 && out[resume] > 0.0);
    }

    #[test]
    fn short_pauses_are_kept() {
        let settings = SilenceSkip {
            threshold_db: -40.0,
            min_duration: Duration::from_millis(500),
        };
        let mut cutter = SilenceCutter::new(2, 1_000, settings);
        let mut input = vec![0.5; 400];
        input.extend(vec![0.0; 600]);
        input.extend(vec![0.5; 400]);
        let mut out = Vec::new();
        cutter.process(&input, &mut out);
        assert_eq!(cutter.take_skipped(), 0);
        assert_eq!(out.len(), input.len() - cutter.latency() * 2);
        assert_eq!(out[..], input[..out.len()]);
    }
}
