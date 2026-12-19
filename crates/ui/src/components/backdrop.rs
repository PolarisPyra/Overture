//! The vibrant, slowly drifting album-art mesh backdrop behind the lyrics.
//!
//! Four distinct colors are sampled from the cover (preserving vivid accents
//! instead of averaging complementary hues into mud) and rendered into three
//! soft gradient textures on a background thread. The view stretches those
//! layers larger than the panel and drifts them along independent paths so the
//! colors swirl smoothly without ever exposing a texture border.

// Rust guideline compliant 2026-10-09

use std::{path::Path, sync::Arc};

use gpui::RenderImage;
use image::{Frame, RgbaImage};
use overture_library::load_cover;

/// Edge of the cover sample, in pixels.
const SAMPLE_EDGE: u32 = 48;
/// Edge of each gradient layer, in pixels; the GPU interpolates it smoothly.
const LAYER_EDGE: u32 = 96;
/// Histogram bins per RGB channel when clustering cover colors.
const BINS: usize = 12;

/// An RGB color with channels in `0.0..=1.0`.
type Rgb = [f32; 3];

/// Four gradient textures built from one cover or accent color, to stack and drift.
#[derive(Debug)]
pub struct Backdrop {
    /// The layers, bottom first: an opaque base mesh and three transparent orb sheets.
    pub layers: [Arc<RenderImage>; 4],
}

impl Backdrop {
    /// The backdrop for the cover of the track at `path`.
    ///
    /// Returns `None` when the track has no readable cover.
    #[must_use]
    pub fn for_cover(path: &Path) -> Option<Self> {
        let cover = load_cover(path, SAMPLE_EDGE)?;
        let sample = RgbaImage::from_raw(cover.size, cover.size, cover.bgra)?;
        let (base, orbs) = extract_palette(&sample);
        Some(Self::from_palette(base, orbs))
    }

    /// A backdrop built around one `0xRRGGBB` color, for tracks without a cover.    #[must_use]
    pub fn for_color(rgb: u32) -> Self {
        let [_, r, g, b] = rgb.to_be_bytes();
        let primary = [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        ];
        let (h, s, l) = rgb_to_hsl(primary);
        let sat = if s > 0.06 { s.clamp(0.45, 0.85) } else { s };
        let base = hsl_to_rgb(h, (sat * 0.72).min(0.70), 0.14);
        let orbs = [
            hsl_to_rgb(h, sat, l.clamp(0.40, 0.56)),
            hsl_to_rgb((h + 0.12).rem_euclid(1.0), sat, 0.46),
            hsl_to_rgb((h - 0.11).rem_euclid(1.0), (sat * 0.92).min(0.88), 0.28),
            hsl_to_rgb((h + 0.24).rem_euclid(1.0), (sat * 0.90).min(0.90), 0.50),
        ];
        Self::from_palette(base, orbs)
    }

    /// Renders the base mesh and three drifting orb layers from `base` and four `orbs`.
    fn from_palette(base: Rgb, orbs: [Rgb; 4]) -> Self {
        let mesh = render_mesh(base, orbs);
        let sheet_a = render_orbs(
            (0.32, 0.34, 0.16, 0.92, orbs[0]),
            (0.68, 0.66, 0.17, 0.88, orbs[3]),
        );
        let sheet_b = render_orbs(
            (0.67, 0.32, 0.16, 0.90, orbs[1]),
            (0.33, 0.68, 0.18, 0.80, orbs[2]),
        );
        let sheet_c = render_orbs(
            (0.50, 0.28, 0.15, 0.76, orbs[3]),
            (0.48, 0.72, 0.16, 0.76, orbs[1]),
        );
        Self {
            layers: [mesh, sheet_a, sheet_b, sheet_c]
                .map(|layer| Arc::new(RenderImage::new([Frame::new(layer)]))),
        }
    }
}

/// Extracts a deep base color and four distinct, vibrant colors from a BGRA cover sample.
fn extract_palette(sample: &RgbaImage) -> (Rgb, [Rgb; 4]) {
    let mut bins = vec![([0.0_f32; 3], 0_u32); BINS * BINS * BINS];
    let mut all_sum = [0.0_f32; 3];
    let mut all_count = 0_u32;

    for pixel in sample.pixels() {
        let [b, g, r, a] = pixel.0;
        if a < 128 {
            continue;
        }
        let rgb = [
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
        ];
        all_sum[0] += rgb[0];
        all_sum[1] += rgb[1];
        all_sum[2] += rgb[2];
        all_count += 1;

        let idx = bin_index(r, g, b);
        let entry = &mut bins[idx];
        entry.0[0] += rgb[0];
        entry.0[1] += rgb[1];
        entry.0[2] += rgb[2];
        entry.1 += 1;
    }

    let mean = if all_count > 0 {
        #[expect(clippy::cast_precision_loss, reason = "small sample count")]
        let inv = 1.0 / all_count as f32;
        [all_sum[0] * inv, all_sum[1] * inv, all_sum[2] * inv]
    } else {
        [0.18, 0.18, 0.22]
    };

    // Score each populated bucket, favoring vivid midtones without ignoring large regions.
    let mut candidates: Vec<(Rgb, f32)> = Vec::new();
    for (sum, count) in bins {
        if count == 0 {
            continue;
        }
        #[expect(clippy::cast_precision_loss, reason = "small bucket count")]
        let inv = 1.0 / count as f32;
        let rgb = [sum[0] * inv, sum[1] * inv, sum[2] * inv];
        let (_, s, l) = rgb_to_hsl(rgb);
        // Skip near-black and near-white pixels when richer tones exist.
        if !(0.07..=0.93).contains(&l) {
            continue;
        }
        #[expect(clippy::cast_precision_loss, reason = "small bucket count")]
        let pop = (count as f32).sqrt();
        let chroma = 0.22 + 2.6 * s * s;
        let midtone = 1.0 - ((l - 0.5).abs() * 1.4).min(0.72);
        candidates.push((rgb, pop * chroma * midtone));
    }

    if candidates.is_empty() {
        candidates.push((mean, 1.0));
    }

    // Greedy farthest-point selection picks up to 4 distinct cover colors.
    let mut chosen: Vec<Rgb> = Vec::with_capacity(4);
    if let Some(&(first, _)) = candidates.iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
        chosen.push(first);
    }
    while chosen.len() < 4 {
        let best = candidates
            .iter()
            .filter_map(|&(rgb, weight)| {
                let min_dist = chosen
                    .iter()
                    .map(|&other| color_distance(rgb, other))
                    .fold(f32::INFINITY, f32::min);
                (min_dist > 0.14).then_some((rgb, weight * min_dist.powf(1.6)))
            })
            .max_by(|a, b| a.1.total_cmp(&b.1));
        match best {
            Some((rgb, _)) => chosen.push(rgb),
            None => break,
        }
    }

    // Fill any remaining slots with tasteful hue/lightness variations of the dominant tone.
    let seed = chosen.first().copied().unwrap_or(mean);
    let (sh, ss, sl) = rgb_to_hsl(seed);
    let fallbacks = [
        hsl_to_rgb(
            (sh + 0.09).rem_euclid(1.0),
            ss,
            (sl + 0.08).clamp(0.26, 0.56),
        ),
        hsl_to_rgb(
            (sh - 0.09).rem_euclid(1.0),
            ss,
            (sl - 0.10).clamp(0.20, 0.44),
        ),
        hsl_to_rgb(
            (sh + 0.18).rem_euclid(1.0),
            (ss * 0.85).min(0.85),
            (sl + 0.12).clamp(0.32, 0.58),
        ),
    ];
    let mut fb = fallbacks.into_iter();
    while chosen.len() < 4 {
        chosen.push(fb.next().unwrap_or(seed));
    }

    // Grade the four orbs into distinct, luminous, readable ranges (white text on top stays crisp).
    let ranges = [
        (0.38, 0.56), // primary glow
        (0.36, 0.55), // contrasting glow
        (0.20, 0.34), // deeper shadow-tone
        (0.42, 0.58), // highlight accent
    ];
    let mut orbs = [seed; 4];
    for i in 0..4 {
        orbs[i] = grade_color(chosen[i], ranges[i].0, ranges[i].1);
    }

    // Base anchor color: deep, rich version of the cover's average/dominant hue so orbs pop.
    let (bh, bs, bl) = rgb_to_hsl(mean);
    let (_, cs, _) = rgb_to_hsl(chosen[0]);
    let base_sat = if bs > 0.08 || cs > 0.12 {
        bs.max(cs * 0.70).clamp(0.30, 0.75)
    } else {
        bs.min(0.10)
    };
    let base_hue = if bs > 0.08 { bh } else { sh };
    let base = hsl_to_rgb(base_hue, base_sat, (bl * 0.36).clamp(0.10, 0.17));

    (base, orbs)
}

/// Grades one color so vivid covers pop and bright/washed-out covers stay readable under white text.
fn grade_color(rgb: Rgb, min_l: f32, max_l: f32) -> Rgb {
    let (h, s, l) = rgb_to_hsl(rgb);
    let graded_s = if s > 0.07 {
        (s * 1.44 + 0.12).clamp(0.32, 0.94)
    } else {
        // Keep monochrome/neutral covers classy rather than inventing a tint.
        s.min(0.08)
    };
    // Keep neutral grays slightly darker so bright white covers remain high-contrast.
    let cap_l = if graded_s < 0.12 {
        max_l.min(0.42)
    } else {
        max_l
    };
    let graded_l = l.clamp(min_l.min(cap_l), cap_l);
    hsl_to_rgb(h, graded_s, graded_l)
}

/// Renders an opaque 4-lobe organic gradient mesh over `base`.
fn render_mesh(base: Rgb, orbs: [Rgb; 4]) -> RgbaImage {
    let lobes = [
        (0.24_f32, 0.24_f32, 0.22_f32, orbs[0]),
        (0.76, 0.27, 0.22, orbs[1]),
        (0.27, 0.76, 0.23, orbs[2]),
        (0.74, 0.74, 0.22, orbs[3]),
    ];
    let mut image = RgbaImage::new(LAYER_EDGE, LAYER_EDGE);
    #[expect(clippy::cast_precision_loss, reason = "small texture")]
    let inv = 1.0 / LAYER_EDGE as f32;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        #[expect(clippy::cast_precision_loss, reason = "small texture")]
        let u = (x as f32 + 0.5) * inv;
        #[expect(clippy::cast_precision_loss, reason = "small texture")]
        let v = (y as f32 + 0.5) * inv;

        let mut acc = [base[0] * 0.55, base[1] * 0.55, base[2] * 0.55];
        let mut total = 0.55_f32;
        for (cx, cy, sigma, color) in lobes {
            let d2 = (u - cx).mul_add(u - cx, (v - cy) * (v - cy));
            let w = (-d2 / (2.0 * sigma * sigma)).exp();
            acc[0] += color[0] * w;
            acc[1] += color[1] * w;
            acc[2] += color[2] * w;
            total += w;
        }
        let r = to_channel(acc[0] / total * 255.0);
        let g = to_channel(acc[1] / total * 255.0);
        let b = to_channel(acc[2] / total * 255.0);
        // Pixels are stored in straight BGRA order for GPUI.
        pixel.0 = [b, g, r, 255];
    }
    image
}

/// Renders a transparent layer holding two soft Gaussian color orbs in straight BGRA.
fn render_orbs(first: (f32, f32, f32, f32, Rgb), second: (f32, f32, f32, f32, Rgb)) -> RgbaImage {
    let mut image = RgbaImage::new(LAYER_EDGE, LAYER_EDGE);
    #[expect(clippy::cast_precision_loss, reason = "small texture")]
    let inv = 1.0 / LAYER_EDGE as f32;
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        #[expect(clippy::cast_precision_loss, reason = "small texture")]
        let u = (x as f32 + 0.5) * inv;
        #[expect(clippy::cast_precision_loss, reason = "small texture")]
        let v = (y as f32 + 0.5) * inv;

        let w1 = gaussian(u, v, first.0, first.1, first.2) * first.3;
        let w2 = gaussian(u, v, second.0, second.1, second.2) * second.3;
        // Fade cleanly to zero near the texture border so no hard edge exists in the sheet.
        let edge_u = (u.min(1.0 - u) / 0.14).clamp(0.0, 1.0);
        let edge_v = (v.min(1.0 - v) / 0.14).clamp(0.0, 1.0);
        let border = smooth(edge_u) * smooth(edge_v);

        let alpha = (w1 + w2 - w1 * w2).clamp(0.0, 0.88) * border;
        let sum = (w1 + w2).max(1e-5);
        let r = (first.4[0] * w1 + second.4[0] * w2) / sum;
        let g = (first.4[1] * w1 + second.4[1] * w2) / sum;
        let b = (first.4[2] * w1 + second.4[2] * w2) / sum;
        pixel.0 = [
            to_channel(b * 255.0),
            to_channel(g * 255.0),
            to_channel(r * 255.0),
            to_channel(alpha * 255.0),
        ];
    }
    image
}

/// 2D Gaussian weight centered at `(cx, cy)` with standard deviation `sigma`.
fn gaussian(u: f32, v: f32, cx: f32, cy: f32, sigma: f32) -> f32 {
    let d2 = (u - cx).mul_add(u - cx, (v - cy) * (v - cy));
    (-d2 / (2.0 * sigma * sigma)).exp()
}

/// Smoothstep easing of `t` from 0 to 1.
fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// Histogram bucket index for an 8-bit RGB triple.
fn bin_index(r: u8, g: u8, b: u8) -> usize {
    let q = |c: u8| ((usize::from(c) * BINS) / 256).min(BINS - 1);
    (q(r) * BINS + q(g)) * BINS + q(b)
}

/// Perceptual weighted distance between two `0..=1` RGB colors.
fn color_distance(a: Rgb, b: Rgb) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (2.0 * dr * dr + 4.0 * dg * dg + 3.0 * db * db).sqrt() / 3.0
}

/// Converts `0..=1` RGB to `(hue, saturation, lightness)` in `0..=1`.
fn rgb_to_hsl([r, g, b]: Rgb) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let delta = max - min;
    if delta < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = delta / (1.0 - (2.0 * l - 1.0).abs()).max(1e-5);
    let h = if (max - r).abs() < 1e-5 {
        ((g - b) / delta).rem_euclid(6.0)
    } else if (max - g).abs() < 1e-5 {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    } / 6.0;
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

/// Converts `(hue, saturation, lightness)` in `0..=1` back to `0..=1` RGB.
fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgb {
    if s <= 1e-5 {
        return [l, l, l];
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let channel = |mut t: f32| {
        t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    [channel(h + 1.0 / 3.0), channel(h), channel(h - 1.0 / 3.0)]
}

/// A color channel from 0 to 255, rounded.
fn to_channel(value: f32) -> u8 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=255 first"
    )]
    let channel = value.clamp(0.0, 255.0).round() as u8;
    channel
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bright_covers_are_toned_down() {
        let sample = RgbaImage::from_pixel(16, 16, image::Rgba([250, 250, 250, 255]));
        let (base, orbs) = extract_palette(&sample);
        assert!(base[0] < 0.35 && base[1] < 0.35 && base[2] < 0.35);
        for orb in orbs {
            assert!(orb[0] < 0.55 && orb[1] < 0.55 && orb[2] < 0.55, "{orb:?}");
        }
    }

    #[test]
    fn colorful_covers_keep_distinct_hues() {
        // Left half fiery orange (BGRA), right half electric blue (BGRA).
        let mut sample = RgbaImage::new(24, 24);
        for (x, _, pixel) in sample.enumerate_pixels_mut() {
            pixel.0 = if x < 12 {
                [25, 110, 240, 255]
            } else {
                [235, 130, 25, 255]
            };
        }
        let (_, orbs) = extract_palette(&sample);
        let max_sep = orbs
            .iter()
            .flat_map(|a| orbs.iter().map(move |b| color_distance(*a, *b)))
            .fold(0.0_f32, f32::max);
        assert!(max_sep > 0.35, "expected distinct hues, got {orbs:?}");
    }

    #[test]
    fn color_backdrops_have_four_layers() {
        let backdrop = Backdrop::for_color(0x33_66cc);
        assert_eq!(backdrop.layers.len(), 4);
        for layer in &backdrop.layers {
            assert_eq!(layer.size(0).width.0, i32::try_from(LAYER_EDGE).unwrap());
        }
    }

    #[test]
    fn orb_sheets_are_transparent_at_borders() {
        let sheet = render_orbs(
            (0.35, 0.35, 0.19, 0.84, [0.9, 0.4, 0.1]),
            (0.66, 0.65, 0.20, 0.80, [0.1, 0.5, 0.9]),
        );
        assert_eq!(sheet.get_pixel(0, 0).0[3], 0);
        assert_eq!(sheet.get_pixel(LAYER_EDGE / 2, 0).0[3], 0);
        assert!(sheet.get_pixel(LAYER_EDGE / 3, LAYER_EDGE / 3).0[3] > 140);
    }
}
