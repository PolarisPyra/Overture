//! Colors of the interface, and how they reach the kit's components.

// Rust guideline compliant 2026-10-09

use gpui::component::theme::{Theme, ThemeMode};
use gpui::{App, Font, FontFallbacks, Global, Hsla, Rgba, px, rgb};
use overture_system::{Config, Theme as Surfaces, settings::CustomTheme};

/// The font every text is drawn in.
pub const FONT: &str = "Allo";

/// Families tried in order for characters [`FONT`] lacks, such as CJK in titles.
///
/// An explicit chain lets the text system pick a fallback per character from each
/// font's character map. Without one, cosmic-text searches the system fonts by
/// shaping, which took 1 to 2.5 ms per line of Japanese text. Families that aren't
/// installed are skipped, and characters none of them cover still go through
/// cosmic-text's search.
const FALLBACK_FONTS: [&str; 7] = [
    "Noto Sans CJK JP",
    "Noto Sans CJK KR",
    "Noto Sans CJK SC",
    "Noto Sans",
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "DejaVu Sans",
];

/// [`FONT`] with its fallback chain, in the default weight and style.
#[must_use]
pub fn font() -> Font {
    Font {
        fallbacks: Some(FontFallbacks::from_fonts(
            FALLBACK_FONTS
                .iter()
                .map(|&family| family.to_owned())
                .collect(),
        )),
        ..gpui::font(FONT)
    }
}

/// Accent colors offered in settings, as `0xRRGGBB`.
pub const ACCENTS: [u32; 8] = [
    0x007c_9cff,
    0x00a7_8bfa,
    0x00f4_72b6,
    0x00ff_6b6b,
    0x00fb_923c,
    0x00fa_cc15,
    0x005b_d19a,
    0x0022_d3ee,
];

/// Foreground used on top of the accent color.
const ON_ACCENT: u32 = 0x000b_0d12;
/// Error red.
const ERROR: u32 = 0x00ff_6b6b;
/// Success green.
const SUCCESS: u32 = 0x005b_d19a;

/// The colors every view paints with.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// Highlight for the current item, active toggles and primary actions.
    pub accent: Hsla,
    /// Text on top of [`Palette::accent`].
    pub on_accent: Hsla,
    /// Page background.
    pub bg: Hsla,
    /// Sidebar, player bar and panels.
    pub bg2: Hsla,
    /// Hovered rows, inputs and menus.
    pub bg3: Hsla,
    /// Hovered items inside menus.
    pub bg4: Hsla,
    /// Primary text.
    pub fg: Hsla,
    /// Secondary text.
    pub fg2: Hsla,
    /// Tertiary text: numbers, captions.
    pub fg3: Hsla,
    /// Borders and separators.
    pub line: Hsla,
    /// Errors.
    pub err: Hsla,
    /// Success.
    pub ok: Hsla,
}

/// Fill of a primary play button: the accent, flat.
pub(crate) fn play_fill(cx: &App) -> Hsla {
    palette(cx).accent
}

impl Global for Palette {}

impl Palette {
    /// The palette for `surfaces` with `accent` as `0xRRGGBB`.
    #[must_use]
    pub fn new(surfaces: Surfaces, accent: u32) -> Self {
        let [bg, bg2, bg3, bg4, fg, fg2, fg3] = match surfaces {
            Surfaces::Dark => [
                0x0011_1113,
                0x0026_2528,
                0x0035_3439,
                0x0045_4249,
                0x00f6_f5f7,
                0x00c2_bfc6,
                0x00a3_9ea9,
            ],
            Surfaces::Black => [
                0x0000_0000,
                0x000a_0a0b,
                0x0015_1517,
                0x001f_1f22,
                0x00ec_ecf0,
                0x00a4_a4ad,
                0x006e_6e78,
            ],
            Surfaces::Light => [
                0x00f6_f6f8,
                0x00ff_ffff,
                0x00ec_ecf0,
                0x00e0_e0e6,
                0x0016_161a,
                0x0055_555f,
                0x008a_8a94,
            ],
        };
        if surfaces == Surfaces::Dark {
            return Self::tinted(accent);
        }
        Self {
            accent: color(accent),
            on_accent: color(ON_ACCENT),
            bg: color(bg),
            bg2: color(bg2),
            bg3: color(bg3),
            bg4: color(bg4),
            fg: color(fg),
            fg2: color(fg2),
            fg3: color(fg3),
            line: color(bg4),
            err: color(ERROR),
            ok: color(SUCCESS),
        }
    }
}

impl Palette {
    /// Near-black surfaces carrying a trace of the hue of `accent`.
    ///
    /// The tint is slight: enough that the greys sit with the accent
    /// instead of beside it, never enough to read as a colored window.
    /// Covers and the accent itself are the only saturated things on screen.
    fn tinted(accent: u32) -> Self {
        let hue = color(accent).h;
        let tint = |saturation: f32, lightness: f32| gpui::hsla(hue, saturation, lightness, 1.0);
        let line = tint(0.07, 0.17);
        Self {
            accent: color(accent),
            on_accent: color(readable_on(accent)),
            bg: tint(0.10, 0.055),
            bg2: tint(0.08, 0.095),
            bg3: tint(0.08, 0.14),
            bg4: tint(0.07, 0.19),
            fg: tint(0.12, 0.95),
            fg2: tint(0.07, 0.70),
            fg3: tint(0.06, 0.52),
            line,
            err: color(ERROR),
            ok: color(SUCCESS),
        }
    }

    /// The palette of the user-defined `theme`, with `accent` replacing its own when given.
    ///
    /// A custom theme names five colors; the hover and menu surfaces between
    /// its surface and text, and the tertiary text, are blended from them.
    #[must_use]
    pub fn custom(theme: &CustomTheme, accent: Option<u32>) -> Self {
        let accent = accent.unwrap_or(theme.accent);
        Self {
            accent: color(accent),
            on_accent: color(readable_on(accent)),
            bg: color(theme.background),
            bg2: color(theme.surface),
            bg3: color(mix(theme.surface, theme.text, HOVER_BLEND)),
            bg4: color(mix(theme.surface, theme.text, MENU_BLEND)),
            fg: color(theme.text),
            fg2: color(theme.muted),
            fg3: color(mix(theme.muted, theme.background, TERTIARY_BLEND)),
            line: color(mix(theme.surface, theme.text, MENU_BLEND)),
            err: color(ERROR),
            ok: color(SUCCESS),
        }
    }
}

/// Share of the text color blended into a custom theme's hover surface.
const HOVER_BLEND: f32 = 0.06;
/// Share of the text color blended into a custom theme's menu surface and lines.
const MENU_BLEND: f32 = 0.11;
/// Share of the background blended into a custom theme's tertiary text.
const TERTIARY_BLEND: f32 = 0.35;
/// Relative luminance above which dark text reads better than light text.
const LIGHT_LUMINANCE: f32 = 0.45;
/// Light text drawn on a dark accent.
const ON_DARK_ACCENT: u32 = 0x00ff_ffff;

/// `from` moved `amount` (0 to 1) of the way toward `to`, both `0xRRGGBB`.
#[must_use]
pub fn mix(from: u32, to: u32, amount: f32) -> u32 {
    let amount = amount.clamp(0.0, 1.0);
    let channel = |shift: u32| {
        let a = ((from >> shift) & 0xff) as f32;
        let b = ((to >> shift) & 0xff) as f32;
        // Rounded and within 0..=255, so the cast cannot truncate.
        let value = (a + (b - a) * amount).round().clamp(0.0, 255.0) as u32;
        value << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Relative luminance of `0xRRGGBB`, from 0 (black) to 1 (white).
#[must_use]
pub fn luminance(hex: u32) -> f32 {
    let linear = |shift: u32| {
        let value = ((hex >> shift) & 0xff) as f32 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
}

/// The text color that reads on top of `accent`.
#[must_use]
pub fn readable_on(accent: u32) -> u32 {
    if luminance(accent) > LIGHT_LUMINANCE {
        ON_ACCENT
    } else {
        ON_DARK_ACCENT
    }
}

/// The current palette.
#[must_use]
pub fn palette(cx: &App) -> Palette {
    *cx.global::<Palette>()
}

/// `0xRRGGBB` as a color.
#[must_use]
pub fn color(hex: u32) -> Hsla {
    Hsla::from(rgb(hex))
}

/// `0xRRGGBB` as a CSS-style hex string.
#[must_use]
pub fn hex(value: u32) -> String {
    format!("#{value:06x}")
}

/// Installs the palette for `surfaces` and `accent` and repaints every window.
///
/// The kit's components (the search field, menus, tooltips) take their colors
/// from the same palette, so they match the rest of the interface.
pub fn apply(surfaces: Surfaces, accent: u32, cx: &mut App) {
    install(
        Palette::new(surfaces, accent),
        surfaces == Surfaces::Light,
        cx,
    );
}

/// Installs the palette `config` asks for: its active custom theme, else its surfaces.
///
/// `dynamic_accent` replaces the configured accent, for the color taken from
/// the playing track's cover.
pub fn apply_config(config: &Config, dynamic_accent: Option<u32>, cx: &mut App) {
    match config.interface.custom_theme() {
        Some(custom) => install(Palette::custom(custom, dynamic_accent), custom.light, cx),
        None => apply(config.theme, dynamic_accent.unwrap_or(config.accent), cx),
    }
}

/// Makes `palette` current, for light or dark surfaces, and repaints every window.
fn install(palette: Palette, light: bool, cx: &mut App) {
    cx.set_global(palette);
    let mode = if light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    Theme::update(cx, |theme| theme.mode = mode);
    Theme::update(cx, |theme| {
        theme.font_family = FONT.into();
        theme.font_size = px(crate::tokens::TEXT);
        theme.radius = px(crate::tokens::RADIUS);
        theme.radius_lg = px(crate::tokens::RADIUS);
        theme.window_radius = px(crate::tokens::RADIUS_WINDOW);
        theme.shadow = true;
        theme.focus_ring = false;
        let colors = &mut theme.colors;
        colors.background = palette.bg;
        colors.foreground = palette.fg;
        colors.muted_foreground = palette.fg2;
        colors.border = palette.line;
        // A faint light edge separates the dark window from a dark desktop.
        colors.window_border = palette.fg.alpha(0.14);
        colors.input = palette.line;
        colors.ring = palette.accent;
        colors.caret = palette.accent;
        colors.selection = palette.accent.alpha(0.3);
        colors.accent = palette.bg4;
        colors.accent_foreground = palette.fg;
        colors.primary = palette.accent;
        colors.primary_hover = palette.accent.alpha(0.9);
        colors.primary_active = palette.accent.alpha(0.8);
        colors.primary_foreground = palette.on_accent;
        colors.popover = palette.bg3;
        colors.popover_foreground = palette.fg;
        colors.secondary = palette.bg3;
        colors.secondary_hover = palette.bg4;
        colors.secondary_active = palette.bg4;
        colors.secondary_foreground = palette.fg;
        colors.muted = palette.bg3;
        colors.list = palette.bg3;
        colors.list_hover = palette.bg4;
        colors.list_active = palette.accent.alpha(0.14);
        colors.list_active_border = palette.accent;
        colors.scrollbar = Hsla::transparent_black();
        colors.scrollbar_thumb = palette.fg.alpha(0.18);
        colors.scrollbar_thumb_hover = palette.fg.alpha(0.3);
        colors.overlay = Hsla::from(Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.4,
        });
    });
}
