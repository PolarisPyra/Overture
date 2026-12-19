//! Ranked, diacritics-insensitive search with a small filter syntax.
//!
//! Text is folded (lowercase, accents dropped), so `beyonce` finds "Beyoncé".
//! Results are ranked: an exact name first, then names starting with the
//! query, then names with a word starting with it, then names merely
//! containing it, then matches in secondary text (a track's artist or album).
//!
//! Words of the form `key:value` filter tracks instead of matching text:
//!
//! | Filter | Meaning |
//! |---|---|
//! | `artist:foo`, `album:`, `albumartist:`, `title:`, `genre:`, `composer:`, `comment:`, `path:`, `folder:`, `format:`, `provider:` | text contains (`=foo` for equality, `-artist:foo` to exclude) |
//! | `year:`, `rating:`, `plays:`, `skips:`, `bpm:`, `bitrate:`, `samplerate:`, `bitdepth:`, `duration:`, `track:`, `disc:` | `2000`, `>2000`, `>=8`, `<3`, `<=3`, `1990..1999` |
//! | `favorite:`, `lyrics:`, `compilation:` | `yes`/`no` |
//! | `added:`, `played:` | `<30d` (within), `>2w` (longer ago), `2024`, `2024-05`, `>=2024-05-01`, `2020..2022` |
//!
//! Relative ages count days (`d`), weeks (`w`), months of 30 days (`m`) or
//! years of 365 days (`y`). Calendar dates are UTC and cover their whole
//! year, month or day. [`query_definition`] turns a query into a smart
//! playlist that keeps matching what the search found.
//!
//! Values may be quoted: `genre:"hard rock"`. Albums and artists are kept
//! when one of their tracks passes the filters.

// Rust guideline compliant 2026-10-09

use std::{
    cmp::Reverse,
    collections::HashMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    models::{AlbumId, Library, Track},
    smart::{Condition, Context, Field, Group, Matcher, Operator, Rule, SmartPlaylist, Value},
    text::fold,
};

/// Seconds in a day.
const DAY: i64 = 86_400;
/// Fields a free search word is looked for in when a query becomes a smart playlist.
const WORD_FIELDS: [Field; 5] = [
    Field::Title,
    Field::Artist,
    Field::Album,
    Field::AlbumArtist,
    Field::Composer,
];

/// Most results returned per kind; the page shows no more than this.
const LIMIT: usize = 200;

/// What matched a query, best match first.
#[derive(Debug, Clone, Default)]
pub struct SearchResults {
    /// Matching tracks, as indices into [`Library::tracks`].
    pub tracks: Vec<usize>,
    /// Matching albums.
    pub albums: Vec<AlbumId>,
    /// Matching artists, as indices into [`Library::artists`].
    pub artists: Vec<usize>,
    /// Matching genres, by name.
    pub genres: Vec<Arc<str>>,
    /// Matching composers, by name.
    pub composers: Vec<Arc<str>>,
    /// Matching playlists, by the ids passed to [`search_with_playlists`].
    pub playlists: Vec<i64>,
}

/// One searchable item: its folded name and folded secondary text.
#[derive(Debug)]
struct Entry {
    primary: String,
    secondary: Vec<String>,
}

/// Folded text of every searchable item of a library, built once per library.
#[derive(Debug, Default)]
pub(crate) struct SearchIndex {
    tracks: Vec<Entry>,
    albums: Vec<Entry>,
    artists: Vec<Entry>,
    genres: Vec<(Arc<str>, Entry)>,
    composers: Vec<(Arc<str>, Entry)>,
}

fn entry(primary: &str, secondary: &[&str]) -> Entry {
    Entry {
        primary: fold(primary),
        secondary: secondary
            .iter()
            .filter(|text| !text.is_empty())
            .map(|text| fold(text))
            .collect(),
    }
}

/// Distinct names (first spelling wins) across tracks, by name.
fn names<'a>(
    tracks: &'a [Track],
    pick: impl Fn(&'a Track) -> Vec<&'a Arc<str>>,
) -> Vec<(Arc<str>, Entry)> {
    let mut seen: HashMap<String, Arc<str>> = HashMap::new();
    for track in tracks {
        for name in pick(track) {
            if !name.trim().is_empty() {
                seen.entry(fold(name)).or_insert_with(|| Arc::clone(name));
            }
        }
    }
    let mut names: Vec<(Arc<str>, Entry)> = seen
        .into_iter()
        .map(|(primary, name)| {
            (
                name,
                Entry {
                    primary,
                    secondary: Vec::new(),
                },
            )
        })
        .collect();
    names.sort_by(|left, right| left.1.primary.cmp(&right.1.primary));
    names
}

/// The values of a multi-valued field, or the raw tag when it was not split.
fn values<'a>(split: &'a [Arc<str>], raw: &'a Arc<str>) -> Vec<&'a Arc<str>> {
    if split.is_empty() {
        vec![raw]
    } else {
        split.iter().collect()
    }
}

impl SearchIndex {
    /// Folds the searchable text of `library`.
    pub(crate) fn build(library: &Library) -> Self {
        Self {
            tracks: library
                .tracks
                .iter()
                .map(|track| {
                    entry(
                        &track.title,
                        &[
                            &track.artist,
                            &track.album,
                            &track.album_artist,
                            &track.composer,
                        ],
                    )
                })
                .collect(),
            albums: library
                .albums
                .iter()
                .map(|album| entry(&album.title, &[&album.artist]))
                .collect(),
            artists: library
                .artists
                .iter()
                .map(|artist| entry(&artist.name, &[]))
                .collect(),
            genres: names(&library.tracks, |track| values(&track.genres, &track.genre)),
            composers: names(&library.tracks, |track| {
                values(&track.composers, &track.composer)
            }),
        }
    }
}

/// Whether `word` occurs in `text` at the start of a word.
fn at_word_start(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        text[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_alphanumeric())
    })
}

/// How well `word` matches `text`; 0 for not at all.
fn text_score(text: &str, word: &str) -> u32 {
    if text == word {
        100
    } else if text.starts_with(word) {
        80
    } else if at_word_start(text, word) {
        60
    } else if text.contains(word) {
        30
    } else {
        0
    }
}

/// The score of `entry` for every word of the query, or `None` when a word is missing.
fn score(entry: &Entry, words: &[String], phrase: &str) -> Option<u32> {
    let mut total = 0;
    for word in words {
        let secondary = entry
            .secondary
            .iter()
            .map(|text| text_score(text, word) / 4)
            .max()
            .unwrap_or(0);
        let best = text_score(&entry.primary, word).max(secondary);
        if best == 0 {
            return None;
        }
        total += best;
    }
    if words.len() > 1 {
        if entry.primary == phrase {
            total += 200;
        } else if entry.primary.starts_with(phrase) {
            total += 100;
        }
    }
    Some(total)
}

/// Indices of `entries` matching the query, best first; `keep` pre-filters by index.
fn rank<'a>(
    entries: impl Iterator<Item = &'a Entry>,
    words: &[String],
    phrase: &str,
    keep: impl Fn(usize) -> bool,
    limit: usize,
) -> Vec<usize> {
    let mut scored: Vec<(u32, usize, usize)> = entries
        .enumerate()
        .filter(|&(index, _)| keep(index))
        .filter_map(|(index, entry)| {
            if words.is_empty() {
                return Some((0, 0, index));
            }
            score(entry, words, phrase).map(|score| (score, entry.primary.len(), index))
        })
        .collect();
    // Best score first, then shorter names, then library order.
    scored.sort_by_key(|&(score, length, index)| (Reverse(score), length, index));
    scored.truncate(limit);
    scored.into_iter().map(|(_, _, index)| index).collect()
}

/// A parsed query: free words and track filters.
#[derive(Debug, Default)]
struct Query {
    words: Vec<String>,
    filters: Vec<Condition>,
}

/// Splits `query` at whitespace, keeping quoted runs together and dropping the quotes.
fn tokens(query: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in query.chars() {
        match character {
            '"' => quoted = !quoted,
            space if space.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn filter_field(key: &str) -> Option<Field> {
    Some(match key {
        "title" => Field::Title,
        "artist" => Field::Artist,
        "album" => Field::Album,
        "albumartist" | "album_artist" => Field::AlbumArtist,
        "composer" => Field::Composer,
        "genre" => Field::Genre,
        "comment" => Field::Comment,
        "path" => Field::Path,
        "folder" => Field::Folder,
        "format" | "ext" => Field::Format,
        "provider" | "source" => Field::Provider,
        "year" => Field::Year,
        "rating" => Field::Rating,
        "plays" | "playcount" => Field::PlayCount,
        "skips" => Field::SkipCount,
        "bpm" => Field::Bpm,
        "bitrate" => Field::Bitrate,
        "samplerate" => Field::SampleRate,
        "bitdepth" => Field::BitDepth,
        "duration" => Field::Duration,
        "track" => Field::TrackNumber,
        "disc" => Field::DiscNumber,
        "favorite" | "fav" | "loved" => Field::Favorite,
        "lyrics" => Field::HasLyrics,
        "compilation" => Field::Compilation,
        "added" | "dateadded" => Field::DateAdded,
        "played" | "lastplayed" => Field::LastPlayed,
        _ => return None,
    })
}

/// The comparison a numeric filter value asks for.
fn number_operator(value: &str) -> Option<Operator> {
    let parse = |text: &str| text.trim().parse::<f64>().ok();
    if let Some(rest) = value.strip_prefix(">=") {
        Some(Operator::Between(parse(rest)?, f64::INFINITY))
    } else if let Some(rest) = value.strip_prefix("<=") {
        Some(Operator::Between(f64::NEG_INFINITY, parse(rest)?))
    } else if let Some(rest) = value.strip_prefix('>') {
        Some(Operator::Greater(parse(rest)?))
    } else if let Some(rest) = value.strip_prefix('<') {
        Some(Operator::Less(parse(rest)?))
    } else if let Some((low, high)) = value.split_once("..") {
        Some(Operator::Between(parse(low)?, parse(high)?))
    } else {
        Some(Operator::Is(Value::Number(parse(
            value.trim_start_matches('='),
        )?)))
    }
}

/// Days since 1970-01-01 of the proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The UTC span `[start, end]` in seconds of `2024`, `2024-05` or `2024-05-01`.
fn calendar_span(text: &str) -> Option<(i64, i64)> {
    let parts: Vec<&str> = text.trim().split('-').collect();
    let number = |part: &str| part.parse::<i64>().ok();
    let year = number(parts.first()?).filter(|year| (1000..=9999).contains(year))?;
    let month = parts.get(1).map(|part| number(part)).unwrap_or(Some(0))?;
    let day = parts.get(2).map(|part| number(part)).unwrap_or(Some(0))?;
    if parts.len() > 3 || (parts.len() >= 2 && !(1..=12).contains(&month)) {
        return None;
    }
    let (start, next) = match parts.len() {
        1 => (days_from_civil(year, 1, 1), days_from_civil(year + 1, 1, 1)),
        2 => {
            let (next_year, next_month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            (
                days_from_civil(year, month, 1),
                days_from_civil(next_year, next_month, 1),
            )
        }
        _ => {
            let start = days_from_civil(year, month, day);
            let in_month = days_from_civil(year, month, 1);
            let after = if month == 12 {
                days_from_civil(year + 1, 1, 1)
            } else {
                days_from_civil(year, month + 1, 1)
            };
            if day < 1 || start >= after || start < in_month {
                return None;
            }
            (start, start + 1)
        }
    };
    Some((start * DAY, next * DAY - 1))
}

/// Whole days in an age such as `30d`, `2w`, `6m` or `1y`.
fn age_days(text: &str) -> Option<u32> {
    let text = text.trim();
    let unit = text.chars().last()?;
    let days_per = match unit.to_ascii_lowercase() {
        'd' => 1,
        'w' => 7,
        'm' => 30,
        'y' => 365,
        _ => return None,
    };
    let count: u32 = text[..text.len() - unit.len_utf8()].parse().ok()?;
    count.checked_mul(days_per).filter(|days| *days > 0)
}

/// What a date filter asks of a date.
#[derive(Debug, Clone, Copy, PartialEq)]
enum DateTest {
    /// Within the last this many days.
    Within(u32),
    /// Set, and longer ago than this many days.
    Older(u32),
    /// Inside the inclusive span of seconds since the epoch.
    Span(f64, f64),
}

/// An age no real date reaches: `NotInLast(NEVER)` matches only a missing date.
const NEVER: u32 = u32::MAX;

/// The test a date filter value such as `<30d` or `2020..2022` asks for.
fn date_test(value: &str) -> Option<DateTest> {
    // Timestamps are far below 2^53, so the conversions are exact.
    #[expect(clippy::cast_precision_loss, reason = "timestamps fit in f64 exactly")]
    let seconds = |value: i64| value as f64;
    let span = calendar_span;
    if let Some(rest) = value.strip_prefix(">=") {
        let (start, _) = span(rest)?;
        return Some(DateTest::Span(seconds(start), f64::INFINITY));
    }
    if let Some(rest) = value.strip_prefix("<=") {
        let (_, end) = span(rest)?;
        return Some(DateTest::Span(f64::NEG_INFINITY, seconds(end)));
    }
    if let Some(rest) = value.strip_prefix('<') {
        return match age_days(rest) {
            Some(days) => Some(DateTest::Within(days)),
            None => Some(DateTest::Span(
                f64::NEG_INFINITY,
                seconds(span(rest)?.0 - 1),
            )),
        };
    }
    if let Some(rest) = value.strip_prefix('>') {
        return match age_days(rest) {
            Some(days) => Some(DateTest::Older(days)),
            None => Some(DateTest::Span(seconds(span(rest)?.1 + 1), f64::INFINITY)),
        };
    }
    if let Some((low, high)) = value.split_once("..") {
        let (start, _) = span(low)?;
        let (_, end) = span(high)?;
        return Some(DateTest::Span(seconds(start), seconds(end)));
    }
    let value = value.trim_start_matches('=');
    if let Some(days) = age_days(value) {
        return Some(DateTest::Within(days));
    }
    let (start, end) = span(value)?;
    Some(DateTest::Span(seconds(start), seconds(end)))
}

/// The condition testing `field` with `test`, or failing it when `negated`.
///
/// Ages stay relative (`InLast`), so a saved smart playlist keeps moving
/// with the clock. A negated test also matches tracks without the date: a
/// never-played track was not played in 2024.
fn date_condition(field: Field, test: DateTest, negated: bool) -> Condition {
    let rule = |op| Condition::Rule(Rule::new(field, op));
    let missing = || rule(Operator::NotInLast(NEVER));
    match (test, negated) {
        (DateTest::Within(days), false) => rule(Operator::InLast(days)),
        (DateTest::Within(days), true) => rule(Operator::NotInLast(days)),
        (DateTest::Older(days), false) => Condition::Group(Group::all(vec![
            rule(Operator::NotInLast(days)),
            rule(Operator::Greater(f64::NEG_INFINITY)),
        ])),
        (DateTest::Older(days), true) => {
            Condition::Group(Group::any(vec![rule(Operator::InLast(days)), missing()]))
        }
        (DateTest::Span(low, high), false) => rule(Operator::Between(low, high)),
        (DateTest::Span(low, high), true) => Condition::Group(Group::any(vec![
            rule(Operator::Less(low)),
            rule(Operator::Greater(high)),
            missing(),
        ])),
    }
}

/// The filter a `key:value` token stands for, or `None` when it is ordinary text.
fn filter(token: &str) -> Option<Condition> {
    let (negated, token) = token
        .strip_prefix('-')
        .map_or((false, token), |rest| (true, rest));
    let (key, value) = token.split_once(':')?;
    let field = filter_field(&key.to_lowercase())?;
    if value.is_empty() {
        return None;
    }
    let op = match field.kind() {
        crate::smart::FieldKind::Text => match (negated, value.strip_prefix('=')) {
            (false, Some(exact)) => Operator::Is(exact.into()),
            (true, Some(exact)) => Operator::IsNot(exact.into()),
            (false, None) => Operator::Contains(value.to_owned()),
            (true, None) => Operator::NotContains(value.to_owned()),
        },
        crate::smart::FieldKind::Flag => {
            let yes = matches!(value.to_lowercase().as_str(), "yes" | "true" | "1" | "y");
            if yes != negated {
                Operator::IsTrue
            } else {
                Operator::IsFalse
            }
        }
        crate::smart::FieldKind::Number => number_operator(value)?,
        crate::smart::FieldKind::Date => {
            return Some(date_condition(field, date_test(value)?, negated));
        }
    };
    Some(Rule::new(field, op).into())
}

fn parse(query: &str) -> Query {
    let mut parsed = Query::default();
    for token in tokens(query) {
        if let Some(condition) = filter(&token) {
            parsed.filters.push(condition);
        } else {
            let word = fold(&token);
            if !word.is_empty() {
                parsed.words.push(word);
            }
        }
    }
    parsed
}

/// Finds tracks, albums, artists, genres and composers matching `query`, best first.
///
/// See the [module documentation](self) for ranking and filter syntax.
#[must_use]
pub fn search(library: &Library, query: &str) -> SearchResults {
    search_with_playlists(library, query, &[])
}

/// Like [`search`], also ranking `playlists` given as `(id, name)` pairs.
#[must_use]
pub fn search_with_playlists(
    library: &Library,
    query: &str,
    playlists: &[(i64, &str)],
) -> SearchResults {
    let now = unix_now();
    search_at(library, query, playlists, now, LIMIT)
}

/// Every track matching `query`, best first, without the result cap of [`search`].
#[must_use]
pub fn search_tracks(library: &Library, query: &str) -> Vec<usize> {
    search_at(library, query, &[], unix_now(), usize::MAX).tracks
}

/// Seconds since the epoch now.
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// A smart playlist holding the tracks `query` finds, or `None` for an empty query.
///
/// Filters become rules as they are; each free word must appear in the title,
/// artist, album, album artist or composer. Ranking has no rule equivalent, so
/// the playlist keeps library order.
#[must_use]
pub fn query_definition(query: &str) -> Option<SmartPlaylist> {
    let query = parse(query);
    if query.words.is_empty() && query.filters.is_empty() {
        return None;
    }
    let words = query.words.into_iter().map(|word| {
        Condition::Group(Group::any(
            WORD_FIELDS
                .iter()
                .map(|&field| Rule::new(field, Operator::Contains(word.clone())).into())
                .collect(),
        ))
    });
    let conditions = words.chain(query.filters).collect();
    Some(SmartPlaylist {
        rules: Group::all(conditions),
        ..SmartPlaylist::default()
    })
}

/// [`search_with_playlists`] with the clock at `now` seconds since the epoch,
/// keeping at most `track_limit` tracks.
fn search_at(
    library: &Library,
    query: &str,
    playlists: &[(i64, &str)],
    now: i64,
    track_limit: usize,
) -> SearchResults {
    let query = parse(query);
    if query.words.is_empty() && query.filters.is_empty() {
        return SearchResults::default();
    }
    let phrase = query.words.join(" ");
    let index = library.search_index();

    let passing: Option<Vec<bool>> = (!query.filters.is_empty()).then(|| {
        let matcher = Matcher::new(&Group::all(query.filters.clone()));
        let context = Context {
            now,
            offline: None,
            seed: 0,
        };
        library
            .tracks
            .iter()
            .map(|track| matcher.matches(track, library, &context))
            .collect()
    });
    let album_passes: Option<Vec<bool>> = passing.as_ref().map(|passing| {
        library
            .albums
            .iter()
            .map(|album| album.tracks.iter().any(|&track| passing[track]))
            .collect()
    });
    let track_ok = |track: usize| passing.as_ref().is_none_or(|passing| passing[track]);
    let album_ok = |album: usize| album_passes.as_ref().is_none_or(|passes| passes[album]);

    let mut results = SearchResults {
        tracks: rank(
            index.tracks.iter(),
            &query.words,
            &phrase,
            track_ok,
            track_limit,
        ),
        albums: rank(index.albums.iter(), &query.words, &phrase, album_ok, LIMIT)
            .into_iter()
            .map(AlbumId)
            .collect(),
        artists: rank(
            index.artists.iter(),
            &query.words,
            &phrase,
            |artist| {
                library.artists[artist]
                    .albums
                    .iter()
                    .any(|album| album_ok(album.0))
            },
            LIMIT,
        ),
        ..SearchResults::default()
    };
    // Genres, composers and playlists only answer text, not track filters.
    if !query.words.is_empty() {
        let named = |names: &[(Arc<str>, Entry)]| -> Vec<Arc<str>> {
            rank(
                names.iter().map(|(_, entry)| entry),
                &query.words,
                &phrase,
                |_| true,
                LIMIT,
            )
            .into_iter()
            .map(|position| Arc::clone(&names[position].0))
            .collect()
        };
        results.genres = named(&index.genres);
        results.composers = named(&index.composers);
        let entries: Vec<Entry> = playlists.iter().map(|(_, name)| entry(name, &[])).collect();
        results.playlists = rank(entries.iter(), &query.words, &phrase, |_| true, LIMIT)
            .into_iter()
            .map(|position| playlists[position].0)
            .collect();
    }
    results
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use super::*;
    use crate::models::TrackId;

    fn track(id: i64, title: &str, artist: &str, album: &str, genre: &str, year: u16) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(format!("/music/{id}.flac")),
            title: title.into(),
            artist: artist.into(),
            album_artist: artist.into(),
            album: album.into(),
            genre: genre.into(),
            year: Some(year),
            duration: Duration::from_secs(180),
            ..Track::default()
        }
    }

    fn library() -> Library {
        let mut tracks = vec![
            track(1, "Halo", "Beyoncé", "I Am... Sasha Fierce", "Pop", 2008),
            track(2, "Shallow Halo", "Someone", "Covers", "Rock", 1999),
            track(3, "Halo", "Depeche Mode", "Violator", "Synth-pop", 1990),
            track(4, "Halogen", "Other", "Elements", "Hard Rock", 2010),
            track(
                5,
                "Enter Sandman",
                "Metallica",
                "Metallica",
                "Heavy Metal",
                1991,
            ),
        ];
        tracks[0].rating = Some(9);
        tracks[2].rating = Some(7);
        tracks[4].composer = "James Hetfield".into();
        Library::new(tracks)
    }

    fn titles(library: &Library, results: &SearchResults) -> Vec<i64> {
        results
            .tracks
            .iter()
            .map(|&index| library.tracks[index].id.0)
            .collect()
    }

    #[test]
    fn ranks_exact_then_prefix_then_word_then_substring() {
        let library = library();
        let results = search(&library, "halo");
        let ids = titles(&library, &results);
        // Exact titles first (library order breaks the tie), then the prefix, then the word.
        assert_eq!(
            &ids[..2]
                .iter()
                .copied()
                .collect::<std::collections::HashSet<_>>(),
            &[1, 3].into()
        );
        assert_eq!(ids[2..], [4, 2]);
    }

    #[test]
    fn ignores_case_and_diacritics() {
        let library = library();
        let results = search(&library, "BEYONCE");
        assert_eq!(titles(&library, &results), [1]);
        assert_eq!(results.artists.len(), 1);
        assert_eq!(&*library.artists[results.artists[0]].name, "Beyoncé");
    }

    #[test]
    fn every_word_must_match() {
        let library = library();
        assert_eq!(titles(&library, &search(&library, "halo depeche")), [3]);
        assert!(search(&library, "halo zebra").tracks.is_empty());
        assert!(search(&library, "   ").tracks.is_empty());
    }

    #[test]
    fn filters_narrow_tracks_albums_and_artists() {
        let library = library();
        assert_eq!(
            titles(&library, &search(&library, "halo year:>2000")),
            [1, 4]
        );
        assert_eq!(titles(&library, &search(&library, "halo rating:>=8")), [1]);
        assert_eq!(
            titles(&library, &search(&library, "genre:\"hard rock\"")),
            [4]
        );
        assert_eq!(
            titles(&library, &search(&library, "halo -genre:pop")),
            [4, 2]
        );
        assert_eq!(
            titles(&library, &search(&library, "year:1990..1991")),
            [3, 5]
        );
        assert_eq!(
            titles(&library, &search(&library, "artist:=metallica")),
            [5]
        );
        let albums = search(&library, "year:1991").albums;
        assert_eq!(albums.len(), 1);
        assert_eq!(&*library.albums[albums[0].0].title, "Metallica");
        assert_eq!(
            search(&library, "unknown:thing").tracks,
            Vec::<usize>::new(),
            "unknown keys are plain text"
        );
    }

    #[test]
    fn genres_composers_and_playlists() {
        let library = library();
        let results =
            search_with_playlists(&library, "rock", &[(7, "Rock classics"), (8, "Chill")]);
        assert_eq!(
            results
                .genres
                .iter()
                .map(|genre| &**genre)
                .collect::<Vec<_>>(),
            ["Rock", "Hard Rock"]
        );
        assert_eq!(results.playlists, [7]);
        let results = search(&library, "hetfield");
        assert_eq!(
            results
                .composers
                .iter()
                .map(|name| &**name)
                .collect::<Vec<_>>(),
            ["James Hetfield"]
        );
        assert_eq!(
            titles(&library, &results),
            [5],
            "composer is secondary track text"
        );
    }

    #[test]
    fn calendar_spans_cover_whole_periods() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        let (start, end) = calendar_span("2024").expect("a year");
        assert_eq!(start, days_from_civil(2024, 1, 1) * DAY);
        assert_eq!(end, days_from_civil(2025, 1, 1) * DAY - 1);
        let (start, end) = calendar_span("2024-02").expect("a month");
        assert_eq!(end - start + 1, 29 * DAY, "2024 is a leap year");
        assert_eq!(calendar_span("2023-02-29"), None);
        assert_eq!(calendar_span("2024-13"), None);
        assert_eq!(calendar_span("24"), None);
        assert_eq!(age_days("2w"), Some(14));
        assert_eq!(age_days("1y"), Some(365));
        assert_eq!(age_days("0d"), None);
    }

    #[test]
    fn date_filters_relative_and_calendar() {
        let mut library = library();
        let now = days_from_civil(2026, 6, 15) * DAY;
        // Added 3 days ago, 60 days ago, in 2024, in 2019, and never played.
        let added = [
            now - 3 * DAY,
            now - 60 * DAY,
            days_from_civil(2024, 5, 9) * DAY,
            days_from_civil(2019, 1, 1) * DAY,
            now,
        ];
        let mut tracks = library.tracks.clone();
        for track in &mut tracks {
            let position = usize::try_from(track.id.0 - 1).expect("ids start at 1");
            track.added_at = added[position];
            track.last_played = match track.id.0 {
                1 => Some(now - DAY),
                3 => Some(now - 400 * DAY),
                _ => None,
            };
        }
        library = Library::new(tracks);
        let ids = |query: &str| {
            let mut ids = titles(&library, &search_at(&library, query, &[], now, LIMIT));
            ids.sort_unstable();
            ids
        };
        assert_eq!(ids("added:<30d"), [1, 5]);
        assert_eq!(ids("added:>30d"), [2, 3, 4]);
        assert_eq!(ids("added:2024"), [3]);
        assert_eq!(ids("added:2024-05"), [3]);
        assert_eq!(ids("added:<2024"), [4]);
        assert_eq!(ids("added:>=2024-05-09"), [1, 2, 3, 5]);
        assert_eq!(ids("added:2019..2024"), [3, 4]);
        assert_eq!(ids("played:<1w"), [1]);
        assert_eq!(
            ids("played:>1y"),
            [3],
            "never played is not played long ago"
        );
        assert_eq!(ids("-played:<1w"), [2, 3, 4, 5]);
        // Track 3 was played 400 days before mid-2026, in May 2025.
        assert_eq!(ids("-played:2025..2026"), [2, 4, 5]);
    }

    #[test]
    fn query_definitions_match_what_search_finds() {
        let library = library();
        let context = Context {
            now: 0,
            offline: None,
            seed: 0,
        };
        for query in [
            "halo year:>2000",
            "genre:\"hard rock\"",
            "beyonce",
            "halo -genre:pop",
        ] {
            let definition = query_definition(query).expect("a query");
            let matcher = Matcher::new(&definition.rules);
            let mut matched: Vec<i64> = library
                .tracks
                .iter()
                .filter(|track| matcher.matches(track, &library, &context))
                .map(|track| track.id.0)
                .collect();
            let mut found = titles(&library, &search_at(&library, query, &[], 0, LIMIT));
            matched.sort_unstable();
            found.sort_unstable();
            assert_eq!(matched, found, "{query}");
        }
        assert!(query_definition("  ").is_none());
    }

    #[test]
    fn tokens_keep_quotes_together() {
        assert_eq!(
            tokens(r#"a genre:"hard rock" "b c""#),
            ["a", "genre:hard rock", "b c"]
        );
    }
}
