//! Scrobbling: when a play counts, the offline queue and the background submitter.
//!
//! The pieces, from the inside out:
//!
//! - [`ScrobblePolicy`] decides when a play counts as a listen: the track is at least 30
//!   seconds long and was listened to for half its length or four minutes, whichever comes
//!   first (the Last.fm and ListenBrainz rule; all three values are configurable).
//! - [`PlayTracker`] measures the time actually spent listening (pauses and seeks excluded)
//!   and emits a [`Scrobble`] once the policy is met.
//! - [`ScrobbleQueue`] is the persistent JSON-lines file of scrobbles not yet accepted by a
//!   backend.
//! - [`Scrobbler`] ties them together: it is fed playback events, sends "now playing"
//!   notices, queues scrobbles for every configured [`Backend`] and submits them in batches
//!   from a worker thread, retrying with exponential backoff while offline.

// Rust guideline compliant 2026-10-09

mod queue;
mod scrobbler;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

#[doc(inline)]
pub use queue::{Entry, ScrobbleQueue};
#[doc(inline)]
pub use scrobbler::{Backend, RetryPolicy, Scrobbler, ScrobblerConfig, Status};

/// What a scrobble says about a track.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TrackMeta {
    pub artist: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album_artist: Option<String>,
    /// The length of the track; scrobble rules depend on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<Duration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_number: Option<u32>,
    /// The MusicBrainz recording id, when the tags carry one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// The MusicBrainz release id, when the tags carry one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_mbid: Option<String>,
    /// The MusicBrainz artist ids, when the tags carry them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artist_mbids: Vec<String>,
}

/// One completed listen: a track and when its playback started.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Scrobble {
    pub track: TrackMeta,
    /// When playback started, in Unix seconds (what Last.fm and ListenBrainz expect).
    pub timestamp: u64,
}

/// When a play counts as a listen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrobblePolicy {
    /// Shorter tracks are never scrobbled.
    pub min_duration: Duration,
    /// The fraction of the track that must have been heard, between 0 and 1.
    pub min_fraction: f64,
    /// Listening this long always counts, however long the track is.
    pub max_wait: Duration,
}

impl Default for ScrobblePolicy {
    /// The Last.fm rule: 30 second tracks or longer, half the track or four minutes.
    fn default() -> Self {
        Self {
            min_duration: Duration::from_secs(30),
            min_fraction: 0.5,
            max_wait: Duration::from_secs(240),
        }
    }
}

impl ScrobblePolicy {
    /// Creates the default policy.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns how long a track must be listened to, or `None` when it can never count.
    ///
    /// Tracks of unknown length count after [`ScrobblePolicy::max_wait`].
    #[must_use]
    pub fn threshold(&self, length: Option<Duration>) -> Option<Duration> {
        let Some(length) = length else {
            return Some(self.max_wait);
        };
        if length < self.min_duration || length.is_zero() {
            return None;
        }
        let fraction = self.min_fraction.clamp(0.0, 1.0);
        Some(length.mul_f64(fraction).min(self.max_wait))
    }

    /// Returns true when `listened` of a track of `length` counts as a listen.
    #[must_use]
    pub fn is_met(&self, length: Option<Duration>, listened: Duration) -> bool {
        self.threshold(length)
            .is_some_and(|threshold| listened >= threshold)
    }
}

/// The play being measured.
#[derive(Clone, Debug)]
struct Play {
    track: TrackMeta,
    started: u64,
    listened: Duration,
    running_since: Option<Instant>,
    emitted: bool,
}

impl Play {
    fn listened(&self, now: Instant) -> Duration {
        self.listened
            + self
                .running_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}

/// Measures listening time of the current track and decides when it scrobbles.
///
/// The tracker is a pure state machine: every method takes the current time, so it can be
/// driven by a real clock or by tests. Each play produces at most one scrobble, returned by
/// whichever of [`PlayTracker::poll`], [`PlayTracker::start`] or [`PlayTracker::stop`] first
/// sees the policy met.
#[derive(Clone, Debug, Default)]
pub struct PlayTracker {
    policy: ScrobblePolicy,
    current: Option<Play>,
}

impl PlayTracker {
    /// Creates a tracker applying `policy`.
    #[must_use]
    pub fn new(policy: ScrobblePolicy) -> Self {
        Self {
            policy,
            current: None,
        }
    }

    /// Returns the policy in use.
    #[must_use]
    pub fn policy(&self) -> ScrobblePolicy {
        self.policy
    }

    /// Replaces the policy; the current play is judged by the new one.
    pub fn set_policy(&mut self, policy: ScrobblePolicy) {
        self.policy = policy;
    }

    /// Starts measuring a new play that began at Unix time `started`.
    ///
    /// Returns the previous play's scrobble when it qualified and was not emitted yet.
    pub fn start(&mut self, track: TrackMeta, started: u64, now: Instant) -> Option<Scrobble> {
        let previous = self.stop(now);
        self.current = Some(Play {
            track,
            started,
            listened: Duration::ZERO,
            running_since: Some(now),
            emitted: false,
        });
        previous
    }

    /// Stops counting time until [`PlayTracker::resume`].
    pub fn pause(&mut self, now: Instant) {
        if let Some(play) = &mut self.current
            && let Some(since) = play.running_since.take()
        {
            play.listened += now.saturating_duration_since(since);
        }
    }

    /// Counts time again after a pause.
    pub fn resume(&mut self, now: Instant) {
        if let Some(play) = &mut self.current
            && play.running_since.is_none()
        {
            play.running_since = Some(now);
        }
    }

    /// Ends the current play and returns its scrobble if it qualified and was not emitted.
    pub fn stop(&mut self, now: Instant) -> Option<Scrobble> {
        let scrobble = self.poll(now);
        self.current = None;
        scrobble
    }

    /// Returns the current play's scrobble the first time the policy is met.
    pub fn poll(&mut self, now: Instant) -> Option<Scrobble> {
        let policy = self.policy;
        let play = self.current.as_mut()?;
        if play.emitted || !policy.is_met(play.track.duration, play.listened(now)) {
            return None;
        }
        play.emitted = true;
        Some(Scrobble {
            track: play.track.clone(),
            timestamp: play.started,
        })
    }

    /// Returns how long the current track has been listened to.
    #[must_use]
    pub fn listened(&self, now: Instant) -> Duration {
        self.current
            .as_ref()
            .map_or(Duration::ZERO, |play| play.listened(now))
    }

    /// Returns the track being measured.
    #[must_use]
    pub fn current(&self) -> Option<&TrackMeta> {
        self.current.as_ref().map(|play| &play.track)
    }
}

/// Returns the current time in Unix seconds.
pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(seconds: Option<u64>) -> TrackMeta {
        TrackMeta {
            artist: "A".into(),
            title: "T".into(),
            duration: seconds.map(Duration::from_secs),
            ..TrackMeta::default()
        }
    }

    #[test]
    fn thresholds() {
        let policy = ScrobblePolicy::default();
        assert_eq!(policy.threshold(Some(Duration::from_secs(29))), None);
        assert_eq!(
            policy.threshold(Some(Duration::from_secs(30))),
            Some(Duration::from_secs(15))
        );
        assert_eq!(
            policy.threshold(Some(Duration::from_secs(200))),
            Some(Duration::from_secs(100))
        );
        // Half of 10 minutes is more than the four minute cap.
        assert_eq!(
            policy.threshold(Some(Duration::from_secs(600))),
            Some(Duration::from_secs(240))
        );
        assert_eq!(policy.threshold(None), Some(Duration::from_secs(240)));
        assert!(policy.is_met(Some(Duration::from_secs(200)), Duration::from_secs(100)));
        assert!(!policy.is_met(Some(Duration::from_secs(200)), Duration::from_secs(99)));
        let custom = ScrobblePolicy {
            min_fraction: 0.9,
            ..ScrobblePolicy::default()
        };
        assert_eq!(
            custom.threshold(Some(Duration::from_secs(100))),
            Some(Duration::from_secs(90))
        );
    }

    #[test]
    fn tracker_excludes_pauses_and_emits_once() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + Duration::from_secs(s);
        let mut tracker = PlayTracker::new(ScrobblePolicy::default());
        assert!(tracker.start(track(Some(100)), 1000, at(0)).is_none());
        tracker.pause(at(30));
        // Time spent paused does not count.
        assert!(tracker.poll(at(500)).is_none());
        tracker.resume(at(500));
        assert_eq!(tracker.listened(at(510)), Duration::from_secs(40));
        let scrobble = tracker.poll(at(520)).unwrap();
        assert_eq!(scrobble.timestamp, 1000);
        assert!(tracker.poll(at(530)).is_none());
        assert!(tracker.stop(at(540)).is_none());
        assert!(tracker.current().is_none());
    }

    #[test]
    fn track_change_scrobbles_previous() {
        let t0 = Instant::now();
        let mut tracker = PlayTracker::new(ScrobblePolicy::default());
        tracker.start(track(Some(60)), 1, t0);
        let previous = tracker.start(track(Some(60)), 2, t0 + Duration::from_secs(31));
        assert_eq!(previous.map(|s| s.timestamp), Some(1));
        // A skip after 5 seconds does not count.
        let skipped = tracker.start(track(Some(60)), 3, t0 + Duration::from_secs(36));
        assert!(skipped.is_none());
        // Short tracks never count.
        tracker.start(track(Some(20)), 4, t0);
        assert!(tracker.stop(t0 + Duration::from_secs(20)).is_none());
    }

    #[test]
    fn scrobble_round_trips_through_json() {
        let scrobble = Scrobble {
            track: track(Some(10)),
            timestamp: 5,
        };
        let text = serde_json::to_string(&scrobble).unwrap();
        assert!(!text.contains("album"));
        assert_eq!(serde_json::from_str::<Scrobble>(&text).unwrap(), scrobble);
    }
}
