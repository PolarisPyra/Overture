//! Generated mixes: song, artist and genre mixes, daily mixes and Smart Flow.
//!
//! Every mix scores library tracks against a taste profile (artists, similar
//! artists, genres), then draws tracks at random weighted by score, using the
//! seed in [`MixOptions`], so the same inputs always give the same mix.
//! Recently played tracks are drawn less often, favorites and well-rated
//! tracks more often, and one artist never dominates a mix.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use crate::{
    database::PlayRecord,
    models::{Library, Track, TrackId},
    rng::Rng,
    text::fold,
};

/// Seconds in a day.
const DAY: i64 = 86_400;

/// Weight of a track unrelated to the profile, so mixes can still surprise.
const BACKGROUND: f64 = 0.02;

/// Settings shared by every mix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixOptions {
    /// How many tracks to return.
    pub length: usize,
    /// Random seed; the same seed and inputs give the same mix.
    pub seed: u64,
    /// The current time, in seconds since the epoch.
    pub now: i64,
    /// Tracks played within this many days are drawn less often.
    pub avoid_recent_days: u32,
    /// Artists similar to the seed (for example from Last.fm), most similar first.
    pub similar_artists: Vec<String>,
}

impl Default for MixOptions {
    fn default() -> Self {
        Self {
            length: 50,
            seed: 0,
            now: 0,
            avoid_recent_days: 3,
            similar_artists: Vec::new(),
        }
    }
}

/// A generated mix with a name and the artists it revolves around.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mix {
    /// Display name, for example "Daily Mix 1".
    pub name: String,
    /// The genre the mix is built around, when there is one.
    pub genre: Option<Arc<str>>,
    /// The artists that define the mix, most important first.
    pub artists: Vec<Arc<str>>,
    /// The tracks, in play order.
    pub tracks: Vec<TrackId>,
}

/// What a mix should sound like: weighted folded artist and genre names.
#[derive(Debug, Default)]
struct Profile {
    artists: HashMap<String, f64>,
    genres: HashMap<String, f64>,
    similar: HashMap<String, f64>,
    /// Release year to stay close to.
    year: Option<u16>,
    /// Most tracks one artist may contribute; `None` for no limit.
    per_artist: Option<usize>,
}

fn artists_of(track: &Track) -> Vec<&Arc<str>> {
    if track.artists.is_empty() {
        vec![&track.artist]
    } else {
        track.artists.iter().collect()
    }
}

fn genres_of(track: &Track) -> Vec<&Arc<str>> {
    if track.genres.is_empty() {
        if track.genre.is_empty() {
            Vec::new()
        } else {
            vec![&track.genre]
        }
    } else {
        track.genres.iter().collect()
    }
}

impl Profile {
    fn add_artist(&mut self, name: &str, weight: f64) {
        *self.artists.entry(fold(name)).or_default() += weight;
    }

    fn add_genre(&mut self, name: &str, weight: f64) {
        *self.genres.entry(fold(name)).or_default() += weight;
    }

    fn add_similar(&mut self, names: &[String]) {
        for (rank, name) in names.iter().enumerate() {
            // The most similar artists weigh more.
            let weight = 1.0 / (1.0 + rank as f64 * 0.1);
            let entry = self.similar.entry(fold(name)).or_default();
            *entry = entry.max(weight);
        }
    }

    /// How well `track` fits; above [`BACKGROUND`] when related at all.
    fn score(&self, track: &Track, options: &MixOptions) -> f64 {
        let artists = artists_of(track);
        let artist = artists
            .iter()
            .map(|name| {
                let name = fold(name);
                let own = self.artists.get(&name).copied().unwrap_or(0.0) * 3.0;
                let similar = self.similar.get(&name).copied().unwrap_or(0.0) * 1.5;
                own.max(similar)
            })
            .fold(0.0, f64::max);
        let genre: f64 = genres_of(track)
            .iter()
            .filter_map(|name| self.genres.get(&fold(name)))
            .sum::<f64>()
            * 2.0;
        let mut score = BACKGROUND + artist + genre;
        if score > BACKGROUND {
            if let (Some(center), Some(year)) = (self.year, track.year) {
                let distance = f64::from(center.abs_diff(year));
                score += 0.5 / (1.0 + distance / 5.0);
            }
            if track.favorite {
                score *= 1.5;
            }
            score *= 0.8 + f64::from(track.rating.unwrap_or(5).min(10)) / 25.0;
        }
        let recent = options.now - i64::from(options.avoid_recent_days) * DAY;
        if track.last_played.is_some_and(|played| played >= recent) {
            score *= 0.05;
        }
        score
    }
}

/// Draws up to `options.length` tracks weighted by profile score, then spreads artists apart.
fn draw(
    library: &Library,
    profile: &Profile,
    options: &MixOptions,
    exclude: &HashSet<TrackId>,
    first: Option<TrackId>,
) -> Vec<TrackId> {
    let mut rng = Rng::new(options.seed);
    // Efraimidis-Spirakis: keep the largest u^(1/w), a weighted sample without replacement.
    let mut keyed: Vec<(f64, &Track)> = library
        .tracks
        .iter()
        .filter(|track| !exclude.contains(&track.id) && Some(track.id) != first)
        .map(|track| {
            let weight = profile.score(track, options);
            (rng.unit().powf(1.0 / weight), track)
        })
        .collect();
    keyed.sort_by(|left, right| right.0.total_cmp(&left.0));

    let mut picked: Vec<&Track> = Vec::with_capacity(options.length);
    if let Some(track) = first.and_then(|id| library.track(id)) {
        picked.push(track);
    }
    let mut per_artist: HashMap<String, usize> = HashMap::new();
    for track in &picked {
        *per_artist.entry(fold(&track.artist)).or_default() += 1;
    }
    for (_, track) in keyed {
        if picked.len() >= options.length {
            break;
        }
        let count = per_artist.entry(fold(&track.artist)).or_default();
        if profile.per_artist.is_some_and(|limit| *count >= limit) {
            continue;
        }
        *count += 1;
        picked.push(track);
    }
    spread(picked, first.is_some())
}

/// Reorders `tracks` so the same artist rarely plays twice in a row.
fn spread(tracks: Vec<&Track>, keep_first: bool) -> Vec<TrackId> {
    let mut pending = tracks;
    let mut ordered: Vec<&Track> = Vec::with_capacity(pending.len());
    if keep_first && !pending.is_empty() {
        ordered.push(pending.remove(0));
    }
    while !pending.is_empty() {
        let last = ordered.last().map(|track| fold(&track.artist));
        let next = pending
            .iter()
            .position(|track| Some(fold(&track.artist)) != last)
            .unwrap_or(0);
        ordered.push(pending.remove(next));
    }
    ordered.into_iter().map(|track| track.id).collect()
}

/// The default per-artist cap: about a third of the mix, at least three tracks.
fn variety(options: &MixOptions) -> Option<usize> {
    Some((options.length / 3).max(3))
}

/// A mix starting with `seed` and continuing with tracks that sound like it.
///
/// Returns an empty list when `seed` is not in the library.
#[must_use]
pub fn song_mix(library: &Library, seed: TrackId, options: &MixOptions) -> Vec<TrackId> {
    let Some(track) = library.track(seed) else {
        return Vec::new();
    };
    let mut profile = Profile {
        year: track.year,
        per_artist: variety(options),
        ..Profile::default()
    };
    for artist in artists_of(track) {
        profile.add_artist(artist, 1.0);
    }
    for genre in genres_of(track) {
        profile.add_genre(genre, 1.0);
    }
    profile.add_similar(&options.similar_artists);
    draw(library, &profile, options, &HashSet::new(), Some(seed))
}

/// A mix of `artist` and similar music.
#[must_use]
pub fn artist_mix(library: &Library, artist: &str, options: &MixOptions) -> Vec<TrackId> {
    let folded = fold(artist);
    let mut profile = Profile {
        // The artist itself may fill half the mix.
        per_artist: Some((options.length / 2).max(2)),
        ..Profile::default()
    };
    profile.add_artist(artist, 1.0);
    let own: Vec<&Track> = library
        .tracks
        .iter()
        .filter(|track| artists_of(track).iter().any(|name| fold(name) == folded))
        .collect();
    let mut genres: HashMap<String, usize> = HashMap::new();
    for track in &own {
        for genre in genres_of(track) {
            *genres.entry(genre.to_string()).or_default() += 1;
        }
    }
    let total = own.len().max(1) as f64;
    for (genre, count) in genres {
        profile.add_genre(&genre, count as f64 / total * 0.5);
    }
    profile.add_similar(&options.similar_artists);
    draw(library, &profile, options, &HashSet::new(), None)
}

/// A mix of `genre`, varied across artists.
#[must_use]
pub fn genre_mix(library: &Library, genre: &str, options: &MixOptions) -> Vec<TrackId> {
    let mut profile = Profile {
        per_artist: variety(options),
        ..Profile::default()
    };
    profile.add_genre(genre, 1.0);
    profile.add_similar(&options.similar_artists);
    draw(library, &profile, options, &HashSet::new(), None)
}

/// Listening history of one genre, for daily mixes.
struct Cluster {
    genre: Arc<str>,
    /// Plays minus half the skips.
    weight: f64,
    /// The same weight per artist.
    artists: HashMap<Arc<str>, f64>,
}

/// Up to `count` mixes, one per genre the history leans to, each around its most played artists.
///
/// Mixes share no tracks. Vary `options.seed` daily for fresh daily mixes.
#[must_use]
pub fn daily_mixes(
    library: &Library,
    history: &[PlayRecord],
    count: usize,
    options: &MixOptions,
) -> Vec<Mix> {
    // Plays per genre, and per artist within each genre.
    let mut genres: HashMap<String, Cluster> = HashMap::new();
    for record in history {
        let Some(track) = library.track(record.track) else {
            continue;
        };
        let weight = if record.skipped { -0.5 } else { 1.0 };
        let Some(genre) = genres_of(track).first().copied() else {
            continue;
        };
        let entry = genres.entry(fold(genre)).or_insert_with(|| Cluster {
            genre: Arc::clone(genre),
            weight: 0.0,
            artists: HashMap::new(),
        });
        entry.weight += weight;
        for artist in artists_of(track) {
            *entry.artists.entry(Arc::clone(artist)).or_default() += weight;
        }
    }
    let mut clusters: Vec<Cluster> = genres
        .into_values()
        .filter(|cluster| cluster.weight > 0.0)
        .collect();
    clusters.sort_by(|left, right| {
        right
            .weight
            .total_cmp(&left.weight)
            .then_with(|| left.genre.cmp(&right.genre))
    });
    clusters.truncate(count);

    let mut used: HashSet<TrackId> = HashSet::new();
    let mut mixes = Vec::with_capacity(clusters.len());
    for (number, Cluster { genre, artists, .. }) in clusters.into_iter().enumerate() {
        let mut artists: Vec<(Arc<str>, f64)> = artists
            .into_iter()
            .filter(|(_, weight)| *weight > 0.0)
            .collect();
        artists.sort_by(|left, right| {
            right
                .1
                .total_cmp(&left.1)
                .then_with(|| left.0.cmp(&right.0))
        });
        let total: f64 = artists
            .iter()
            .map(|(_, weight)| weight)
            .sum::<f64>()
            .max(1.0);
        let mut profile = Profile {
            per_artist: variety(options),
            ..Profile::default()
        };
        profile.add_genre(&genre, 1.0);
        for (artist, weight) in &artists {
            profile.add_artist(artist, weight / total);
        }
        profile.add_similar(&options.similar_artists);
        let seeded = MixOptions {
            seed: options.seed.wrapping_add(number as u64),
            ..options.clone()
        };
        let tracks = draw(library, &profile, &seeded, &used, None);
        used.extend(tracks.iter().copied());
        mixes.push(Mix {
            name: format!("Daily Mix {}", number + 1),
            genre: Some(genre),
            artists: artists
                .into_iter()
                .take(3)
                .map(|(artist, _)| artist)
                .collect(),
            tracks,
        });
    }
    mixes
}

/// Smart Flow: an endless continuation of what is playing.
///
/// `recent` lists the latest queue entries, oldest first; newer ones weigh
/// more. Tracks in `recent` or `exclude` are never returned. Call again
/// with the extended queue and a new seed to keep the flow going.
#[must_use]
pub fn smart_flow(
    library: &Library,
    recent: &[TrackId],
    exclude: &HashSet<TrackId>,
    options: &MixOptions,
) -> Vec<TrackId> {
    let mut profile = Profile {
        per_artist: variety(options),
        ..Profile::default()
    };
    let mut weight = 1.0;
    let mut years: Vec<u16> = Vec::new();
    for track in recent
        .iter()
        .rev()
        .take(25)
        .filter_map(|&id| library.track(id))
    {
        for artist in artists_of(track) {
            profile.add_artist(artist, weight * 0.6);
        }
        for genre in genres_of(track) {
            profile.add_genre(genre, weight);
        }
        years.extend(track.year);
        weight *= 0.85;
    }
    years.sort_unstable();
    profile.year = years.get(years.len() / 2).copied();
    profile.add_similar(&options.similar_artists);
    let mut skip: HashSet<TrackId> = exclude.clone();
    skip.extend(recent.iter().copied());
    if profile.artists.is_empty() && profile.genres.is_empty() {
        // Nothing to go on yet: favorites and well-rated tracks lead.
        let favorites: Vec<&Track> = library
            .tracks
            .iter()
            .filter(|track| track.favorite)
            .collect();
        for track in favorites {
            for genre in genres_of(track) {
                profile.add_genre(genre, 0.2);
            }
        }
    }
    draw(library, &profile, options, &skip, None)
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use super::*;
    use crate::database::PlayId;

    fn library() -> Library {
        let mut tracks = Vec::new();
        let groups = [
            ("Metallica", "Metal", 1991),
            ("Megadeth", "Metal", 1990),
            ("Slayer", "Metal", 1986),
            ("Miles Davis", "Jazz", 1959),
            ("Coltrane", "Jazz", 1965),
            ("Daft Punk", "Electronic", 2001),
        ];
        let mut id = 0;
        for (artist, genre, year) in groups {
            for number in 0..8 {
                id += 1;
                tracks.push(Track {
                    id: TrackId(id),
                    path: PathBuf::from(format!("/m/{id}.flac")),
                    title: format!("{artist} {number}").into(),
                    artist: artist.into(),
                    album_artist: artist.into(),
                    album: format!("{artist} album").into(),
                    genre: genre.into(),
                    year: Some(year),
                    duration: Duration::from_secs(200),
                    ..Track::default()
                });
            }
        }
        Library::new(tracks)
    }

    fn options(length: usize, seed: u64) -> MixOptions {
        MixOptions {
            length,
            seed,
            now: 100 * DAY,
            ..MixOptions::default()
        }
    }

    fn genre_share(library: &Library, tracks: &[TrackId], genre: &str) -> usize {
        tracks
            .iter()
            .filter(|&&id| &*library.track(id).unwrap().genre == genre)
            .count()
    }

    #[test]
    fn song_mix_starts_with_seed_and_stays_close() {
        let library = library();
        let mix = song_mix(&library, TrackId(1), &options(12, 9));
        assert_eq!(mix[0], TrackId(1));
        assert_eq!(mix.len(), 12);
        assert!(genre_share(&library, &mix, "Metal") >= 10, "{mix:?}");
        assert_eq!(
            mix,
            song_mix(&library, TrackId(1), &options(12, 9)),
            "deterministic"
        );
        assert_ne!(mix, song_mix(&library, TrackId(1), &options(12, 10)));
        let unique: HashSet<_> = mix.iter().collect();
        assert_eq!(unique.len(), mix.len());
        assert!(song_mix(&library, TrackId(999), &options(5, 1)).is_empty());
    }

    #[test]
    fn artist_cap_and_spread() {
        let library = library();
        let mix = genre_mix(&library, "metal", &options(12, 3));
        let mut counts: HashMap<Arc<str>, usize> = HashMap::new();
        for id in &mix {
            *counts
                .entry(Arc::clone(&library.track(*id).unwrap().artist))
                .or_default() += 1;
        }
        assert!(counts.values().all(|&count| count <= 4), "{counts:?}");
        assert_eq!(
            genre_share(&library, &mix, "Metal"),
            12,
            "three metal artists of four tracks"
        );
        for pair in mix.windows(2) {
            let artist = |id: TrackId| Arc::clone(&library.track(id).unwrap().artist);
            assert_ne!(artist(pair[0]), artist(pair[1]), "{mix:?}");
        }
    }

    #[test]
    fn artist_mix_uses_similar_artists() {
        let library = library();
        let mut with_similar = options(10, 4);
        with_similar.similar_artists = vec!["Daft Punk".into()];
        let mix = artist_mix(&library, "miles davis", &with_similar);
        let share = |artist: &str| {
            mix.iter()
                .filter(|&&id| &*library.track(id).unwrap().artist == artist)
                .count()
        };
        assert_eq!(share("Miles Davis"), 5);
        assert!(share("Daft Punk") >= 1, "{mix:?}");
        assert_eq!(share("Daft Punk") + share("Coltrane"), 5, "{mix:?}");
    }

    #[test]
    fn recently_played_is_avoided() {
        let mut library = library();
        for track in &mut library.tracks {
            if &*track.genre == "Jazz" && track.title.ends_with(['0', '1', '2', '3', '4', '5']) {
                track.last_played = Some(100 * DAY - 10);
            }
        }
        // Four fresh jazz tracks against twelve recent ones: fresh ones dominate.
        let mut fresh = 0;
        let mut total = 0;
        for seed in 0..20 {
            for id in genre_mix(&library, "jazz", &options(4, seed)) {
                total += 1;
                fresh += usize::from(library.track(id).unwrap().last_played.is_none());
            }
        }
        assert!(fresh * 10 >= total * 7, "{fresh} of {total}");
    }

    #[test]
    fn daily_mixes_follow_history() {
        let library = library();
        let play = |track: i64, at: i64| PlayRecord {
            id: PlayId(at),
            track: TrackId(track),
            started_at: at,
            listened: Duration::from_secs(200),
            completed: true,
            skipped: false,
            source: String::new(),
        };
        let mut history: Vec<PlayRecord> = (0..10).map(|at| play(1, at)).collect();
        history.extend((0..4).map(|at| play(25, 100 + at)));
        let mixes = daily_mixes(&library, &history, 3, &options(8, 5));
        assert_eq!(mixes.len(), 2, "only genres with plays");
        assert_eq!(mixes[0].name, "Daily Mix 1");
        assert_eq!(mixes[0].genre.as_deref(), Some("Metal"));
        assert_eq!(&*mixes[0].artists[0], "Metallica");
        assert_eq!(mixes[1].genre.as_deref(), Some("Jazz"));
        assert!(genre_share(&library, &mixes[1].tracks, "Jazz") >= 6);
        let first: HashSet<_> = mixes[0].tracks.iter().collect();
        assert!(mixes[1].tracks.iter().all(|id| !first.contains(id)));
    }

    #[test]
    fn smart_flow_continues_the_queue() {
        let library = library();
        let recent = [TrackId(41), TrackId(42), TrackId(43)];
        let flow = smart_flow(&library, &recent, &[TrackId(44)].into(), &options(4, 8));
        assert_eq!(flow.len(), 4);
        for id in &flow {
            assert!(!recent.contains(id) && *id != TrackId(44));
        }
        assert!(genre_share(&library, &flow, "Electronic") >= 2, "{flow:?}");
        assert_eq!(
            flow,
            smart_flow(&library, &recent, &[TrackId(44)].into(), &options(4, 8))
        );
        assert_eq!(
            smart_flow(&library, &[], &HashSet::new(), &options(5, 1)).len(),
            5
        );
    }
}
