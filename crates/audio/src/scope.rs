//! A tap on the samples leaving for the device, and a spectrum analyzer that reads it.
//!
//! The device callback writes every frame it plays, mixed to mono, into
//! [`Scope`] without locking or allocating. The interface reads the latest
//! frames whenever it draws and turns them into bands with [`Spectrum`].

// Rust guideline compliant 2026-10-09

use std::{
    f32::consts::PI,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicUsize, Ordering},
    },
};

/// Frames the scope keeps; a power of two so positions wrap with a mask.
pub const SCOPE_FRAMES: usize = 4096;
/// Mask turning a running frame count into a slot of the scope.
const SCOPE_MASK: usize = SCOPE_FRAMES - 1;
/// Lowest frequency a spectrum band starts at, in hertz.
const LOW_HZ: f32 = 30.0;
/// Highest frequency a spectrum band ends at, in hertz.
const HIGH_HZ: f32 = 16_000.0;
/// Level shown as an empty band, in dB below full scale.
const FLOOR_DB: f32 = -72.0;

/// The latest frames played, mixed to mono, shared by the device callback and readers.
#[derive(Debug)]
struct Frames {
    samples: Box<[AtomicU32]>,
    /// Frames written since the stream opened; the newest is at `written - 1`.
    written: AtomicUsize,
    /// Rate of the frames, in hertz.
    rate: AtomicU32,
}

/// What is playing right now, as the device hears it, for visualizers.
///
/// Cloning is cheap: every clone reads the same frames.
#[derive(Debug, Clone)]
pub struct Scope(Arc<Frames>);

impl Default for Scope {
    fn default() -> Self {
        Self(Arc::new(Frames {
            samples: (0..SCOPE_FRAMES).map(|_| AtomicU32::new(0)).collect(),
            written: AtomicUsize::new(0),
            rate: AtomicU32::new(0),
        }))
    }
}

impl Scope {
    /// Records the rate of the frames about to be written.
    pub(crate) fn set_rate(&self, rate: u32) {
        self.0.rate.store(rate, Ordering::Relaxed);
    }

    /// Appends `frames` mono samples; called only from the device callback.
    pub(crate) fn write(&self, frames: impl IntoIterator<Item = f32>) {
        let mut position = self.0.written.load(Ordering::Relaxed);
        for sample in frames {
            self.0.samples[position & SCOPE_MASK].store(sample.to_bits(), Ordering::Relaxed);
            position = position.wrapping_add(1);
        }
        self.0.written.store(position, Ordering::Release);
    }

    /// Rate of the frames in hertz, zero before any output opened.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.0.rate.load(Ordering::Relaxed)
    }

    /// Frames written so far; unchanged between two reads means nothing new played.
    #[must_use]
    pub fn written(&self) -> usize {
        self.0.written.load(Ordering::Acquire)
    }

    /// Fills `out` with the newest frames, oldest first; at most [`SCOPE_FRAMES`] are kept.
    pub fn latest(&self, out: &mut [f32]) {
        let len = out.len().min(SCOPE_FRAMES);
        let end = self.written();
        let start = end.wrapping_sub(len);
        for (offset, slot) in out[..len].iter_mut().enumerate() {
            let position = start.wrapping_add(offset);
            *slot = f32::from_bits(self.0.samples[position & SCOPE_MASK].load(Ordering::Relaxed));
        }
        out[len..].fill(0.0);
    }
}

/// Turns blocks of samples into levels of log-spaced frequency bands.
///
/// Holds its buffers so analyzing does not allocate.
#[derive(Debug, Clone)]
pub struct Spectrum {
    size: usize,
    window: Vec<f32>,
    /// Sum of the window, to scale a full-scale sine to 0 dB.
    window_sum: f32,
    real: Vec<f32>,
    imaginary: Vec<f32>,
    /// Cosine and sine of each twiddle angle.
    twiddles: Vec<(f32, f32)>,
}

impl Spectrum {
    /// An analyzer of blocks of `size` samples, rounded up to a power of two of at least 64.
    #[must_use]
    pub fn new(size: usize) -> Self {
        let size = size.max(64).next_power_of_two();
        // Hann window: low leakage between neighboring bands.
        let window: Vec<f32> = (0..size)
            .map(|index| 0.5 - 0.5 * (2.0 * PI * index as f32 / size as f32).cos())
            .collect();
        let window_sum = window.iter().sum();
        let twiddles = (0..size / 2)
            .map(|index| {
                let angle = -2.0 * PI * index as f32 / size as f32;
                (angle.cos(), angle.sin())
            })
            .collect();
        Self {
            size,
            window,
            window_sum,
            real: vec![0.0; size],
            imaginary: vec![0.0; size],
            twiddles,
        }
    }

    /// Samples per block.
    #[must_use]
    pub fn size(&self) -> usize {
        self.size
    }

    /// Fills `bands` with levels from 0 (silent) to 1 (full scale) of `samples` played at `rate` hertz.
    ///
    /// Bands are spaced evenly in pitch from 30 Hz to 16 kHz (or half
    /// `rate`, if lower); each takes the loudest frequency in its range.
    /// Only the first [`Spectrum::size`] samples are read; missing ones count as silence.
    pub fn analyze(&mut self, samples: &[f32], rate: u32, bands: &mut [f32]) {
        if bands.is_empty() {
            return;
        }
        if rate == 0 {
            bands.fill(0.0);
            return;
        }
        for (index, (real, imaginary)) in self.real.iter_mut().zip(&mut self.imaginary).enumerate()
        {
            *real = samples.get(index).copied().unwrap_or(0.0) * self.window[index];
            *imaginary = 0.0;
        }
        self.transform();
        let bin_hz = rate as f32 / self.size as f32;
        let high = HIGH_HZ.min(rate as f32 / 2.0);
        let ratio = (high / LOW_HZ).max(1.0);
        let count = bands.len() as f32;
        let last_bin = self.size / 2;
        for (band, level) in bands.iter_mut().enumerate() {
            let from = LOW_HZ * ratio.powf(band as f32 / count);
            let to = LOW_HZ * ratio.powf((band + 1) as f32 / count);
            let first = ((from / bin_hz).floor() as usize).clamp(1, last_bin);
            let last = ((to / bin_hz).ceil() as usize).clamp(first, last_bin);
            let mut peak = 0.0_f32;
            for bin in first..=last {
                let power =
                    self.real[bin] * self.real[bin] + self.imaginary[bin] * self.imaginary[bin];
                peak = peak.max(power);
            }
            let amplitude = 2.0 * peak.sqrt() / self.window_sum;
            let db = 20.0 * amplitude.max(1e-9).log10();
            *level = ((db - FLOOR_DB) / -FLOOR_DB).clamp(0.0, 1.0);
        }
    }

    /// In-place iterative radix-2 FFT of `real` + i·`imaginary`.
    fn transform(&mut self) {
        let size = self.size;
        let bits = size.trailing_zeros();
        for index in 0..size {
            let reversed = index.reverse_bits() >> (usize::BITS - bits);
            if reversed > index {
                self.real.swap(index, reversed);
                self.imaginary.swap(index, reversed);
            }
        }
        let mut length = 2;
        while length <= size {
            let half = length / 2;
            let stride = size / length;
            for start in (0..size).step_by(length) {
                for offset in 0..half {
                    let (cos, sin) = self.twiddles[offset * stride];
                    let (a, b) = (start + offset, start + offset + half);
                    let real = self.real[b] * cos - self.imaginary[b] * sin;
                    let imaginary = self.real[b] * sin + self.imaginary[b] * cos;
                    self.real[b] = self.real[a] - real;
                    self.imaginary[b] = self.imaginary[a] - imaginary;
                    self.real[a] += real;
                    self.imaginary[a] += imaginary;
                }
            }
            length *= 2;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, rate: u32, len: usize, amplitude: f32) -> Vec<f32> {
        (0..len)
            .map(|index| amplitude * (2.0 * PI * hz * index as f32 / rate as f32).sin())
            .collect()
    }

    #[test]
    fn scope_keeps_the_newest_frames_in_order() {
        let scope = Scope::default();
        scope.write((0..SCOPE_FRAMES + 10).map(|index| index as f32));
        let mut out = [0.0; 4];
        scope.latest(&mut out);
        let newest = (SCOPE_FRAMES + 9) as f32;
        assert_eq!(out, [newest - 3.0, newest - 2.0, newest - 1.0, newest]);
        assert_eq!(scope.written(), SCOPE_FRAMES + 10);
    }

    #[test]
    fn a_sine_lights_only_the_band_holding_it() {
        let rate = 48_000;
        let mut spectrum = Spectrum::new(2048);
        let mut bands = [0.0; 24];
        spectrum.analyze(&sine(1000.0, rate, 2048, 1.0), rate, &mut bands);
        let loudest = bands
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .map(|(index, _)| index)
            .unwrap();
        let ratio = HIGH_HZ / LOW_HZ;
        let from = LOW_HZ * ratio.powf(loudest as f32 / 24.0);
        let to = LOW_HZ * ratio.powf((loudest + 1) as f32 / 24.0);
        assert!(
            from <= 1100.0 && to >= 900.0,
            "1 kHz landed in {from}..{to} Hz"
        );
        assert!(
            bands[loudest] > 0.95,
            "a full-scale sine reads near 0 dB: {}",
            bands[loudest]
        );
        assert!(
            bands[0] < 0.3 && bands[23] < 0.3,
            "far bands stay low: {bands:?}"
        );
    }

    #[test]
    fn silence_and_unknown_rate_read_empty() {
        let mut spectrum = Spectrum::new(1024);
        let mut bands = [1.0; 8];
        spectrum.analyze(&[0.0; 1024], 44_100, &mut bands);
        assert!(bands.iter().all(|&level| level == 0.0));
        bands.fill(1.0);
        spectrum.analyze(&sine(440.0, 44_100, 1024, 1.0), 0, &mut bands);
        assert!(bands.iter().all(|&level| level == 0.0));
    }
}
