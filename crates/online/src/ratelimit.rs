//! A blocking rate limiter shared between clones.

// Rust guideline compliant 2026-10-09

use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Spaces calls at least `interval` apart, across threads and clones.
///
/// Each [`RateLimiter::acquire`] reserves the next free slot and sleeps until it comes, so
/// concurrent callers queue up instead of bursting. Clones share the schedule: give every
/// client of one service a clone of the same limiter.
#[derive(Clone, Debug)]
pub struct RateLimiter {
    interval: Duration,
    next: Arc<Mutex<Option<Instant>>>,
}

impl RateLimiter {
    /// Creates a limiter allowing one call per `interval`.
    #[must_use]
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            next: Arc::new(Mutex::new(None)),
        }
    }

    /// Returns the minimum spacing between calls.
    #[must_use]
    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Blocks until the caller may make its call.
    pub fn acquire(&self) {
        let slot = {
            // A panic while holding this lock cannot leave the instant half-written.
            let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let slot = next.map_or(now, |next| next.max(now));
            *next = Some(slot + self.interval);
            slot
        };
        let wait = slot.saturating_duration_since(Instant::now());
        if !wait.is_zero() {
            thread::sleep(wait);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spaces_calls_across_clones_and_threads() {
        let limiter = RateLimiter::new(Duration::from_millis(40));
        let start = Instant::now();
        limiter.acquire();
        assert!(start.elapsed() < Duration::from_millis(30));
        let clone = limiter.clone();
        let handle = thread::spawn(move || clone.acquire());
        limiter.acquire();
        handle.join().unwrap();
        // Three calls need two full intervals.
        assert!(start.elapsed() >= Duration::from_millis(80));
    }
}
