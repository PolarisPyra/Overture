//! Tempo and pitch changes with WSOLA time stretching.
//!
//! Speed changes keep the pitch: the stream is cut into Hann-windowed
//! frames that are overlap-added at a fixed synthesis hop while the analysis
//! hop moves faster or slower through the input. Each frame is shifted by a
//! few milliseconds to the position that best continues the previous one
//! (waveform similarity), which avoids the phasing of plain overlap-add.
//!
//! Pitch shifting stretches by the pitch ratio first and then resamples by
//! the same ratio, so the duration only depends on the speed.

// Rust guideline compliant 2026-10-09

use crate::{
    biquad::FilterBank,
    eq::{EqFilter, FilterKind, Speaker, Width},
};

/// Slowest supported playback speed.
pub const MIN_SPEED: f64 = 0.5;
/// Fastest supported playback speed.
pub const MAX_SPEED: f64 = 3.0;
/// Largest pitch shift in either direction, in semitones.
pub const MAX_PITCH_SEMITONES: f64 = 12.0;

/// WSOLA frame length in seconds; 30 ms keeps voices natural.
const FRAME_SECONDS: f64 = 0.030;
/// How far a frame may move to find the best match, in seconds.
const TOLERANCE_SECONDS: f64 = 0.008;
/// Step of the coarse similarity search, in frames.
const COARSE_STEP: usize = 4;
/// Butterworth Q of the anti-alias low-pass sections.
const BUTTERWORTH_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;
/// Anti-alias cutoff as a fraction of the output Nyquist band.
const ANTI_ALIAS_FRACTION: f64 = 0.45;

/// The pitch ratio of a shift in semitones.
fn pitch_ratio(semitones: f64) -> f64 {
    2.0_f64.powf(semitones / 12.0)
}

/// Streaming speed and pitch changer for interleaved f64 audio.
#[derive(Debug)]
pub(crate) struct Stretch {
    channels: usize,
    rate: u32,
    speed: f64,
    ratio: f64,
    wsola: Wsola,
    pitch: PitchShifter,
}

impl Stretch {
    /// A neutral stretcher for `channels` channels at `rate` Hz.
    pub(crate) fn new(channels: usize, rate: u32) -> Self {
        Self {
            channels,
            rate,
            speed: 1.0,
            ratio: 1.0,
            wsola: Wsola::new(channels, rate),
            pitch: PitchShifter::new(channels, rate),
        }
    }

    /// Changes speed and pitch; values are clamped to the supported range.
    pub(crate) fn set(&mut self, speed: f64, semitones: f64) {
        let speed = if speed.is_finite() {
            speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        let semitones = if semitones.is_finite() {
            semitones.clamp(-MAX_PITCH_SEMITONES, MAX_PITCH_SEMITONES)
        } else {
            0.0
        };
        let ratio = pitch_ratio(semitones);
        let was_bypassed = self.is_bypassed();
        self.speed = speed;
        self.ratio = ratio;
        if was_bypassed && !self.is_bypassed() {
            // Start from clean state so old audio is not replayed.
            self.wsola = Wsola::new(self.channels, self.rate);
            self.pitch = PitchShifter::new(self.channels, self.rate);
        }
        self.pitch.set_ratio(ratio);
    }

    /// Whether audio passes through untouched (speed 1, no pitch shift).
    pub(crate) fn is_bypassed(&self) -> bool {
        self.speed == 1.0 && self.ratio == 1.0
    }

    /// The current speed, by which media time advances per output frame.
    pub(crate) fn speed(&self) -> f64 {
        self.speed
    }

    /// Stretches `input`, appending the result to `out`.
    pub(crate) fn process(&mut self, input: &[f64], out: &mut Vec<f64>) {
        if self.is_bypassed() {
            out.extend_from_slice(input);
            return;
        }
        let hop = self.speed / self.ratio;
        if self.ratio == 1.0 {
            self.wsola.process(input, hop, out);
        } else {
            let mut stretched = Vec::with_capacity(input.len() * 2);
            self.wsola.process(input, hop, &mut stretched);
            self.pitch.process(&stretched, out);
        }
    }

    /// Pushes out what is still buffered at the end of a stream.
    pub(crate) fn finish(&mut self, out: &mut Vec<f64>) {
        if self.is_bypassed() {
            return;
        }
        let silence = vec![0.0; self.wsola.frame * 2 * self.channels];
        self.process(&silence, out);
        self.wsola = Wsola::new(self.channels, self.rate);
        self.pitch = PitchShifter::new(self.channels, self.rate);
        self.pitch.set_ratio(self.ratio);
    }

    /// Drops buffered audio, as after a seek.
    pub(crate) fn reset(&mut self) {
        self.wsola = Wsola::new(self.channels, self.rate);
        self.pitch = PitchShifter::new(self.channels, self.rate);
        self.pitch.set_ratio(self.ratio);
    }
}

/// Waveform-similarity overlap-add time stretcher.
#[derive(Debug)]
struct Wsola {
    channels: usize,
    /// Frame length in frames (even).
    frame: usize,
    /// Synthesis hop, half a frame.
    synthesis: usize,
    tolerance: usize,
    window: Vec<f64>,
    /// Buffered input, interleaved; `input[0]` is frame `base`.
    input: Vec<f64>,
    base: usize,
    /// Mono copy of `input` for the similarity search.
    mono: Vec<f64>,
    /// Ideal start of the next analysis frame.
    position: f64,
    /// Actual start of the previous frame, once there is one.
    previous: Option<usize>,
    /// Overlap-add accumulator, one frame long.
    overlap: Vec<f64>,
}

impl Wsola {
    fn new(channels: usize, rate: u32) -> Self {
        let frame = ((f64::from(rate) * FRAME_SECONDS) as usize / 2 * 2).max(8);
        let tolerance = ((f64::from(rate) * TOLERANCE_SECONDS) as usize).max(1);
        // A periodic Hann window sums to exactly one at 50% overlap.
        let window = (0..frame)
            .map(|n| 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / frame as f64).cos())
            .collect();
        Self {
            channels,
            frame,
            synthesis: frame / 2,
            tolerance,
            window,
            input: Vec::new(),
            base: 0,
            mono: Vec::new(),
            // Start late enough that the search never reaches before frame 0.
            position: tolerance as f64,
            previous: None,
            overlap: vec![0.0; frame * channels],
        }
    }

    fn process(&mut self, input: &[f64], hop: f64, out: &mut Vec<f64>) {
        let channels = self.channels;
        self.input.extend_from_slice(input);
        self.mono.extend(
            input
                .chunks_exact(channels)
                .map(|frame| frame.iter().sum::<f64>() / channels as f64),
        );
        loop {
            let target = self.position.round() as usize;
            let natural = self.previous.map(|previous| previous + self.synthesis);
            let needed =
                (target + self.tolerance + self.frame).max(natural.map_or(0, |n| n + self.frame));
            if needed > self.base + self.mono.len() {
                break;
            }
            let start = match natural {
                Some(natural) => self.best_match(target, natural),
                None => target,
            };
            self.overlap_add(start, out);
            self.previous = Some(start);
            self.position += hop * self.synthesis as f64;
        }
        self.discard();
    }

    /// The frame start near `target` most similar to the `natural` continuation.
    fn best_match(&self, target: usize, natural: usize) -> usize {
        let low = target.saturating_sub(self.tolerance).max(self.base);
        let high = target + self.tolerance;
        let length = self.synthesis;
        let template = &self.mono[natural - self.base..natural - self.base + length];
        let score = |candidate: usize, step: usize| {
            let slice = &self.mono[candidate - self.base..candidate - self.base + length];
            let mut dot = 0.0;
            let mut energy = 1e-12;
            for index in (0..length).step_by(step) {
                dot += slice[index] * template[index];
                energy += slice[index] * slice[index];
            }
            dot / energy.sqrt()
        };
        let mut best = (target.clamp(low, high), f64::NEG_INFINITY);
        for candidate in (low..=high).step_by(COARSE_STEP) {
            let value = score(candidate, 2);
            if value > best.1 {
                best = (candidate, value);
            }
        }
        let coarse = best.0;
        best.1 = f64::NEG_INFINITY;
        let fine_low = coarse.saturating_sub(COARSE_STEP).max(low);
        let fine_high = (coarse + COARSE_STEP).min(high);
        for candidate in fine_low..=fine_high {
            let value = score(candidate, 1);
            if value > best.1 {
                best = (candidate, value);
            }
        }
        best.0
    }

    fn overlap_add(&mut self, start: usize, out: &mut Vec<f64>) {
        let channels = self.channels;
        let offset = (start - self.base) * channels;
        let source = &self.input[offset..offset + self.frame * channels];
        for (index, (sum, sample)) in self.overlap.iter_mut().zip(source).enumerate() {
            *sum += sample * self.window[index / channels];
        }
        let hop = self.synthesis * channels;
        out.extend_from_slice(&self.overlap[..hop]);
        self.overlap.copy_within(hop.., 0);
        let length = self.overlap.len();
        self.overlap[length - hop..].fill(0.0);
    }

    /// Drops input no future frame or search can reach.
    fn discard(&mut self) {
        let next = (self.position.round() as usize).saturating_sub(self.tolerance);
        let keep_from = match self.previous {
            Some(previous) => next.min(previous + self.synthesis),
            None => next,
        };
        let drop = keep_from.saturating_sub(self.base).min(self.mono.len());
        if drop > 0 {
            self.mono.drain(..drop);
            self.input.drain(..drop * self.channels);
            self.base += drop;
        }
    }
}

/// Resampler that shifts pitch by reading the input faster or slower.
#[derive(Debug)]
struct PitchShifter {
    channels: usize,
    rate: u32,
    ratio: f64,
    anti_alias: FilterBank,
    /// Buffered frames, interleaved, starting with one frame of history.
    buffer: Vec<f64>,
    /// Read position in frames into `buffer`.
    position: f64,
}

impl PitchShifter {
    fn new(channels: usize, rate: u32) -> Self {
        Self {
            channels,
            rate,
            ratio: 1.0,
            anti_alias: FilterBank::default(),
            buffer: vec![0.0; channels],
            position: 1.0,
        }
    }

    fn set_ratio(&mut self, ratio: f64) {
        self.ratio = ratio;
        let filters = if ratio > 1.0 {
            // Reading faster folds content above rate / (2 ratio) back down.
            let lowpass = EqFilter {
                kind: FilterKind::LowPass,
                frequency: ANTI_ALIAS_FRACTION * f64::from(self.rate) / ratio,
                gain_db: 0.0,
                width: Width::Q(BUTTERWORTH_Q),
                speaker: Speaker::Both,
                enabled: true,
            };
            vec![lowpass, lowpass]
        } else {
            Vec::new()
        };
        self.anti_alias
            .configure(&filters, self.channels, self.rate);
    }

    fn process(&mut self, input: &[f64], out: &mut Vec<f64>) {
        let channels = self.channels;
        let start = self.buffer.len();
        self.buffer.extend_from_slice(input);
        self.anti_alias.process(&mut self.buffer[start..]);
        let frames = self.buffer.len() / channels;
        loop {
            let index = self.position as usize;
            if index + 2 >= frames {
                break;
            }
            let t = self.position - index as f64;
            for channel in 0..channels {
                let at = |frame: usize| self.buffer[frame * channels + channel];
                let (p0, p1, p2, p3) = (at(index - 1), at(index), at(index + 1), at(index + 2));
                let value = p1
                    + 0.5
                        * t
                        * (p2 - p0
                            + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                                + t * (3.0 * (p1 - p2) + p3 - p0)));
                out.push(value);
            }
            self.position += self.ratio;
        }
        let drop = (self.position as usize).saturating_sub(1).min(frames);
        self.buffer.drain(..drop * channels);
        self.position -= drop as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn sine(frequency: f64, frames: usize, channels: usize) -> Vec<f64> {
        (0..frames)
            .flat_map(|n| {
                let value =
                    (std::f64::consts::TAU * frequency * n as f64 / f64::from(RATE)).sin() * 0.5;
                std::iter::repeat_n(value, channels)
            })
            .collect()
    }

    fn run(stretch: &mut Stretch, input: &[f64]) -> Vec<f64> {
        let mut out = Vec::new();
        // Feed in uneven blocks like the decoder does.
        for block in input.chunks(1_234) {
            stretch.process(block, &mut out);
        }
        stretch.finish(&mut out);
        out
    }

    /// Frequency estimated from rising zero crossings of channel 0.
    fn frequency(samples: &[f64], channels: usize) -> f64 {
        let mono: Vec<f64> = samples.iter().step_by(channels).copied().collect();
        let middle = &mono[mono.len() / 4..mono.len() * 3 / 4];
        let crossings = middle
            .windows(2)
            .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
            .count();
        crossings as f64 * f64::from(RATE) / middle.len() as f64
    }

    #[test]
    fn neutral_settings_are_bit_transparent() {
        let mut stretch = Stretch::new(2, RATE);
        stretch.set(1.0, 0.0);
        let input = sine(440.0, 10_000, 2);
        assert_eq!(run(&mut stretch, &input), input);
    }

    #[test]
    fn output_length_follows_the_speed() {
        let frames = RATE as usize * 4;
        let input = sine(440.0, frames, 2);
        for speed in [0.5, 0.75, 1.5, 2.0, 3.0] {
            for pitch in [0.0, 5.0, -7.0] {
                let mut stretch = Stretch::new(2, RATE);
                stretch.set(speed, pitch);
                let out = run(&mut stretch, &input);
                let expected = frames as f64 / speed;
                let actual = (out.len() / 2) as f64;
                assert!(
                    (actual - expected).abs() < expected * 0.02 + 4_000.0,
                    "speed {speed} pitch {pitch}: {actual} frames, expected {expected}"
                );
            }
        }
    }

    #[test]
    fn speed_keeps_the_pitch() {
        let input = sine(1_000.0, RATE as usize * 2, 1);
        for speed in [0.5, 2.0] {
            let mut stretch = Stretch::new(1, RATE);
            stretch.set(speed, 0.0);
            let out = run(&mut stretch, &input);
            let found = frequency(&out, 1);
            assert!((found - 1_000.0).abs() < 15.0, "speed {speed}: {found} Hz");
        }
    }

    #[test]
    fn pitch_moves_by_semitones() {
        let input = sine(500.0, RATE as usize * 2, 1);
        let mut stretch = Stretch::new(1, RATE);
        stretch.set(1.0, 12.0);
        let up = run(&mut stretch, &input);
        assert!((frequency(&up, 1) - 1_000.0).abs() < 15.0);
        let mut stretch = Stretch::new(1, RATE);
        stretch.set(1.0, -12.0);
        let down = run(&mut stretch, &input);
        assert!((frequency(&down, 1) - 250.0).abs() < 8.0);
    }

    #[test]
    fn stretched_sine_stays_smooth() {
        let input = sine(220.0, RATE as usize, 2);
        let mut stretch = Stretch::new(2, RATE);
        stretch.set(1.3, 0.0);
        let out = run(&mut stretch, &input);
        let body = &out[RATE as usize / 10..out.len() - RATE as usize / 5];
        let largest_step = body
            .as_chunks::<2>()
            .0
            .iter()
            .map(|frame| frame[0])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f64::max);
        // A 220 Hz sine at 0.5 never moves more than about 0.015 per frame.
        assert!(largest_step < 0.03, "step {largest_step}");
    }
}
