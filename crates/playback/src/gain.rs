//! Loudness adjustment applied to each track: ReplayGain modes and normalization.

// Rust guideline compliant 2026-10-09

use overture_library::{Library, Track, TrackId};

/// Loudness every track is brought to by default, in LUFS.
///
/// The level Apple Music and the AES streaming guidelines use: loud modern
/// masters (around -8 LUFS) come down about 8 dB, and most quiet ones can be
/// raised without clipping.
pub const DEFAULT_TARGET_LUFS: f32 = -16.0;

/// Loudness assumed for a track not measured yet, in LUFS.
///
/// Typical of recent releases, so an unmeasured loud track does not blast
/// before its measurement arrives; a quiet one rises when it does.
const UNMEASURED_LUFS: f32 = -10.0;

/// Loudness ReplayGain tags bring tracks to, in LUFS.
const REPLAYGAIN_LUFS: f32 = -18.0;

/// Highest boost the smart mode applies, in dB.
const MAX_BOOST_DB: f32 = 12.0;

/// Level a boosted track's peak may reach in smart mode, in dBFS.
const PEAK_CEILING_DB: f32 = -1.0;

/// Which loudness information sets each track's gain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GainMode {
    /// Tracks play as they are.
    Off,
    /// Each track's ReplayGain, so every track sounds equally loud.
    Track,
    /// The album's ReplayGain, keeping the loudness steps within an album.
    Album,
    /// Album gain while an album plays in order, track gain otherwise.
    Auto,
    /// Measured loudness first, then tags, with a capped, peak-safe boost.
    #[default]
    Smart,
}

/// How track gains are worked out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainSettings {
    /// Which information is used.
    pub mode: GainMode,
    /// Gain added to every track, in dB.
    pub preamp_db: f32,
    /// Whether gains are lowered so a track's peak never exceeds full scale.
    pub prevent_clipping: bool,
    /// Loudness tracks are brought to, in LUFS.
    pub target_lufs: f32,
}

impl Default for GainSettings {
    fn default() -> Self {
        Self {
            mode: GainMode::Smart,
            preamp_db: 0.0,
            prevent_clipping: true,
            target_lufs: DEFAULT_TARGET_LUFS,
        }
    }
}

/// The gain to play `track` at, in dB.
///
/// `in_album_order` says whether the track plays among its album
/// neighbors, which [`GainMode::Auto`] turns into album gain.
pub fn track_gain(track: &Track, settings: &GainSettings, in_album_order: bool) -> f32 {
    match settings.mode {
        GainMode::Off => 0.0,
        GainMode::Smart => smart_gain(track, settings),
        GainMode::Track => replay_gain(track, settings, false),
        GainMode::Album => replay_gain(track, settings, true),
        GainMode::Auto => replay_gain(track, settings, in_album_order),
    }
}

/// Measured loudness is preferred, then a ReplayGain tag, then a guess.
fn smart_gain(track: &Track, settings: &GainSettings) -> f32 {
    let target = settings.target_lufs;
    let gain = match (track.loudness, track.gain_db) {
        (Some(lufs), _) => target - lufs,
        (None, Some(tagged)) => tagged + target - REPLAYGAIN_LUFS,
        (None, None) => target - UNMEASURED_LUFS,
    } + settings.preamp_db;
    if gain <= 0.0 {
        return gain;
    }
    let headroom = track
        .peak
        .or(track.track_peak)
        .filter(|peak| *peak > 0.0)
        .map_or(MAX_BOOST_DB, |peak| PEAK_CEILING_DB - amplitude_db(peak));
    gain.min(MAX_BOOST_DB).min(headroom.max(0.0))
}

/// ReplayGain from the album or track tag, falling back to measurements.
fn replay_gain(track: &Track, settings: &GainSettings, album: bool) -> f32 {
    let album_tag = album
        .then_some(track.album_gain_db)
        .flatten()
        .map(|gain| (gain, track.album_peak.or(track.track_peak).or(track.peak)));
    let (reference, peak) = album_tag.unwrap_or_else(|| {
        let peak = track.track_peak.or(track.peak);
        match (track.gain_db, track.loudness) {
            (Some(tagged), _) => (tagged, peak),
            (None, Some(lufs)) => (REPLAYGAIN_LUFS - lufs, peak),
            (None, None) => (REPLAYGAIN_LUFS - UNMEASURED_LUFS, peak),
        }
    });
    let gain = reference + settings.target_lufs - REPLAYGAIN_LUFS + settings.preamp_db;
    match peak.filter(|peak| settings.prevent_clipping && *peak > 0.0) {
        Some(peak) => gain.min(-amplitude_db(peak)),
        None => gain,
    }
}

/// A linear amplitude in dB relative to full scale.
fn amplitude_db(amplitude: f32) -> f32 {
    20.0 * amplitude.log10()
}

/// Whether `next` is the track right after `previous` on the same album.
pub fn album_successor(library: &Library, previous: TrackId, next: TrackId) -> bool {
    let (Some(a), Some(b)) = (library.index_of(previous), library.index_of(next)) else {
        return false;
    };
    if library.album_of.get(a) != library.album_of.get(b) {
        return false;
    }
    let Some(album) = library.album_of(a) else {
        return false;
    };
    let order = |index| album.tracks.iter().position(|track| *track == index);
    matches!((order(a), order(b)), (Some(x), Some(y)) if y == x + 1)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn smart() -> GainSettings {
        GainSettings::default()
    }

    fn track(loudness: Option<f32>, peak: Option<f32>, gain_db: Option<f32>) -> Track {
        Track {
            id: TrackId(1),
            duration: Duration::from_secs(1),
            gain_db,
            loudness,
            peak,
            ..Track::default()
        }
    }

    fn tagged(track_gain: f32, album_gain: f32) -> Track {
        Track {
            gain_db: Some(track_gain),
            album_gain_db: Some(album_gain),
            ..Track::default()
        }
    }

    fn mode(mode: GainMode) -> GainSettings {
        GainSettings {
            mode,
            target_lufs: REPLAYGAIN_LUFS,
            ..GainSettings::default()
        }
    }

    #[test]
    fn loud_tracks_come_down_to_the_target() {
        let gain = track_gain(&track(Some(-7.0), Some(1.0), None), &smart(), false);
        assert!((gain + 9.0).abs() < 1e-4);
    }

    #[test]
    fn quiet_tracks_rise_only_as_far_as_their_peak_allows() {
        // -26 LUFS wants +10 dB, but a peak at -6 dBFS leaves 5 dB.
        let peak = 10.0_f32.powf(-6.0 / 20.0);
        let gain = track_gain(&track(Some(-26.0), Some(peak), None), &smart(), false);
        assert!((gain - 5.0).abs() < 1e-3, "{gain}");
        let free = track_gain(&track(Some(-20.0), Some(0.1), None), &smart(), false);
        assert!((free - 4.0).abs() < 1e-4, "{free}");
    }

    #[test]
    fn boost_is_capped() {
        let gain = track_gain(&track(Some(-50.0), Some(0.001), None), &smart(), false);
        assert!((gain - MAX_BOOST_DB).abs() < 1e-4);
    }

    #[test]
    fn falls_back_to_tags_then_a_guess() {
        let tagged = track_gain(&track(None, None, Some(-8.0)), &smart(), false);
        assert!((tagged + 6.0).abs() < 1e-4);
        let unknown = track_gain(&track(None, None, None), &smart(), false);
        assert!((unknown + 6.0).abs() < 1e-4);
    }

    #[test]
    fn off_means_untouched() {
        let off = mode(GainMode::Off);
        assert!(track_gain(&track(Some(-5.0), Some(1.0), None), &off, false).abs() < f32::EPSILON);
    }

    #[test]
    fn modes_pick_track_or_album_gain() {
        let song = tagged(-7.0, -4.0);
        let gain = |m, in_order| track_gain(&song, &mode(m), in_order);
        assert!((gain(GainMode::Track, true) + 7.0).abs() < 1e-4);
        assert!((gain(GainMode::Album, false) + 4.0).abs() < 1e-4);
        assert!((gain(GainMode::Auto, true) + 4.0).abs() < 1e-4);
        assert!((gain(GainMode::Auto, false) + 7.0).abs() < 1e-4);
    }

    #[test]
    fn album_mode_falls_back_to_track_gain() {
        let song = Track {
            gain_db: Some(-3.0),
            ..Track::default()
        };
        let gain = track_gain(&song, &mode(GainMode::Album), true);
        assert!((gain + 3.0).abs() < 1e-4);
    }

    #[test]
    fn preamp_adds_and_clipping_prevention_caps_at_the_peak() {
        let song = Track {
            gain_db: Some(2.0),
            track_peak: Some(10.0_f32.powf(-3.0 / 20.0)),
            ..Track::default()
        };
        let mut settings = GainSettings {
            preamp_db: 4.0,
            prevent_clipping: false,
            ..mode(GainMode::Track)
        };
        assert!((track_gain(&song, &settings, false) - 6.0).abs() < 1e-4);
        settings.prevent_clipping = true;
        let capped = track_gain(&song, &settings, false);
        assert!((capped - 3.0).abs() < 1e-3, "{capped}");
    }

    #[test]
    fn target_shifts_replay_gain() {
        let song = tagged(-7.0, -4.0);
        let settings = GainSettings {
            mode: GainMode::Track,
            target_lufs: -14.0,
            ..GainSettings::default()
        };
        assert!((track_gain(&song, &settings, false) + 3.0).abs() < 1e-4);
    }
}
