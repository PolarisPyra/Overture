//! Typed groups of settings stored inside [`crate::Config`].
//!
//! Each group is a plain struct with public fields, a [`Default`] that holds the
//! factory value of every field, and `#[serde(default)]` so a `settings.json`
//! written by an older Overture (or missing a group entirely) still loads: absent
//! fields take their default, unknown fields are ignored.
//!
//! Groups never hold secrets. Passwords, tokens and session keys live in the OS
//! keyring through [`crate::secrets::Secrets`]; settings only keep a
//! [`crate::secrets::SecretRef`] naming the entry.
//!
//! Values that come from user input are not validated on deserialization;
//! call the `normalized` methods (or [`crate::Config::normalized`]) to clamp them
//! into their documented ranges before use.

// Rust guideline compliant 2026-10-09

mod api;
mod cast;
mod convert;
mod dsp;
mod interface;
mod library;
mod lyrics;
mod offline;
mod online;
mod output;
mod playback;
mod providers;
mod scrobble;
mod shortcuts;

pub(crate) use playback::clamp;

#[doc(inline)]
pub use api::{ApiSettings, DEFAULT_API_PORT};
#[doc(inline)]
pub use cast::CastSettings;
#[doc(inline)]
pub use convert::ConvertSettings;
#[doc(inline)]
pub use dsp::{
    BAND_LIMIT_DB, Crossfeed, DspSettings, EqMode, EqProfile, FilterKind, GRAPHIC_BANDS_HZ,
    MAX_BANDS, ParametricBand, Speaker,
};
#[doc(inline)]
pub use interface::{
    CustomTheme, Geometry, HomeSection, HomeSectionKind, InterfaceSettings, MiniPlayer,
    NowPlayingStyle, Page, SidebarItem, ViewMode, WindowSettings,
};
#[doc(inline)]
pub use library::{AlbumGrouping, LibrarySettings, RatingScale};
#[doc(inline)]
pub use lyrics::{LyricsAlignment, LyricsSettings, TranslationDisplay};
#[doc(inline)]
pub use offline::{OfflineSettings, TranscodeFormat, TranscodeSettings};
#[doc(inline)]
pub use online::{ImageSource, OnlineSettings};
#[doc(inline)]
pub use output::{DeviceSettings, OutputSettings};
#[doc(inline)]
pub use playback::{
    DEFAULT_TARGET_LUFS, GainMode, MAX_SPEED, MIN_SPEED, PlaybackSettings, ResumeSettings,
    SleepDefaults, TransitionMode,
};
#[doc(inline)]
pub use providers::{ProviderEntry, ProviderKind};
#[doc(inline)]
pub use scrobble::{LastFmSettings, ListenBrainzSettings, ScrobbleSettings};
#[doc(inline)]
pub use shortcuts::ShortcutSettings;
