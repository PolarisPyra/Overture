//! The Appearance extras and the Styles, Window and Shortcuts panes.

// Rust guideline compliant 2026-10-09

use gpui::{
    AnyElement, App, ElementId, IntoElement as _, ParentElement as _, Styled as _, div, px,
};
use overture_system::{
    Config,
    keymap::{Action, Platform},
    settings::CustomTheme,
};

use super::Kit;
use crate::{assets::Icon, components::controls::switch, theme::color};

/// Edge of one color sample of a theme.
const SWATCH: f32 = 18.0;
const THEME_BUTTON_WIDTH: f32 = 112.0;

/// A ready-made color theme.
#[derive(Debug, Clone, Copy)]
struct Preset {
    /// Name shown in the list and stored with the theme.
    name: &'static str,
    /// Whether the palette is light.
    light: bool,
    /// Window background as `0xRRGGBB`.
    background: u32,
    /// Raised surfaces as `0xRRGGBB`.
    surface: u32,
    /// Primary text as `0xRRGGBB`.
    text: u32,
    /// Secondary text as `0xRRGGBB`.
    muted: u32,
    /// Accent as `0xRRGGBB`.
    accent: u32,
}

impl Preset {
    /// A dark preset.
    const fn dark(name: &'static str, colors: [u32; 5]) -> Self {
        let [background, surface, text, muted, accent] = colors;
        Self {
            name,
            light: false,
            background,
            surface,
            text,
            muted,
            accent,
        }
    }

    /// A light preset.
    const fn light(name: &'static str, colors: [u32; 5]) -> Self {
        Self {
            light: true,
            ..Self::dark(name, colors)
        }
    }

    /// The theme as it is stored in the settings.
    fn theme(self) -> CustomTheme {
        CustomTheme {
            name: self.name.to_owned(),
            light: self.light,
            background: self.background,
            surface: self.surface,
            text: self.text,
            muted: self.muted,
            accent: self.accent,
        }
    }
}

/// The themes offered besides the built-in look; colors are background,
/// surface, text, secondary text and accent, from each scheme's published palette.
const PRESETS: [Preset; 13] = [
    Preset::dark(
        "Nord",
        [0x2E_3440, 0x3B_4252, 0xEC_EFF4, 0x9A_A5B8, 0x88_C0D0],
    ),
    Preset::dark(
        "Dracula",
        [0x28_2A36, 0x34_3746, 0xF8_F8F2, 0x9A_A0C0, 0xBD_93F9],
    ),
    Preset::dark(
        "Gruvbox Dark",
        [0x28_2828, 0x3C_3836, 0xEB_DBB2, 0xA8_9984, 0xFA_BD2F],
    ),
    Preset::light(
        "Gruvbox Light",
        [0xFB_F1C7, 0xEB_DBB2, 0x3C_3836, 0x7C_6F64, 0xAF_3A03],
    ),
    Preset::dark(
        "Solarized Dark",
        [0x00_2B36, 0x07_3642, 0xEE_E8D5, 0x93_A1A1, 0x26_8BD2],
    ),
    Preset::light(
        "Solarized Light",
        [0xFD_F6E3, 0xEE_E8D5, 0x07_3642, 0x58_6E75, 0x26_8BD2],
    ),
    Preset::dark(
        "Catppuccin Mocha",
        [0x1E_1E2E, 0x31_3244, 0xCD_D6F4, 0xA6_ADC8, 0xCB_A6F7],
    ),
    Preset::light(
        "Catppuccin Latte",
        [0xEF_F1F5, 0xE6_E9EF, 0x4C_4F69, 0x6C_6F85, 0x88_39EF],
    ),
    Preset::dark(
        "Tokyo Night",
        [0x1A_1B26, 0x24_283B, 0xC0_CAF5, 0x9A_A5CE, 0x7A_A2F7],
    ),
    Preset::dark(
        "Rose Pine",
        [0x19_1724, 0x1F_1D2E, 0xE0_DEF4, 0x90_8CAA, 0xEB_BCBA],
    ),
    Preset::dark(
        "Everforest",
        [0x2D_353B, 0x34_3F44, 0xD3_C6AA, 0x9D_A9A0, 0xA7_C080],
    ),
    Preset::dark(
        "One Dark",
        [0x28_2C34, 0x31_353F, 0xD7_DAE0, 0x9D_A5B4, 0x61_AFEF],
    ),
    Preset::dark(
        "Monokai",
        [0x27_2822, 0x34_352F, 0xF8_F8F2, 0xA5_9F85, 0xA6_E22E],
    ),
];

/// The Appearance settings beyond theme and sizing: label, hint and control of each.
pub(crate) fn appearance_rows(
    kit: &Kit<'_>,
    config: &Config,
) -> Vec<(&'static str, &'static str, AnyElement)> {
    let dynamic = config.interface.dynamic_theme;
    let dynamic_store = kit.store.clone();
    let dynamic_switch = switch("dynamic-theme-toggle", dynamic, kit.palette, move |cx| {
        dynamic_store.update(cx, |store, cx| store.set_dynamic_theme(!dynamic, cx));
    });
    let visualizer = config.interface.visualizer;
    let visualizer_store = kit.store.clone();
    let visualizer_switch = switch("visualizer-toggle", visualizer, kit.palette, move |cx| {
        visualizer_store.update(cx, |store, cx| store.set_visualizer(!visualizer, cx));
    });
    vec![
        (
            "Accent from album art",
            "Tints the interface with the cover of the playing album.",
            dynamic_switch,
        ),
        (
            "Visualizer",
            "Shows the spectrum and drifts dots across the playing song to the music.",
            visualizer_switch,
        ),
    ]
}

/// The five colors of `theme` side by side.
fn swatches(kit: &Kit<'_>, theme: &CustomTheme) -> AnyElement {
    let colors = [
        theme.background,
        theme.surface,
        theme.text,
        theme.muted,
        theme.accent,
    ];
    div()
        .flex()
        .flex_none()
        .rounded(px(5.0))
        .border_1()
        .border_color(kit.palette.line)
        .overflow_hidden()
        .children(
            colors
                .into_iter()
                .map(|hex| div().size(px(SWATCH)).bg(color(hex))),
        )
        .into_any_element()
}

/// One theme: its colors, a button to use it and, for a saved one, to remove it.
fn theme_row(
    kit: &Kit<'_>,
    index: usize,
    theme: CustomTheme,
    active: bool,
    removable: bool,
) -> AnyElement {
    let name = theme.name.clone();
    let mut controls = vec![swatches(kit, &theme)];
    let use_store = kit.store.clone();
    controls.push(
        kit.button_base(
            ElementId::NamedInteger("theme-use".into(), index as u64),
            if active { "In use" } else { "Use" },
            active.then_some(Icon::Check),
            !active,
            move |_, cx| {
                let theme = theme.clone();
                use_store.update(cx, |store, cx| store.save_custom_theme(theme, cx));
            },
        )
        .w(px(THEME_BUTTON_WIDTH))
        .justify_center()
        .into_any_element(),
    );
    if removable {
        let remove_store = kit.store.clone();
        let remove_name = name.clone();
        controls.insert(
            0,
            kit.button(
                ElementId::NamedInteger("theme-remove".into(), index as u64),
                "Remove",
                Some(Icon::Trash),
                true,
                move |_, cx| {
                    remove_store
                        .update(cx, |store, cx| store.delete_custom_theme(&remove_name, cx));
                },
            ),
        );
    }
    kit.row(name, None, kit.cluster(controls))
}

/// The Styles pane: the built-in look and whole color themes.
pub(crate) fn styles(kit: &Kit<'_>, config: &Config) -> AnyElement {
    let interface = &config.interface;
    let active = interface.active_custom_theme.as_deref();
    let builtin_store = kit.store.clone();
    let builtin = kit
        .button_base(
            "theme-builtin",
            if active.is_none() { "In use" } else { "Use" },
            active.is_none().then_some(Icon::Check),
            active.is_some(),
            move |_, cx| {
                builtin_store.update(cx, |store, cx| store.set_active_custom_theme(None, cx));
            },
        )
        .w(px(THEME_BUTTON_WIDTH))
        .justify_center()
        .into_any_element();
    let mut rows = vec![
        kit.row(
            "Overture",
            Some("The built-in look, with the theme and accent chosen under Appearance."),
            builtin,
        ),
        kit.group("Color themes"),
    ];
    rows.extend(PRESETS.iter().enumerate().map(|(index, preset)| {
        theme_row(
            kit,
            index,
            preset.theme(),
            active == Some(preset.name),
            false,
        )
    }));
    let own: Vec<&CustomTheme> = interface
        .custom_themes
        .iter()
        .filter(|theme| PRESETS.iter().all(|preset| preset.name != theme.name))
        .collect();
    if !own.is_empty() {
        rows.push(kit.group("Your themes"));
        rows.extend(own.into_iter().enumerate().map(|(index, theme)| {
            theme_row(
                kit,
                PRESETS.len() + index,
                theme.clone(),
                active == Some(theme.name.as_str()),
                true,
            )
        }));
    }
    kit.pane("Styles", rows)
}

/// The Window pane: what closing and starting do.
pub(crate) fn window(kit: &Kit<'_>, config: &Config) -> AnyElement {
    let window = &config.interface.window;
    let background = kit.toggle("close-to-background", window.close_to_tray, |config| {
        let window = &mut config.interface.window;
        window.close_to_tray = !window.close_to_tray;
    });
    let hidden = kit.toggle("start-hidden", window.start_minimized, |config| {
        let window = &mut config.interface.window;
        window.start_minimized = !window.start_minimized;
    });
    let geometry = kit.toggle("remember-geometry", window.remember_geometry, |config| {
        let window = &mut config.interface.window;
        window.remember_geometry = !window.remember_geometry;
        if !window.remember_geometry {
            window.geometry = None;
        }
    });
    kit.pane(
        "Window",
        vec![
            kit.row(
                "Keep playing when the window is closed",
                Some("Overture stays running without a window. Start it again to bring the window back."),
                background,
            ),
            kit.row(
                "Start without a window",
                Some("Starts in the background, ready for media keys. Start Overture a second time to show the window."),
                hidden,
            ),
            kit.row(
                "Remember window size",
                Some("Reopens the window as large as it was. The position is restored where the desktop allows it."),
                geometry,
            ),
        ],
    )
}

/// The Shortcuts pane: every action with its keys.
pub(crate) fn shortcuts(kit: &Kit<'_>, cx: &App) -> AnyElement {
    let state = kit.store.read(cx);
    let keymap = state.keymap();
    let recording = state.recording_shortcut();
    let platform = Platform::current();
    let mut rows = vec![kit.note(
        "Click a shortcut, then press the new keys. Escape cancels, Backspace removes the shortcut.",
    )];
    rows.extend(keymap.conflicts().into_iter().map(|conflict| {
        let actions: Vec<String> = conflict
            .actions
            .iter()
            .map(|action| action.label())
            .collect();
        kit.note(format!(
            "{} is set for more than one action: {}.",
            conflict.keystroke.label(platform),
            actions.join(", ")
        ))
    }));
    for (index, action) in Action::all().into_iter().enumerate() {
        let waiting = recording == Some(action);
        let keys = if waiting {
            "Press keys...".to_owned()
        } else {
            keymap
                .binding(action)
                .map_or_else(|| "None".to_owned(), |stroke| stroke.label(platform))
        };
        let bind_store = kit.store.clone();
        let bind = kit.button(
            ElementId::NamedInteger("shortcut-bind".into(), index as u64),
            keys,
            None,
            true,
            move |_, cx| {
                bind_store.update(cx, |store, cx| {
                    store.record_shortcut((!waiting).then_some(action), cx);
                });
            },
        );
        let reset_store = kit.store.clone();
        let reset = kit.button(
            ElementId::NamedInteger("shortcut-reset".into(), index as u64),
            "Default",
            None,
            true,
            move |_, cx| reset_store.update(cx, |store, cx| store.reset_shortcut(action, cx)),
        );
        rows.push(kit.row(action.label(), None, kit.cluster(vec![bind, reset])));
    }
    let all_store = kit.store.clone();
    let reset_all = kit.button(
        "shortcut-reset-all",
        "Restore defaults",
        Some(Icon::Sync),
        true,
        move |_, cx| {
            all_store.update(cx, |store, cx| store.reset_all_shortcuts(cx));
        },
    );
    rows.push(kit.row("All shortcuts", None, reset_all));
    kit.pane("Shortcuts", rows)
}
