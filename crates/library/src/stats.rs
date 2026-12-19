//! Listening statistics computed from play history.
//!
//! Load the plays of a period with [`Database::plays`](crate::Database::plays)
//! (using [`Period::range`]) and pass them to the functions here. Skipped
//! plays count toward listening time and skip counts, but not toward play counts.

// Rust guideline compliant 2026-10-09

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap},
    hash::Hash,
    sync::Arc,
    time::Duration,
};

use crate::{
    database::PlayRecord,
    models::{Library, Track, TrackId},
};

/// Seconds in a day.
const DAY: i64 = 86_400;

/// A span of time to compute statistics over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Period {
    /// The last 7 days.
    Week,
    /// The last 30 days.
    Month,
    /// The last 365 days.
    Year,
    /// Everything.
    All,
    /// From `from` (inclusive) to `to` (exclusive), seconds since the epoch.
    Custom {
        /// Start of the span.
        from: i64,
        /// End of the span.
        to: i64,
    },
}

impl Period {
    /// The span as `(from, to)` seconds since the epoch, `to` exclusive.
    #[must_use]
    pub const fn range(self, now: i64) -> (i64, i64) {
        match self {
            Self::Week => (now - 7 * DAY, now + 1),
            Self::Month => (now - 30 * DAY, now + 1),
            Self::Year => (now - 365 * DAY, now + 1),
            Self::All => (i64::MIN, i64::MAX),
            Self::Custom { from, to } => (from, to),
        }
    }
}

/// What to rank by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RankBy {
    /// Number of plays.
    #[default]
    Plays,
    /// Time listened.
    ListeningTime,
}

/// One entry of a top list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ranked<K> {
    /// What is ranked: a track, an artist name, an album, a genre.
    pub key: K,
    /// Plays (not counting skips).
    pub plays: u32,
    /// Time listened, skips included.
    pub listened: Duration,
}

/// An album identified by album artist and title.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AlbumKey {
    /// Album artist.
    pub artist: Arc<str>,
    /// Album title.
    pub title: Arc<str>,
}

/// Listening on one day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayCount {
    /// Days since 1970-01-01 in the caller's time zone.
    pub day: i64,
    /// Plays that day.
    pub plays: u32,
    /// Time listened that day.
    pub listened: Duration,
}

/// Consecutive days with at least one play.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Streaks {
    /// The run that includes today, or yesterday when nothing was played yet today.
    pub current: u32,
    /// The longest run ever in the given plays.
    pub longest: u32,
}

/// Sums plays and listening time per key, then sorts and truncates.
fn tally<K: Hash + Eq + Ord + Clone>(
    records: &[PlayRecord],
    by: RankBy,
    limit: usize,
    keys: impl Fn(&PlayRecord) -> Vec<K>,
) -> Vec<Ranked<K>> {
    let mut totals: HashMap<K, (u32, Duration)> = HashMap::new();
    for record in records {
        for key in keys(record) {
            let total = totals.entry(key).or_default();
            total.0 += u32::from(!record.skipped);
            total.1 += record.listened;
        }
    }
    let mut ranked: Vec<Ranked<K>> = totals
        .into_iter()
        .filter(|(_, (plays, listened))| *plays > 0 || !listened.is_zero())
        .map(|(key, (plays, listened))| Ranked {
            key,
            plays,
            listened,
        })
        .collect();
    ranked.sort_by(|left, right| {
        let primary = match by {
            RankBy::Plays => (right.plays, right.listened).cmp(&(left.plays, left.listened)),
            RankBy::ListeningTime => {
                (right.listened, right.plays).cmp(&(left.listened, left.plays))
            }
        };
        primary.then_with(|| left.key.cmp(&right.key))
    });
    ranked.truncate(limit);
    ranked
}

/// The track of a play record, when it is still in the library.
fn track_of<'a>(library: &'a Library, record: &PlayRecord) -> Option<&'a Track> {
    library.track(record.track)
}

/// Every artist credited on `track`.
fn artists_of(track: &Track) -> Vec<Arc<str>> {
    if track.artists.is_empty() {
        vec![Arc::clone(&track.artist)]
    } else {
        track.artists.to_vec()
    }
}

/// The most played tracks.
#[must_use]
pub fn top_tracks(records: &[PlayRecord], by: RankBy, limit: usize) -> Vec<Ranked<TrackId>> {
    tally(records, by, limit, |record| vec![record.track])
}

/// The most played artists; a play counts for every artist credited on the track.
#[must_use]
pub fn top_artists(
    records: &[PlayRecord],
    library: &Library,
    by: RankBy,
    limit: usize,
) -> Vec<Ranked<Arc<str>>> {
    tally(records, by, limit, |record| {
        track_of(library, record)
            .map(artists_of)
            .unwrap_or_default()
    })
}

/// The most played albums.
#[must_use]
pub fn top_albums(
    records: &[PlayRecord],
    library: &Library,
    by: RankBy,
    limit: usize,
) -> Vec<Ranked<AlbumKey>> {
    tally(records, by, limit, |record| {
        track_of(library, record)
            .map(|track| {
                vec![AlbumKey {
                    artist: Arc::clone(&track.album_artist),
                    title: Arc::clone(&track.album),
                }]
            })
            .unwrap_or_default()
    })
}

/// The most played genres; a play counts for every genre of the track.
#[must_use]
pub fn top_genres(
    records: &[PlayRecord],
    library: &Library,
    by: RankBy,
    limit: usize,
) -> Vec<Ranked<Arc<str>>> {
    tally(records, by, limit, |record| {
        track_of(library, record)
            .map(|track| {
                if track.genres.is_empty() {
                    vec![Arc::clone(&track.genre)]
                } else {
                    track.genres.to_vec()
                }
            })
            .unwrap_or_default()
            .into_iter()
            .filter(|genre| !genre.is_empty())
            .collect()
    })
}

/// Total time listened.
#[must_use]
pub fn total_listening(records: &[PlayRecord]) -> Duration {
    records.iter().map(|record| record.listened).sum()
}

/// The day of `at` in a zone `utc_offset` seconds east of UTC.
const fn day_of(at: i64, utc_offset: i32) -> i64 {
    (at + utc_offset as i64).div_euclid(DAY)
}

/// Plays and listening time per day, every day from the first play to the last.
///
/// `utc_offset` is the caller's time zone in seconds east of UTC.
#[must_use]
pub fn plays_per_day(records: &[PlayRecord], utc_offset: i32) -> Vec<DayCount> {
    let mut days: BTreeMap<i64, (u32, Duration)> = BTreeMap::new();
    for record in records {
        let day = days
            .entry(day_of(record.started_at, utc_offset))
            .or_default();
        day.0 += u32::from(!record.skipped);
        day.1 += record.listened;
    }
    let (Some(&first), Some(&last)) = (days.keys().next(), days.keys().next_back()) else {
        return Vec::new();
    };
    (first..=last)
        .map(|day| {
            let (plays, listened) = days.get(&day).copied().unwrap_or_default();
            DayCount {
                day,
                plays,
                listened,
            }
        })
        .collect()
}

/// Runs of consecutive days with at least one (non-skipped) play.
#[must_use]
pub fn streaks(records: &[PlayRecord], now: i64, utc_offset: i32) -> Streaks {
    let days: BTreeSet<i64> = records
        .iter()
        .filter(|record| !record.skipped)
        .map(|record| day_of(record.started_at, utc_offset))
        .collect();
    let mut longest = 0;
    let mut run = 0;
    let mut previous = None;
    for &day in &days {
        run = if previous == Some(day - 1) {
            run + 1
        } else {
            1
        };
        longest = longest.max(run);
        previous = Some(day);
    }
    let today = day_of(now, utc_offset);
    let mut day = if days.contains(&today) {
        today
    } else {
        today - 1
    };
    let mut current = 0;
    while days.contains(&day) {
        current += 1;
        day -= 1;
    }
    Streaks { current, longest }
}

/// The most skipped tracks, with `plays` holding the number of skips.
#[must_use]
pub fn most_skipped(records: &[PlayRecord], limit: usize) -> Vec<Ranked<TrackId>> {
    let mut skips: HashMap<TrackId, (u32, Duration)> = HashMap::new();
    for record in records.iter().filter(|record| record.skipped) {
        let entry = skips.entry(record.track).or_default();
        entry.0 += 1;
        entry.1 += record.listened;
    }
    let mut ranked: Vec<Ranked<TrackId>> = skips
        .into_iter()
        .map(|(key, (plays, listened))| Ranked {
            key,
            plays,
            listened,
        })
        .collect();
    ranked.sort_by_key(|ranked| (Reverse(ranked.plays), ranked.key));
    ranked.truncate(limit);
    ranked
}

/// Tracks first played within `[from, to)`, earliest first.
///
/// `first_plays` comes from [`Database::first_plays`](crate::Database::first_plays).
#[must_use]
pub fn newly_discovered(first_plays: &HashMap<TrackId, i64>, from: i64, to: i64) -> Vec<TrackId> {
    let mut found: Vec<(i64, TrackId)> = first_plays
        .iter()
        .filter(|&(_, &at)| (from..to).contains(&at))
        .map(|(&track, &at)| (at, track))
        .collect();
    found.sort_unstable();
    found.into_iter().map(|(_, track)| track).collect()
}

/// Artists whose first play of any of their tracks falls within `[from, to)`, earliest first.
#[must_use]
pub fn newly_discovered_artists(
    first_plays: &HashMap<TrackId, i64>,
    library: &Library,
    from: i64,
    to: i64,
) -> Vec<Arc<str>> {
    let mut first: HashMap<Arc<str>, i64> = HashMap::new();
    for (&track, &at) in first_plays {
        let Some(track) = library.track(track) else {
            continue;
        };
        for artist in artists_of(track) {
            let earliest = first.entry(artist).or_insert(at);
            *earliest = (*earliest).min(at);
        }
    }
    let mut found: Vec<(i64, Arc<str>)> = first
        .into_iter()
        .filter(|(_, at)| (from..to).contains(at))
        .map(|(artist, at)| (at, artist))
        .collect();
    found.sort();
    found.into_iter().map(|(_, artist)| artist).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::database::PlayId;

    fn play(track: i64, at: i64, seconds: u64, skipped: bool) -> PlayRecord {
        PlayRecord {
            id: PlayId(at),
            track: TrackId(track),
            started_at: at,
            listened: Duration::from_secs(seconds),
            completed: !skipped,
            skipped,
            source: String::new(),
        }
    }

    fn library() -> Library {
        let track = |id: i64, artists: &[&str], album: &str, genre: &str| Track {
            id: TrackId(id),
            path: PathBuf::from(format!("/m/{id}.flac")),
            title: format!("t{id}").into(),
            artist: artists.join("; ").into(),
            artists: artists.iter().map(|&artist| Arc::from(artist)).collect(),
            album_artist: artists[0].into(),
            album: album.into(),
            genre: genre.into(),
            ..Track::default()
        };
        Library::new(vec![
            track(1, &["A"], "X", "Rock"),
            track(2, &["A", "B"], "X", "Rock"),
            track(3, &["C"], "Y", "Jazz"),
        ])
    }

    fn records() -> Vec<PlayRecord> {
        vec![
            play(1, DAY, 200, false),
            play(1, DAY + 10, 200, false),
            play(2, 2 * DAY, 300, false),
            play(3, 2 * DAY + 5, 1000, false),
            play(3, 5 * DAY, 20, true),
            play(3, 5 * DAY + 1, 10, true),
            play(2, 5 * DAY + 2, 5, true),
        ]
    }

    #[test]
    fn top_lists() {
        let library = library();
        let records = records();
        let tracks = top_tracks(&records, RankBy::Plays, 10);
        assert_eq!(tracks[0].key, TrackId(1));
        assert_eq!(tracks[0].plays, 2);
        let by_time = top_tracks(&records, RankBy::ListeningTime, 1);
        assert_eq!(by_time[0].key, TrackId(3));
        assert_eq!(by_time[0].listened, Duration::from_secs(1030));

        let artists = top_artists(&records, &library, RankBy::Plays, 10);
        assert_eq!(&*artists[0].key, "A");
        assert_eq!(artists[0].plays, 3);
        assert!(
            artists
                .iter()
                .any(|ranked| &*ranked.key == "B" && ranked.plays == 1)
        );

        let albums = top_albums(&records, &library, RankBy::Plays, 10);
        assert_eq!(&*albums[0].key.title, "X");
        assert_eq!(albums[0].plays, 3);
        let genres = top_genres(&records, &library, RankBy::ListeningTime, 10);
        assert_eq!(&*genres[0].key, "Jazz");
        assert_eq!(total_listening(&records), Duration::from_secs(1735));
    }

    #[test]
    fn days_and_streaks() {
        let records = records();
        let days = plays_per_day(&records, 0);
        assert_eq!(days.len(), 5, "days 1 to 5, gaps filled");
        assert_eq!(days[0].plays, 2);
        assert_eq!(days[2].plays, 0);
        assert_eq!(days[4].plays, 0, "skips do not count as plays");
        assert_eq!(days[4].listened, Duration::from_secs(35));

        let streaks = streaks(&records, 2 * DAY + 100, 0);
        assert_eq!(
            streaks,
            Streaks {
                current: 2,
                longest: 2
            }
        );
        assert_eq!(
            super::streaks(&records, 3 * DAY + 100, 0).current,
            2,
            "yesterday counts"
        );
        assert_eq!(super::streaks(&records, 4 * DAY + 100, 0).current, 0);
        // An offset pushes a late-evening play into the next local day.
        let shifted = plays_per_day(&[play(1, DAY - 3600, 1, false)], 7200);
        assert_eq!(shifted[0].day, 1);
    }

    #[test]
    fn skips_and_discoveries() {
        let skipped = most_skipped(&records(), 10);
        assert_eq!(skipped[0].key, TrackId(3));
        assert_eq!(skipped[0].plays, 2);
        assert_eq!(skipped[1].key, TrackId(2));

        let first: HashMap<TrackId, i64> = [
            (TrackId(1), DAY),
            (TrackId(2), 2 * DAY),
            (TrackId(3), 3 * DAY),
        ]
        .into();
        assert_eq!(
            newly_discovered(&first, 2 * DAY, 10 * DAY),
            [TrackId(2), TrackId(3)]
        );
        let artists = newly_discovered_artists(&first, &library(), 2 * DAY, 10 * DAY);
        assert_eq!(
            artists.iter().map(|artist| &**artist).collect::<Vec<_>>(),
            ["B", "C"]
        );
        assert_eq!(Period::Week.range(10 * DAY), (3 * DAY, 10 * DAY + 1));
    }
}
