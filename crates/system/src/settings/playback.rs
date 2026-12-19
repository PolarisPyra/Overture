//! How tracks play: transitions, loudness, speed, resume and the sleep timer.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

/// Slowest playback speed offered, as a multiple of normal speed.
///
/// Below half speed time stretching smears transients badly enough that the
/// option stops being useful; MPRIS advertises the same range as `MinimumRate`.
pub const MIN_SPEED: f32 = 0.5;

/// Fastest playback speed offered, as a multiple of normal speed.
///
/// Three times is the upper end podcast listeners use; MPRIS advertises it as
/// `MaximumRate`.
pub const MAX_SPEED: f32 = 3.0;

/// Loudness tracks are brought to unless the user picks another, in LUFS.
///
/// The level Apple Music and the AES streaming guidelines use.
pub const DEFAULT_TARGET_LUFS: f32 = -16.0;

/// How one track hands over to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionMode {
    /// No gap and no overlap, the default.
    #[default]
    Gapless,
    /// The outgoing track fades out while the next fades in.
    Crossfade,
    /// Crossfade, except between consecutive tracks of the same album.
    Smart,
}

/// Which loudness reference levels tracks when normalization is on.
///
/// Whether normalization happens at all is [`crate::Config::normalize_volume`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GainMode {
    /// `ReplayGain` track gain.
    Track,
    /// `ReplayGain` album gain, keeping loudness differences within an album.
    Album,
    /// Album gain while playing an album in order, track gain otherwise.
    Auto,
    /// Overture's own loudness measurement, aimed at [`PlaybackSettings::target_lufs`],
    /// the default.
    #[default]
    Smart,
}

/// When playback resumes where a track was left.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeSettings {
    /// Whether podcast episodes resume.
    pub podcasts: bool,
    /// Whether audiobook chapters resume.
    pub audiobooks: bool,
    /// Whether any track longer than [`Self::long_track_minutes`] resumes.
    pub long_tracks: bool,
    /// Minimum length of a track that resumes under [`Self::long_tracks`].
    pub long_track_minutes: u16,
    /// Whether the last queue and position are restored when Overture starts.
    pub restore_queue_on_start: bool,
}

impl Default for ResumeSettings {
    fn default() -> Self {
        Self {
            podcasts: true,
            audiobooks: true,
            long_tracks: false,
            long_track_minutes: 20,
            restore_queue_on_start: true,
        }
    }
}

impl ResumeSettings {
    /// Whether a track should resume at its stored position.
    ///
    /// `podcast` and `audiobook` describe the track's kind; `length_secs` is
    /// its duration.
    #[must_use]
    pub fn resumes(&self, podcast: bool, audiobook: bool, length_secs: u64) -> bool {
        (podcast && self.podcasts)
            || (audiobook && self.audiobooks)
            || (self.long_tracks && length_secs >= u64::from(self.long_track_minutes) * 60)
    }
}

/// What the sleep timer dialog starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SleepDefaults {
    /// Minutes until playback stops.
    pub minutes: u16,
    /// Whether the timer waits for the current track to end.
    pub finish_track: bool,
    /// Whether the volume fades out over the last minute.
    pub fade_out: bool,
}

impl Default for SleepDefaults {
    fn default() -> Self {
        Self {
            minutes: 30,
            finish_track: true,
            fade_out: true,
        }
    }
}

/// Everything about how tracks play.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackSettings {
    /// Gapless, crossfade or smart transitions.
    pub transition: TransitionMode,
    /// Length of a crossfade, from 1 to 12 seconds.
    pub crossfade_secs: f32,
    /// Loudness reference used when normalization is on.
    pub gain_mode: GainMode,
    /// Gain added on top of normalization, in dB, from -15 to 15.
    pub preamp_db: f32,
    /// Integrated loudness tracks are brought to, in LUFS, from -30 to -5.
    ///
    /// `ReplayGain` modes shift their tagged gains by the distance to the -18 LUFS
    /// the tags assume.
    pub target_lufs: f32,
    /// Whether gain is lowered so peaks never clip.
    pub prevent_clipping: bool,
    /// Playback speed, from [`MIN_SPEED`] to [`MAX_SPEED`].
    pub speed: f32,
    /// Pitch shift in semitones, from -12 to 12, independent of speed.
    pub pitch_semitones: f32,
    /// Whether silence at track edges and inside tracks is skipped.
    pub skip_silence: bool,
    /// Level below which audio counts as silence, in dBFS, from -90 to -20.
    pub silence_threshold_db: f32,
    /// When tracks resume at their last position.
    pub resume: ResumeSettings,
    /// Within this many seconds of a track's start, Previous goes to the
    /// previous track; later, it restarts the current one. Zero always restarts.
    pub previous_restarts_after_secs: u16,
    /// Defaults of the sleep timer.
    pub sleep: SleepDefaults,
    /// Whether playback stops when the queue ends, even with repeat on.
    pub stop_after_queue: bool,
    /// Whether similar tracks are appended when the queue runs out.
    pub smart_flow: bool,
    /// Whether playback pauses when the output device disappears.
    pub pause_on_disconnect: bool,
    /// Whether playback resumes when a disconnected device returns.
    pub resume_on_reconnect: bool,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self {
            transition: TransitionMode::Gapless,
            crossfade_secs: 5.0,
            gain_mode: GainMode::Smart,
            preamp_db: 0.0,
            target_lufs: DEFAULT_TARGET_LUFS,
            prevent_clipping: true,
            speed: 1.0,
            pitch_semitones: 0.0,
            skip_silence: false,
            silence_threshold_db: -60.0,
            resume: ResumeSettings::default(),
            previous_restarts_after_secs: 3,
            sleep: SleepDefaults::default(),
            stop_after_queue: false,
            smart_flow: false,
            pause_on_disconnect: true,
            resume_on_reconnect: false,
        }
    }
}

impl PlaybackSettings {
    /// Returns a copy with every number clamped into its documented range.
    ///
    /// Non-finite numbers fall back to their defaults.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let fallback = Self::default();
        Self {
            crossfade_secs: clamp(self.crossfade_secs, 1.0, 12.0, fallback.crossfade_secs),
            preamp_db: clamp(self.preamp_db, -15.0, 15.0, fallback.preamp_db),
            target_lufs: clamp(self.target_lufs, -30.0, -5.0, fallback.target_lufs),
            speed: clamp(self.speed, MIN_SPEED, MAX_SPEED, fallback.speed),
            pitch_semitones: clamp(self.pitch_semitones, -12.0, 12.0, 0.0),
            silence_threshold_db: clamp(
                self.silence_threshold_db,
                -90.0,
                -20.0,
                fallback.silence_threshold_db,
            ),
            ..self.clone()
        }
    }

    /// Whether Previous at `position_secs` into a track restarts it.
    #[must_use]
    pub fn previous_restarts(&self, position_secs: f64) -> bool {
        self.previous_restarts_after_secs == 0
            || position_secs > f64::from(self.previous_restarts_after_secs)
    }

    /// Crossfade length to use between two tracks, or `None` for a gapless join.
    ///
    /// `same_album_in_order` tells whether `next` directly follows the current
    /// track on the same album, which [`TransitionMode::Smart`] keeps gapless.
    #[must_use]
    pub fn crossfade_for(&self, same_album_in_order: bool) -> Option<f32> {
        match self.transition {
            TransitionMode::Gapless => None,
            TransitionMode::Smart if same_album_in_order => None,
            TransitionMode::Crossfade | TransitionMode::Smart => {
                Some(self.normalized().crossfade_secs)
            }
        }
    }
}

/// `value` within `min..=max`, or `fallback` when it is not a number.
pub(crate) fn clamp(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_clamps_out_of_range_values() {
        let settings = PlaybackSettings {
            speed: 9.0,
            crossfade_secs: 0.0,
            preamp_db: f32::NAN,
            ..PlaybackSettings::default()
        }
        .normalized();
        assert!((settings.speed - MAX_SPEED).abs() < f32::EPSILON);
        assert!((settings.crossfade_secs - 1.0).abs() < f32::EPSILON);
        assert!(settings.preamp_db.abs() < f32::EPSILON);
    }

    #[test]
    fn previous_restart_threshold() {
        let settings = PlaybackSettings::default();
        assert!(!settings.previous_restarts(2.0));
        assert!(settings.previous_restarts(3.5));
        let always = PlaybackSettings {
            previous_restarts_after_secs: 0,
            ..PlaybackSettings::default()
        };
        assert!(always.previous_restarts(0.0));
    }

    #[test]
    fn smart_transition_keeps_albums_gapless() {
        let settings = PlaybackSettings {
            transition: TransitionMode::Smart,
            crossfade_secs: 4.0,
            ..PlaybackSettings::default()
        };
        assert_eq!(settings.crossfade_for(true), None);
        assert_eq!(settings.crossfade_for(false), Some(4.0));
        assert_eq!(PlaybackSettings::default().crossfade_for(false), None);
    }

    #[test]
    fn resume_rules() {
        let resume = ResumeSettings {
            long_tracks: true,
            ..ResumeSettings::default()
        };
        assert!(resume.resumes(true, false, 60));
        assert!(resume.resumes(false, false, 20 * 60));
        assert!(!resume.resumes(false, false, 19 * 60));
        assert!(!ResumeSettings::default().resumes(false, false, 3 * 60 * 60));
    }

    #[test]
    fn missing_fields_take_defaults() {
        let settings: PlaybackSettings =
            serde_json::from_str(r#"{"transition":"crossfade"}"#).unwrap();
        assert_eq!(settings.transition, TransitionMode::Crossfade);
        assert_eq!(settings.sleep, SleepDefaults::default());
    }
}
