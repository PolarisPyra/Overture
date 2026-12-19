//! Sample-rate conversion for sources that do not match the device.

// Rust guideline compliant 2026-10-09

/// Converts interleaved frames between rates with cubic Hermite interpolation.
///
/// Cheap enough to run inline with decoding, and free of the stepping
/// artifacts of linear interpolation. Equal rates pass through untouched.
#[derive(Debug)]
pub(crate) struct Resampler {
    channels: usize,
    /// Source frames advanced per output frame.
    step: f64,
    /// Read position in `pending`, in frames.
    position: f64,
    /// Source frames not yet fully consumed, interleaved.
    pending: Vec<f32>,
}

impl Resampler {
    /// Creates a converter from `from` Hz to `to` Hz for `channels` channels.
    pub(crate) fn new(from: u32, to: u32, channels: usize) -> Self {
        Self {
            channels,
            step: f64::from(from) / f64::from(to),
            // One frame of history before the first sample keeps the
            // interpolation window inside the buffer.
            position: 1.0,
            pending: vec![0.0; channels],
        }
    }

    /// Whether the rates match and frames pass through unchanged.
    pub(crate) fn is_passthrough(&self) -> bool {
        (self.step - 1.0).abs() < f64::EPSILON
    }

    /// Converts `input`, appending the result to `out`.
    pub(crate) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_passthrough() {
            out.extend_from_slice(input);
            return;
        }
        let channels = self.channels;
        self.pending.extend_from_slice(input);
        let frames = self.pending.len() / channels;
        out.reserve(((frames as f64) / self.step) as usize * channels + channels);
        while self.position + 2.0 < frames as f64 {
            let index = self.position as usize;
            let t = (self.position - index as f64) as f32;
            for channel in 0..channels {
                let at = |frame: usize| self.pending[frame * channels + channel];
                out.push(hermite(
                    at(index - 1),
                    at(index),
                    at(index + 1),
                    at(index + 2),
                    t,
                ));
            }
            self.position += self.step;
        }
        // Keep one frame before the read position as history.
        let keep_from = (self.position as usize).saturating_sub(1);
        self.pending.drain(..keep_from * channels);
        self.position -= keep_from as f64;
    }
}

/// Catmull-Rom interpolation between `b` and `c` at `t` in 0..1.
fn hermite(a: f32, b: f32, c: f32, d: f32, t: f32) -> f32 {
    let c1 = 0.5 * (c - a);
    let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
    let c3 = 0.5 * (d - a) + 1.5 * (b - c);
    ((c3 * t + c2) * t + c1) * t + b
}
