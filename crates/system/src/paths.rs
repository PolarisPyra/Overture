//! Locations of Overture's files, following each platform's conventions.
//!
//! Settings and secrets live under the config folder (`~/.config/overture` on
//! Linux), the library database and profiles under the data folder, and
//! everything that can be rebuilt (artwork, lyrics, waveforms, offline copies)
//! under the cache folder. Every function creates its folder on first use; a
//! folder that cannot be created surfaces later as a failed read or write.

// Rust guideline compliant 2026-10-09

use std::path::PathBuf;

/// Folder name under the platform's config and data directories.
const APP_DIR: &str = "overture";

/// Where settings are stored, creating its folder if needed.
#[must_use]
pub fn config_file() -> PathBuf {
    in_dir(dirs::config_dir(), "settings.json")
}

/// Where the library database is stored, creating its folder if needed.
#[must_use]
pub fn database_file() -> PathBuf {
    in_dir(dirs::data_dir(), "library.db")
}

/// The private fallback file of [`crate::secrets::Secrets`].
#[must_use]
pub fn secrets_file() -> PathBuf {
    in_dir(dirs::config_dir(), "secrets.json")
}

/// The folder named configuration profiles are saved in.
#[must_use]
pub fn profiles_dir() -> PathBuf {
    sub_dir(dirs::data_dir(), "profiles")
}

/// The root of every rebuildable cache.
#[must_use]
pub fn cache_dir() -> PathBuf {
    sub_dir(dirs::cache_dir(), "")
}

/// Default folder of offline copies of remote tracks and the streaming cache.
#[must_use]
pub fn offline_cache_dir() -> PathBuf {
    sub_dir(dirs::cache_dir(), "offline")
}

/// Cached album artwork, including the covers handed to MPRIS.
#[must_use]
pub fn artwork_cache_dir() -> PathBuf {
    sub_dir(dirs::cache_dir(), "artwork")
}

/// Cached artist images fetched online.
#[must_use]
pub fn artist_images_dir() -> PathBuf {
    sub_dir(dirs::cache_dir(), "artists")
}

/// Cached lyrics fetched online.
#[must_use]
pub fn lyrics_cache_dir() -> PathBuf {
    sub_dir(dirs::cache_dir(), "lyrics")
}

/// Cached waveforms for the seek bar.
#[must_use]
pub fn waveforms_dir() -> PathBuf {
    sub_dir(dirs::cache_dir(), "waveforms")
}

/// Folder of per-session runtime files such as the single-instance socket.
///
/// The XDG runtime folder where there is one (private to the user and cleared
/// at logout), otherwise the cache folder.
#[must_use]
pub fn runtime_dir() -> PathBuf {
    sub_dir(dirs::runtime_dir().or_else(dirs::cache_dir), "")
}

/// `name` inside the app's folder under `base`, or the working directory without one.
fn in_dir(base: Option<PathBuf>, name: &str) -> PathBuf {
    sub_dir(base, "").join(name)
}

/// The `name` folder inside the app's folder under `base`, created if needed.
fn sub_dir(base: Option<PathBuf>, name: &str) -> PathBuf {
    let mut dir = base.unwrap_or_default().join(APP_DIR);
    if !name.is_empty() {
        dir.push(name);
    }
    // A missing folder surfaces later as a failed read or write with its own message.
    let _ = std::fs::create_dir_all(&dir);
    dir
}
