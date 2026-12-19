//! Channel mapping and gain applied between the decoder and the ring.

// Rust guideline compliant 2026-10-09

/// Maps `input` from `from` channels to `to` channels, scaled by `gain`.
///
/// `gain` holds the factors at the first and past the last frame; frames in
/// between are scaled by a straight line between them, so a gain change has
/// no click. Mono is copied to every output channel; more channels than the
/// device has are folded down by keeping the front pair, which is what
/// stereo devices are expected to play for multichannel music.
pub(crate) fn remix(input: &[f32], from: usize, to: usize, gain: (f32, f32), out: &mut Vec<f32>) {
    let frames = input.len() / from;
    out.reserve(frames * to);
    let (start, end) = gain;
    if (end - start).abs() > f32::EPSILON {
        let step = (end - start) / frames.max(1) as f32;
        for (index, frame) in input.chunks_exact(from).enumerate() {
            let gain = start + step * index as f32;
            let first = out.len();
            remix(frame, from, to, (gain, gain), out);
            debug_assert_eq!(out.len() - first, to);
        }
        return;
    }
    let gain = start;
    if from == to {
        if (gain - 1.0).abs() < f32::EPSILON {
            out.extend_from_slice(input);
        } else {
            out.extend(input.iter().map(|sample| sample * gain));
        }
        return;
    }
    for frame in input.chunks_exact(from) {
        match (from, to) {
            (1, _) => out.extend(std::iter::repeat_n(frame[0] * gain, to)),
            (_, 1) => out.push((frame[0] + frame[1]) * 0.5 * gain),
            _ => {
                let shared = from.min(to);
                out.extend(frame[..shared].iter().map(|sample| sample * gain));
                out.extend(std::iter::repeat_n(0.0, to - shared));
            }
        }
    }
}

/// Converts a decibel adjustment into an amplitude factor.
pub(crate) fn db_to_amplitude(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ramp_moves_linearly_between_gains() {
        let mut out = Vec::new();
        remix(&[1.0; 8], 2, 2, (0.0, 1.0), &mut out);
        assert_eq!(out, [0.0, 0.0, 0.25, 0.25, 0.5, 0.5, 0.75, 0.75]);
    }

    #[test]
    fn steady_gain_scales_and_maps_mono() {
        let mut out = Vec::new();
        remix(&[0.5, 1.0], 1, 2, (0.5, 0.5), &mut out);
        assert_eq!(out, [0.25, 0.25, 0.5, 0.5]);
    }
}
