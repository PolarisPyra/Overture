//! The real-time device callback.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use cpal::{Device, FromSample, SizedSample, Stream, StreamConfig, traits::DeviceTrait};

use crate::{
    buffer::Shared,
    dop::{DSD_SILENCE, DopMonitor, MARKER_A, MARKER_B, dop_level, sample_to_word, word_to_sample},
    format::DeviceFormat,
};

/// Length of the gain ramp on pause, resume and volume changes, in seconds.
///
/// Five milliseconds removes the click of a hard cut while still sounding
/// instant.
const RAMP_SECONDS: f32 = 0.005;

/// State the device callback owns. It never locks or allocates.
pub(crate) struct Callback {
    consumer: rtrb::Consumer<f32>,
    shared: Arc<Shared>,
    channels: usize,
    consumed: u64,
    gain: f32,
    ramp_step: f32,
    /// Whether samples pass untouched (DoP): no gain, DSD silence on gaps.
    raw: bool,
    /// Marker of the last DoP frame sent, so silence continues the alternation.
    last_marker: u8,
    /// Decodes DoP frames for the scope, which needs PCM.
    monitor: DopMonitor,
}

impl Callback {
    /// Creates a callback reading from `consumer` in `format`.
    pub(crate) fn new(
        consumer: rtrb::Consumer<f32>,
        shared: Arc<Shared>,
        format: DeviceFormat,
        raw: bool,
    ) -> Self {
        let consumed = shared.consumed();
        let monitor = DopMonitor::new(format.sample_rate);
        shared.scope.set_rate(if raw {
            monitor.rate(format.sample_rate)
        } else {
            format.sample_rate
        });
        Self {
            consumer,
            shared,
            channels: usize::from(format.channels),
            consumed,
            gain: 0.0,
            ramp_step: 1.0 / (format.sample_rate as f32 * RAMP_SECONDS),
            raw,
            last_marker: MARKER_B,
            monitor,
        }
    }

    /// Fills `data` with the next frames from the ring.
    fn fill<T: SizedSample + FromSample<f32>>(&mut self, data: &mut [T]) {
        let channels = self.channels;
        // Frames written before the last flush are stale: drop them unplayed.
        let skip_to = self.shared.skip_to();
        if self.consumed < skip_to {
            let stale = (skip_to - self.consumed).min((self.consumer.slots() / channels) as u64);
            if let Ok(chunk) = self.consumer.read_chunk(stale as usize * channels) {
                chunk.commit_all();
                self.consumed += stale;
            }
        }
        let paused = self.shared.paused();
        let target = if paused { 0.0 } else { self.shared.volume() };
        let silent = paused && self.gain <= 0.0;
        let wanted = data.len() / channels;
        let available = if silent || self.consumed < skip_to {
            0
        } else {
            wanted.min(self.consumer.slots() / channels)
        };
        let mut written = 0;
        if self.raw {
            if let Ok(chunk) = self.consumer.read_chunk(available * channels) {
                let (first, second) = chunk.as_slices();
                for (out, sample) in data.iter_mut().zip(first.iter().chain(second)) {
                    *out = T::from_sample(*sample);
                }
                let monitor = &mut self.monitor;
                self.shared.scope.write(
                    first
                        .chunks_exact(channels)
                        .chain(second.chunks_exact(channels))
                        .filter_map(|frame| monitor.push(dop_level(frame))),
                );
                if let Some(last) = second.last().or_else(|| first.last()) {
                    // The marker is the top byte of the 24-bit word.
                    self.last_marker = (sample_to_word(*last) >> 16) as u8;
                }
                chunk.commit_all();
                written = available * channels;
            }
            // DoP has no zero: a gap is filled with DSD silence whose
            // markers continue the alternation so the DAC stays locked.
            for frame in data[written..].chunks_exact_mut(channels) {
                self.last_marker = if self.last_marker == MARKER_A {
                    MARKER_B
                } else {
                    MARKER_A
                };
                let sample =
                    T::from_sample(word_to_sample(self.last_marker, DSD_SILENCE, DSD_SILENCE));
                frame.fill(sample);
            }
            // The DSD silence filling the gap reads as silence.
            let monitor = &mut self.monitor;
            self.shared
                .scope
                .write((available..data.len() / channels).filter_map(|_| monitor.push(0.0)));
            self.consumed += available as u64;
            self.shared.set_consumed(self.consumed);
            return;
        }
        if let Ok(chunk) = self.consumer.read_chunk(available * channels) {
            let (first, second) = chunk.as_slices();
            for (frame, samples) in data.chunks_exact_mut(channels).zip(
                first
                    .chunks_exact(channels)
                    .chain(second.chunks_exact(channels)),
            ) {
                self.gain = step_toward(self.gain, target, self.ramp_step);
                for (out, sample) in frame.iter_mut().zip(samples) {
                    *out = T::from_sample(sample * self.gain);
                }
            }
            let scale = 1.0 / channels as f32;
            self.shared.scope.write(
                first
                    .chunks_exact(channels)
                    .chain(second.chunks_exact(channels))
                    .map(|frame| frame.iter().sum::<f32>() * scale),
            );
            chunk.commit_all();
            written = available * channels;
        }
        data[written..].fill(T::EQUILIBRIUM);
        // Gaps and pauses read as silence, so a visualizer falls instead of freezing.
        self.shared
            .scope
            .write(std::iter::repeat_n(0.0, wanted - available));
        if available == 0 && paused {
            self.gain = 0.0;
        }
        self.consumed += available as u64;
        self.shared.set_consumed(self.consumed);
    }
}

/// Moves `value` one ramp step toward `target`.
fn step_toward(value: f32, target: f32, step: f32) -> f32 {
    if value < target {
        (value + step).min(target)
    } else {
        (value - step).max(target)
    }
}

/// Builds an output stream on `device` that plays from `callback`.
///
/// # Errors
///
/// Returns the backend's error when the configuration is refused.
pub(crate) fn build<T: SizedSample + FromSample<f32>>(
    device: &Device,
    config: StreamConfig,
    mut callback: Callback,
    on_error: impl Fn() + Send + 'static,
) -> Result<Stream, cpal::Error> {
    device.build_output_stream::<T, _, _>(
        config,
        move |data: &mut [T], _| callback.fill(data),
        move |_| on_error(),
        None,
    )
}
