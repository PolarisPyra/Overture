//! How one track hands over to the next.
//!
//! Gapless playback appends the next track's first sample right after the
//! last one of the current track. Crossfades overlap the two with an
//! equal-power curve, so the loudness stays even through the overlap. Smart
//! transitions look at the loudness envelope of both tracks: trailing and
//! leading silence is skipped and the fade starts where the outgoing track's
//! energy drops away.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

/// Shortest fixed crossfade.
pub const MIN_CROSSFADE: Duration = Duration::from_millis(500);
/// Longest fixed crossfade.
pub const MAX_CROSSFADE: Duration = Duration::from_secs(12);

/// Length of one envelope step.
pub(crate) const HOP: Duration = Duration::from_millis(50);
/// Level under which an envelope step counts as silence, in dBFS.
const SILENCE_DB: f64 = -55.0;
/// How far below the track's typical level its outro must drop, in dB.
const DROP_DB: f64 = 8.0;
/// Shortest smart fade.
const MIN_SMART_FADE: Duration = Duration::from_secs(1);
/// Smart fade used when the outgoing track ends without dropping off.
const DEFAULT_SMART_FADE: Duration = Duration::from_secs(6);
/// Smart fade used when the incoming track starts at full level.
const LOUD_START_FADE: Duration = Duration::from_secs(2);
/// How much of the incoming track's start is judged for loudness.
const HEAD_JUDGED: Duration = Duration::from_secs(1);
/// Incoming starts count as loud when within this many dB of the outgoing level.
const LOUD_START_MARGIN_DB: f64 = 3.0;

/// How consecutive tracks are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transition {
    /// The next track starts on the sample after the current one ends.
    #[default]
    Gapless,
    /// Tracks overlap by a fixed time (0.5 to 12 s) with an equal-power fade.
    Crossfade(Duration),
    /// The overlap follows the music, up to `max`, skipping silence at the seam.
    Smart {
        /// Longest overlap.
        max: Duration,
    },
}

impl Transition {
    /// The transition with its duration clamped to the supported range.
    #[must_use]
    pub fn clamped(self) -> Self {
        match self {
            Self::Gapless => Self::Gapless,
            Self::Crossfade(length) => Self::Crossfade(length.clamp(MIN_CROSSFADE, MAX_CROSSFADE)),
            Self::Smart { max } => Self::Smart {
                max: max.clamp(MIN_SMART_FADE, MAX_CROSSFADE),
            },
        }
    }

    /// The longest overlap this transition can ask for.
    #[must_use]
    pub fn max_overlap(self) -> Duration {
        match self.clamped() {
            Self::Gapless => Duration::ZERO,
            Self::Crossfade(length) => length,
            Self::Smart { max } => max,
        }
    }
}

/// Gains of the outgoing and incoming track at `progress` (0 to 1) through a fade.
///
/// The squares of the two gains always sum to one, which keeps the power of
/// uncorrelated music constant through the overlap.
pub(crate) fn equal_power(progress: f64) -> (f64, f64) {
    let angle = progress.clamp(0.0, 1.0) * std::f64::consts::FRAC_PI_2;
    (angle.cos(), angle.sin())
}

/// Where and how long to overlap two tracks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FadePlan {
    /// Silence at the end of the outgoing track that is not played.
    pub(crate) trim_tail: Duration,
    /// Silence at the start of the incoming track that is not played.
    pub(crate) skip_head: Duration,
    /// Length of the overlap.
    pub(crate) fade: Duration,
}

/// Level of each [`HOP`] of interleaved samples, in dBFS RMS.
pub(crate) fn envelope(samples: &[f32], channels: usize, rate: u32) -> Vec<f64> {
    let hop = ((HOP.as_secs_f64() * f64::from(rate)) as usize).max(1) * channels.max(1);
    samples
        .chunks(hop)
        .map(|chunk| {
            let power = chunk
                .iter()
                .map(|&s| f64::from(s) * f64::from(s))
                .sum::<f64>()
                / chunk.len() as f64;
            10.0 * power.max(1e-12).log10()
        })
        .collect()
}

/// Plans a smart fade from the outgoing `tail` and incoming `head` envelopes.
///
/// Both are [`envelope`]s: `tail` covers the end of the outgoing track,
/// `head` the start of the incoming one.
pub(crate) fn smart_plan(tail: &[f64], head: &[f64], max: Duration) -> FadePlan {
    let hop = HOP.as_secs_f64();
    let max = max.clamp(MIN_SMART_FADE, MAX_CROSSFADE);
    let trailing = tail
        .iter()
        .rev()
        .take_while(|level| **level < SILENCE_DB)
        .count();
    let leading = head.iter().take_while(|level| **level < SILENCE_DB).count();
    let audible = &tail[..tail.len() - trailing];
    let fade = if audible.is_empty() {
        MIN_SMART_FADE
    } else {
        let mut sorted: Vec<f64> = audible.to_vec();
        sorted.sort_by(f64::total_cmp);
        // The upper quartile stands for the body of the track, not its fade.
        let reference = sorted[sorted.len() * 3 / 4];
        let quiet = audible
            .iter()
            .rev()
            .take_while(|level| **level < reference - DROP_DB)
            .count();
        let mut fade = if quiet == 0 {
            DEFAULT_SMART_FADE
        } else {
            Duration::from_secs_f64(quiet as f64 * hop)
        };
        let judged = (HEAD_JUDGED.as_secs_f64() / hop) as usize;
        let start = &head[leading.min(head.len())..];
        let start = &start[..judged.min(start.len())];
        if !start.is_empty() {
            let level = start.iter().sum::<f64>() / start.len() as f64;
            if level >= reference - LOUD_START_MARGIN_DB {
                fade = fade.min(LOUD_START_FADE);
            }
        }
        fade
    };
    let available = Duration::from_secs_f64(audible.len() as f64 * hop);
    FadePlan {
        trim_tail: Duration::from_secs_f64(trailing as f64 * hop),
        skip_head: Duration::from_secs_f64(leading as f64 * hop),
        fade: fade
            .clamp(MIN_SMART_FADE, max)
            .min(available.max(MIN_SMART_FADE)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_power_gains_keep_the_sum_of_squares() {
        for step in 0..=100 {
            let (out, incoming) = equal_power(f64::from(step) / 100.0);
            assert!((out * out + incoming * incoming - 1.0).abs() < 1e-12);
        }
        assert_eq!(equal_power(0.0), (1.0, 0.0));
        let (out, incoming) = equal_power(1.0);
        assert!(out.abs() < 1e-12 && (incoming - 1.0).abs() < 1e-12);
        let (out, incoming) = equal_power(0.5);
        assert!((out - incoming).abs() < 1e-12);
    }

    #[test]
    fn durations_are_clamped() {
        assert_eq!(
            Transition::Crossfade(Duration::from_secs(60)).clamped(),
            Transition::Crossfade(MAX_CROSSFADE)
        );
        assert_eq!(
            Transition::Crossfade(Duration::ZERO).max_overlap(),
            MIN_CROSSFADE
        );
        assert_eq!(Transition::Gapless.max_overlap(), Duration::ZERO);
    }

    #[test]
    fn envelope_reads_rms_levels() {
        let full: Vec<f32> = (0..4_800)
            .map(|n| if n % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        let levels = envelope(&full, 1, 48_000);
        assert_eq!(levels.len(), 2);
        assert!((levels[0] - 20.0 * 0.5_f64.log10()).abs() < 1e-6);
    }

    #[test]
    fn smart_fade_starts_where_the_outro_drops() {
        // 20 s at -10 dB, a 3 s outro at -30 dB, then 2 s of silence.
        let mut tail = vec![-10.0; 400];
        tail.extend(vec![-30.0; 60]);
        tail.extend(vec![-90.0; 40]);
        // The next track opens with 1 s of silence, then starts softly.
        let mut head = vec![-90.0; 20];
        head.extend(vec![-35.0; 100]);
        let plan = smart_plan(&tail, &head, Duration::from_secs(8));
        assert_eq!(plan.trim_tail, Duration::from_secs(2));
        assert_eq!(plan.skip_head, Duration::from_secs(1));
        assert_eq!(plan.fade, Duration::from_secs(3));
    }

    #[test]
    fn loud_openings_get_a_short_fade() {
        let tail = vec![-10.0; 400];
        let head = vec![-9.0; 100];
        let plan = smart_plan(&tail, &head, Duration::from_secs(8));
        assert_eq!(plan.fade, LOUD_START_FADE);
        assert_eq!(plan.trim_tail, Duration::ZERO);
        let quiet_head = vec![-40.0; 100];
        let plan = smart_plan(&tail, &quiet_head, Duration::from_secs(4));
        assert_eq!(plan.fade, Duration::from_secs(4));
    }
}
