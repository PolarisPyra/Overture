//! Where the services keep their files, and which servers they talk to.

// Rust guideline compliant 2026-10-09

use std::path::{Path, PathBuf};

/// Files and folders used by the services.
///
/// [`Paths::system`] gives the standard locations; tests and portable setups use
/// [`Paths::under`] to keep everything below one folder. The offline cache folder comes
/// from the configuration (`OfflineSettings::cache_dir`), not from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Settings file written when providers or accounts change; `None` keeps changes in memory.
    pub config_file: Option<PathBuf>,
    /// The library database file, the target of a restored backup.
    pub database_file: Option<PathBuf>,
    /// Saved profiles, included in backups.
    pub profiles_dir: Option<PathBuf>,
    /// Service state: sync bookkeeping, the tag cache and the scrobble queue.
    pub state_dir: PathBuf,
    /// Downloaded artist pictures.
    pub artist_images_dir: PathBuf,
    /// Lyrics fetched from providers and online services.
    pub lyrics_cache_dir: PathBuf,
    /// Other caches: radio favicons and online metadata responses.
    pub cache_dir: PathBuf,
}

impl Paths {
    /// The standard locations of the current user.
    #[must_use]
    pub fn system() -> Self {
        let database = overture_system::database_file();
        let state_dir = database
            .parent()
            .map_or_else(|| overture_system::cache_dir().join("services"), |dir| dir.join("services"));
        Self {
            config_file: Some(overture_system::config_file()),
            database_file: Some(database),
            profiles_dir: Some(overture_system::profiles_dir()),
            state_dir,
            artist_images_dir: overture_system::artist_images_dir(),
            lyrics_cache_dir: overture_system::lyrics_cache_dir(),
            cache_dir: overture_system::cache_dir(),
        }
    }

    /// Everything below `root`, for tests and portable installs.
    #[must_use]
    pub fn under(root: &Path) -> Self {
        Self {
            config_file: Some(root.join("config.json")),
            database_file: Some(root.join("library.db")),
            profiles_dir: Some(root.join("profiles")),
            state_dir: root.join("state"),
            artist_images_dir: root.join("artists"),
            lyrics_cache_dir: root.join("lyrics"),
            cache_dir: root.join("cache"),
        }
    }
}

/// Base URLs of the online services, overridable for self-hosted mirrors and tests.
///
/// `None` uses the public service.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Endpoints {
    /// LRCLIB server, such as `https://lrclib.net`.
    pub lrclib: Option<String>,
    /// A Radio Browser server, such as `https://de1.api.radio-browser.info`.
    pub radio_browser: Option<String>,
    /// Last.fm API and authorization page URLs.
    pub lastfm: Option<(String, String)>,
    /// ListenBrainz Labs API URL; the main API URL comes from the scrobbling settings.
    pub listenbrainz_labs: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn under_keeps_everything_below_root() {
        let root = Path::new("/tmp/overture-test");
        let paths = Paths::under(root);
        for dir in [
            &paths.state_dir,
            &paths.artist_images_dir,
            &paths.lyrics_cache_dir,
            &paths.cache_dir,
        ] {
            assert!(dir.starts_with(root));
        }
        assert!(paths.config_file.unwrap().starts_with(root));
    }
}
