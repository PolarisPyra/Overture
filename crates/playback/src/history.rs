//! Play counting: how much of a track was heard and whether it counts.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_library::{PlayEnd, TrackId};

/// Listening this long always counts as a play, as on Last.fm.
pub const PLAY_MIN_LISTEN: Duration = Duration::from_secs(4 * 60);

/// Largest position step between two observations still counted as listening.
///
/// Observations come a few times a second; anything larger is a seek.
const MAX_STEP: Duration = Duration::from_secs(5);

/// How close to its end a track may have been last seen and still count as played out.
///
/// Covers crossfades, during which the next track already counts as current.
const END_STEP: Duration = Duration::from_secs(15);

/// Whether hearing `listened` of a track lasting `duration` counts as a play.
///
/// It does past half the track or past [`PLAY_MIN_LISTEN`].
#[must_use]
pub fn counts_as_play(listened: Duration, duration: Duration) -> bool {
    listened > PLAY_MIN_LISTEN || (!duration.is_zero() && listened * 2 > duration)
}

/// Why playback left a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Leave {
    /// It played to its end.
    Finished,
    /// The user moved to another track.
    Skipped,
    /// Playback stopped or moved elsewhere.
    Stopped,
}

/// Follows one play of a track, adding up what was heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlayTracker {
    /// The track playing.
    pub track: TrackId,
    /// Its length.
    pub duration: Duration,
    /// The journal's handle for this play.
    pub play: Option<u64>,
    listened: Duration,
    last: Option<Duration>,
}

impl PlayTracker {
    pub(crate) fn new(track: TrackId, duration: Duration, start: Duration) -> Self {
        Self {
            track,
            duration,
            play: None,
            listened: Duration::ZERO,
            last: Some(start),
        }
    }

    /// How much was heard so far.
    pub(crate) fn listened(&self) -> Duration {
        self.listened
    }

    /// Notes that playback is at `position`, counting the time since the last note.
    pub(crate) fn observe(&mut self, position: Duration) {
        if let Some(last) = self.last
            && position >= last
            && position - last <= MAX_STEP
        {
            self.listened += position - last;
        }
        self.last = Some(position);
    }

    /// Notes a jump to `position`, which does not count as listening.
    pub(crate) fn seeked(&mut self, position: Duration) {
        self.last = Some(position);
    }

    /// Notes that the track played out, counting the end not observed yet.
    pub(crate) fn reached_end(&mut self) {
        if let Some(last) = self.last
            && self.duration > last
            && self.duration - last <= END_STEP
        {
            self.listened += self.duration - last;
        }
        self.last = Some(self.duration);
    }

    /// How the play is recorded when left for `reason`.
    pub(crate) fn end(&self, reason: Leave) -> PlayEnd {
        if counts_as_play(self.listened, self.duration) {
            PlayEnd::Completed
        } else if reason == Leave::Skipped {
            PlayEnd::Skipped
        } else {
            PlayEnd::Stopped
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn half_or_four_minutes_counts() {
        let song = 200 * SECOND;
        assert!(!counts_as_play(100 * SECOND, song));
        assert!(counts_as_play(101 * SECOND, song));
        let long = 3_600 * SECOND;
        assert!(!counts_as_play(240 * SECOND, long));
        assert!(counts_as_play(241 * SECOND, long));
        assert!(!counts_as_play(SECOND, Duration::ZERO));
    }

    #[test]
    fn seeks_do_not_count_as_listening() {
        let mut play = PlayTracker::new(TrackId(1), 300 * SECOND, Duration::ZERO);
        for step in 1..=20 {
            play.observe(step * SECOND);
        }
        assert_eq!(play.listened(), 20 * SECOND);
        play.observe(200 * SECOND);
        assert_eq!(play.listened(), 20 * SECOND);
        play.seeked(10 * SECOND);
        play.observe(12 * SECOND);
        assert_eq!(play.listened(), 22 * SECOND);
        assert_eq!(play.end(Leave::Skipped), PlayEnd::Skipped);
        assert_eq!(play.end(Leave::Stopped), PlayEnd::Stopped);
    }

    #[test]
    fn playing_out_counts_the_unobserved_end() {
        let mut play = PlayTracker::new(TrackId(1), 100 * SECOND, Duration::ZERO);
        for step in 1..=45 {
            play.observe(step * 2 * SECOND);
        }
        assert_eq!(play.listened(), 90 * SECOND);
        play.reached_end();
        assert_eq!(play.listened(), 100 * SECOND);
        assert_eq!(play.end(Leave::Finished), PlayEnd::Completed);
        assert_eq!(play.end(Leave::Skipped), PlayEnd::Completed);
    }
}
