//! The Playback, Equalizer and Output panes.

// Rust guideline compliant 2026-10-09

use std::{path::PathBuf, rc::Rc, time::Duration};

use gpui::{AnyElement, App, Entity, IntoElement as _, PathPromptOptions, SharedString, Window};
use overture_system::{
    Config,
    settings::{DeviceSettings, EqProfile, GainMode, TransitionMode},
};

use super::{
    Kit,
    eq_editor::{EqEditor, change_with_undo, edit_profile},
    prompt_path, signed,
};
use crate::{
    assets::Icon,
    components::{
        controls::switch,
        dialog::{Prompt, PromptDialog},
        toast,
    },
    store::{Store, tuning},
    views::playlists::safe_filename,
};

/// Sleep timer lengths offered, in minutes.
const SLEEP_MINUTES: [u64; 5] = [15, 30, 45, 60, 90];

/// The Playback pane: loudness, transitions, speed and the transport's habits.
pub(crate) fn playback(kit: &Kit<'_>, config: &Config, cx: &mut App) -> AnyElement {
    let playback = &config.playback;
    let normalize = config.normalize_volume;
    let normalize_store = kit.store.clone();
    let normalize_switch = switch(
        "normalize-volume-toggle",
        normalize,
        kit.palette,
        move |cx| {
            normalize_store.update(cx, |store, cx| store.set_normalize_volume(!normalize, cx));
        },
    );
    let gain_mode = kit.choice(
        "gain-mode",
        &[
            (GainMode::Smart, "Measured loudness"),
            (GainMode::Track, "ReplayGain, track"),
            (GainMode::Album, "ReplayGain, album"),
            (GainMode::Auto, "ReplayGain, automatic"),
        ],
        &playback.gain_mode,
        "Measured loudness",
        |config, mode| config.playback.gain_mode = mode,
        cx,
    );
    let target = kit.choice(
        "target-loudness",
        &[
            (-23.0_f32, "-23 LUFS (broadcast)"),
            (-18.0, "-18 LUFS (ReplayGain)"),
            (-16.0, "-16 LUFS"),
            (-14.0, "-14 LUFS (streaming)"),
            (-11.0, "-11 LUFS (loud)"),
        ],
        &playback.target_lufs,
        format!("{:.0} LUFS", playback.target_lufs),
        |config, lufs| config.playback.target_lufs = lufs,
        cx,
    );
    let preamp = kit.stepper(
        "gain-preamp",
        signed(playback.preamp_db, "dB"),
        |config, direction| config.playback.preamp_db += direction * 0.5,
    );
    let clipping = kit.toggle("prevent-clipping", playback.prevent_clipping, |config| {
        config.playback.prevent_clipping = !config.playback.prevent_clipping;
    });
    let transition = kit.choice(
        "transition-mode",
        &[
            (TransitionMode::Gapless, "Gapless"),
            (TransitionMode::Crossfade, "Crossfade"),
            (TransitionMode::Smart, "Crossfade between albums"),
        ],
        &playback.transition,
        "Gapless",
        |config, mode| config.playback.transition = mode,
        cx,
    );
    let crossfade = kit.stepper(
        "crossfade-length",
        format!("{:.0} s", playback.crossfade_secs),
        |config, direction| config.playback.crossfade_secs += direction,
    );
    let speed = kit.choice(
        "playback-speed",
        &[
            (0.5_f32, "0.5x"),
            (0.75, "0.75x"),
            (1.0, "Normal"),
            (1.25, "1.25x"),
            (1.5, "1.5x"),
            (1.75, "1.75x"),
            (2.0, "2x"),
            (2.5, "2.5x"),
            (3.0, "3x"),
        ],
        &playback.speed,
        format!("{:.2}x", playback.speed),
        |config, speed| config.playback.speed = speed,
        cx,
    );
    let pitch = kit.stepper(
        "playback-pitch",
        format!("{:+.0} st", playback.pitch_semitones),
        |config, direction| config.playback.pitch_semitones += direction,
    );
    let skip_silence = kit.toggle("skip-silence", playback.skip_silence, |config| {
        config.playback.skip_silence = !config.playback.skip_silence;
    });
    let threshold = kit.choice(
        "silence-threshold",
        &[
            (-70.0_f32, "-70 dB (only digital silence)"),
            (-60.0, "-60 dB"),
            (-50.0, "-50 dB"),
            (-40.0, "-40 dB (also quiet passages)"),
        ],
        &playback.silence_threshold_db,
        format!("{:.0} dB", playback.silence_threshold_db),
        |config, level| config.playback.silence_threshold_db = level,
        cx,
    );
    let restart = kit.choice(
        "previous-restarts",
        &[
            (0_u16, "Always restarts the track"),
            (3, "After 3 seconds"),
            (5, "After 5 seconds"),
            (10, "After 10 seconds"),
        ],
        &playback.previous_restarts_after_secs,
        format!("After {} seconds", playback.previous_restarts_after_secs),
        |config, secs| config.playback.previous_restarts_after_secs = secs,
        cx,
    );
    let remaining = kit.store.read(cx).sleep_remaining();
    let mut sleep_options: Vec<(Option<Duration>, SharedString)> = vec![(None, "Off".into())];
    sleep_options.extend(SLEEP_MINUTES.map(|minutes| {
        (
            Some(Duration::from_secs(minutes * 60)),
            format!("{minutes} minutes").into(),
        )
    }));
    let sleep_store = kit.store.clone();
    let sleep = kit.pick(
        "sleep-timer",
        sleep_options,
        remaining.is_none().then_some(&None),
        remaining.map_or_else(String::new, |left| {
            format!("{} min left", left.as_secs().div_ceil(60))
        }),
        move |delay, cx| sleep_store.update(cx, |store, cx| store.set_sleep_timer(delay, cx)),
        cx,
    );
    kit.pane(
        "Playback",
        vec![
            kit.group("Loudness"),
            kit.row(
                "Normalize volume",
                Some("Plays every song at a similar loudness, measured once per song in the background."),
                normalize_switch,
            ),
            kit.row(
                "Loudness source",
                Some("Measured loudness works for every file. ReplayGain uses the gain written in the tags; automatic picks album gain while an album plays in order."),
                gain_mode,
            ),
            kit.row(
                "Target loudness",
                Some("Higher is louder but leaves less room for peaks."),
                target,
            ),
            kit.row("Preamp", Some("Added on top of normalization."), preamp),
            kit.row(
                "Prevent clipping",
                Some("Lowers the gain of a track whose peaks would distort."),
                clipping,
            ),
            kit.group("Transitions"),
            kit.row(
                "Between tracks",
                Some("Gapless joins tracks without a pause. Crossfade between albums keeps an album's own tracks gapless."),
                transition,
            ),
            kit.row("Crossfade length", None, crossfade),
            kit.group("Speed and pitch"),
            kit.row("Speed", Some("Changes tempo without changing pitch."), speed),
            kit.row("Pitch", Some("In semitones, independent of speed."), pitch),
            kit.row(
                "Skip silence",
                Some("Jumps over silent stretches at the edges of tracks and inside them."),
                skip_silence,
            ),
            kit.row("Silence is anything below", None, threshold),
            kit.group("Controls"),
            kit.row(
                "Previous",
                Some("When the Previous button restarts the track instead of going back one."),
                restart,
            ),
            kit.row("Sleep timer", Some("Pauses playback when the time is up."), sleep),
        ],
    )
}

/// Asks for a profile name and hands it to `apply`, which returns whether it was free.
fn prompt_name(
    title: &'static str,
    confirm: &'static str,
    name: String,
    store: Entity<Store>,
    apply: impl Fn(&mut Config, &str) -> bool + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let on_submit = move |name: String, _: String, _: &mut Window, cx: &mut App| {
        let mut free = false;
        store.update(cx, |store, cx| {
            store.change_settings(|config| free = apply(config, &name), cx);
        });
        if !free {
            toast::show(
                format!("There is already a profile named “{name}”"),
                None,
                cx,
            );
        }
    };
    PromptDialog::open(
        Prompt {
            title: title.into(),
            confirm: confirm.into(),
            name,
            description: None,
            on_submit: Rc::new(on_submit),
        },
        window,
        cx,
    );
}

/// Asks where to write the profile `name` and exports it for Equalizer APO.
fn export_profile(store: Entity<Store>, name: String, cx: &mut App) {
    let directory = std::env::var_os("HOME").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let suggested = format!("{}.txt", safe_filename(&name));
    let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(path))) = prompt.await {
            cx.update(|cx| {
                if store.update(cx, |store, cx| store.export_eq_profile(&name, &path, cx)) {
                    toast::show(format!("Exported “{name}”"), None, cx);
                }
            });
        }
    })
    .detach();
}

/// The buttons that save, rename, export, reset and delete the `active` profile.
fn profile_actions(kit: &Kit<'_>, active: &EqProfile) -> AnyElement {
    let own = !EqProfile::is_preset_name(&active.name);
    let (store, profile) = (kit.store.clone(), active.clone());
    let save = kit.button("eq-save", "Save as", None, true, move |window, cx| {
        let profile = profile.clone();
        prompt_name(
            "Save profile as",
            "Save",
            String::new(),
            store.clone(),
            move |config, name| {
                let free = config.dsp.profile(name).is_none();
                if free {
                    config.dsp.upsert_profile(EqProfile {
                        name: name.to_owned(),
                        ..profile.clone()
                    });
                    name.clone_into(&mut config.dsp.active_profile);
                }
                free
            },
            window,
            cx,
        );
    });
    let (store, name) = (kit.store.clone(), active.name.clone());
    let rename = kit.button(
        "eq-rename",
        "Rename",
        Some(Icon::Pencil),
        own,
        move |window, cx| {
            let from = name.clone();
            prompt_name(
                "Rename profile",
                "Rename",
                name.clone(),
                store.clone(),
                move |config, to| config.dsp.rename_profile(&from, to),
                window,
                cx,
            );
        },
    );
    let (store, name) = (kit.store.clone(), active.name.clone());
    let export = kit.button(
        "eq-export",
        "Export",
        Some(Icon::Export),
        true,
        move |_, cx| {
            export_profile(store.clone(), name.clone(), cx);
        },
    );
    let store = kit.store.clone();
    let reset = kit.button("eq-flat", "Reset to flat", None, true, move |_, cx| {
        change_with_undo(
            &store,
            "Reset the equalizer",
            |config| {
                edit_profile(config, |profile| {
                    *profile = EqProfile::flat(&profile.name);
                });
            },
            cx,
        );
    });
    let (store, name) = (kit.store.clone(), active.name.clone());
    let delete = kit.button(
        "eq-delete",
        "Delete",
        Some(Icon::Trash),
        own,
        move |_, cx| {
            change_with_undo(
                &store,
                format!("Deleted “{name}”"),
                |config| {
                    config.dsp.remove_profile(&name);
                },
                cx,
            );
        },
    );
    kit.cluster(vec![save, rename, export, reset, delete])
}

/// The Equalizer pane: profiles, the band editor and the stereo tools.
pub(crate) fn equalizer(
    kit: &Kit<'_>,
    config: &Config,
    editor: &Entity<EqEditor>,
    cx: &mut App,
) -> AnyElement {
    let dsp = &config.dsp;
    let enabled = kit.toggle("eq-enabled", dsp.eq_enabled, |config| {
        config.dsp.eq_enabled = !config.dsp.eq_enabled;
    });
    let names: Vec<(String, SharedString)> = dsp
        .profiles
        .iter()
        .map(|profile| (profile.name.clone(), profile.name.clone().into()))
        .collect();
    let profile_store = kit.store.clone();
    let profile_menu = kit.pick(
        "eq-profile",
        names,
        Some(&dsp.active_profile),
        "None",
        move |name, cx| {
            profile_store.update(cx, |store, cx| {
                store.change_settings(|config| config.dsp.active_profile = name, cx);
            });
        },
        cx,
    );
    let import_store = kit.store.clone();
    let import = kit.button(
        "eq-import",
        "Import",
        Some(Icon::Plus),
        true,
        move |_, cx| {
            prompt_path(
                &import_store,
                PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Import an AutoEQ or Equalizer APO profile".into()),
                },
                cx,
                |store, path, cx| store.import_eq_profile(&path, cx),
            );
        },
    );
    let active = dsp
        .profile(&dsp.active_profile)
        .cloned()
        .unwrap_or_default();
    let actions = profile_actions(kit, &active);
    let prevent = kit.toggle("eq-prevent-clipping", dsp.eq_prevent_clipping, |config| {
        config.dsp.eq_prevent_clipping = !config.dsp.eq_prevent_clipping;
    });
    let clipping = tuning::clipping_db(&active);
    let prevent_hint = if clipping < 0.05 {
        "Lowers the level as far as boosted bands need. This profile needs no lowering.".to_owned()
    } else {
        format!("Lowers the level as far as boosted bands need, {clipping:.1} dB for this profile.")
    };
    let crossfeed = kit.toggle("crossfeed-enabled", dsp.crossfeed.enabled, |config| {
        config.dsp.crossfeed.enabled = !config.dsp.crossfeed.enabled;
    });
    let crossfeed_level = kit.choice(
        "crossfeed-level",
        &[(0.0_f32, "Light"), (0.3, "Medium"), (1.0, "Strong")],
        &dsp.crossfeed.level,
        format!("{:.0}%", dsp.crossfeed.level * 100.0),
        |config, level| config.dsp.crossfeed.level = level,
        cx,
    );
    let balance_label = if dsp.balance.abs() < 0.005 {
        "Center".to_owned()
    } else if dsp.balance < 0.0 {
        format!("{:.0}% left", -dsp.balance * 100.0)
    } else {
        format!("{:.0}% right", dsp.balance * 100.0)
    };
    let balance = kit.stepper("stereo-balance", balance_label, |config, direction| {
        // Rounded to the notch, so ten steps from center land exactly on the end.
        config.dsp.balance = ((config.dsp.balance + direction * 0.1) * 10.0).round() / 10.0;
    });
    let mono = kit.toggle("mono-downmix", dsp.mono, |config| {
        config.dsp.mono = !config.dsp.mono;
    });
    let boost = kit.choice(
        "volume-boost",
        &[
            (0.0_f32, "Off"),
            (3.0, "+3 dB"),
            (6.0, "+6 dB"),
            (9.0, "+9 dB"),
            (12.0, "+12 dB"),
        ],
        &dsp.volume_boost_db,
        signed(dsp.volume_boost_db, "dB"),
        |config, boost| config.dsp.volume_boost_db = boost,
        cx,
    );
    kit.pane(
        "Equalizer",
        vec![
            kit.row("Equalizer", None, enabled),
            kit.row(
                "Profile",
                Some("Changing a preset continues in a profile named Custom. Import reads AutoEQ and Equalizer APO files."),
                kit.cluster(vec![profile_menu, import]),
            ),
            kit.row("Profile actions", None, actions),
            editor.clone().into_any_element(),
            kit.row("Prevent clipping", Some(&prevent_hint), prevent),
            kit.group("Stereo and level"),
            kit.row(
                "Headphone crossfeed",
                Some("Feeds a little of each channel into the other, like speakers in a room."),
                crossfeed,
            ),
            kit.row("Crossfeed strength", None, crossfeed_level),
            kit.row("Balance", None, balance),
            kit.row("Mono", Some("Plays both channels mixed together."), mono),
            kit.row(
                "Volume boost",
                Some("For quiet recordings; a limiter keeps the boost from distorting."),
                boost,
            ),
        ],
    )
}

/// The options stored for the chosen output device, created on first change.
fn device(config: &mut Config) -> &mut DeviceSettings {
    let key = tuning::device_key(&config.output).to_owned();
    config.output.devices.entry(key).or_default()
}

/// A sample rate as "44.1 kHz".
fn rate_label(rate: u32) -> String {
    format!("{} kHz", f64::from(rate) / 1_000.0)
}

/// The Output pane: the device and how it is opened.
pub(crate) fn output(kit: &Kit<'_>, config: &Config, cx: &mut App) -> AnyElement {
    let output = &config.output;
    let current = output.device_settings(tuning::device_key(output));
    let state = kit.store.read(cx);
    let listing = state.listing_output_devices();
    let mut devices: Vec<(Option<String>, SharedString)> = vec![(None, "System default".into())];
    devices.extend(state.output_devices().iter().map(|device| {
        (
            Some(device.id.clone()),
            format!("{} ({})", device.name, device.host).into(),
        )
    }));
    let device_store = kit.store.clone();
    let device_menu = kit.pick(
        "output-device",
        devices,
        Some(&output.device),
        output.device.clone().unwrap_or_default(),
        move |id, cx| {
            device_store.update(cx, |store, cx| {
                store.change_settings(|config| config.output.device = id, cx);
            });
        },
        cx,
    );
    let refresh_store = kit.store.clone();
    let refresh = kit.button(
        "output-refresh",
        if listing { "Looking..." } else { "Refresh" },
        Some(Icon::Sync),
        !listing,
        move |_, cx| refresh_store.update(cx, |store, cx| store.refresh_output_devices(cx)),
    );
    let exclusive = kit.toggle("output-exclusive", current.exclusive, |config| {
        let device = device(config);
        device.exclusive = !device.exclusive;
    });
    let match_rate = kit.toggle("output-match-rate", current.match_source_rate, |config| {
        let device = device(config);
        device.match_source_rate = !device.match_source_rate;
    });
    let rates = [44_100_u32, 48_000, 88_200, 96_000, 176_400, 192_000];
    let mut preferred: Vec<(Option<u32>, SharedString)> = vec![(None, "Follow each track".into())];
    preferred.extend(rates.map(|rate| (Some(rate), rate_label(rate).into())));
    let mut highest: Vec<(Option<u32>, SharedString)> = vec![(None, "No limit".into())];
    highest.extend(rates.map(|rate| (Some(rate), rate_label(rate).into())));
    let preferred_store = kit.store.clone();
    let preferred_menu = kit.pick(
        "output-preferred-rate",
        preferred,
        Some(&current.preferred_sample_rate),
        current
            .preferred_sample_rate
            .map_or_else(String::new, rate_label),
        move |rate, cx| {
            preferred_store.update(cx, |store, cx| {
                store.change_settings(|config| device(config).preferred_sample_rate = rate, cx);
            });
        },
        cx,
    );
    let highest_store = kit.store.clone();
    let highest_menu = kit.pick(
        "output-max-rate",
        highest,
        Some(&current.max_sample_rate),
        current.max_sample_rate.map_or_else(String::new, rate_label),
        move |rate, cx| {
            highest_store.update(cx, |store, cx| {
                store.change_settings(|config| device(config).max_sample_rate = rate, cx);
            });
        },
        cx,
    );
    let buffer = kit.choice(
        "output-buffer",
        &[
            (None, "Automatic"),
            (Some(256_u32), "256 frames (fast)"),
            (Some(512), "512 frames"),
            (Some(1_024), "1024 frames"),
            (Some(2_048), "2048 frames"),
            (Some(4_096), "4096 frames (safe)"),
        ],
        &current.buffer_frames,
        current
            .buffer_frames
            .map_or_else(String::new, |frames| format!("{frames} frames")),
        |config, frames| device(config).buffer_frames = frames,
        cx,
    );
    let dop = kit.toggle("output-dop", output.dop, |config| {
        config.output.dop = !config.output.dop;
    });
    let choose_store = kit.store.clone();
    let choose = kit.button(
        "ffmpeg-choose",
        "Choose",
        Some(Icon::Folder),
        true,
        move |_, cx| {
            prompt_path(
                &choose_store,
                PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Choose the ffmpeg program".into()),
                },
                cx,
                |store, path, cx| {
                    store.change_settings(|config| config.output.ffmpeg_path = Some(path), cx);
                },
            );
        },
    );
    let clear_store = kit.store.clone();
    let clear = kit.button(
        "ffmpeg-clear",
        "Use the one on PATH",
        None,
        output.ffmpeg_path.is_some(),
        move |_, cx| {
            clear_store.update(cx, |store, cx| {
                store.change_settings(|config| config.output.ffmpeg_path = None, cx);
            });
        },
    );
    let ffmpeg_hint = output.ffmpeg_path.as_ref().map_or_else(
        || {
            "Plays the formats Overture cannot decode itself. Found on PATH when not chosen."
                .to_owned()
        },
        |path| format!("Using {}", path.display()),
    );
    kit.pane(
        "Output",
        vec![
            kit.row(
                "Output device",
                Some("Options below are remembered for each device."),
                kit.cluster(vec![device_menu, refresh]),
            ),
            kit.row(
                "Exclusive mode",
                Some("Takes the device for Overture alone, bypassing the system mixer where the device allows it."),
                exclusive,
            ),
            kit.row(
                "Match each track's sample rate",
                Some("Switches the device to the rate of the playing track instead of resampling."),
                match_rate,
            ),
            kit.row(
                "Resample everything to",
                Some("A fixed rate avoids clicks on devices that switch rates slowly."),
                preferred_menu,
            ),
            kit.row("Highest sample rate", None, highest_menu),
            kit.row(
                "Buffer size",
                Some("Smaller reacts faster; larger survives a busy system without dropouts."),
                buffer,
            ),
            kit.row(
                "DSD over PCM",
                Some("Sends DSD untouched to DACs that understand DoP. Needs exclusive mode."),
                dop,
            ),
            kit.group("Decoding"),
            kit.row("ffmpeg", Some(&ffmpeg_hint), kit.cluster(vec![choose, clear])),
        ],
    )
}
