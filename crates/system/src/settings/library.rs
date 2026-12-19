//! How tags are read into the library and how it sorts and filters.

// Rust guideline compliant 2026-10-09

use serde::{Deserialize, Serialize};

/// Whether albums with the same title but different album artists merge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlbumGrouping {
    /// Same title in the same folder is one album.
    Merge,
    /// Album artist is part of the album identity, the default.
    #[default]
    Split,
}

/// How ratings are entered and shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RatingScale {
    /// Whole stars from 1 to 5, the default.
    #[default]
    FiveStars,
    /// Half stars from 0.5 to 5.
    HalfStars,
    /// A single like/favorite toggle.
    Like,
}

impl RatingScale {
    /// Rounds a rating on the 0..=10 internal scale to this scale's steps.
    ///
    /// The internal scale counts half stars; [`RatingScale::Like`] maps any
    /// rating to 0 or 10.
    #[must_use]
    pub fn quantize(self, rating: u8) -> u8 {
        let rating = rating.min(10);
        match self {
            Self::FiveStars => rating.div_ceil(2) * 2,
            Self::HalfStars => rating,
            Self::Like => {
                if rating > 0 {
                    10
                } else {
                    0
                }
            }
        }
    }
}

/// Library tag parsing, grouping, sorting and filtering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySettings {
    /// Strings that split a single tag value into several (artists, genres).
    pub tag_separators: Vec<String>,
    /// Whether same-titled albums merge.
    pub album_grouping: AlbumGrouping,
    /// Whether leading articles are ignored when sorting.
    pub ignore_articles: bool,
    /// Articles ignored when sorting, matched case-insensitively as whole words.
    pub articles: Vec<String>,
    /// Whether compilation albums appear in album lists.
    pub show_compilations: bool,
    /// Tracks shorter than this many seconds are hidden; zero shows all.
    pub hide_shorter_than_secs: u32,
    /// How ratings are entered and shown.
    pub rating_scale: RatingScale,
}

impl Default for LibrarySettings {
    fn default() -> Self {
        Self {
            tag_separators: vec![";".to_owned(), "/".to_owned(), "\0".to_owned()],
            album_grouping: AlbumGrouping::Split,
            ignore_articles: true,
            articles: vec!["The".to_owned(), "A".to_owned(), "An".to_owned()],
            show_compilations: true,
            hide_shorter_than_secs: 0,
            rating_scale: RatingScale::FiveStars,
        }
    }
}

impl LibrarySettings {
    /// Splits a tag value at every configured separator, trimming the parts.
    ///
    /// Empty parts are dropped and duplicates keep their first occurrence.
    #[must_use]
    pub fn split_tag(&self, value: &str) -> Vec<String> {
        let mut parts = vec![value.to_owned()];
        for separator in self.tag_separators.iter().filter(|s| !s.is_empty()) {
            parts = parts
                .iter()
                .flat_map(|part| part.split(separator.as_str()))
                .map(str::to_owned)
                .collect();
        }
        let mut unique: Vec<String> = Vec::new();
        for part in parts {
            let part = part.trim();
            if !part.is_empty() && !unique.iter().any(|seen| seen == part) {
                unique.push(part.to_owned());
            }
        }
        unique
    }

    /// The key `name` sorts by: lowercased, without a leading article.
    ///
    /// "The Beatles" sorts as "beatles" when articles are ignored. A name that
    /// is only an article keeps it.
    #[must_use]
    pub fn sort_key(&self, name: &str) -> String {
        let trimmed = name.trim();
        if self.ignore_articles {
            for article in &self.articles {
                let Some(head) = trimmed.get(..article.len()) else {
                    continue;
                };
                let rest = &trimmed[article.len()..];
                if head.eq_ignore_ascii_case(article) && rest.starts_with(char::is_whitespace) {
                    let rest = rest.trim_start();
                    if !rest.is_empty() {
                        return rest.to_lowercase();
                    }
                }
            }
        }
        trimmed.to_lowercase()
    }

    /// Whether a track of `length_secs` is hidden by the minimum length filter.
    #[must_use]
    pub fn hides(&self, length_secs: u64) -> bool {
        length_secs < u64::from(self.hide_shorter_than_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_tag_on_every_separator() {
        let library = LibrarySettings::default();
        assert_eq!(
            library.split_tag("Rock; Pop / Jazz\0Rock;"),
            vec!["Rock", "Pop", "Jazz"]
        );
        assert_eq!(library.split_tag("AC/DC"), vec!["AC", "DC"]);
        let none = LibrarySettings {
            tag_separators: Vec::new(),
            ..LibrarySettings::default()
        };
        assert_eq!(none.split_tag(" AC/DC "), vec!["AC/DC"]);
    }

    #[test]
    fn sort_key_drops_leading_articles() {
        let library = LibrarySettings::default();
        assert_eq!(library.sort_key("The Beatles"), "beatles");
        assert_eq!(
            library.sort_key("a Tribe Called Quest"),
            "tribe called quest"
        );
        assert_eq!(library.sort_key("Theory"), "theory");
        assert_eq!(library.sort_key("The"), "the");
        assert_eq!(library.sort_key("Été"), "été");
        let keep = LibrarySettings {
            ignore_articles: false,
            ..LibrarySettings::default()
        };
        assert_eq!(keep.sort_key("The Beatles"), "the beatles");
    }

    #[test]
    fn rating_quantization() {
        assert_eq!(RatingScale::FiveStars.quantize(7), 8);
        assert_eq!(RatingScale::HalfStars.quantize(7), 7);
        assert_eq!(RatingScale::Like.quantize(1), 10);
        assert_eq!(RatingScale::Like.quantize(0), 0);
        assert_eq!(RatingScale::FiveStars.quantize(200), 10);
    }

    #[test]
    fn short_track_filter() {
        let library = LibrarySettings {
            hide_shorter_than_secs: 30,
            ..LibrarySettings::default()
        };
        assert!(library.hides(29));
        assert!(!library.hides(30));
        assert!(!LibrarySettings::default().hides(0));
    }
}
