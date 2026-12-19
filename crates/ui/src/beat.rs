//! A shared beat for views that animate while music plays.
//!
//! The disc and the seek bar redraw on their own timers. Timed from one
//! epoch, their redraws land on the same beats and share a frame, instead of
//! each costing a redraw of the window of its own.

// Rust guideline compliant 2026-10-09

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

/// Time between beats: thirty a second.
///
/// The spinning disc has a copy for every beat, and the seek bar's waves move
/// a fraction of a pixel per beat, so a faster display gains nothing visible
/// from redrawing them more often.
pub const BEAT: Duration = Duration::from_micros(33_333);

/// When the beats are counted from.
static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Time from now until the next beat.
#[must_use]
pub fn until_next() -> Duration {
    let period = BEAT.as_nanos();
    let into = EPOCH.elapsed().as_nanos() % period;
    // Below one beat, so it fits in a u64 of nanoseconds.
    Duration::from_nanos(u64::try_from(period - into).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_beat_is_within_one_beat() {
        let wait = until_next();
        assert!(wait > Duration::ZERO);
        assert!(wait <= BEAT);
    }
}
