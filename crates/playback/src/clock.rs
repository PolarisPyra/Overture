//! Time sources, injectable so timers and history can be tested.

// Rust guideline compliant 2026-10-09

use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Where the player reads the time from.
///
/// [`SystemClock`] is the real one; [`ManualClock`] only moves when told to.
pub trait Clock: Send + Sync + fmt::Debug {
    /// Monotonic time, for timers and intervals.
    fn now(&self) -> Instant;

    /// Wall-clock time in seconds since the Unix epoch, for history.
    fn unix(&self) -> i64;
}

/// The operating system's clocks.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX))
    }
}

/// A clock that stands still until [`ManualClock::advance`] moves it.
///
/// Clones share the same time, so a test can keep one and hand another to
/// the player.
#[derive(Debug, Clone)]
pub struct ManualClock {
    inner: Arc<Mutex<ManualTime>>,
}

#[derive(Debug)]
struct ManualTime {
    start: Instant,
    unix_start: i64,
    elapsed: Duration,
}

impl ManualClock {
    /// A clock reading `unix` seconds since the epoch.
    #[must_use]
    pub fn new(unix: i64) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ManualTime {
                start: Instant::now(),
                unix_start: unix,
                elapsed: Duration::ZERO,
            })),
        }
    }

    /// Moves the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        self.time().elapsed += by;
    }

    fn time(&self) -> std::sync::MutexGuard<'_, ManualTime> {
        // The lock guards plain values that stay consistent even after a
        // panic elsewhere, so a poisoned lock is still usable.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        let time = self.time();
        time.start + time.elapsed
    }

    fn unix(&self) -> i64 {
        let time = self.time();
        time.unix_start + i64::try_from(time.elapsed.as_secs()).unwrap_or(i64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_clock_moves_only_when_advanced() {
        let clock = ManualClock::new(1_000);
        let shared = clock.clone();
        let before = clock.now();
        assert_eq!(clock.now(), before);
        shared.advance(Duration::from_secs(90));
        assert_eq!(clock.now() - before, Duration::from_secs(90));
        assert_eq!(clock.unix(), 1_090);
    }
}
