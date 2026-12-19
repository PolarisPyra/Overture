//! Splitting multi-value tag text such as `Artist A; Artist B` into separate names.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

/// How tag values are split into several artists, composers or genres.
///
/// Comes from the user's settings. Separators are matched case-insensitively
/// and in the order given; a value listed in `exceptions` (such as `AC/DC`)
/// is never split, even when it contains a separator.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Separators {
    /// Separators between artist, album artist, composer and performer names.
    pub artists: Vec<String>,
    /// Separators between genres.
    pub genres: Vec<String>,
    /// Names kept whole although they contain a separator.
    pub exceptions: Vec<String>,
}

impl Default for Separators {
    /// Conservative defaults: `&`, `,` and `and` are left out because band names use them.
    fn default() -> Self {
        Self {
            artists: [";", " / ", " feat. ", " feat ", " ft. ", " featuring "]
                .map(String::from)
                .to_vec(),
            genres: [";", "/", ","].map(String::from).to_vec(),
            exceptions: ["AC/DC"].map(String::from).to_vec(),
        }
    }
}

impl Separators {
    /// Separators that split nothing but NUL, the ID3v2.4 multi-value delimiter.
    #[must_use]
    pub fn none() -> Self {
        Self {
            artists: Vec::new(),
            genres: Vec::new(),
            exceptions: Vec::new(),
        }
    }

    /// Splits each artist-like value and returns the distinct names, in order.
    #[must_use]
    pub fn split_artists<'a>(&self, values: impl IntoIterator<Item = &'a str>) -> Vec<Arc<str>> {
        split_all(values, &self.artists, &self.exceptions)
    }

    /// Splits each genre value and returns the distinct genres, in order.
    #[must_use]
    pub fn split_genres<'a>(&self, values: impl IntoIterator<Item = &'a str>) -> Vec<Arc<str>> {
        split_all(values, &self.genres, &self.exceptions)
    }
}

/// Splits every value on `separators`, keeping `exceptions` whole, without duplicates.
fn split_all<'a>(
    values: impl IntoIterator<Item = &'a str>,
    separators: &[String],
    exceptions: &[String],
) -> Vec<Arc<str>> {
    let mut out: Vec<Arc<str>> = Vec::new();
    for value in values {
        for part in split_one(value, separators, exceptions) {
            if !out.iter().any(|seen| seen.eq_ignore_ascii_case(&part)) {
                out.push(Arc::from(part));
            }
        }
    }
    out
}

/// Splits `value` on NUL and the `separators`, protecting the `exceptions`.
fn split_one(value: &str, separators: &[String], exceptions: &[String]) -> Vec<String> {
    let lower = value.to_lowercase();
    // Byte ranges covered by an exception; separators inside them are ignored.
    let mut protected: Vec<(usize, usize)> = Vec::new();
    for exception in exceptions.iter().filter(|exception| !exception.is_empty()) {
        let needle = exception.to_lowercase();
        let mut from = 0;
        while let Some(found) = lower.get(from..).and_then(|rest| rest.find(&needle)) {
            let start = from + found;
            protected.push((start, start + needle.len()));
            from = start + needle.len();
        }
    }
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    let lowered: Vec<String> = separators
        .iter()
        .filter(|separator| !separator.is_empty())
        .map(|separator| separator.to_lowercase())
        .chain(std::iter::once("\0".to_owned()))
        .collect();
    let mut index = 0;
    // Lowercasing can change byte lengths for some scripts; only split when it did not.
    let aligned = lower.len() == value.len();
    while index < lower.len() {
        let hit = lowered.iter().find(|separator| {
            lower[index..].starts_with(separator.as_str())
                && (separator.as_str() == "\0" || aligned)
                && !protected
                    .iter()
                    .any(|&(start, end)| index < end && index + separator.len() > start)
        });
        if let Some(separator) = hit {
            cuts.push((index, index + separator.len()));
            index += separator.len();
        } else {
            index += lower[index..].chars().next().map_or(1, char::len_utf8);
        }
    }
    let mut parts = Vec::with_capacity(cuts.len() + 1);
    let mut start = 0;
    for (cut_start, cut_end) in cuts {
        parts.push(&value[start..cut_start]);
        start = cut_end;
    }
    parts.push(&value[start..]);
    parts
        .into_iter()
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[Arc<str>]) -> Vec<&str> {
        values.iter().map(|value| &**value).collect()
    }

    #[test]
    fn splits_on_configured_separators() {
        let separators = Separators::default();
        let split = separators.split_artists(["Daft Punk feat. Pharrell Williams; Nile Rodgers"]);
        assert_eq!(
            names(&split),
            ["Daft Punk", "Pharrell Williams", "Nile Rodgers"]
        );
    }

    #[test]
    fn separators_match_case_insensitively() {
        let separators = Separators::default();
        let split = separators.split_artists(["A FEAT. B"]);
        assert_eq!(names(&split), ["A", "B"]);
    }

    #[test]
    fn exceptions_stay_whole() {
        let separators = Separators {
            artists: vec!["/".to_owned()],
            genres: Vec::new(),
            exceptions: vec!["AC/DC".to_owned()],
        };
        let split = separators.split_artists(["AC/DC/Motörhead"]);
        assert_eq!(names(&split), ["AC/DC", "Motörhead"]);
    }

    #[test]
    fn nul_always_splits_and_duplicates_go() {
        let separators = Separators::none();
        let split = separators.split_artists(["A\0B", "b", "C"]);
        assert_eq!(names(&split), ["A", "B", "C"]);
    }

    #[test]
    fn caller_supplied_ampersand_splits() {
        let separators = Separators {
            artists: vec![" & ".to_owned(), ", ".to_owned()],
            genres: vec![",".to_owned()],
            exceptions: vec!["Simon & Garfunkel".to_owned()],
        };
        let split = separators.split_artists(["Simon & Garfunkel, Tom & Jerry"]);
        assert_eq!(names(&split), ["Simon & Garfunkel", "Tom", "Jerry"]);
        let genres = separators.split_genres(["Rock,Pop, ,"]);
        assert_eq!(names(&genres), ["Rock", "Pop"]);
    }
}
