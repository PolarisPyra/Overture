//! The accent color taken from the playing track's cover, and theme switching.

// Rust guideline compliant 2026-10-09

use std::{collections::HashMap, path::PathBuf};

use gpui::{AsyncApp, Context, WeakEntity};
use overture_library::{TrackId, load_cover};
use overture_system::settings::CustomTheme;

use super::Store;
use crate::theme;

/// Edge of the cover thumbnail sampled for the accent, in pixels.
const SAMPLE_EDGE: u32 = 48;
/// Hue buckets of the color histogram.
const HUE_BUCKETS: usize = 24;
/// Saturation below which a pixel counts as gray.
const GRAY_SATURATION: f32 = 0.10;
/// Brightness below which a pixel counts as black.
const DARK_VALUE: f32 = 0.18;
/// Share of colorful weight below which a cover counts as colorless.
const MIN_COLORFUL: f32 = 0.005;
/// Least saturation of a derived accent.
const ACCENT_SATURATION: f32 = 0.55;
/// Lightness range of a derived accent, readable on dark and light surfaces.
const ACCENT_LIGHTNESS: (f32, f32) = (0.55, 0.68);
/// Covers whose accent is kept before the cache starts over.
const CACHE_LIMIT: usize = 256;

/// The accent of the playing cover and the covers sampled so far.
#[derive(Debug, Default)]
pub(super) struct AccentState {
    /// Accent of the playing cover; `None` when it has no clear color.
    current: Option<u32>,
    /// Track awaiting the background artwork lookup.
    requested: Option<TrackId>,
    /// The cover file followed now.
    source: Option<PathBuf>,
    /// Accents found so far by cover file.
    found: HashMap<PathBuf, Option<u32>>,
}

impl Store {
    /// Cover color for the player, independent of the window theme.
    pub(crate) fn cover_accent(&self) -> Option<u32> {
        self.shell.accent.current
    }

    /// The audio file whose cover stands for the playing track.
    pub(crate) fn playing_cover_source(&self) -> Option<&std::path::Path> {
        self.shell.accent.source.as_deref()
    }

    /// The accent taken from the playing cover, when the dynamic theme is on and it has one.
    #[must_use]
    pub fn dynamic_accent(&self) -> Option<u32> {
        self.config
            .interface
            .dynamic_theme
            .then_some(self.shell.accent.current)
            .flatten()
    }

    /// Turns the accent taken from the playing cover on or off.
    pub fn set_dynamic_theme(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.config.interface.dynamic_theme == enabled {
            return;
        }
        self.config.interface.dynamic_theme = enabled;
        self.save_later(cx);
        self.refresh_theme(cx);
        cx.notify();
    }

    /// Adds `theme`, or replaces the custom theme with its name, and makes it active.
    pub fn save_custom_theme(&mut self, theme: CustomTheme, cx: &mut Context<Self>) {
        let interface = &mut self.config.interface;
        interface.active_custom_theme = Some(theme.name.clone());
        match interface
            .custom_themes
            .iter_mut()
            .find(|existing| existing.name == theme.name)
        {
            Some(existing) => *existing = theme,
            None => interface.custom_themes.push(theme),
        }
        self.save_later(cx);
        self.refresh_theme(cx);
        cx.notify();
    }

    /// Deletes the custom theme named `name`, going back to the built-in theme if it was active.
    pub fn delete_custom_theme(&mut self, name: &str, cx: &mut Context<Self>) {
        let interface = &mut self.config.interface;
        interface.custom_themes.retain(|theme| theme.name != name);
        if interface.active_custom_theme.as_deref() == Some(name) {
            interface.active_custom_theme = None;
        }
        self.save_later(cx);
        self.refresh_theme(cx);
        cx.notify();
    }

    /// Uses the custom theme named `name`, or the built-in theme for `None`.
    pub fn set_active_custom_theme(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let interface = &mut self.config.interface;
        let name = name.filter(|name| {
            interface
                .custom_themes
                .iter()
                .any(|theme| &theme.name == name)
        });
        if interface.active_custom_theme == name {
            return;
        }
        interface.active_custom_theme = name;
        self.save_later(cx);
        self.refresh_theme(cx);
        cx.notify();
    }

    /// Installs the palette for the settings and the playing cover.
    pub(super) fn refresh_theme(&mut self, cx: &mut Context<Self>) {
        theme::apply_config(&self.config, self.dynamic_accent(), cx);
        cx.refresh_windows();
    }

    /// Takes the accent from the cover of `track` in the background.
    pub(super) fn follow_cover(&mut self, track: Option<TrackId>, cx: &mut Context<Self>) {
        let index = track.and_then(|id| self.library.index_of(id));
        let source = index.and_then(|i| self.cover_source(i));
        let state = &mut self.shell.accent;
        state.requested = track;
        state.source.clone_from(&source);
        let Some(source) = source else {
            self.set_current_accent(None, cx);
            return;
        };
        if let Some(&accent) = state.found.get(&source) {
            self.set_current_accent(accent, cx);
            return;
        }
        let playing = index.map(|i| self.library.tracks[i].path.clone());
        self.set_current_accent(None, cx);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    // Keep album artwork consistent unless the first file has no usable art.
                    let (path, cover) = if let Some(cover) = load_cover(&source, SAMPLE_EDGE) {
                        (source, cover)
                    } else {
                        let path = playing.filter(|path| path != &source)?;
                        let cover = load_cover(&path, SAMPLE_EDGE)?;
                        (path, cover)
                    };
                    Some((path, dominant_accent(&cover.bgra)))
                })
                .await;
            let Some((path, accent)) = result else { return };
            let _ = this.update(cx, |store, cx| {
                let state = &mut store.shell.accent;
                if state.found.len() >= CACHE_LIMIT {
                    state.found.clear();
                }
                state.found.insert(path.clone(), accent);
                if state.requested == track {
                    if state.source.as_ref() != Some(&path) {
                        state.source = Some(path);
                        cx.notify();
                    }
                    store.set_current_accent(accent, cx);
                }
            });
        })
        .detach();
    }

    /// Switches to `accent` when it differs from the current one.
    fn set_current_accent(&mut self, accent: Option<u32>, cx: &mut Context<Self>) {
        if self.shell.accent.current != accent {
            self.shell.accent.current = accent;
            if self.config.interface.dynamic_theme {
                self.refresh_theme(cx);
            }
            cx.notify();
        }
    }
}

/// A readable accent from the most common vivid hue in `bgra` pixels.
///
/// Returns `None` when the image is mostly gray, black or white.
#[must_use]
pub(crate) fn dominant_accent(bgra: &[u8]) -> Option<u32> {
    let mut weight = [0.0_f32; HUE_BUCKETS];
    let mut sums = [[0.0_f32; 3]; HUE_BUCKETS];
    let mut pixels = 0_usize;
    for pixel in bgra.chunks_exact(4) {
        if pixel[3] == 0 {
            continue;
        }
        let rgb = [pixel[2], pixel[1], pixel[0]].map(|channel| f32::from(channel) / 255.0);
        pixels += 1;
        let max = rgb[0].max(rgb[1]).max(rgb[2]);
        let min = rgb[0].min(rgb[1]).min(rgb[2]);
        let saturation = if max > 0.0 { (max - min) / max } else { 0.0 };
        if saturation < GRAY_SATURATION || max < DARK_VALUE {
            continue;
        }
        let bucket = hue_bucket(rgb, max, min);
        // Vivid, bright pixels say more about the cover's color than dull ones.
        let w = saturation * max;
        weight[bucket] += w;
        for (sum, channel) in sums[bucket].iter_mut().zip(rgb) {
            *sum += channel * w;
        }
    }
    let total: f32 = weight.iter().sum();
    #[expect(clippy::cast_precision_loss, reason = "pixel counts are small")]
    let colorful = total / pixels.max(1) as f32;
    if colorful < MIN_COLORFUL {
        return None;
    }
    let (best, &best_weight) = weight
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))?;
    let rgb = sums[best].map(|sum| sum / best_weight);
    let (hue, saturation, lightness) = to_hsl(rgb);
    Some(from_hsl(
        hue,
        saturation.max(ACCENT_SATURATION),
        lightness.clamp(ACCENT_LIGHTNESS.0, ACCENT_LIGHTNESS.1),
    ))
}

/// The histogram bucket of the hue of `rgb`, whose largest and smallest channels are given.
fn hue_bucket(rgb: [f32; 3], max: f32, min: f32) -> usize {
    let hue = hue_of(rgb, max, min);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "hue is in 0..1, so the bucket fits"
    )]
    let bucket = (hue * HUE_BUCKETS as f32) as usize;
    bucket.min(HUE_BUCKETS - 1)
}

/// The hue of `rgb` from 0 to 1.
fn hue_of([r, g, b]: [f32; 3], max: f32, min: f32) -> f32 {
    let delta = max - min;
    if delta <= f32::EPSILON {
        return 0.0;
    }
    let sixths = if (max - r).abs() <= f32::EPSILON {
        ((g - b) / delta).rem_euclid(6.0)
    } else if (max - g).abs() <= f32::EPSILON {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    sixths / 6.0
}

/// Hue, saturation and lightness of `rgb`, each from 0 to 1.
fn to_hsl(rgb: [f32; 3]) -> (f32, f32, f32) {
    let max = rgb[0].max(rgb[1]).max(rgb[2]);
    let min = rgb[0].min(rgb[1]).min(rgb[2]);
    let lightness = f32::midpoint(max, min);
    let delta = max - min;
    let saturation = if delta <= f32::EPSILON {
        0.0
    } else {
        delta / (1.0 - (2.0 * lightness - 1.0).abs())
    };
    (hue_of(rgb, max, min), saturation.min(1.0), lightness)
}

/// The `0xRRGGBB` color with hue, saturation and lightness from 0 to 1.
fn from_hsl(hue: f32, saturation: f32, lightness: f32) -> u32 {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sixths = hue * 6.0;
    let second = chroma * (1.0 - (sixths.rem_euclid(2.0) - 1.0).abs());
    let (r, g, b) = match sixths {
        h if h < 1.0 => (chroma, second, 0.0),
        h if h < 2.0 => (second, chroma, 0.0),
        h if h < 3.0 => (0.0, chroma, second),
        h if h < 4.0 => (0.0, second, chroma),
        h if h < 5.0 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let offset = lightness - chroma / 2.0;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "channels are clamped to 0..=255 first"
    )]
    let channel = |value: f32| ((value + offset).clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(r) << 16) | (channel(g) << 8) | channel(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A BGRA image of `count` pixels of `rgb` followed by `rest` pixels of `other`.
    fn image(rgb: u32, count: usize, other: u32, rest: usize) -> Vec<u8> {
        let pixel = |hex: u32| {
            let [_, r, g, b] = hex.to_be_bytes();
            [b, g, r, 255]
        };
        std::iter::repeat_n(pixel(rgb), count)
            .chain(std::iter::repeat_n(pixel(other), rest))
            .flatten()
            .collect()
    }

    fn hue(hex: u32) -> f32 {
        let [_, r, g, b] = hex.to_be_bytes();
        to_hsl([r, g, b].map(|c| f32::from(c) / 255.0)).0
    }

    #[test]
    fn gray_covers_have_no_accent() {
        assert_eq!(
            dominant_accent(&image(0x80_8080, 100, 0x10_1010, 100)),
            None
        );
        assert_eq!(dominant_accent(&[]), None);
    }

    #[test]
    fn muted_gold_details_survive_a_neutral_background() {
        let accent = dominant_accent(&image(0xc5_b9a2, 8, 0xde_dede, 92)).unwrap();
        assert!((0.08..0.15).contains(&hue(accent)));
        assert_eq!(dominant_accent(&image(0x80_8080, 999, 0xff_0000, 1)), None);
    }

    #[test]
    fn the_vivid_hue_wins_over_gray() {
        let accent = dominant_accent(&image(0xd0_2020, 30, 0x60_6060, 70)).unwrap();
        assert!(
            hue(accent) < 0.02 || hue(accent) > 0.98,
            "{accent:06x} is not red"
        );
    }

    #[test]
    fn the_more_common_hue_wins() {
        let accent = dominant_accent(&image(0x20_40e0, 60, 0x20_c040, 40)).unwrap();
        let h = hue(accent);
        assert!((0.6..0.7).contains(&h), "{accent:06x} is not blue");
    }

    #[test]
    fn accents_stay_readable() {
        let accent = dominant_accent(&image(0x30_0008, 100, 0, 0)).unwrap();
        let [_, r, g, b] = accent.to_be_bytes();
        let (_, saturation, lightness) = to_hsl([r, g, b].map(|c| f32::from(c) / 255.0));
        assert!(saturation >= ACCENT_SATURATION - 0.02);
        assert!((ACCENT_LIGHTNESS.0 - 0.01..=ACCENT_LIGHTNESS.1 + 0.01).contains(&lightness));
    }

    #[test]
    fn hsl_round_trips() {
        for hex in [0xff_0000, 0x00_ff00, 0x00_00ff, 0x33_6699, 0xcc_8844] {
            let [_, r, g, b] = u32::to_be_bytes(hex);
            let (h, s, l) = to_hsl([r, g, b].map(|c| f32::from(c) / 255.0));
            assert_eq!(from_hsl(h, s, l), hex);
        }
    }
}
