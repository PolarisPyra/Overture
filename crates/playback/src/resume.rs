//! Which tracks remember where they were left, and where to pick them up.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_library::Track;

/// Provider kind whose items are audiobooks and podcasts.
const AUDIOBOOKSHELF: &str = "audiobookshelf";

/// Positions this close to the start are not worth resuming.
const MIN_RESUME: Duration = Duration::from_secs(10);

/// Positions this close to the end count as finished.
const END_MARGIN: Duration = Duration::from_secs(20);

/// What a track holds, as far as resuming is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    /// Music.
    Music,
    /// A chapter of an audiobook.
    Audiobook,
    /// A podcast episode.
    Podcast,
}

/// Which tracks get resume points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResumeRules {
    /// Podcast episodes.
    pub podcasts: bool,
    /// Audiobook chapters.
    pub audiobooks: bool,
    /// Tracks longer than `long_track_minutes`.
    pub long_tracks: bool,
    /// How long a track must be to count as long, in minutes.
    pub long_track_minutes: u32,
}

impl Default for ResumeRules {
    fn default() -> Self {
        Self {
            podcasts: true,
            audiobooks: true,
            long_tracks: true,
            long_track_minutes: 20,
        }
    }
}

impl ResumeRules {
    /// Whether a track of `kind` lasting `duration` gets a resume point.
    #[must_use]
    pub fn applies(&self, kind: ContentKind, duration: Duration) -> bool {
        let long = duration > Duration::from_secs(u64::from(self.long_track_minutes) * 60);
        match kind {
            ContentKind::Podcast => self.podcasts || (self.long_tracks && long),
            ContentKind::Audiobook => self.audiobooks || (self.long_tracks && long),
            ContentKind::Music => self.long_tracks && long,
        }
    }
}

/// What `track` holds, from its genres and `provider_kind`, the kind of server it comes from.
#[must_use]
pub fn content_kind(track: &Track, provider_kind: Option<&str>) -> ContentKind {
    let genres = std::iter::once(&track.genre)
        .chain(track.genres.iter())
        .map(|genre| genre.to_lowercase());
    let mut kind = None;
    for genre in genres {
        if genre.contains("podcast") {
            return ContentKind::Podcast;
        }
        if genre.contains("audiobook") || genre.contains("audio book") {
            kind = Some(ContentKind::Audiobook);
        }
    }
    let audiobookshelf =
        provider_kind.is_some_and(|provider| provider.eq_ignore_ascii_case(AUDIOBOOKSHELF));
    kind.or(audiobookshelf.then_some(ContentKind::Audiobook))
        .unwrap_or(ContentKind::Music)
}

/// Where to resume a track of `duration` saved at `saved`; `None` starts over.
#[must_use]
pub fn resume_from(saved: Duration, duration: Duration) -> Option<Duration> {
    (saved >= MIN_RESUME && !is_finished(saved, duration)).then_some(saved)
}

/// Whether `position` is close enough to the end of `duration` to count as finished.
#[must_use]
pub fn is_finished(position: Duration, duration: Duration) -> bool {
    !duration.is_zero() && position + END_MARGIN >= duration
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    fn genre(name: &str) -> Track {
        Track {
            genre: Arc::from(name),
            ..Track::default()
        }
    }

    #[test]
    fn kinds_come_from_genre_or_provider() {
        assert_eq!(content_kind(&genre("Rock"), None), ContentKind::Music);
        assert_eq!(content_kind(&genre("Podcast"), None), ContentKind::Podcast);
        assert_eq!(
            content_kind(&genre("Audiobooks"), None),
            ContentKind::Audiobook
        );
        assert_eq!(
            content_kind(&genre(""), Some("Audiobookshelf")),
            ContentKind::Audiobook
        );
        assert_eq!(
            content_kind(&genre("Podcast"), Some("audiobookshelf")),
            ContentKind::Podcast
        );
        let tagged = Track {
            genres: Arc::from(vec![Arc::from("Jazz"), Arc::from("Audio Book")]),
            ..Track::default()
        };
        assert_eq!(content_kind(&tagged, Some("subsonic")), ContentKind::Audiobook);
    }

    #[test]
    fn rules_pick_spoken_word_and_long_tracks() {
        let rules = ResumeRules::default();
        assert!(rules.applies(ContentKind::Podcast, MINUTE));
        assert!(rules.applies(ContentKind::Audiobook, MINUTE));
        assert!(!rules.applies(ContentKind::Music, 20 * MINUTE));
        assert!(rules.applies(ContentKind::Music, 21 * MINUTE));
        let music_only = ResumeRules {
            podcasts: false,
            audiobooks: false,
            ..rules
        };
        assert!(!music_only.applies(ContentKind::Podcast, MINUTE));
        assert!(music_only.applies(ContentKind::Podcast, 30 * MINUTE));
        let none = ResumeRules {
            long_tracks: false,
            ..music_only
        };
        assert!(!none.applies(ContentKind::Music, 300 * MINUTE));
    }

    #[test]
    fn resume_skips_the_very_start_and_the_end() {
        let length = 30 * MINUTE;
        assert_eq!(resume_from(Duration::from_secs(5), length), None);
        assert_eq!(resume_from(MINUTE, length), Some(MINUTE));
        assert_eq!(resume_from(length - Duration::from_secs(10), length), None);
        assert!(is_finished(length, length));
        assert!(!is_finished(length / 2, length));
        assert!(!is_finished(MINUTE, Duration::ZERO));
    }
}
