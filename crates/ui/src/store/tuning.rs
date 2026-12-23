//! Applies the sound, output and library settings to the player and the library.
//!
//! The settings model describes far more than the engine is told by default;
//! this module turns the stored values into the engine's own types and sends
//! them whenever one changes.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use gpui::{AsyncApp, Context, WeakEntity};
use overture_audio::{
    Crossfeed, DeviceInfo, DspSettings, Ffmpeg, OutputConfig, SilenceSkip, Transition,
    eq::{self, EqFilter, Width},
};
use overture_library::{AlbumGrouping, Library};
use overture_playback::gain::{GainMode, GainSettings};
use overture_system::{
    Config,
    settings::{self, LibrarySettings, OutputSettings, PlaybackSettings},
};

use super::Store;

/// Key of the options stored for whichever device the system picks.
pub const DEFAULT_DEVICE: &str = "default";

/// Shortest pause that counts as silence worth skipping.
///
/// Half a second keeps the rests inside a piece of music intact.
const SILENCE_MIN: Duration = Duration::from_millis(500);

/// The loudness options the controller levels tracks with.
#[must_use]
pub fn gain_settings(playback: &PlaybackSettings) -> GainSettings {
    GainSettings {
        mode: match playback.gain_mode {
            settings::GainMode::Track => GainMode::Track,
            settings::GainMode::Album => GainMode::Album,
            settings::GainMode::Auto => GainMode::Auto,
            settings::GainMode::Smart => GainMode::Smart,
        },
        preamp_db: playback.preamp_db,
        prevent_clipping: playback.prevent_clipping,
        target_lufs: playback.target_lufs,
    }
}

/// How the engine joins one track to the next.
#[must_use]
pub fn transition(playback: &PlaybackSettings) -> Transition {
    let length = Duration::from_secs_f32(playback.crossfade_secs.clamp(1.0, 12.0));
    match playback.transition {
        settings::TransitionMode::Gapless => Transition::Gapless,
        settings::TransitionMode::Crossfade => Transition::Crossfade(length),
        settings::TransitionMode::Smart => Transition::Smart { max: length },
    }
}

/// The crossfeed between bs2b's light and strong presets at `level` (0 to 1).
fn crossfeed(level: f32) -> Crossfeed {
    let level = f64::from(level.clamp(0.0, 1.0));
    let mix = |light: f64, strong: f64| light + (strong - light) * level;
    Crossfeed {
        cutoff_hz: mix(Crossfeed::LOW.cutoff_hz, Crossfeed::HIGH.cutoff_hz),
        feed_db: mix(Crossfeed::LOW.feed_db, Crossfeed::HIGH.feed_db),
    }
}

/// The engine's signal chain for the stored sound settings.
#[must_use]
pub fn dsp_settings(config: &Config) -> DspSettings {
    let mut dsp = DspSettings {
        boost_db: f64::from(config.dsp.volume_boost_db),
        crossfeed: config
            .dsp
            .crossfeed
            .enabled
            .then(|| crossfeed(config.dsp.crossfeed.level)),
        mono: config.dsp.mono,
        balance: f64::from(config.dsp.balance),
        speed: f64::from(config.playback.speed),
        pitch_semitones: f64::from(config.playback.pitch_semitones),
        skip_silence: config.playback.skip_silence.then(|| SilenceSkip {
            threshold_db: f64::from(config.playback.silence_threshold_db),
            min_duration: SILENCE_MIN,
        }),
        ..DspSettings::default()
    };
    if let Some(profile) = config.dsp.active() {
        dsp.preamp_db = f64::from(profile.preamp_db);
        // On the engine's own profile preamp, which adds to the user's.
        let guard_db = if config.dsp.eq_prevent_clipping {
            -clipping_db(profile)
        } else {
            0.0
        };
        match profile.mode {
            settings::EqMode::Graphic => {
                dsp.graphic = profile
                    .graphic
                    .map(|gain| f64::from(gain).clamp(-eq::GRAPHIC_LIMIT_DB, eq::GRAPHIC_LIMIT_DB));
                dsp.parametric = (guard_db < 0.0).then(|| eq::EqProfile {
                    preamp_db: guard_db,
                    filters: Vec::new(),
                });
            }
            settings::EqMode::Parametric => {
                dsp.parametric = Some(eq::EqProfile {
                    preamp_db: guard_db,
                    filters: profile.parametric.iter().map(filter).collect(),
                });
            }
        }
    }
    dsp
}

/// Sample rate the peak of a profile is worked out at.
///
/// The response below 20 kHz hardly differs at other rates.
const PEAK_RATE: u32 = 48_000;

/// How far `profile` lifts its loudest frequency past full scale, in dB, at least 0.
#[must_use]
pub fn clipping_db(profile: &settings::EqProfile) -> f64 {
    let filters: Vec<EqFilter> = profile.bands().iter().map(filter).collect();
    (eq::peak_boost_db(&filters, PEAK_RATE) + f64::from(profile.preamp_db)).max(0.0)
}

/// A stored profile in the format of Equalizer APO, which Peace and `AutoEQ` share.
#[must_use]
pub fn exported_profile(profile: &settings::EqProfile) -> String {
    eq::EqProfile {
        preamp_db: f64::from(profile.preamp_db),
        filters: profile.bands().iter().map(filter).collect(),
    }
    .to_apo()
}

/// One stored parametric band as an engine filter.
fn filter(band: &settings::ParametricBand) -> EqFilter {
    let band = band.normalized();
    EqFilter {
        kind: match band.kind {
            settings::FilterKind::Peak => eq::FilterKind::Peaking,
            settings::FilterKind::LowShelf => eq::FilterKind::LowShelf,
            settings::FilterKind::HighShelf => eq::FilterKind::HighShelf,
            settings::FilterKind::LowPass => eq::FilterKind::LowPass,
            settings::FilterKind::HighPass => eq::FilterKind::HighPass,
            settings::FilterKind::Notch => eq::FilterKind::Notch,
            settings::FilterKind::BandPass => eq::FilterKind::BandPass,
        },
        frequency: f64::from(band.frequency_hz),
        gain_db: f64::from(band.gain_db),
        width: Width::Q(f64::from(band.q)),
        speaker: match band.speaker {
            settings::Speaker::Both => eq::Speaker::Both,
            settings::Speaker::Left => eq::Speaker::Left,
            settings::Speaker::Right => eq::Speaker::Right,
        },
        enabled: band.enabled,
    }
}

/// An engine profile, as read from an AutoEQ or Equalizer APO file, as a stored one.
#[must_use]
pub fn imported_profile(name: &str, profile: &eq::EqProfile) -> settings::EqProfile {
    let band = |filter: &EqFilter| settings::ParametricBand {
        enabled: filter.enabled,
        kind: match filter.kind {
            eq::FilterKind::Peaking => settings::FilterKind::Peak,
            eq::FilterKind::LowShelf => settings::FilterKind::LowShelf,
            eq::FilterKind::HighShelf => settings::FilterKind::HighShelf,
            eq::FilterKind::LowPass => settings::FilterKind::LowPass,
            eq::FilterKind::HighPass => settings::FilterKind::HighPass,
            eq::FilterKind::Notch => settings::FilterKind::Notch,
            eq::FilterKind::BandPass => settings::FilterKind::BandPass,
        },
        // Settings keep single precision; the loss is far below what is audible.
        #[expect(clippy::cast_possible_truncation, reason = "audio values fit f32")]
        frequency_hz: filter.frequency as f32,
        #[expect(clippy::cast_possible_truncation, reason = "audio values fit f32")]
        gain_db: filter.gain_db as f32,
        #[expect(clippy::cast_possible_truncation, reason = "audio values fit f32")]
        q: match filter.width {
            Width::Q(q) => q as f32,
            // A shelf slope has no direct Q; the Butterworth value is the neutral choice.
            Width::Slope(_) => std::f32::consts::FRAC_1_SQRT_2,
        },
        speaker: match filter.speaker {
            eq::Speaker::Both => settings::Speaker::Both,
            eq::Speaker::Left => settings::Speaker::Left,
            eq::Speaker::Right => settings::Speaker::Right,
        },
    };
    settings::EqProfile {
        name: name.to_owned(),
        mode: settings::EqMode::Parametric,
        #[expect(clippy::cast_possible_truncation, reason = "audio values fit f32")]
        preamp_db: profile.preamp_db as f32,
        graphic: [0.0; 10],
        parametric: profile.filters.iter().map(band).collect(),
    }
    .normalized()
}

/// The key the options of the chosen device are stored under.
#[must_use]
pub fn device_key(output: &OutputSettings) -> &str {
    output.device.as_deref().unwrap_or(DEFAULT_DEVICE)
}

/// The device and options the engine opens.
#[must_use]
pub fn output_config(output: &OutputSettings) -> OutputConfig {
    let device = output.device_settings(device_key(output));
    OutputConfig {
        device: output.device.clone(),
        settings: overture_audio::DeviceSettings {
            preferred_rate: device.preferred_sample_rate,
            max_rate: device.max_sample_rate,
            match_source_rate: device.match_source_rate,
            buffer_frames: device.buffer_frames,
            exclusive: device.exclusive,
            dop: output.dop,
        },
    }
}

/// The album grouping rules for the stored library settings.
#[must_use]
pub fn grouping(library: &LibrarySettings) -> AlbumGrouping {
    let merge = library.album_grouping == settings::AlbumGrouping::Merge;
    AlbumGrouping {
        merge_by_title: merge,
        split_by_folder: merge,
        ignore_articles: library.ignore_articles,
    }
}

/// `library` regrouped and filtered as the library settings ask.
///
/// The library comes back untouched when the settings ask for nothing special.
#[must_use]
pub fn shaped(library: Library, settings: &LibrarySettings) -> Library {
    let grouping = grouping(settings);
    let shortest = Duration::from_secs(u64::from(settings.hide_shorter_than_secs));
    if grouping == AlbumGrouping::default() && shortest.is_zero() {
        return library;
    }
    let mut tracks = library.tracks;
    if !shortest.is_zero() {
        tracks.retain(|track| track.duration >= shortest);
    }
    Library::with_grouping(tracks, grouping)
}

impl Store {
    /// Changes any settings and applies whatever the change affects.
    ///
    /// Numbers are clamped into their ranges first. Loudness, transitions, the
    /// signal chain, the output device and the library's shape follow at once;
    /// everything is saved shortly after.
    pub fn change_settings(&mut self, change: impl FnOnce(&mut Config), cx: &mut Context<Self>) {
        let before = self.config.clone();
        change(&mut self.config);
        self.config = self.config.normalized();
        self.apply_settings(&before, cx);
        self.save_later(cx);
        cx.notify();
    }

    /// Sends the sound settings to the player once, when the app starts.
    pub(super) fn apply_startup_settings(&mut self) {
        let config = &self.config;
        self.controller
            .set_gain(&self.library, gain_settings(&config.playback));
        self.controller
            .set_restart_after(Duration::from_secs(u64::from(
                config.playback.previous_restarts_after_secs,
            )));
        self.controller.set_transition(transition(&config.playback));
        self.controller.set_dsp(dsp_settings(config));
        // Reopening the device is audible, so the default output is left alone.
        let output = output_config(&config.output);
        if output != OutputConfig::default() {
            self.controller.set_output(output);
        }
        if let Some(path) = config
            .output
            .ffmpeg_path
            .clone()
            .filter(|path| path.is_file())
        {
            self.controller.set_ffmpeg(Some(Ffmpeg::new(path)));
        }
    }

    /// Applies what differs between `before` and the current settings.
    fn apply_settings(&mut self, before: &Config, cx: &mut Context<Self>) {
        let config = self.config.clone();
        if config.playback != before.playback {
            self.controller
                .set_gain(&self.library, gain_settings(&config.playback));
            self.controller
                .set_restart_after(Duration::from_secs(u64::from(
                    config.playback.previous_restarts_after_secs,
                )));
            if transition(&config.playback) != transition(&before.playback) {
                self.controller.set_transition(transition(&config.playback));
            }
        }
        let dsp = dsp_settings(&config);
        if dsp != dsp_settings(before) {
            self.controller.set_dsp(dsp);
        }
        let output = output_config(&config.output);
        if output != output_config(&before.output) {
            self.controller.set_output(output);
        }
        if config.output.ffmpeg_path != before.output.ffmpeg_path {
            let ffmpeg = config
                .output
                .ffmpeg_path
                .clone()
                .filter(|path| path.is_file())
                .map(Ffmpeg::new)
                .or_else(Ffmpeg::locate);
            self.controller.set_ffmpeg(ffmpeg);
        }
        if config.library != before.library {
            self.reload_library(cx);
        }
        if config.interface.active_custom_theme != before.interface.active_custom_theme
            || config.interface.custom_themes != before.interface.custom_themes
        {
            self.refresh_theme(cx);
        }
    }

    /// Reads the tracks again and shapes them as the library settings now ask.
    fn reload_library(&mut self, cx: &mut Context<Self>) {
        let Some(database) = &self.database else {
            return;
        };
        match database.tracks() {
            Ok(tracks) => self.replace_library(Library::new(tracks), cx),
            Err(error) => self.report(&error),
        }
    }

    /// Reads an AutoEQ or Equalizer APO file, stores it as a profile and switches to it.
    ///
    /// A file that cannot be read or parsed is reported in [`Store::error`].
    pub fn import_eq_profile(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        let parsed = std::fs::read_to_string(path)
            .map_err(|error| error.to_string())
            .and_then(|text| eq::EqProfile::parse(&text).map_err(|error| error.to_string()));
        match parsed {
            Ok(profile) => {
                let name = path.file_stem().map_or_else(
                    || "Imported".to_owned(),
                    |stem| stem.to_string_lossy().into_owned(),
                );
                let profile = imported_profile(&name, &profile);
                self.change_settings(
                    |config| {
                        config.dsp.upsert_profile(profile);
                        config.dsp.active_profile = name;
                        config.dsp.eq_enabled = true;
                    },
                    cx,
                );
            }
            Err(error) => {
                self.error = Some(format!("Cannot import the equalizer profile: {error}").into());
                cx.notify();
            }
        }
    }

    /// Writes the equalizer profile `name` to `path` for Equalizer APO, Peace or Overture.
    ///
    /// Returns whether it was written; a failure is reported in [`Store::error`].
    pub fn export_eq_profile(
        &mut self,
        name: &str,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(profile) = self.config.dsp.profile(name) else {
            return false;
        };
        match std::fs::write(path, exported_profile(profile)) {
            Ok(()) => true,
            Err(error) => {
                self.error = Some(format!("Cannot export the equalizer profile: {error}").into());
                cx.notify();
                false
            }
        }
    }

    /// The output devices found by the last [`Store::refresh_output_devices`].
    #[must_use]
    pub fn output_devices(&self) -> &[DeviceInfo] {
        &self.shell.devices
    }

    /// Whether the output devices are being listed right now.
    #[must_use]
    pub fn listing_output_devices(&self) -> bool {
        self.shell.listing_devices
    }

    /// Lists the output devices in the background; probing them takes a moment.
    pub fn refresh_output_devices(&mut self, cx: &mut Context<Self>) {
        if self.shell.listing_devices {
            return;
        }
        self.shell.listing_devices = true;
        cx.notify();
        let listing = cx
            .background_executor()
            .spawn(async move { overture_audio::output_devices() });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let devices = listing.await;
            let _ = this.update(cx, |store, cx| {
                store.shell.devices = devices;
                store.shell.listing_devices = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// Keeps the main window's bounds for the next start, when they are remembered.
    pub fn remember_window(
        &mut self,
        geometry: overture_system::settings::Geometry,
        cx: &mut Context<Self>,
    ) {
        let window = &mut self.config.interface.window;
        if window.remember_geometry && window.geometry != Some(geometry) {
            window.geometry = Some(geometry);
            self.save_later(cx);
        }
    }

    /// The action waiting for its new shortcut, while the user records one.
    #[must_use]
    pub fn recording_shortcut(&self) -> Option<overture_system::keymap::Action> {
        self.shell.recording
    }

    /// Starts or stops recording a shortcut for an action.
    pub fn record_shortcut(
        &mut self,
        action: Option<overture_system::keymap::Action>,
        cx: &mut Context<Self>,
    ) {
        self.shell.recording = action;
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_leave_the_engine_defaults() {
        let config = Config::default();
        assert_eq!(dsp_settings(&config), DspSettings::default());
        assert_eq!(output_config(&config.output), OutputConfig::default());
        assert_eq!(transition(&config.playback), Transition::Gapless);
        assert_eq!(gain_settings(&config.playback), GainSettings::default());
    }

    #[test]
    fn the_active_profile_reaches_the_chain_only_when_the_equalizer_is_on() {
        let mut config = Config::default();
        config.dsp.active_profile = "Bass boost".to_owned();
        assert_eq!(dsp_settings(&config).parametric, None);
        config.dsp.eq_enabled = true;
        let filters = dsp_settings(&config).parametric.unwrap().filters;
        assert!((filters[1].gain_db - 5.5).abs() < f64::EPSILON);
        assert!(filters[12].gain_db.abs() < f64::EPSILON);
    }

    #[test]
    fn clipping_prevention_lowers_the_gain_by_what_would_clip() {
        let mut config = Config::default();
        config.dsp.eq_enabled = true;
        config.dsp.eq_prevent_clipping = true;
        // The flat profile leaves playback bit-perfect.
        assert!(dsp_settings(&config).is_neutral());
        let mut profile = settings::EqProfile {
            preamp_db: -2.0,
            ..settings::EqProfile::default()
        };
        if let Some(band) = profile.bands_mut(settings::Speaker::Both).nth(5) {
            band.gain_db = 8.0;
        }
        config.dsp.upsert_profile(profile);
        let guard = |config: &Config| dsp_settings(config).parametric.unwrap().preamp_db;
        assert!((guard(&config) + 6.0).abs() < 0.1);
        config.dsp.eq_prevent_clipping = false;
        assert!(guard(&config).abs() < f64::EPSILON);
    }

    #[test]
    fn exported_profiles_import_unchanged() {
        let mut profile = settings::EqProfile::graphic("Mine", [3.0; 10]);
        profile.preamp_db = -4.5;
        profile.add_band(settings::Speaker::Left, 0);
        let parsed = eq::EqProfile::parse(&exported_profile(&profile)).unwrap();
        assert_eq!(imported_profile("Mine", &parsed), profile);
    }

    #[test]
    fn device_options_follow_the_chosen_device() {
        let mut output = OutputSettings::default();
        output.devices.insert(
            DEFAULT_DEVICE.to_owned(),
            settings::DeviceSettings {
                exclusive: true,
                ..settings::DeviceSettings::default()
            },
        );
        assert!(output_config(&output).settings.exclusive);
        output.device = Some("hw:1".to_owned());
        assert!(!output_config(&output).settings.exclusive);
    }

    #[test]
    fn merge_grouping_joins_same_titled_albums_per_folder() {
        let library = LibrarySettings {
            album_grouping: settings::AlbumGrouping::Merge,
            ignore_articles: false,
            ..LibrarySettings::default()
        };
        let rules = grouping(&library);
        assert!(rules.merge_by_title && rules.split_by_folder);
    }
}
