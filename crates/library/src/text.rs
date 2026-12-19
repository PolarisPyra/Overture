//! Text folding shared by search, smart playlists and browsing.

// Rust guideline compliant 2026-10-09

use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Folds `text` for loose comparison: decomposes it, drops diacritics and lowercases it.
///
/// "Beyoncé" and "BEYONCE" fold to the same string.
pub(crate) fn fold(text: &str) -> String {
    text.nfd()
        .filter(|&character| !is_combining_mark(character))
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::fold;

    #[test]
    fn drops_case_and_diacritics() {
        assert_eq!(fold("Beyoncé"), "beyonce");
        assert_eq!(fold("ÅNGSTRÖM"), "angstrom");
        assert_eq!(fold("Sigur Rós"), "sigur ros");
    }
}
