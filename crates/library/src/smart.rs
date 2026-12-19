//! Smart playlists: rule groups evaluated over the in-memory library.
//!
//! A [`SmartPlaylist`] is plain data that round-trips through JSON (see
//! [`SmartPlaylist::to_json`]), so it can be stored and edited freely. Call
//! [`SmartPlaylist::evaluate`] with the current [`Library`] to get the
//! matching track ids in playlist order.
//!
//! ```
//! use overture_library::smart::{Field, Group, Operator, Rule, SmartPlaylist, Sort};
//!
//! let rules = Group::all(vec![
//!     Rule::new(Field::Genre, Operator::Contains("rock".into())).into(),
//!     Rule::new(Field::Rating, Operator::Greater(7.0)).into(),
//! ]);
//! let playlist = SmartPlaylist { rules, sort: Some(Sort::Descending(Field::PlayCount)), limit: None };
//! let json = playlist.to_json();
//! assert_eq!(SmartPlaylist::from_json(&json).unwrap(), playlist);
//! ```

// Rust guideline compliant 2026-10-09

use std::{cmp::Ordering, collections::HashSet, fmt};

use serde::{Deserialize, Serialize};

use crate::{
    models::{Library, Track, TrackId},
    rng::Rng,
    text::fold,
};

/// Seconds in a day, for "in the last N days" rules.
const DAY: i64 = 86_400;

/// A track property a rule can test or a playlist can be sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    /// Track title.
    Title,
    /// Any of the track's artists.
    Artist,
    /// Album title.
    Album,
    /// Any of the album artists.
    AlbumArtist,
    /// Any of the composers.
    Composer,
    /// Any of the genres.
    Genre,
    /// Release year.
    Year,
    /// Rating from 0 to 10; unrated tracks count as 0.
    Rating,
    /// How often the track was played.
    PlayCount,
    /// How often the track was skipped.
    SkipCount,
    /// When the track was last played (seconds since the epoch).
    LastPlayed,
    /// When the track was added (seconds since the epoch).
    DateAdded,
    /// Length in seconds.
    Duration,
    /// Marked as favorite.
    Favorite,
    /// Bitrate in kbit/s.
    Bitrate,
    /// Sample rate in Hz.
    SampleRate,
    /// Bits per sample.
    BitDepth,
    /// File extension, lowercase without the dot.
    Format,
    /// Full file path (or remote locator).
    Path,
    /// Folder containing the file.
    Folder,
    /// Name of the remote provider, or `local`.
    Provider,
    /// Downloaded for offline playback.
    OfflineCached,
    /// Comment tag.
    Comment,
    /// Beats per minute.
    Bpm,
    /// Track number.
    TrackNumber,
    /// Disc number.
    DiscNumber,
    /// Has embedded or sidecar lyrics.
    HasLyrics,
    /// Part of a compilation.
    Compilation,
}

/// What kind of value a [`Field`] holds, which decides the operators it accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// Compared as case- and diacritics-insensitive text.
    Text,
    /// Compared numerically.
    Number,
    /// A moment in time, in seconds since the epoch.
    Date,
    /// True or false.
    Flag,
}

impl Field {
    /// Every field, in the order a rule editor would list them.
    pub const ALL: [Self; 28] = [
        Self::Title,
        Self::Artist,
        Self::Album,
        Self::AlbumArtist,
        Self::Composer,
        Self::Genre,
        Self::Year,
        Self::Rating,
        Self::PlayCount,
        Self::SkipCount,
        Self::LastPlayed,
        Self::DateAdded,
        Self::Duration,
        Self::Favorite,
        Self::Bitrate,
        Self::SampleRate,
        Self::BitDepth,
        Self::Format,
        Self::Path,
        Self::Folder,
        Self::Provider,
        Self::OfflineCached,
        Self::Comment,
        Self::Bpm,
        Self::TrackNumber,
        Self::DiscNumber,
        Self::HasLyrics,
        Self::Compilation,
    ];

    /// The kind of value this field holds.
    #[must_use]
    pub const fn kind(self) -> FieldKind {
        match self {
            Self::Title
            | Self::Artist
            | Self::Album
            | Self::AlbumArtist
            | Self::Composer
            | Self::Genre
            | Self::Format
            | Self::Path
            | Self::Folder
            | Self::Provider
            | Self::Comment => FieldKind::Text,
            Self::Year
            | Self::Rating
            | Self::PlayCount
            | Self::SkipCount
            | Self::Duration
            | Self::Bitrate
            | Self::SampleRate
            | Self::BitDepth
            | Self::Bpm
            | Self::TrackNumber
            | Self::DiscNumber => FieldKind::Number,
            Self::LastPlayed | Self::DateAdded => FieldKind::Date,
            Self::Favorite | Self::OfflineCached | Self::HasLyrics | Self::Compilation => {
                FieldKind::Flag
            }
        }
    }
}

/// A comparison operand: text or a number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Value {
    /// A number (also accepted for text fields, compared as its decimal text).
    Number(f64),
    /// Text (also accepted for number fields when it parses as a number).
    Text(String),
}

impl Value {
    fn number(&self) -> Option<f64> {
        match self {
            Self::Number(number) => Some(*number),
            Self::Text(text) => text.trim().parse().ok(),
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Text(text) => text.clone(),
        }
    }
}

impl From<&str> for Value {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<f64> for Value {
    fn from(number: f64) -> Self {
        Self::Number(number)
    }
}

/// How a rule compares a field with its operand.
///
/// Text comparisons ignore case and diacritics. On multi-valued fields
/// (artists, genres, ...) a positive operator matches when any value does,
/// and its negation matches when none does. Dates compare with seconds since
/// the epoch; `Greater`/`Less` on a date mean after/before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    /// Equal (text or number).
    Is(Value),
    /// Not equal.
    IsNot(Value),
    /// Text contains.
    Contains(String),
    /// Text does not contain.
    NotContains(String),
    /// Text starts with.
    StartsWith(String),
    /// Text ends with.
    EndsWith(String),
    /// Strictly greater (number) or after (date).
    Greater(f64),
    /// Strictly less (number) or before (date).
    Less(f64),
    /// Within the inclusive range (number or date).
    Between(f64, f64),
    /// Date within the last N days; never-set dates do not match.
    InLast(u32),
    /// Date not within the last N days; never-set dates match.
    NotInLast(u32),
    /// Flag is set.
    IsTrue,
    /// Flag is not set.
    IsFalse,
}

impl Operator {
    /// Whether this operator makes sense for fields of `kind`.
    #[must_use]
    pub const fn accepts(&self, kind: FieldKind) -> bool {
        match self {
            Self::Is(_) | Self::IsNot(_) => !matches!(kind, FieldKind::Flag),
            Self::Contains(_) | Self::NotContains(_) | Self::StartsWith(_) | Self::EndsWith(_) => {
                matches!(kind, FieldKind::Text)
            }
            Self::Greater(_) | Self::Less(_) | Self::Between(..) => {
                matches!(kind, FieldKind::Number | FieldKind::Date)
            }
            Self::InLast(_) | Self::NotInLast(_) => matches!(kind, FieldKind::Date),
            Self::IsTrue | Self::IsFalse => matches!(kind, FieldKind::Flag),
        }
    }

    const fn name(&self) -> &'static str {
        match self {
            Self::Is(_) => "is",
            Self::IsNot(_) => "is_not",
            Self::Contains(_) => "contains",
            Self::NotContains(_) => "not_contains",
            Self::StartsWith(_) => "starts_with",
            Self::EndsWith(_) => "ends_with",
            Self::Greater(_) => "greater",
            Self::Less(_) => "less",
            Self::Between(..) => "between",
            Self::InLast(_) => "in_last",
            Self::NotInLast(_) => "not_in_last",
            Self::IsTrue => "is_true",
            Self::IsFalse => "is_false",
        }
    }
}

/// One test of one field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// The property tested.
    pub field: Field,
    /// How it is tested.
    pub op: Operator,
}

impl Rule {
    /// A rule testing `field` with `op`.
    #[must_use]
    pub const fn new(field: Field, op: Operator) -> Self {
        Self { field, op }
    }
}

/// Whether a group needs all or any of its conditions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    /// Every condition must hold (an empty group matches everything).
    #[default]
    All,
    /// At least one condition must hold (an empty group matches nothing).
    Any,
}

/// A rule or a nested group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Condition {
    /// A single rule.
    Rule(Rule),
    /// A nested group.
    Group(Group),
}

impl From<Rule> for Condition {
    fn from(rule: Rule) -> Self {
        Self::Rule(rule)
    }
}

impl From<Group> for Condition {
    fn from(group: Group) -> Self {
        Self::Group(group)
    }
}

/// Conditions combined with All or Any.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Group {
    /// How the conditions combine.
    #[serde(rename = "match")]
    pub matching: Match,
    /// The conditions.
    pub conditions: Vec<Condition>,
}

impl Group {
    /// A group where every condition must hold.
    #[must_use]
    pub const fn all(conditions: Vec<Condition>) -> Self {
        Self {
            matching: Match::All,
            conditions,
        }
    }

    /// A group where any condition may hold.
    #[must_use]
    pub const fn any(conditions: Vec<Condition>) -> Self {
        Self {
            matching: Match::Any,
            conditions,
        }
    }
}

/// Playlist order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sort {
    /// Smallest or alphabetically first value first; missing values last.
    Ascending(Field),
    /// Largest or alphabetically last value first; missing values last.
    Descending(Field),
    /// Shuffled with the evaluation seed.
    Random,
}

/// How much a playlist may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    /// At most this many tracks.
    Tracks(usize),
    /// Tracks whose total length stays within this many seconds.
    Seconds(u64),
}

/// A complete smart playlist definition.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SmartPlaylist {
    /// Which tracks belong.
    pub rules: Group,
    /// Their order; `None` keeps library order.
    #[serde(default)]
    pub sort: Option<Sort>,
    /// How many to keep after sorting.
    #[serde(default)]
    pub limit: Option<Limit>,
}

/// Problems with a smart playlist definition.
#[derive(Debug, thiserror::Error)]
pub enum SmartError {
    /// The JSON could not be parsed.
    #[error("invalid smart playlist JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// A rule uses an operator its field does not support.
    #[error("operator {op} does not apply to field {field:?}")]
    Incompatible {
        /// The rule's field.
        field: Field,
        /// The operator's name.
        op: &'static str,
    },
}

/// Facts outside the library a smart playlist may depend on.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    /// The current time, in seconds since the epoch.
    pub now: i64,
    /// Tracks available offline, for [`Field::OfflineCached`].
    pub offline: Option<&'a HashSet<TrackId>>,
    /// Seed for [`Sort::Random`].
    pub seed: u64,
}

impl fmt::Debug for Context<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Context")
            .field("now", &self.now)
            .field("offline", &self.offline.map(HashSet::len))
            .field("seed", &self.seed)
            .finish()
    }
}

impl SmartPlaylist {
    /// The definition as JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        // Serializing plain data with string keys cannot fail.
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Parses and validates a definition.
    ///
    /// # Errors
    ///
    /// Returns [`SmartError::Json`] for malformed JSON and
    /// [`SmartError::Incompatible`] when a rule cannot apply to its field.
    pub fn from_json(json: &str) -> Result<Self, SmartError> {
        let playlist: Self = serde_json::from_str(json)?;
        playlist.validate()?;
        Ok(playlist)
    }

    /// Checks that every rule's operator applies to its field.
    ///
    /// # Errors
    ///
    /// Returns [`SmartError::Incompatible`] for the first rule that does not.
    pub fn validate(&self) -> Result<(), SmartError> {
        fn check(group: &Group) -> Result<(), SmartError> {
            for condition in &group.conditions {
                match condition {
                    Condition::Rule(rule) if !rule.op.accepts(rule.field.kind()) => {
                        return Err(SmartError::Incompatible {
                            field: rule.field,
                            op: rule.op.name(),
                        });
                    }
                    Condition::Rule(_) => {}
                    Condition::Group(inner) => check(inner)?,
                }
            }
            Ok(())
        }
        check(&self.rules)
    }

    /// The ids of the matching tracks, sorted and limited.
    ///
    /// Rules whose operator does not apply to their field never match.
    #[must_use]
    pub fn evaluate(&self, library: &Library, context: &Context<'_>) -> Vec<TrackId> {
        let rules = Prepared::group(&self.rules);
        let mut matching: Vec<&Track> = library
            .tracks
            .iter()
            .filter(|track| {
                rules.matches(&Subject {
                    track,
                    library,
                    context,
                })
            })
            .collect();
        match self.sort {
            Some(Sort::Random) => Rng::new(context.seed).shuffle(&mut matching),
            Some(Sort::Ascending(field)) => sort_by(&mut matching, field, false, library, context),
            Some(Sort::Descending(field)) => sort_by(&mut matching, field, true, library, context),
            None => {}
        }
        let mut ids: Vec<TrackId> = matching.iter().map(|track| track.id).collect();
        match self.limit {
            Some(Limit::Tracks(count)) => ids.truncate(count),
            Some(Limit::Seconds(seconds)) => {
                let mut total = 0_u64;
                let keep = matching
                    .iter()
                    .take_while(|track| {
                        total += track.duration.as_secs();
                        total <= seconds
                    })
                    .count();
                ids.truncate(keep);
            }
            None => {}
        }
        ids
    }
}

/// A rule group prepared once to test many tracks, for crate-internal filters.
pub(crate) struct Matcher(Prepared);

impl Matcher {
    /// Prepares `group` for repeated testing.
    pub(crate) fn new(group: &Group) -> Self {
        Self(Prepared::group(group))
    }

    /// Whether `track` satisfies the group.
    pub(crate) fn matches(&self, track: &Track, library: &Library, context: &Context<'_>) -> bool {
        self.0.matches(&Subject {
            track,
            library,
            context,
        })
    }
}

/// A track being tested, with what rules need around it.
struct Subject<'a> {
    track: &'a Track,
    library: &'a Library,
    context: &'a Context<'a>,
}

/// A field's value on one track.
enum Fact {
    Texts(Vec<String>),
    Number(Option<f64>),
    Date(Option<i64>),
    Flag(bool),
}

impl Subject<'_> {
    fn texts(values: &[std::sync::Arc<str>], fallback: &str) -> Vec<String> {
        if values.is_empty() {
            vec![fold(fallback)]
        } else {
            values.iter().map(|value| fold(value)).collect()
        }
    }

    fn fact(&self, field: Field) -> Fact {
        let track = self.track;
        match field {
            Field::Title => Fact::Texts(vec![fold(&track.title)]),
            Field::Artist => Fact::Texts(Self::texts(&track.artists, &track.artist)),
            Field::Album => Fact::Texts(vec![fold(&track.album)]),
            Field::AlbumArtist => {
                Fact::Texts(Self::texts(&track.album_artists, &track.album_artist))
            }
            Field::Composer => Fact::Texts(Self::texts(&track.composers, &track.composer)),
            Field::Genre => Fact::Texts(Self::texts(&track.genres, &track.genre)),
            Field::Format => Fact::Texts(vec![track.extension()]),
            Field::Path => Fact::Texts(vec![fold(&track.path.to_string_lossy())]),
            Field::Folder => Fact::Texts(vec![
                track
                    .folder()
                    .map(|folder| fold(&folder.to_string_lossy()))
                    .unwrap_or_default(),
            ]),
            Field::Provider => {
                Fact::Texts(vec![self.library.provider_of(track).map_or_else(
                    || "local".to_owned(),
                    |provider| fold(&provider.name),
                )])
            }
            Field::Comment => Fact::Texts(vec![fold(&track.comment)]),
            Field::Year => Fact::Number(track.year.map(f64::from)),
            Field::Rating => Fact::Number(Some(f64::from(track.rating.unwrap_or(0)))),
            Field::PlayCount => Fact::Number(Some(f64::from(track.play_count))),
            Field::SkipCount => Fact::Number(Some(f64::from(track.skip_count))),
            Field::Duration => Fact::Number(Some(track.duration.as_secs_f64())),
            Field::Bitrate => Fact::Number(track.bitrate.map(f64::from)),
            Field::SampleRate => Fact::Number(track.sample_rate.map(f64::from)),
            Field::BitDepth => Fact::Number(track.bit_depth.map(f64::from)),
            Field::Bpm => Fact::Number(track.bpm.map(f64::from)),
            Field::TrackNumber => Fact::Number(track.track_no.map(f64::from)),
            Field::DiscNumber => Fact::Number(track.disc_no.map(f64::from)),
            Field::LastPlayed => Fact::Date(track.last_played),
            Field::DateAdded => Fact::Date(Some(track.added_at)),
            Field::Favorite => Fact::Flag(track.favorite),
            Field::OfflineCached => Fact::Flag(
                self.context
                    .offline
                    .is_some_and(|cached| cached.contains(&track.id)),
            ),
            Field::HasLyrics => Fact::Flag(track.has_lyrics),
            Field::Compilation => Fact::Flag(track.compilation),
        }
    }
}

/// Rules with their text operands folded once, ready to test many tracks.
enum Prepared {
    Rule {
        field: Field,
        op: Operator,
        text: String,
    },
    Group {
        matching: Match,
        conditions: Vec<Self>,
    },
}

impl Prepared {
    fn group(group: &Group) -> Self {
        Self::Group {
            matching: group.matching,
            conditions: group
                .conditions
                .iter()
                .map(|condition| match condition {
                    Condition::Rule(rule) => Self::Rule {
                        field: rule.field,
                        text: match &rule.op {
                            Operator::Is(value) | Operator::IsNot(value) => fold(&value.text()),
                            Operator::Contains(text)
                            | Operator::NotContains(text)
                            | Operator::StartsWith(text)
                            | Operator::EndsWith(text) => fold(text),
                            _ => String::new(),
                        },
                        op: rule.op.clone(),
                    },
                    Condition::Group(inner) => Self::group(inner),
                })
                .collect(),
        }
    }

    fn matches(&self, subject: &Subject<'_>) -> bool {
        match self {
            Self::Group {
                matching: Match::All,
                conditions,
            } => conditions
                .iter()
                .all(|condition| condition.matches(subject)),
            Self::Group {
                matching: Match::Any,
                conditions,
            } => conditions
                .iter()
                .any(|condition| condition.matches(subject)),
            Self::Rule { field, op, text } => {
                op.accepts(field.kind())
                    && test(&subject.fact(*field), op, text, subject.context.now)
            }
        }
    }
}

/// Applies `op` to `fact`; `text` is the operator's folded text operand.
fn test(fact: &Fact, op: &Operator, text: &str, now: i64) -> bool {
    match (fact, op) {
        (Fact::Texts(values), Operator::Is(_)) => values.iter().any(|value| value == text),
        (Fact::Texts(values), Operator::IsNot(_)) => values.iter().all(|value| value != text),
        (Fact::Texts(values), Operator::Contains(_)) => {
            values.iter().any(|value| value.contains(text))
        }
        (Fact::Texts(values), Operator::NotContains(_)) => {
            values.iter().all(|value| !value.contains(text))
        }
        (Fact::Texts(values), Operator::StartsWith(_)) => {
            values.iter().any(|value| value.starts_with(text))
        }
        (Fact::Texts(values), Operator::EndsWith(_)) => {
            values.iter().any(|value| value.ends_with(text))
        }
        (Fact::Number(number), _) => compare(*number, op),
        (Fact::Date(date), Operator::InLast(days)) => {
            date.is_some_and(|date| date >= now - i64::from(*days) * DAY)
        }
        (Fact::Date(date), Operator::NotInLast(days)) => {
            date.is_none_or(|date| date < now - i64::from(*days) * DAY)
        }
        // Timestamps are far below 2^53, so the conversion is exact.
        (Fact::Date(date), _) => compare(date.map(|date| date as f64), op),
        (Fact::Flag(flag), Operator::IsTrue) => *flag,
        (Fact::Flag(flag), Operator::IsFalse) => !*flag,
        _ => false,
    }
}

/// Numeric comparisons; a missing value only satisfies `IsNot`.
fn compare(number: Option<f64>, op: &Operator) -> bool {
    let Some(number) = number else {
        return matches!(op, Operator::IsNot(_));
    };
    match op {
        Operator::Is(value) => value
            .number()
            .is_some_and(|value| (number - value).abs() < 1e-9),
        Operator::IsNot(value) => value
            .number()
            .is_none_or(|value| (number - value).abs() >= 1e-9),
        Operator::Greater(value) => number > *value,
        Operator::Less(value) => number < *value,
        Operator::Between(low, high) => (low.min(*high)..=high.max(*low)).contains(&number),
        _ => false,
    }
}

/// A comparable value of one field, for sorting.
#[derive(PartialEq, PartialOrd)]
enum Key {
    Text(String),
    Number(f64),
}

fn sort_key(subject: &Subject<'_>, field: Field) -> Option<Key> {
    match subject.fact(field) {
        Fact::Texts(values) => values
            .into_iter()
            .next()
            .filter(|value| !value.is_empty())
            .map(Key::Text),
        Fact::Number(number) => number.map(Key::Number),
        Fact::Date(date) => date.map(|date| Key::Number(date as f64)),
        Fact::Flag(flag) => Some(Key::Number(f64::from(u8::from(flag)))),
    }
}

/// Stable sort by `field`, missing values last, ties in album order.
fn sort_by(
    tracks: &mut [&Track],
    field: Field,
    descending: bool,
    library: &Library,
    context: &Context<'_>,
) {
    let mut keyed: Vec<(Option<Key>, &Track)> = tracks
        .iter()
        .map(|&track| {
            (
                sort_key(
                    &Subject {
                        track,
                        library,
                        context,
                    },
                    field,
                ),
                track,
            )
        })
        .collect();
    keyed.sort_by(|(left, left_track), (right, right_track)| {
        let order = match (left, right) {
            (Some(left), Some(right)) => {
                let order = left.partial_cmp(right).unwrap_or(Ordering::Equal);
                if descending { order.reverse() } else { order }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        order.then_with(|| album_order(left_track, right_track))
    });
    for (slot, (_, track)) in tracks.iter_mut().zip(keyed) {
        *slot = track;
    }
}

/// The natural order of tracks: album artist, album, disc, track, title.
pub(crate) fn album_order(left: &Track, right: &Track) -> Ordering {
    left.album_artist
        .cmp(&right.album_artist)
        .then_with(|| left.album.cmp(&right.album))
        .then_with(|| left.disc_no.cmp(&right.disc_no))
        .then_with(|| left.track_no.cmp(&right.track_no))
        .then_with(|| left.title.cmp(&right.title))
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc, time::Duration};

    use super::*;

    const NOW: i64 = 1_000 * DAY;

    fn track(id: i64, title: &str, artists: &[&str], genre: &str) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(format!("/music/{genre}/{title}.flac")),
            title: title.into(),
            artist: artists.join("; ").into(),
            artists: artists.iter().map(|&artist| Arc::from(artist)).collect(),
            album: format!("{title} album").into(),
            album_artist: artists[0].into(),
            genre: genre.into(),
            genres: vec![Arc::from(genre)].into(),
            duration: Duration::from_secs(200),
            added_at: NOW - 10 * DAY,
            ..Track::default()
        }
    }

    fn library() -> Library {
        let mut tracks = vec![
            track(1, "Alpha", &["Beyoncé"], "Pop"),
            track(2, "Bravo", &["Metallica"], "Metal"),
            track(3, "Charlie", &["Daft Punk", "Pharrell"], "Electronic"),
            track(4, "Delta", &["Metallica"], "Rock"),
        ];
        tracks[0].rating = Some(9);
        tracks[0].favorite = true;
        tracks[0].play_count = 12;
        tracks[0].last_played = Some(NOW - DAY);
        tracks[1].rating = Some(6);
        tracks[1].play_count = 3;
        tracks[1].last_played = Some(NOW - 60 * DAY);
        tracks[1].year = Some(1986);
        tracks[2].play_count = 7;
        tracks[2].year = Some(2013);
        tracks[2].duration = Duration::from_secs(400);
        tracks[3].year = Some(1991);
        Library::new(tracks)
    }

    fn run(playlist: &SmartPlaylist, offline: Option<&HashSet<TrackId>>) -> Vec<i64> {
        let context = Context {
            now: NOW,
            offline,
            seed: 5,
        };
        playlist
            .evaluate(&library(), &context)
            .into_iter()
            .map(|id| id.0)
            .collect()
    }

    fn sorted(rules: Group) -> SmartPlaylist {
        SmartPlaylist {
            rules,
            sort: Some(Sort::Ascending(Field::Title)),
            limit: None,
        }
    }

    fn rule(field: Field, op: Operator) -> Condition {
        Rule::new(field, op).into()
    }

    #[test]
    fn text_rules_ignore_case_and_accents() {
        let any = |op| run(&sorted(Group::all(vec![rule(Field::Artist, op)])), None);
        assert_eq!(any(Operator::Is("beyonce".into())), [1]);
        assert_eq!(any(Operator::Contains("PUNK".into())), [3]);
        assert_eq!(any(Operator::StartsWith("phar".into())), [3]);
        assert_eq!(any(Operator::EndsWith("ica".into())), [2, 4]);
        assert_eq!(any(Operator::NotContains("metal".into())), [1, 3]);
        assert_eq!(any(Operator::IsNot("Pharrell".into())), [1, 2, 4]);
    }

    #[test]
    fn number_and_date_rules() {
        let one = |field, op| run(&sorted(Group::all(vec![rule(field, op)])), None);
        assert_eq!(one(Field::Rating, Operator::Greater(7.0)), [1]);
        assert_eq!(one(Field::Rating, Operator::Less(1.0)), [3, 4]);
        assert_eq!(one(Field::Year, Operator::Between(1990.0, 2020.0)), [3, 4]);
        assert_eq!(
            one(Field::Year, Operator::Is(Value::Text("1986".into()))),
            [2]
        );
        assert_eq!(one(Field::LastPlayed, Operator::InLast(7)), [1]);
        assert_eq!(one(Field::LastPlayed, Operator::NotInLast(30)), [2, 3, 4]);
        assert_eq!(one(Field::DateAdded, Operator::InLast(30)), [1, 2, 3, 4]);
        assert_eq!(one(Field::Duration, Operator::Greater(300.0)), [3]);
        assert_eq!(
            one(Field::Format, Operator::Is("flac".into())),
            [1, 2, 3, 4]
        );
        assert_eq!(one(Field::Folder, Operator::EndsWith("/rock".into())), [4]);
        assert_eq!(
            one(Field::Provider, Operator::Is("local".into())),
            [1, 2, 3, 4]
        );
    }

    #[test]
    fn flags_and_offline() {
        let cached: HashSet<TrackId> = [TrackId(2)].into();
        let one = |field, op| run(&sorted(Group::all(vec![rule(field, op)])), Some(&cached));
        assert_eq!(one(Field::Favorite, Operator::IsTrue), [1]);
        assert_eq!(one(Field::Favorite, Operator::IsFalse), [2, 3, 4]);
        assert_eq!(one(Field::OfflineCached, Operator::IsTrue), [2]);
    }

    #[test]
    fn nested_groups() {
        let rules = Group::any(vec![
            rule(Field::Genre, Operator::Is("pop".into())),
            Group::all(vec![
                rule(Field::Artist, Operator::Is("metallica".into())),
                rule(Field::Year, Operator::Greater(1990.0)),
            ])
            .into(),
        ]);
        assert_eq!(run(&sorted(rules), None), [1, 4]);
        assert_eq!(
            run(&sorted(Group::any(Vec::new())), None),
            Vec::<i64>::new()
        );
        assert_eq!(run(&sorted(Group::all(Vec::new())), None), [1, 2, 3, 4]);
    }

    #[test]
    fn sorting_and_limits() {
        let mut playlist = SmartPlaylist {
            rules: Group::default(),
            sort: Some(Sort::Descending(Field::PlayCount)),
            limit: None,
        };
        assert_eq!(run(&playlist, None), [1, 3, 2, 4]);
        playlist.sort = Some(Sort::Ascending(Field::Year));
        assert_eq!(
            run(&playlist, None),
            [2, 4, 3, 1],
            "missing years sort last"
        );
        playlist.limit = Some(Limit::Tracks(2));
        assert_eq!(run(&playlist, None), [2, 4]);
        playlist.sort = Some(Sort::Descending(Field::Duration));
        playlist.limit = Some(Limit::Seconds(700));
        assert_eq!(
            run(&playlist, None),
            [3, 1],
            "400 + 200 fits, a third 200 does not"
        );
        playlist.sort = Some(Sort::Random);
        playlist.limit = None;
        let first = run(&playlist, None);
        assert_eq!(first, run(&playlist, None), "the seed fixes the shuffle");
        let mut all = first;
        all.sort_unstable();
        assert_eq!(all, [1, 2, 3, 4]);
    }

    #[test]
    fn json_round_trip_and_validation() {
        let playlist = SmartPlaylist {
            rules: Group::all(vec![
                rule(Field::Genre, Operator::Contains("rock".into())),
                Group::any(vec![
                    rule(Field::Rating, Operator::Between(6.0, 10.0)),
                    rule(Field::Favorite, Operator::IsTrue),
                ])
                .into(),
            ]),
            sort: Some(Sort::Random),
            limit: Some(Limit::Seconds(3600)),
        };
        let json = playlist.to_json();
        assert_eq!(SmartPlaylist::from_json(&json).unwrap(), playlist);

        let parsed = SmartPlaylist::from_json(
            r#"{"rules":{"match":"any","conditions":[{"field":"year","op":{"greater":2000}}]}}"#,
        )
        .unwrap();
        assert_eq!(parsed.rules.matching, Match::Any);
        assert_eq!(parsed.sort, None);

        let invalid = r#"{"rules":{"match":"all","conditions":[{"field":"favorite","op":{"contains":"x"}}]}}"#;
        assert!(matches!(
            SmartPlaylist::from_json(invalid),
            Err(SmartError::Incompatible {
                field: Field::Favorite,
                op: "contains"
            })
        ));
        assert!(matches!(
            SmartPlaylist::from_json("{"),
            Err(SmartError::Json(_))
        ));
    }

    #[test]
    fn incompatible_rules_never_match() {
        let playlist = sorted(Group::all(vec![rule(Field::Title, Operator::IsTrue)]));
        assert!(run(&playlist, None).is_empty());
    }
}
