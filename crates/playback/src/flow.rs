//! Smart flow and instant mixes: what to play when the queue runs out.

// Rust guideline compliant 2026-10-09

use std::collections::HashSet;

use overture_library::{
    Library, TrackId,
    mixes::{MixOptions, artist_mix, genre_mix, smart_flow, song_mix},
};

/// Tracks added each time smart flow extends the queue.
pub const FLOW_BATCH: usize = 25;

/// Tracks in a mix started from a track, artist or genre.
pub const MIX_LENGTH: usize = 100;

/// How many of the latest tracks steer smart flow.
const RECENT_WINDOW: usize = 30;

/// What a radio or mix starts from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MixSeed {
    /// Tracks like this one.
    Track(TrackId),
    /// Tracks by and like this artist.
    Artist(String),
    /// Tracks of this genre.
    Genre(String),
}

/// A mix of [`MIX_LENGTH`] tracks grown from `seed`.
pub(crate) fn mix(library: &Library, seed: &MixSeed, random: u64, now: i64) -> Vec<TrackId> {
    let options = MixOptions {
        length: MIX_LENGTH,
        seed: random,
        now,
        ..MixOptions::default()
    };
    match seed {
        MixSeed::Track(track) => {
            let mut tracks = song_mix(library, *track, &options);
            // The radio starts with the track it was started from.
            tracks.retain(|id| id != track);
            tracks.insert(0, *track);
            tracks
        }
        MixSeed::Artist(artist) => artist_mix(library, artist, &options),
        MixSeed::Genre(genre) => genre_mix(library, genre, &options),
    }
}

/// Tracks to continue `queue` with, steered by `history` and the queue's end.
///
/// Nothing already queued or recently played comes back.
pub(crate) fn continuation(
    library: &Library,
    history: &[TrackId],
    queue: &[TrackId],
    random: u64,
    now: i64,
) -> Vec<TrackId> {
    let mut recent: Vec<TrackId> = Vec::with_capacity(RECENT_WINDOW);
    for id in history.iter().chain(queue.iter()).rev() {
        if recent.len() == RECENT_WINDOW {
            break;
        }
        if !recent.contains(id) {
            recent.push(*id);
        }
    }
    recent.reverse();
    let exclude: HashSet<TrackId> = history.iter().chain(queue.iter()).copied().collect();
    let options = MixOptions {
        length: FLOW_BATCH,
        seed: random,
        now,
        ..MixOptions::default()
    };
    smart_flow(library, &recent, &exclude, &options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing;

    #[test]
    fn continuation_avoids_what_was_queued_or_played() {
        let library = testing::library();
        let queue: Vec<TrackId> = testing::album(&library, 0);
        let history = vec![testing::album(&library, 1)[0]];
        let more = continuation(&library, &history, &queue, 5, 0);
        assert!(!more.is_empty());
        assert!(more.len() <= FLOW_BATCH);
        assert!(more.iter().all(|id| !queue.contains(id) && !history.contains(id)));
    }

    #[test]
    fn track_radio_starts_with_its_track() {
        let library = testing::library();
        let seed = testing::album(&library, 2)[1];
        let tracks = mix(&library, &MixSeed::Track(seed), 9, 0);
        assert_eq!(tracks.first(), Some(&seed));
        assert_eq!(tracks.iter().filter(|id| **id == seed).count(), 1);
    }
}
