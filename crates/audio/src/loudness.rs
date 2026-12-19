//! Integrated loudness and peak of a file, after ITU-R BS.1770 and EBU R128.
//!
//! Each channel goes through the K-weighting filter (a high shelf modeling the
//! head, then a high pass), the weighted power is summed over 400 ms blocks
//! that overlap by 75 %, and blocks quieter than -70 LUFS or 10 LU under the
//! average are dropped before the final average.

// Rust guideline compliant 2026-10-09

use std::{f64::consts::PI, path::Path, time::Duration};

use crate::{decoder::Source, engine::AudioError};

/// Loudness below which a block counts as silence, in LUFS.
const ABSOLUTE_GATE: f64 = -70.0;
/// How far under the ungated average a block may be and still count, in LU.
const RELATIVE_GATE: f64 = -10.0;
/// Offset that makes a 1 kHz tone read as its RMS level after K-weighting.
const OFFSET: f64 = -0.691;
/// Steps per gating block: 4 steps of 100 ms make a 400 ms block.
const STEPS_PER_BLOCK: usize = 4;

/// How loud a track is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loudness {
    /// Integrated loudness in LUFS; -70 or lower for silence.
    pub lufs: f32,
    /// Highest absolute sample value, where 1.0 is full scale.
    pub peak: f32,
}

/// Decodes all of `path` and measures it.
///
/// Mono files are measured as if played on both speakers of a stereo pair,
/// which is how the player outputs them.
///
/// # Errors
///
/// Returns [`AudioError::Open`] when the file cannot be read and
/// [`AudioError::Decode`] when it holds no decodable audio.
pub fn measure(path: &Path) -> Result<Loudness, AudioError> {
    let mut source = Source::open(path, Duration::ZERO)?;
    let info = source.info();
    let mut meter = Meter::new(info.sample_rate, usize::from(info.channels));
    let mut samples = Vec::with_capacity(16 * 1024);
    loop {
        samples.clear();
        if !source.next(&mut samples)? {
            break;
        }
        meter.push(&samples);
    }
    Ok(meter.finish())
}

/// A second-order IIR filter in direct form II transposed.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    state: [f64; 2],
}

impl Biquad {
    fn new(b: [f64; 3], a: [f64; 2]) -> Self {
        Self {
            b,
            a,
            state: [0.0; 2],
        }
    }

    fn process(&mut self, input: f64) -> f64 {
        let output = self.b[0] * input + self.state[0];
        self.state[0] = self.b[1] * input - self.a[0] * output + self.state[1];
        self.state[1] = self.b[2] * input - self.a[1] * output;
        output
    }
}

/// The two K-weighting stages for `rate`, as derived in libebur128.
fn k_weighting(rate: u32) -> [Biquad; 2] {
    let rate = f64::from(rate.max(1));
    let (f0, gain, q) = (
        1_681.974_450_955_533,
        3.999_843_853_973_347,
        0.707_175_236_955_419_6,
    );
    let k = (PI * f0 / rate).tan();
    let vh = 10.0_f64.powf(gain / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    let shelf = Biquad::new(
        [
            (vh + vb * k / q + k * k) / a0,
            2.0 * (k * k - vh) / a0,
            (vh - vb * k / q + k * k) / a0,
        ],
        [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
    );
    let (f0, q) = (38.135_470_876_024_44, 0.500_327_037_323_877_3);
    let k = (PI * f0 / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let high_pass = Biquad::new(
        [1.0, -2.0, 1.0],
        [2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0],
    );
    [shelf, high_pass]
}

/// How much channel `index` of `channels` counts toward loudness.
///
/// Front channels count once, surrounds 1.41 times and the LFE not at all,
/// in the usual 5.1 order. A mono file plays on both speakers, so it counts twice.
fn channel_weight(index: usize, channels: usize) -> f64 {
    match (channels, index) {
        (1, _) => 2.0,
        (5.., 3) => 0.0,
        (5.., 4..) => 1.41,
        _ => 1.0,
    }
}

/// Accumulates interleaved samples into gated loudness.
#[derive(Debug)]
pub(crate) struct Meter {
    channels: usize,
    filters: Vec<[Biquad; 2]>,
    weights: Vec<f64>,
    /// Frames per 100 ms step.
    step_frames: usize,
    /// Frames and weighted energy gathered in the current step.
    frames: usize,
    energy: f64,
    /// Mean weighted energy of the last finished steps, newest last.
    steps: [f64; STEPS_PER_BLOCK],
    finished_steps: usize,
    /// Mean energy of every 400 ms block.
    blocks: Vec<f64>,
    peak: f32,
}

impl Meter {
    /// A meter for `channels` interleaved channels at `rate` Hz.
    pub(crate) fn new(rate: u32, channels: usize) -> Self {
        let channels = channels.max(1);
        Self {
            channels,
            filters: vec![k_weighting(rate); channels],
            weights: (0..channels)
                .map(|index| channel_weight(index, channels))
                .collect(),
            step_frames: (rate as usize / 10).max(1),
            frames: 0,
            energy: 0.0,
            steps: [0.0; STEPS_PER_BLOCK],
            finished_steps: 0,
            blocks: Vec::new(),
            peak: 0.0,
        }
    }

    /// Adds interleaved `samples`; a trailing partial frame is ignored.
    pub(crate) fn push(&mut self, samples: &[f32]) {
        for frame in samples.chunks_exact(self.channels) {
            let mut power = 0.0;
            for (channel, &sample) in frame.iter().enumerate() {
                self.peak = self.peak.max(sample.abs());
                let [shelf, high_pass] = &mut self.filters[channel];
                let weighted = high_pass.process(shelf.process(f64::from(sample)));
                power += self.weights[channel] * weighted * weighted;
            }
            self.energy += power;
            self.frames += 1;
            if self.frames == self.step_frames {
                self.end_step();
            }
        }
    }

    fn end_step(&mut self) {
        self.steps.rotate_left(1);
        self.steps[STEPS_PER_BLOCK - 1] = self.energy / self.frames as f64;
        self.energy = 0.0;
        self.frames = 0;
        self.finished_steps += 1;
        if self.finished_steps >= STEPS_PER_BLOCK {
            self.blocks
                .push(self.steps.iter().sum::<f64>() / STEPS_PER_BLOCK as f64);
        }
    }

    /// The gated loudness and peak of everything pushed.
    ///
    /// Material shorter than one block is measured as a single block.
    pub(crate) fn finish(mut self) -> Loudness {
        if self.blocks.is_empty() {
            let steps = self.finished_steps.min(STEPS_PER_BLOCK);
            let total = self.steps[STEPS_PER_BLOCK - steps..].iter().sum::<f64>()
                * self.step_frames as f64
                + self.energy;
            let frames = steps * self.step_frames + self.frames;
            if frames > 0 {
                self.blocks.push(total / frames as f64);
            }
        }
        let absolute = to_energy(ABSOLUTE_GATE);
        let audible: Vec<f64> = self
            .blocks
            .iter()
            .copied()
            .filter(|&energy| energy > absolute)
            .collect();
        let lufs = if audible.is_empty() {
            ABSOLUTE_GATE
        } else {
            let relative = to_energy(to_lufs(mean(&audible)) + RELATIVE_GATE);
            let gated: Vec<f64> = audible
                .into_iter()
                .filter(|&energy| energy > relative)
                .collect();
            to_lufs(mean(&gated))
        };
        Loudness {
            lufs: lufs as f32,
            peak: self.peak,
        }
    }
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len().max(1) as f64
}

fn to_lufs(energy: f64) -> f64 {
    OFFSET + 10.0 * energy.max(f64::MIN_POSITIVE).log10()
}

fn to_energy(lufs: f64) -> f64 {
    10.0_f64.powf((lufs - OFFSET) / 10.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `seconds` of a sine at `hz` and `amplitude` on `channels` channels.
    fn tone(rate: u32, channels: usize, hz: f64, amplitude: f64, seconds: f64) -> Vec<f32> {
        let frames = (f64::from(rate) * seconds) as usize;
        (0..frames)
            .flat_map(|frame| {
                let value = amplitude * (2.0 * PI * hz * frame as f64 / f64::from(rate)).sin();
                std::iter::repeat_n(value as f32, channels)
            })
            .collect()
    }

    fn measure_samples(rate: u32, channels: usize, samples: &[f32]) -> Loudness {
        let mut meter = Meter::new(rate, channels);
        for chunk in samples.chunks(4_096 * channels) {
            meter.push(chunk);
        }
        meter.finish()
    }

    #[test]
    fn stereo_tone_at_minus_23_dbfs_reads_minus_23_lufs() {
        // EBU Tech 3341, case 1.
        for rate in [44_100, 48_000, 96_000] {
            let amplitude = 10.0_f64.powf(-23.0 / 20.0);
            let samples = tone(rate, 2, 1_000.0, amplitude, 20.0);
            let loudness = measure_samples(rate, 2, &samples);
            assert!(
                (loudness.lufs + 23.0).abs() < 0.1,
                "{rate} Hz: {}",
                loudness.lufs
            );
            assert!((f64::from(loudness.peak) - amplitude).abs() < 1e-3);
        }
    }

    #[test]
    fn relative_gate_ignores_quiet_passages() {
        // EBU Tech 3341, case 3: -36, -23 and -36 dBFS tones read as -23 LUFS.
        let rate = 48_000;
        let level = |db: f64| 10.0_f64.powf(db / 20.0);
        let mut samples = tone(rate, 2, 1_000.0, level(-36.0), 10.0);
        samples.extend(tone(rate, 2, 1_000.0, level(-23.0), 60.0));
        samples.extend(tone(rate, 2, 1_000.0, level(-36.0), 10.0));
        let loudness = measure_samples(rate, 2, &samples);
        assert!((loudness.lufs + 23.0).abs() < 0.1, "{}", loudness.lufs);
    }

    #[test]
    fn mono_counts_as_both_speakers() {
        let rate = 48_000;
        let amplitude = 10.0_f64.powf(-23.0 / 20.0);
        let mono = measure_samples(rate, 1, &tone(rate, 1, 1_000.0, amplitude, 5.0));
        let stereo = measure_samples(rate, 2, &tone(rate, 2, 1_000.0, amplitude, 5.0));
        assert!((mono.lufs - stereo.lufs).abs() < 0.05);
    }

    #[test]
    fn silence_reads_as_the_absolute_gate() {
        let loudness = measure_samples(48_000, 2, &vec![0.0; 48_000 * 2]);
        assert!(loudness.lufs <= -70.0);
        assert!(loudness.peak.abs() < f32::EPSILON);
    }

    #[test]
    fn short_material_is_still_measured() {
        let rate = 48_000;
        let amplitude = 10.0_f64.powf(-23.0 / 20.0);
        let loudness = measure_samples(rate, 2, &tone(rate, 2, 1_000.0, amplitude, 0.25));
        assert!((loudness.lufs + 23.0).abs() < 0.5, "{}", loudness.lufs);
    }
}
