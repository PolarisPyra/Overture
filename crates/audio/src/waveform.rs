//! Peak overviews of whole tracks, for seek bars.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use crate::{
    decoder::{Input, OpenContext, Source},
    engine::AudioError,
};

/// Frames folded into one peak while decoding.
///
/// 256 frames is under 6 ms at 44.1 kHz: far finer than any seek bar, yet
/// it keeps memory for an hour-long track under a megabyte.
const PEAK_FRAMES: usize = 256;

/// Measures `buckets` peak levels spread evenly over `input`.
///
/// Each value is the largest absolute sample (0 to 1, all channels) in its
/// slice of the track. Decoding runs on the calling thread, so call this
/// off the UI thread.
///
/// # Errors
///
/// Returns [`AudioError::Open`] when the input cannot be read and
/// [`AudioError::Decode`] when it holds no decodable audio.
pub fn waveform(input: &Input, buckets: usize) -> Result<Vec<f32>, AudioError> {
    if buckets == 0 {
        return Ok(Vec::new());
    }
    let mut source = Source::open_input(input, Duration::ZERO, &OpenContext::offline())?;
    let channels = usize::from(source.channels()).max(1);
    let mut peaks = Vec::new();
    let mut decoded = Vec::new();
    let mut current = 0.0_f32;
    let mut counted = 0;
    while source.next(&mut decoded)? {
        for frame in decoded.chunks_exact(channels) {
            current = frame
                .iter()
                .fold(current, |peak, sample| peak.max(sample.abs()));
            counted += 1;
            if counted == PEAK_FRAMES {
                peaks.push(current);
                current = 0.0;
                counted = 0;
            }
        }
        decoded.clear();
    }
    if counted > 0 {
        peaks.push(current);
    }
    Ok(merge(&peaks, buckets))
}

/// Folds `peaks` into `buckets` maxima; short inputs are stretched.
fn merge(peaks: &[f32], buckets: usize) -> Vec<f32> {
    if peaks.is_empty() {
        return vec![0.0; buckets];
    }
    (0..buckets)
        .map(|bucket| {
            let start = bucket * peaks.len() / buckets;
            let end = ((bucket + 1) * peaks.len() / buckets)
                .max(start + 1)
                .min(peaks.len());
            peaks[start.min(peaks.len() - 1)..end]
                .iter()
                .fold(0.0_f32, |peak, value| peak.max(*value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merging_keeps_the_maxima() {
        let peaks = [0.1, 0.9, 0.2, 0.3, 0.5, 0.4];
        assert_eq!(merge(&peaks, 3), [0.9, 0.3, 0.5]);
        assert_eq!(merge(&peaks, 1), [0.9]);
        assert_eq!(merge(&[0.5, 0.25], 4), [0.5, 0.5, 0.25, 0.25]);
        assert_eq!(merge(&[], 2), [0.0, 0.0]);
    }
}
