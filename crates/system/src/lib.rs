//! Where Overture keeps its files, what it remembers, and how the desktop controls it.
//!
//! - [`Config`] holds every setting, grouped in [`settings`] sub-structs, and
//!   loads leniently so old or partly invalid `settings.json` files still work.
//! - [`secrets`] keeps provider passwords and tokens in the OS keyring, with a
//!   private-file fallback; settings only hold [`secrets::SecretRef`] names.
//! - [`keymap`] defines remappable keyboard shortcuts.
//! - [`api`] serves a token-protected local HTTP control API.
//! - [`backup`] and [`profiles`] save, restore and switch settings.
//! - [`instance`] keeps one running instance and forwards later launches.
//! - [`MediaControls`] exposes playback to the desktop (MPRIS on Linux) and
//!   puts an icon in the system tray whose menu raises or quits Overture.
//! - [`updates`] checks GitHub for a newer release and installs it.
//! - [`memory`] keeps the heap from holding memory the app has already freed.
//! - The functions re-exported from `paths` locate config, data and cache folders.

// Rust guideline compliant 2026-10-09

pub mod api;
pub mod backup;
mod config;
mod fsutil;
mod hotkeys;
pub mod instance;
pub mod keymap;
mod media;
pub mod memory;
mod paths;
pub mod profiles;
mod random;
pub mod secrets;
pub mod settings;
mod songs_table;
mod tray;
pub mod updates;

#[doc(inline)]
pub use config::{Config, DockSide, Theme};
#[doc(inline)]
pub use hotkeys::{BINDINGS, Binding, Shortcut};
#[doc(inline)]
pub use media::{MediaCommand, MediaControls, MediaPlaylist, MediaRequest, MediaState, NowPlaying};
#[doc(inline)]
pub use paths::{
    artist_images_dir, artwork_cache_dir, cache_dir, config_file, database_file, lyrics_cache_dir,
    offline_cache_dir, profiles_dir, runtime_dir, secrets_file, waveforms_dir,
};
#[doc(inline)]
pub use songs_table::{ColumnLayout, MIN_COLUMN_WIDTH, SongColumn, SongSort, SongTable};
