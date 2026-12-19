//! The sleep timer: stop playback after a while, a track or the queue.

// Rust guideline compliant 2026-10-09

use std::time::{Duration, Instant};

/// When the sleep timer goes off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SleepMode {
    /// After a fixed time.
    After(Duration),
    /// When the current track ends.
    EndOfTrack,
    /// When the queue ends.
    EndOfQueue,
}

/// What the sleep timer does when it goes off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SleepAction {
    /// Pause, keeping the position.
    #[default]
    Pause,
    /// Stop and unload the track.
    Stop,
}

/// How much is left to play, for timers that follow the music.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Left {
    /// Until the current track ends.
    pub track: Duration,
    /// Until the queue ends.
    pub queue: Duration,
}

/// A running sleep timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SleepTimer {
    mode: SleepMode,
    /// When a timed timer goes off.
    deadline: Option<Instant>,
    fade: Duration,
    action: SleepAction,
}

impl SleepTimer {
    /// A timer started at `now` that fades out over its last `fade`.
    #[must_use]
    pub fn new(mode: SleepMode, fade: Duration, action: SleepAction, now: Instant) -> Self {
        let deadline = match mode {
            SleepMode::After(after) => Some(now + after),
            SleepMode::EndOfTrack | SleepMode::EndOfQueue => None,
        };
        Self {
            mode,
            deadline,
            fade,
            action,
        }
    }

    /// When it goes off.
    #[must_use]
    pub fn mode(&self) -> SleepMode {
        self.mode
    }

    /// How long the fade-out lasts; zero for none.
    #[must_use]
    pub fn fade(&self) -> Duration {
        self.fade
    }

    /// What it does when it goes off.
    #[must_use]
    pub fn action(&self) -> SleepAction {
        self.action
    }

    /// Whether it goes off when the current track ends.
    pub(crate) fn waits_for_track(&self) -> bool {
        self.deadline.is_none() && self.mode == SleepMode::EndOfTrack
    }

    /// Whether it goes off when the queue ends.
    pub(crate) fn waits_for_queue(&self) -> bool {
        self.deadline.is_none() && self.mode == SleepMode::EndOfQueue
    }

    /// Time until it goes off.
    pub(crate) fn remaining(&self, now: Instant, left: Left) -> Duration {
        match (self.deadline, self.mode) {
            (Some(deadline), _) => deadline.saturating_duration_since(now),
            (None, SleepMode::EndOfQueue) => left.queue,
            (None, _) => left.track,
        }
    }

    /// Pushes it back by `by`, turning a track or queue timer into a timed one.
    pub(crate) fn extend(&mut self, by: Duration, now: Instant, left: Left) {
        let remaining = self.remaining(now, left) + by;
        self.mode = SleepMode::After(remaining);
        self.deadline = Some(now + remaining);
    }

    /// Whether a timed timer has gone off.
    pub(crate) fn is_due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|deadline| now >= deadline)
    }

    /// Volume factor from 0 to 1 with `remaining` time left.
    pub(crate) fn volume(&self, remaining: Duration) -> f32 {
        if self.fade.is_zero() || remaining >= self.fade {
            return 1.0;
        }
        // Squared, so the fade sounds even rather than dropping off late.
        let linear = remaining.as_secs_f32() / self.fade.as_secs_f32();
        linear * linear
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, ManualClock};

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn timed_timer_counts_down_and_fades() {
        let clock = ManualClock::new(0);
        let timer = SleepTimer::new(
            SleepMode::After(10 * MINUTE),
            MINUTE,
            SleepAction::Pause,
            clock.now(),
        );
        let left = Left::default();
        assert_eq!(timer.remaining(clock.now(), left), 10 * MINUTE);
        assert!((timer.volume(timer.remaining(clock.now(), left)) - 1.0).abs() < f32::EPSILON);
        clock.advance(9 * MINUTE + Duration::from_secs(30));
        let remaining = timer.remaining(clock.now(), left);
        assert_eq!(remaining, Duration::from_secs(30));
        assert!((timer.volume(remaining) - 0.25).abs() < 1e-6);
        assert!(!timer.is_due(clock.now()));
        clock.advance(MINUTE);
        assert!(timer.is_due(clock.now()));
        assert_eq!(timer.remaining(clock.now(), left), Duration::ZERO);
        assert!(timer.volume(Duration::ZERO).abs() < f32::EPSILON);
    }

    #[test]
    fn track_and_queue_timers_follow_the_music() {
        let clock = ManualClock::new(0);
        let left = Left {
            track: Duration::from_secs(40),
            queue: Duration::from_secs(400),
        };
        let track = SleepTimer::new(
            SleepMode::EndOfTrack,
            Duration::ZERO,
            SleepAction::Stop,
            clock.now(),
        );
        assert!(track.waits_for_track());
        assert_eq!(track.remaining(clock.now(), left), left.track);
        clock.advance(MINUTE * 60);
        assert!(!track.is_due(clock.now()), "only the track end sets it off");
        let queue = SleepTimer::new(
            SleepMode::EndOfQueue,
            Duration::ZERO,
            SleepAction::Pause,
            clock.now(),
        );
        assert!(queue.waits_for_queue());
        assert_eq!(queue.remaining(clock.now(), left), left.queue);
    }

    #[test]
    fn extending_turns_into_a_timed_timer() {
        let clock = ManualClock::new(0);
        let left = Left {
            track: Duration::from_secs(40),
            queue: Duration::ZERO,
        };
        let mut timer = SleepTimer::new(
            SleepMode::EndOfTrack,
            Duration::ZERO,
            SleepAction::Pause,
            clock.now(),
        );
        timer.extend(MINUTE, clock.now(), left);
        assert!(!timer.waits_for_track());
        assert_eq!(timer.mode(), SleepMode::After(Duration::from_secs(100)));
        clock.advance(Duration::from_secs(99));
        assert!(!timer.is_due(clock.now()));
        clock.advance(Duration::from_secs(1));
        assert!(timer.is_due(clock.now()));
    }
}
