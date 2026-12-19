//! Matching similar tracks from online services against the local library.
//!
//! Last.fm and ListenBrainz describe similar tracks by artist and title. [`resolve`] maps such
//! pairs onto local track ids through a lookup the caller provides, and [`Index`] is a ready
//! made lookup over (id, artist, title) triples. Both compare names with [`normalize`], so
//! "The Beatles" matches "Beatles", "Björk" matches "Bjork" and "Song (Remastered 2009)"
//! matches "Song".

// Rust guideline compliant 2026-10-09

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// A track suggested by an online service.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub artist: String,
    pub title: String,
    /// Similarity between 0 and 1, or any other descending score.
    pub score: f64,
}

impl From<crate::lastfm::SimilarTrack> for Candidate {
    fn from(track: crate::lastfm::SimilarTrack) -> Self {
        Self {
            artist: track.artist,
            title: track.title,
            score: track.score,
        }
    }
}

impl From<crate::listenbrainz::SimilarRecording> for Candidate {
    fn from(recording: crate::listenbrainz::SimilarRecording) -> Self {
        Self {
            artist: recording.artist,
            title: recording.title,
            score: recording.score,
        }
    }
}

/// Folds a Latin letter with a diacritic to its base letter.
fn fold(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => 'g',
        'ĥ' | 'ħ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => 'i',
        'ĵ' => 'j',
        'ķ' => 'k',
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => 'o',
        'ŕ' | 'ŗ' | 'ř' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' => 's',
        'ţ' | 'ť' | 'ŧ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        other => other,
    }
}

/// Words after which a bracketed or dashed suffix only qualifies the version of a title.
const VERSION_WORDS: [&str; 12] = [
    "remaster",
    "remastered",
    "live",
    "mono",
    "stereo",
    "version",
    "edit",
    "deluxe",
    "bonus",
    "explicit",
    "single",
    "demo",
];

/// Removes "(Remastered 2009)", "[Live]", " - Radio Edit" and featured artists from a title.
fn strip_qualifiers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth = 0_u32;
    let mut bracket = String::new();
    for c in text.chars() {
        match c {
            '(' | '[' => {
                depth += 1;
                if depth == 1 {
                    bracket.clear();
                }
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let lower = bracket.to_lowercase();
                    let qualifier = lower.starts_with("feat")
                        || lower.starts_with("ft.")
                        || lower.starts_with("with ")
                        || lower
                            .split(|c: char| !c.is_alphanumeric())
                            .any(|w| VERSION_WORDS.contains(&w));
                    if !qualifier {
                        out.push(' ');
                        out.push_str(&bracket);
                    }
                }
            }
            _ if depth > 0 => bracket.push(c),
            _ => out.push(c),
        }
    }
    if let Some((head, tail)) = out.split_once(" - ") {
        let lower = tail.to_lowercase();
        if lower
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| VERSION_WORDS.contains(&w))
        {
            out = head.to_owned();
        }
    }
    let lower = out.to_lowercase();
    for marker in [" feat. ", " feat ", " ft. ", " featuring "] {
        if let Some(index) = lower.find(marker) {
            out.truncate(index);
            break;
        }
    }
    out
}

/// Reduces an artist name or title to a comparison key.
///
/// The key is lowercase, without diacritics on Latin letters, punctuation, version
/// qualifiers ("Remastered", "Live", "Radio Edit"), featured artists or a leading "the";
/// "&" and "and" compare equal and whitespace is collapsed. Non-Latin scripts are kept
/// as they are.
#[must_use]
pub fn normalize(text: &str) -> String {
    let stripped = strip_qualifiers(text);
    let mut folded = String::with_capacity(stripped.len());
    for c in stripped.chars().flat_map(char::to_lowercase) {
        match c {
            'æ' => folded.push_str("ae"),
            'œ' => folded.push_str("oe"),
            'ß' => folded.push_str("ss"),
            '&' | '+' => folded.push_str(" and "),
            c if c.is_alphanumeric() => folded.push(fold(c)),
            _ => folded.push(' '),
        }
    }
    let words: Vec<&str> = folded.split_whitespace().collect();
    let words = match words.as_slice() {
        ["the", rest @ ..] if !rest.is_empty() => rest,
        all => all,
    };
    let key = words.join(" ");
    // A title made only of punctuation or qualifiers would otherwise match everything empty.
    if key.is_empty() {
        text.trim().to_lowercase()
    } else {
        key
    }
}

/// Maps candidates to local ids through `lookup`, in candidate order, without duplicates.
///
/// `lookup` receives the candidate's artist and title as given by the service and returns
/// the matching local id, if any; it can use [`normalize`] or an [`Index`]. At most
/// `limit` ids are returned. Candidates are tried best score first.
pub fn resolve<Id, F>(candidates: &[Candidate], limit: usize, mut lookup: F) -> Vec<Id>
where
    Id: Clone + Eq + Hash,
    F: FnMut(&str, &str) -> Option<Id>,
{
    let mut ordered: Vec<&Candidate> = candidates.iter().collect();
    ordered.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for candidate in ordered {
        if ids.len() >= limit {
            break;
        }
        if let Some(id) = lookup(&candidate.artist, &candidate.title)
            && seen.insert(id.clone())
        {
            ids.push(id);
        }
    }
    ids
}

/// A lookup table from normalized (artist, title) to local track ids.
#[derive(Clone, Debug)]
pub struct Index<Id> {
    tracks: HashMap<(String, String), Id>,
    titles: HashMap<String, Vec<(String, Id)>>,
}

impl<Id: Clone> Index<Id> {
    /// Builds an index from (id, artist, title) triples; the first id wins on duplicates.
    pub fn new<'a>(tracks: impl IntoIterator<Item = (Id, &'a str, &'a str)>) -> Self {
        let mut index = Self {
            tracks: HashMap::new(),
            titles: HashMap::new(),
        };
        for (id, artist, title) in tracks {
            let artist = normalize(artist);
            let title = normalize(title);
            index
                .titles
                .entry(title.clone())
                .or_default()
                .push((artist.clone(), id.clone()));
            index.tracks.entry((artist, title)).or_insert(id);
        }
        index
    }

    /// Returns the id of the local track matching `artist` and `title`.
    ///
    /// An exact match of the normalized names wins. Otherwise a track with the same title
    /// whose artist contains or is contained in the wanted artist is accepted, which covers
    /// collaborations credited as "A & B" on one side and "A" on the other.
    #[must_use]
    pub fn lookup(&self, artist: &str, title: &str) -> Option<Id> {
        let artist = normalize(artist);
        let title = normalize(title);
        if let Some(id) = self.tracks.get(&(artist.clone(), title.clone())) {
            return Some(id.clone());
        }
        self.titles.get(&title)?.iter().find_map(|(local, id)| {
            let related = !local.is_empty()
                && !artist.is_empty()
                && (contains_words(local, &artist) || contains_words(&artist, local));
            related.then(|| id.clone())
        })
    }

    /// Returns the number of indexed tracks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Returns true when no track is indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

/// Returns true when `needle` appears in `haystack` on word boundaries.
fn contains_words(haystack: &str, needle: &str) -> bool {
    format!(" {haystack} ").contains(&format!(" {needle} "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization() {
        assert_eq!(normalize("The Beatles"), "beatles");
        assert_eq!(normalize("Björk"), "bjork");
        assert_eq!(
            normalize("Simon & Garfunkel"),
            normalize("Simon and Garfunkel")
        );
        assert_eq!(normalize("Hey Jude (Remastered 2015)"), "hey jude");
        assert_eq!(normalize("Song - Radio Edit"), "song");
        assert_eq!(normalize("Song [Live]"), "song");
        assert_eq!(normalize("Track (feat. Someone)"), "track");
        assert_eq!(normalize("Track feat. Someone"), "track");
        assert_eq!(normalize("Part (II)"), "part ii");
        assert_eq!(normalize("Mr. Brightside!"), "mr brightside");
        assert_eq!(normalize("The The"), "the");
        assert_eq!(normalize("坂本龍一"), "坂本龍一");
        assert_eq!(normalize("..."), "...");
    }

    #[test]
    fn resolves_with_index() {
        let library = [
            (1_u32, "The Beatles", "Hey Jude"),
            (2, "Simon & Garfunkel", "The Boxer"),
            (3, "Daft Punk", "Get Lucky"),
        ];
        let index = Index::new(library.iter().copied());
        assert_eq!(index.len(), 3);
        let candidates = vec![
            Candidate {
                artist: "Beatles".into(),
                title: "Hey Jude - Remastered 2015".into(),
                score: 0.5,
            },
            Candidate {
                artist: "Unknown".into(),
                title: "Nope".into(),
                score: 0.9,
            },
            Candidate {
                artist: "Simon and Garfunkel".into(),
                title: "The Boxer".into(),
                score: 0.7,
            },
            Candidate {
                artist: "Daft Punk feat. Pharrell Williams".into(),
                title: "Get Lucky".into(),
                score: 0.6,
            },
            Candidate {
                artist: "The Beatles".into(),
                title: "Hey Jude".into(),
                score: 0.1,
            },
        ];
        let ids = resolve(&candidates, 10, |artist, title| index.lookup(artist, title));
        assert_eq!(ids, vec![2, 3, 1]);
        assert_eq!(resolve(&candidates, 1, |a, t| index.lookup(a, t)), vec![2]);
    }

    #[test]
    fn related_artist_fallback() {
        let index = Index::new([(7_u8, "Queen & David Bowie", "Under Pressure")]);
        assert_eq!(index.lookup("Queen", "Under Pressure"), Some(7));
        assert_eq!(index.lookup("Queens", "Under Pressure"), None);
    }
}
