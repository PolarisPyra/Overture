//! Scrobbling to Last.fm and `ListenBrainz`.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::secrets::SecretRef;

/// Tracks shorter than this are never scrobbled.
///
/// Both Last.fm and `ListenBrainz` document 30 seconds as the minimum length.
const MIN_SCROBBLE_LENGTH: Duration = Duration::from_secs(30);

/// Last.fm account link.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LastFmSettings {
    /// Whether plays are scrobbled to Last.fm.
    pub enabled: bool,
    /// The linked account's name, for display.
    pub username: String,
    /// Keyring entry holding the session key from the auth flow.
    pub session_key: Option<SecretRef>,
    /// Whether "now playing" is sent when a track starts.
    pub now_playing: bool,
    /// Whether loving a track also loves it on Last.fm.
    pub sync_loves: bool,
}

/// `ListenBrainz` account link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListenBrainzSettings {
    /// Whether plays are submitted to `ListenBrainz`.
    pub enabled: bool,
    /// The account's user name, for display.
    pub username: String,
    /// Keyring entry holding the user token.
    pub token: Option<SecretRef>,
    /// API root, to support self-hosted instances.
    pub api_url: String,
}

impl Default for ListenBrainzSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            username: String::new(),
            token: None,
            api_url: "https://api.listenbrainz.org".to_owned(),
        }
    }
}

/// When and where plays are scrobbled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrobbleSettings {
    /// Last.fm.
    pub lastfm: LastFmSettings,
    /// `ListenBrainz`.
    pub listenbrainz: ListenBrainzSettings,
    /// Share of a track that must be heard, in percent from 1 to 100.
    pub threshold_percent: u8,
    /// Listening time after which a track counts regardless of its length.
    pub threshold_minutes: u8,
    /// Whether scrobbles made offline are queued and sent later.
    pub offline_queue: bool,
}

impl Default for ScrobbleSettings {
    fn default() -> Self {
        Self {
            lastfm: LastFmSettings::default(),
            listenbrainz: ListenBrainzSettings::default(),
            threshold_percent: 50,
            threshold_minutes: 4,
            offline_queue: true,
        }
    }
}

impl ScrobbleSettings {
    /// Whether a play of `listened` out of a `length` track counts as a scrobble.
    ///
    /// Follows the Last.fm rule: tracks over 30 seconds count once played for
    /// the threshold percentage or the threshold minutes, whichever comes first.
    #[must_use]
    pub fn counts(&self, length: Duration, listened: Duration) -> bool {
        if length <= MIN_SCROBBLE_LENGTH {
            return false;
        }
        let percent = u32::from(self.threshold_percent.clamp(1, 100));
        let share = length.mul_f64(f64::from(percent) / 100.0);
        let cap = Duration::from_secs(u64::from(self.threshold_minutes.max(1)) * 60);
        listened >= share.min(cap)
    }

    /// Whether any scrobbling service is enabled.
    #[must_use]
    pub fn any_enabled(&self) -> bool {
        self.lastfm.enabled || self.listenbrainz.enabled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrobble_threshold_follows_lastfm_rules() {
        let settings = ScrobbleSettings::default();
        let secs = Duration::from_secs;
        assert!(!settings.counts(secs(30), secs(30)));
        assert!(settings.counts(secs(200), secs(100)));
        assert!(!settings.counts(secs(200), secs(99)));
        // Ten-minute track: four minutes suffice.
        assert!(settings.counts(secs(600), secs(240)));
        assert!(!settings.counts(secs(600), secs(239)));
    }

    #[test]
    fn any_enabled() {
        let mut settings = ScrobbleSettings::default();
        assert!(!settings.any_enabled());
        settings.listenbrainz.enabled = true;
        assert!(settings.any_enabled());
    }
}
