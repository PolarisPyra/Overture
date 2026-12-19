//! Finding problems in the library: missing files, duplicates, albums without art and incomplete tags.
//!
//! [`check`] reads the disk (whether files exist, whether albums have art), so
//! run it off the main thread. Streamed tracks are left out of every check.

// Rust guideline compliant 2026-10-09

use std::{collections::HashMap, time::Duration};

use rayon::prelude::*;

use crate::{
    artwork::has_cover,
    models::{AlbumId, Library, Track, TrackId},
    tags::{UNKNOWN_ALBUM, UNKNOWN_ARTIST},
};

/// Largest difference in length between two copies of one song.
const SAME_LENGTH: Duration = Duration::from_secs(3);

/// Tags a track lacks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gaps {
    /// No artist is tagged.
    pub artist: bool,
    /// No album is tagged.
    pub album: bool,
    /// No track number is tagged.
    pub track_no: bool,
    /// No year is tagged.
    pub year: bool,
    /// No genre is tagged.
    pub genre: bool,
}

impl Gaps {
    /// The tags `track` lacks.
    #[must_use]
    pub fn of(track: &Track) -> Self {
        Self {
            artist: &*track.artist == UNKNOWN_ARTIST,
            album: &*track.album == UNKNOWN_ALBUM,
            track_no: track.track_no.is_none(),
            year: track.year.is_none(),
            genre: track.genre.trim().is_empty(),
        }
    }

    /// Whether nothing is missing.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// Names of the missing tags, in a fixed order.
    #[must_use]
    pub fn labels(self) -> Vec<&'static str> {
        [
            (self.artist, "Artist"),
            (self.album, "Album"),
            (self.track_no, "Track number"),
            (self.year, "Year"),
            (self.genre, "Genre"),
        ]
        .into_iter()
        .filter_map(|(missing, label)| missing.then_some(label))
        .collect()
    }
}

/// What a health check found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HealthReport {
    /// Tracks whose files are gone, in library order.
    pub missing: Vec<TrackId>,
    /// Groups of tracks with the same artist, title and length, each in library order.
    pub duplicates: Vec<Vec<TrackId>>,
    /// Albums with no cover beside their files or embedded in them.
    pub no_cover: Vec<AlbumId>,
    /// Tracks missing tags, with which.
    pub incomplete: Vec<(TrackId, Gaps)>,
}

impl HealthReport {
    /// Whether the check found nothing.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty()
            && self.duplicates.is_empty()
            && self.no_cover.is_empty()
            && self.incomplete.is_empty()
    }
}

/// Checks `library` for problems, reading the disk in parallel.
#[must_use]
pub fn check(library: &Library) -> HealthReport {
    let local: Vec<usize> = (0..library.tracks.len())
        .filter(|&index| !library.tracks[index].is_remote())
        .collect();
    let (missing, no_cover): (Vec<usize>, Vec<AlbumId>) = crate::scanner::on_passing_pool(|| {
        let missing = local
            .par_iter()
            .copied()
            .filter(|&index| !library.tracks[index].path.exists())
            .collect();
        let no_cover = (0..library.albums.len())
            .into_par_iter()
            .filter(|&album| {
                library.albums[album].tracks.first().is_some_and(|&first| {
                    let track = &library.tracks[first];
                    !track.is_remote() && track.path.exists() && !has_cover(&track.path)
                })
            })
            .map(AlbumId)
            .collect();
        (missing, no_cover)
    });
    let incomplete = local
        .iter()
        .map(|&index| &library.tracks[index])
        .map(|track| (track.id, Gaps::of(track)))
        .filter(|(_, gaps)| !gaps.is_empty())
        .collect();
    HealthReport {
        missing: missing
            .into_iter()
            .map(|index| library.tracks[index].id)
            .collect(),
        duplicates: duplicates(library, &local),
        no_cover,
        incomplete,
    }
}

/// Text compared to find copies: lowercase letters and digits, single spaces between words.
fn normalized(text: &str) -> String {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Groups of the tracks at `indices` sharing artist and title whose lengths are within [`SAME_LENGTH`].
fn duplicates(library: &Library, indices: &[usize]) -> Vec<Vec<TrackId>> {
    let mut by_song: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for &index in indices {
        let track = &library.tracks[index];
        let title = normalized(&track.title);
        if title.is_empty() {
            continue;
        }
        by_song
            .entry((normalized(&track.artist), title))
            .or_default()
            .push(index);
    }
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for mut same in by_song.into_values().filter(|same| same.len() > 1) {
        same.sort_by_key(|&index| library.tracks[index].duration);
        let mut group = vec![same[0]];
        for pair in same.windows(2) {
            let (shorter, longer) = (&library.tracks[pair[0]], &library.tracks[pair[1]]);
            if longer.duration - shorter.duration <= SAME_LENGTH {
                group.push(pair[1]);
            } else {
                if group.len() > 1 {
                    groups.push(std::mem::take(&mut group));
                }
                group = vec![pair[1]];
            }
        }
        if group.len() > 1 {
            groups.push(group);
        }
    }
    for group in &mut groups {
        group.sort_unstable();
    }
    groups.sort_unstable_by_key(|group| group[0]);
    groups
        .into_iter()
        .map(|group| {
            group
                .into_iter()
                .map(|index| library.tracks[index].id)
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc};

    use super::*;

    fn track(id: i64, artist: &str, title: &str, seconds: u64, path: PathBuf) -> Track {
        Track {
            id: TrackId(id),
            path,
            title: Arc::from(title),
            artist: Arc::from(artist),
            album_artist: Arc::from(artist),
            album: Arc::from("Album"),
            genre: Arc::from("Rock"),
            year: Some(2000),
            track_no: Some(u32::try_from(id).unwrap()),
            duration: Duration::from_secs(seconds),
            ..Track::default()
        }
    }

    #[test]
    fn finds_missing_files_duplicates_and_gaps() {
        let dir = std::env::temp_dir().join(format!("overture-health-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = |name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, b"not audio").unwrap();
            path
        };
        let mut untagged = track(5, UNKNOWN_ARTIST, "Five", 100, file("5.flac"));
        untagged.year = None;
        let library = Library::new(vec![
            track(1, "Band", "Song!", 200, file("1.flac")),
            track(2, "band", "song", 201, file("2.mp3")),
            track(3, "Band", "Song", 320, file("3.flac")),
            track(4, "Band", "Other", 200, dir.join("gone.flac")),
            untagged,
        ]);

        let report = check(&library);
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(report.missing, vec![TrackId(4)]);
        assert_eq!(report.duplicates.len(), 1);
        let mut group = report.duplicates[0].clone();
        group.sort();
        assert_eq!(
            group,
            vec![TrackId(1), TrackId(2)],
            "the long version is not a copy"
        );
        assert_eq!(report.incomplete.len(), 1);
        let (id, gaps) = report.incomplete[0];
        assert_eq!(id, TrackId(5));
        assert_eq!(gaps.labels(), vec!["Artist", "Year"]);
        assert!(!report.no_cover.is_empty(), "no album here has art");
    }

    #[test]
    fn normalizing_ignores_case_and_punctuation() {
        assert_eq!(normalized("  Don't Stop -- Me NOW! "), "don t stop me now");
        assert_eq!(normalized("!!!"), "");
    }
}
