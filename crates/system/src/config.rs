//! Settings remembered between runs.

// Rust guideline compliant 2026-10-09

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use overture_playback::Repeat;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    paths::config_file,
    settings::{
        AlbumGrouping, ApiSettings, CastSettings, ConvertSettings, DEFAULT_TARGET_LUFS,
        DspSettings, GainMode, InterfaceSettings, LibrarySettings, LyricsSettings, OfflineSettings,
        OnlineSettings, OutputSettings, PlaybackSettings, ProviderEntry, ScrobbleSettings,
        ShortcutSettings,
    },
    songs_table::SongTable,
};

/// Light or dark surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Theme {
    /// Dark grey surfaces, the default.
    #[default]
    Dark,
    /// Pure black surfaces, for OLED screens.
    Black,
    /// Light surfaces.
    Light,
}

/// An edge of the albums grid the album dock can attach to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DockSide {
    /// Along the bottom, the default.
    #[default]
    Bottom,
    /// Along the top.
    Top,
    /// Along the left edge.
    Left,
    /// Along the right edge.
    Right,
}

/// Revision of the settings layout this version writes.
///
/// Raised when stored values change meaning, so [`Config::from_json`] can carry
/// older files over.
pub const SETTINGS_REVISION: u32 = 3;

/// Everything Overture remembers between runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The folder the library is scanned from.
    pub music_folder: Option<PathBuf>,
    /// Additional folders scanned into the same library.
    pub additional_music_folders: Vec<PathBuf>,
    /// Whether local music folders are watched and rescanned after changes.
    pub watch_folders: bool,
    /// Whether configured local folders are scanned when the app starts.
    pub scan_folders_on_start: bool,
    /// Minutes between automatic local library rescans; zero disables the timer.
    pub auto_rescan_minutes: u16,
    /// Surface colors.
    pub theme: Theme,
    /// Accent color as `0xRRGGBB`.
    pub accent: u32,
    /// Output volume from 0 to 1.
    pub volume: f32,
    /// Whether the queue plays shuffled.
    pub shuffle: bool,
    /// Repeat mode.
    pub repeat: Repeat,
    /// Whether every track is brought to the same loudness.
    pub normalize_volume: bool,
    /// Manual UI percentage, or zero for automatic sizing.
    pub ui_scale: u8,
    /// Text percentage relative to the interface.
    pub text_scale: u8,
    /// Spacing preset, compact (0), comfortable (1), or spacious (2).
    pub density: u8,
    /// Artwork in the player bar, a spinning disc (0) or the square album cover (1).
    pub bar_art: u8,
    /// Album cover edge in grids, in pixels.
    pub grid_size: f32,
    /// Albums per row in album grids; zero chooses automatically from window width.
    pub album_columns: u8,
    /// Width of the album dock along the left or right edge, in pixels.
    pub album_dock_width: f32,
    /// Edge of the albums grid the album dock attaches to.
    pub album_dock_side: DockSide,
    /// Column layout and sort of the songs table.
    pub songs_table: SongTable,
    /// Transitions, loudness, speed, resume and sleep timer.
    pub playback: PlaybackSettings,
    /// Output device and per-device options.
    pub output: OutputSettings,
    /// Equalizer and other sound processing.
    pub dsp: DspSettings,
    /// Lyrics lookup and display.
    pub lyrics: LyricsSettings,
    /// Tag parsing, grouping, sorting and filtering.
    pub library: LibrarySettings,
    /// Configured remote media sources.
    pub providers: Vec<ProviderEntry>,
    /// Offline copies and the streaming cache.
    pub offline: OfflineSettings,
    /// Last.fm and `ListenBrainz`.
    pub scrobbling: ScrobbleSettings,
    /// Casting to other devices.
    pub cast: CastSettings,
    /// Appearance, navigation layout and windows.
    pub interface: InterfaceSettings,
    /// Keyboard shortcut overrides.
    pub shortcuts: ShortcutSettings,
    /// The local control API.
    pub api: ApiSettings,
    /// Online metadata and images.
    pub online: OnlineSettings,
    /// The converter's last choices.
    pub convert: ConvertSettings,
    /// Name of the configuration profile these settings belong to, if any.
    pub active_profile: Option<String>,
    /// Revision of the settings layout the file was written with.
    ///
    /// Files without it predate [`SETTINGS_REVISION`] 1; see [`Config::from_json`].
    pub settings_revision: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            music_folder: dirs::audio_dir(),
            additional_music_folders: Vec::new(),
            watch_folders: true,
            scan_folders_on_start: true,
            auto_rescan_minutes: 60,
            theme: Theme::Dark,
            accent: 0x007c_9cff,
            volume: 0.8,
            shuffle: false,
            repeat: Repeat::Off,
            normalize_volume: true,
            ui_scale: 0,
            text_scale: 100,
            density: 1,
            bar_art: 0,
            grid_size: 180.0,
            album_columns: 0,
            album_dock_width: 460.0,
            album_dock_side: DockSide::Bottom,
            songs_table: SongTable::default(),
            playback: PlaybackSettings::default(),
            output: OutputSettings::default(),
            dsp: DspSettings::default(),
            lyrics: LyricsSettings::default(),
            library: LibrarySettings::default(),
            providers: Vec::new(),
            offline: OfflineSettings::default(),
            scrobbling: ScrobbleSettings::default(),
            cast: CastSettings::default(),
            interface: InterfaceSettings::default(),
            shortcuts: ShortcutSettings::default(),
            api: ApiSettings::default(),
            online: OnlineSettings::default(),
            convert: ConvertSettings::default(),
            active_profile: None,
            settings_revision: SETTINGS_REVISION,
        }
    }
}

impl Config {
    /// Returns every configured music folder without duplicate paths.
    #[must_use]
    pub fn music_folders(&self) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        for folder in self
            .music_folder
            .iter()
            .chain(self.additional_music_folders.iter())
        {
            let path = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.clone());
            if !folders.contains(&path) {
                folders.push(path);
            }
        }
        folders
    }

    /// Reads the saved settings, or the defaults when there are none or they are unreadable.
    ///
    /// A file that is only partly valid (say, one setting holds a value this
    /// version does not know) keeps every setting that does parse; see
    /// [`Config::from_json`].
    #[must_use]
    pub fn load() -> Self {
        Self::load_from(&config_file()).unwrap_or_default()
    }

    /// Reads settings from `path`.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the file cannot be read, or an
    /// [`io::ErrorKind::InvalidData`] error when it is not a JSON object.
    pub fn load_from(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        Self::from_json(&bytes).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "settings are not a JSON object")
        })
    }

    /// Parses settings, keeping every part that is valid.
    ///
    /// Fields missing from `bytes` take their defaults. When the whole document
    /// does not deserialize, values are merged one at a time, descending into
    /// nested objects, and each one that breaks deserialization is replaced by
    /// its default. The result is [normalized](Self::normalized). Returns
    /// `None` when `bytes` is not a JSON object.
    #[must_use]
    pub fn from_json(bytes: &[u8]) -> Option<Self> {
        let loaded: Value = serde_json::from_slice(bytes).ok()?;
        if !loaded.is_object() {
            return None;
        }
        let revision = loaded
            .get("settings_revision")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let config = match Self::deserialize(&loaded) {
            Ok(config) => config,
            Err(_) => {
                let mut merged = serde_json::to_value(Self::default()).ok()?;
                merge_valid(&mut merged, &mut Vec::new(), &loaded);
                Self::deserialize(&merged).ok()?
            }
        };
        Some(config.migrated(revision).normalized())
    }

    /// Carries settings written at `revision` over to [`SETTINGS_REVISION`].
    ///
    /// Before revision 1 the loudness mode, target loudness, album grouping and
    /// article sorting were stored but never applied: playback always used the
    /// smart mode at [`DEFAULT_TARGET_LUFS`], albums were always split by album
    /// artist and sorted with their articles.
    /// Those files take the values that were in effect, so nothing changes
    /// until the user picks something else.
    #[must_use]
    fn migrated(mut self, revision: u64) -> Self {
        if revision < 1 {
            self.playback.gain_mode = GainMode::Smart;
            self.playback.target_lufs = DEFAULT_TARGET_LUFS;
            self.library.album_grouping = AlbumGrouping::Split;
            self.library.ignore_articles = false;
        }
        if revision < 2 {
            // Earlier revisions stored a relative density (5..=20, default 6) rather
            // than an explicit column count; switch to Auto so grids stay balanced.
            self.album_columns = 0;
        }
        if revision < 3 {
            // Equalizer profiles started from ten octave bands; the ones never
            // touched since take the standard bands.
            self.dsp = self.dsp.upgraded();
        }
        self.settings_revision = SETTINGS_REVISION;
        self
    }

    /// Returns a copy with out-of-range values clamped and lists repaired.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let mut config = self.clone();
        config.songs_table = config.songs_table.normalized();
        // Older settings may hold a count from an earlier, wider range.
        if ![0, 80, 90, 100, 110, 125, 150].contains(&config.ui_scale) {
            config.ui_scale = 0;
        }
        if ![90, 100, 110, 125].contains(&config.text_scale) {
            config.text_scale = 100;
        }
        config.density = config.density.min(2);
        config.bar_art = config.bar_art.min(1);
        if config.album_columns != 0 {
            config.album_columns = config.album_columns.clamp(4, 24);
        }
        config.volume = crate::settings::clamp(config.volume, 0.0, 1.0, 0.8);
        config.playback = config.playback.normalized();
        config.dsp = config.dsp.normalized();
        config.interface = config.interface.normalized();
        config
    }

    /// Writes the settings atomically, so a crash mid-write keeps the old file.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the file cannot be written.
    pub fn save(&self) -> io::Result<()> {
        self.save_to(&config_file())
    }

    /// Writes the settings to `path` atomically.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when the file cannot be written.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        crate::fsutil::write_atomic(path, &self.to_json())
    }

    /// The settings as pretty-printed JSON.
    #[must_use]
    pub fn to_json(&self) -> Vec<u8> {
        // Every field serializes to JSON infallibly: no maps with non-string
        // keys and no custom serializers that can fail.
        serde_json::to_vec_pretty(self).expect("settings always serialize to JSON")
    }
}

/// Copies values from `loaded` into `target` where they keep [`Config`] valid.
///
/// `path` is the position inside `target` being merged. A value that breaks
/// deserialization is retried key by key when it is an object, and skipped
/// otherwise, leaving the default in place.
fn merge_valid(target: &mut Value, path: &mut Vec<String>, loaded: &Value) {
    let Some(entries) = loaded.as_object() else {
        return;
    };
    for (key, value) in entries {
        path.push(key.clone());
        let previous = pointer_mut(target, path).map(|slot| std::mem::replace(slot, value.clone()));
        let inserted = previous.is_none() && insert_at(target, path, value.clone());
        if (previous.is_some() || inserted) && Config::deserialize(&*target).is_err() {
            match previous {
                Some(previous) => {
                    if let Some(slot) = pointer_mut(target, path) {
                        *slot = previous;
                    }
                    let nested = pointer_mut(target, path).is_some_and(|slot| slot.is_object());
                    if nested && value.is_object() {
                        merge_valid(target, path, value);
                    }
                }
                None => remove_at(target, path),
            }
        }
        path.pop();
    }
}

/// The value at `path` inside `root`.
fn pointer_mut<'a>(root: &'a mut Value, path: &[String]) -> Option<&'a mut Value> {
    path.iter()
        .try_fold(root, |value, key| value.as_object_mut()?.get_mut(key))
}

/// Inserts `value` at `path` when its parent is an object; returns whether it did.
fn insert_at(root: &mut Value, path: &[String], value: Value) -> bool {
    let Some((key, parent)) = path.split_last() else {
        return false;
    };
    match pointer_mut(root, parent).and_then(Value::as_object_mut) {
        Some(object) => {
            object.insert(key.clone(), value);
            true
        }
        None => false,
    }
}

/// Removes the value at `path`.
fn remove_at(root: &mut Value, path: &[String]) {
    if let Some((key, parent)) = path.split_last()
        && let Some(object) = pointer_mut(root, parent).and_then(Value::as_object_mut)
    {
        object.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::TransitionMode;

    #[test]
    fn old_settings_file_still_loads() {
        let old = br#"{
            "music_folder": "/music",
            "theme": "Black",
            "accent": 255,
            "volume": 0.5,
            "album_columns": 40
        }"#;
        let config = Config::from_json(old).unwrap();
        assert_eq!(config.music_folder, Some(PathBuf::from("/music")));
        assert_eq!(config.theme, crate::Theme::Black);
        assert_eq!(config.album_columns, 0);
        assert_eq!(config.playback, PlaybackSettings::default().normalized());
    }

    #[test]
    fn explicit_album_columns_round_trip_and_clamp() {
        let rev2_high = br#"{ "settings_revision": 2, "album_columns": 40 }"#;
        assert_eq!(Config::from_json(rev2_high).unwrap().album_columns, 24);

        let rev2_low = br#"{ "settings_revision": 2, "album_columns": 2 }"#;
        assert_eq!(Config::from_json(rev2_low).unwrap().album_columns, 4);

        let rev2_exact = br#"{ "settings_revision": 2, "album_columns": 10 }"#;
        assert_eq!(Config::from_json(rev2_exact).unwrap().album_columns, 10);

        let rev2_auto = br#"{ "settings_revision": 2, "album_columns": 0 }"#;
        assert_eq!(Config::from_json(rev2_auto).unwrap().album_columns, 0);
    }

    #[test]
    fn invalid_values_fall_back_individually() {
        let mixed = br#"{
            "settings_revision": 1,
            "accent": 42,
            "theme": "Purple",
            "playback": { "transition": "teleport", "gain_mode": "album", "speed": 1.5 },
            "providers": "not a list"
        }"#;
        let config = Config::from_json(mixed).unwrap();
        assert_eq!(config.accent, 42);
        assert_eq!(config.theme, crate::Theme::Dark);
        assert_eq!(config.playback.transition, TransitionMode::Gapless);
        assert_eq!(config.playback.gain_mode, GainMode::Album);
        assert!((config.playback.speed - 1.5).abs() < f32::EPSILON);
        assert!(config.providers.is_empty());
    }

    #[test]
    fn files_before_revision_one_keep_the_loudness_and_grouping_in_effect() {
        let old = br#"{
            "playback": { "gain_mode": "auto", "target_lufs": -18.0 },
            "library": { "album_grouping": "merge" }
        }"#;
        let config = Config::from_json(old).unwrap();
        assert_eq!(config.playback.gain_mode, GainMode::Smart);
        assert!((config.playback.target_lufs - DEFAULT_TARGET_LUFS).abs() < f32::EPSILON);
        assert_eq!(config.library.album_grouping, AlbumGrouping::Split);
        assert_eq!(config.settings_revision, SETTINGS_REVISION);

        let saved = Config::from_json(&config.to_json()).unwrap();
        assert_eq!(saved.playback.gain_mode, GainMode::Smart);
        let mut chosen = saved;
        chosen.playback.gain_mode = GainMode::Album;
        let back = Config::from_json(&chosen.to_json()).unwrap();
        assert_eq!(back.playback.gain_mode, GainMode::Album);
    }

    #[test]
    fn untouched_equalizer_profiles_are_upgraded_once() {
        let mut config = Config::default();
        config.dsp.profiles = vec![crate::settings::EqProfile::graphic("Mine", [0.0; 10])];
        let current = Config::from_json(&config.to_json()).unwrap();
        assert_eq!(current.dsp.profiles, config.dsp.profiles);

        config.settings_revision = 2;
        let upgraded = Config::from_json(&config.to_json()).unwrap();
        assert_eq!(
            upgraded.dsp.profiles,
            [crate::settings::EqProfile::flat("Mine")]
        );
        assert_eq!(upgraded.settings_revision, SETTINGS_REVISION);
    }

    #[test]
    fn non_objects_are_rejected() {
        assert!(Config::from_json(b"[1, 2]").is_none());
        assert!(Config::from_json(b"garbage").is_none());
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("overture-config-{}", crate::random::token(6)));
        let path = dir.join("settings.json");
        let mut config = Config::default();
        config.playback.transition = TransitionMode::Crossfade;
        config.ui_scale = 125;
        config.text_scale = 110;
        config.density = 2;
        config.active_profile = Some("Work".to_owned());
        config.save_to(&path).unwrap();
        let back = Config::load_from(&path).unwrap();
        assert_eq!(back.playback.transition, TransitionMode::Crossfade);
        assert_eq!(
            (back.ui_scale, back.text_scale, back.density),
            (125, 110, 2)
        );
        assert_eq!(back.active_profile.as_deref(), Some("Work"));
        let _ = fs::remove_dir_all(dir);
    }
}
