//! The now-playing jacket drawn as a compact disc that spins while music plays.
//!
//! GPUI cannot rotate an image when it paints it, so the cover is rotated ahead
//! of time into [`FRAMES`] copies and the disc shows the copy nearest its angle.

// Rust guideline compliant 2026-10-09

use std::{
    f32::consts::TAU,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    Context, ImageId, IntoElement, ParentElement as _, Render, RenderImage, Styled as _, Task,
    Window, div, px,
};
use image::{Frame, RgbaImage};

use crate::{
    components::artwork::cover,
    theme::{Palette, palette},
};

/// Rotated copies of the cover in one turn.
///
/// One copy for every frame a 120 Hz display draws during a [`TURN`], so the
/// disc moves on each frame instead of holding a copy for several. The copies
/// of a 2x disc take about 45 MiB. A multiple of four, as each quarter turn is
/// the one before turned by a right angle.
const FRAMES: usize = 480;
/// Time the disc takes to turn once.
const TURN: Duration = Duration::from_secs(4);
/// Bytes in a pixel of a cover.
const CHANNELS: usize = 4;

/// The disc in the player bar, turning while a track plays.
///
/// It is a view of its own so that each frame of the spin only notifies the disc.
#[derive(Default)]
pub struct Disc {
    /// The upright cover, shown until the first rotated copies are ready.
    cover: Option<Arc<RenderImage>>,
    /// Diameter in logical pixels.
    edge: f32,
    /// Diameter in physical pixels, the size new copies are made at.
    pixels: u32,
    playing: bool,
    /// The cover turned through one revolution, or empty before any is made.
    ///
    /// These stay on the disc while copies of a newer cover are made, so the
    /// spin carries on through a track change or a sharper cover arriving.
    frames: Vec<Arc<RenderImage>>,
    /// The cover and size `frames` were made from.
    frames_of: Option<Copies>,
    /// The cover and size of the copies being made.
    making: Option<Copies>,
    /// Copies of an earlier cover, to remove from the sprite atlas.
    stale: Vec<Arc<RenderImage>>,
    rotating: Option<Task<()>>,
    /// How far the disc has turned, as a share of one revolution.
    turns: f32,
    /// When `turns` was last advanced, while the disc spins.
    tick: Option<Instant>,
}

/// Which cover a set of rotated copies shows, and at what diameter in physical pixels.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Copies(ImageId, u32);

impl std::fmt::Debug for Disc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disc")
            .field("edge", &self.edge)
            .field("playing", &self.playing)
            .field("turns", &self.turns)
            .finish_non_exhaustive()
    }
}

impl Disc {
    /// Sets what the disc shows: `cover` at `edge` logical pixels, spinning while `playing`.
    ///
    /// `scale` is the window's scale factor. A pause keeps the disc at the angle
    /// it reached. While `cover` is `None`, as it is while a track's cover
    /// loads, the disc keeps showing and turning the last cover it had.
    pub fn set(
        &mut self,
        cover: Option<Arc<RenderImage>>,
        edge: f32,
        playing: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a disc's diameter is a small positive number of pixels"
        )]
        let pixels = (edge * scale).ceil().max(0.) as u32;
        if playing != self.playing || edge != self.edge {
            self.playing = playing;
            self.edge = edge;
            cx.notify();
        }
        self.pixels = pixels;
        let Some(image) = cover else {
            return;
        };
        let copies = Copies(image.id, pixels);
        if self.cover.as_ref().is_none_or(|shown| shown.id != image.id) {
            self.cover = Some(Arc::clone(&image));
            cx.notify();
        }
        if self.frames_of == Some(copies) || self.making == Some(copies) {
            return;
        }
        self.making = Some(copies);
        self.rotating = image.as_bytes(0).and_then(|bytes| {
            let source = bytes.to_vec();
            let side = u32::try_from(image.size(0).width.0).ok()?;
            Some(cx.spawn(async move |this, cx| {
                let frames = cx
                    .background_executor()
                    .spawn(async move { rotations(&source, side, pixels) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    // A newer cover may have been asked for while these were made.
                    if this.making != Some(copies) {
                        return;
                    }
                    this.making = None;
                    this.rotating = None;
                    if frames.is_empty() {
                        return;
                    }
                    this.stale.append(&mut this.frames);
                    this.frames = frames;
                    this.frames_of = Some(copies);
                    cx.notify();
                });
            }))
        });
        if self.rotating.is_none() {
            self.making = None;
        }
    }

    /// Empties the disc and lets go of its rotated copies.
    ///
    /// For when nothing is loaded, or the player bar shows a flat cover instead.
    pub fn clear(&mut self, edge: f32, cx: &mut Context<Self>) {
        self.edge = edge;
        if self.cover.is_none() && self.frames.is_empty() && self.making.is_none() {
            return;
        }
        self.stale.append(&mut self.frames);
        self.cover = None;
        self.frames_of = None;
        self.making = None;
        self.rotating = None;
        self.playing = false;
        self.turns = 0.;
        self.tick = None;
        cx.notify();
    }
}

impl Render for Disc {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for image in self.stale.drain(..) {
            let _ = window.drop_image(image);
        }
        // Until the first copies exist the upright cover shows, so the angle
        // waits at zero; the spin then starts from where the cover already is.
        if self.playing && !self.frames.is_empty() && !cx.reduce_motion() {
            let now = Instant::now();
            if let Some(tick) = self.tick {
                let turned = now.duration_since(tick).as_secs_f32() / TURN.as_secs_f32();
                self.turns = (self.turns + turned).fract();
            }
            self.tick = Some(now);
            window.request_animation_frame();
        } else {
            self.tick = None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "turns is in 0..1, so the product is in 0..=FRAMES"
        )]
        let index = (self.turns * FRAMES as f32) as usize;
        let image = self
            .frames
            .get(index % FRAMES.max(1))
            .or(self.cover.as_ref())
            .cloned();
        let palette = palette(cx);
        disc(image, self.edge, &palette).into_any_element()
    }
}

/// The square BGRA cover `source`, `side` pixels wide, turned through one revolution.
///
/// Each copy is `pixels` wide and holds the cover scaled to fit and turned
/// clockwise by its share of the revolution. Pixels outside the disc are left
/// clear. Returns nothing when `source` is not a `side` by `side` image.
///
/// Only the first quarter turn is resampled, spread over the machine's cores;
/// the other three quarters are those copies turned by exact right angles,
/// which moves pixels without blending them.
fn rotations(source: &[u8], side: u32, pixels: u32) -> Vec<Arc<RenderImage>> {
    let (from, to) = (side as usize, pixels as usize);
    if from == 0 || to == 0 || source.len() != from * from * CHANNELS {
        return Vec::new();
    }
    let quarter = FRAMES / 4;
    let mut first = vec![Vec::new(); quarter];
    let workers = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .clamp(1, quarter);
    let share = quarter.div_ceil(workers);
    std::thread::scope(|scope| {
        for (chunk, slots) in first.chunks_mut(share).enumerate() {
            scope.spawn(move || {
                for (offset, slot) in slots.iter_mut().enumerate() {
                    *slot = turn(source, from, to, chunk * share + offset);
                }
            });
        }
    });
    let mut all = Vec::with_capacity(FRAMES);
    all.extend(first.iter().cloned());
    for _ in 1..4 {
        let next: Vec<Vec<u8>> = all[all.len() - quarter..]
            .iter()
            .map(|copy| quarter_turn(copy, to))
            .collect();
        all.extend(next);
    }
    all.into_iter()
        .filter_map(|bytes| {
            let turned = RgbaImage::from_raw(pixels, pixels, bytes)?;
            Some(Arc::new(RenderImage::new([Frame::new(turned)])))
        })
        .collect()
}

/// The square `to`-wide image `copy` turned a quarter turn clockwise.
fn quarter_turn(copy: &[u8], to: usize) -> Vec<u8> {
    let mut turned = vec![0_u8; copy.len()];
    for row in 0..to {
        for column in 0..to {
            // The pixel landing at (row, column) came from the left column, read upward.
            let from = ((to - 1 - column) * to + row) * CHANNELS;
            let into = (row * to + column) * CHANNELS;
            turned[into..into + CHANNELS].copy_from_slice(&copy[from..from + CHANNELS]);
        }
    }
    turned
}

/// Copy `frame` of the revolution: `source`, `from` pixels wide, scaled to `to` and turned.
fn turn(source: &[u8], from: usize, to: usize, frame: usize) -> Vec<u8> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "image sizes and frame counts are far below f32's exact range"
    )]
    let (ratio, half, center, last) = (
        from as f32 / to as f32,
        to as f32 / 2.,
        from as f32 / 2. - 0.5,
        (from - 1) as f32,
    );
    #[expect(
        clippy::cast_precision_loss,
        reason = "image sizes and frame counts are far below f32's exact range"
    )]
    let (sin, cos) = (frame as f32 / FRAMES as f32 * TAU).sin_cos();
    let mut turned = vec![0_u8; to * to * CHANNELS];
    for (index, pixel) in turned.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
        #[expect(
            clippy::cast_precision_loss,
            reason = "image sizes and frame counts are far below f32's exact range"
        )]
        let (x, y) = (
            (index % to) as f32 + 0.5 - half,
            (index / to) as f32 + 0.5 - half,
        );
        // One pixel past the rim, so the clip to a circle has an edge to blend.
        if x * x + y * y > (half + 1.) * (half + 1.) {
            continue;
        }
        // Where this pixel was before the turn, in the source's pixels.
        let column = ((x * cos + y * sin) * ratio + center).clamp(0., last);
        let row = ((y * cos - x * sin) * ratio + center).clamp(0., last);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "both are clamped to the source's pixels"
        )]
        let (left, top) = (column.floor() as usize, row.floor() as usize);
        let (right, bottom) = ((left + 1).min(from - 1), (top + 1).min(from - 1));
        #[expect(
            clippy::cast_precision_loss,
            reason = "image sizes and frame counts are far below f32's exact range"
        )]
        let (across, down) = (column - left as f32, row - top as f32);
        for (channel, value) in pixel.iter_mut().enumerate() {
            let at = |row: usize, column: usize| {
                f32::from(source[(row * from + column) * CHANNELS + channel])
            };
            let upper = at(top, left) + (at(top, right) - at(top, left)) * across;
            let lower = at(bottom, left) + (at(bottom, right) - at(bottom, left)) * across;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a blend of bytes rounds to a byte"
            )]
            {
                *value = (upper + (lower - upper) * down).round() as u8;
            }
        }
    }
    turned
}

/// A compact disc of diameter `edge` with `image` printed on it.
///
/// The clear hub, the center hole and the sheen are drawn over the image, so
/// they stay put while the image under them turns.
fn disc(image: Option<Arc<RenderImage>>, edge: f32, palette: &Palette) -> impl IntoElement {
    let white = |alpha: f32| gpui::hsla(0., 0., 1., alpha);
    // A ring or fill of diameter `share` of the disc, centered on it.
    let centered = |share: f32| {
        let diameter = (edge * share).round();
        div()
            .absolute()
            .top(px((edge - diameter) / 2.))
            .left(px((edge - diameter) / 2.))
            .size(px(diameter))
            .rounded(px(diameter / 2.))
    };
    let layer = || {
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .rounded(px(edge / 2.))
    };
    div()
        .relative()
        .flex_none()
        .size(px(edge))
        .rounded(px(edge / 2.))
        .shadow_md()
        .child(cover(image, edge, edge / 2., palette))
        // Light catching the upper left of the surface.
        .child(layer().bg(gpui::linear_gradient(
            135.,
            gpui::linear_color_stop(white(0.38), 0.),
            gpui::linear_color_stop(white(0.), 0.55),
        )))
        // Softer reflected white light along the opposite edge.
        .child(layer().bg(gpui::linear_gradient(
            135.,
            gpui::linear_color_stop(white(0.), 0.56),
            gpui::linear_color_stop(white(0.19), 1.),
        )))
        // The disc's edge.
        .child(layer().border_1().border_color(white(0.3)))
        // The clear plastic hub, its stacking ring, and the hole.
        .child(
            centered(0.4)
                .bg(white(0.3))
                .border_1()
                .border_color(white(0.55)),
        )
        .child(centered(0.26).border_1().border_color(white(0.45)))
        .child(
            centered(0.15)
                .bg(palette.bg2)
                .border_1()
                .border_color(white(0.4)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotations_turn_the_cover_clockwise() {
        // A 2x2 cover whose top-left pixel alone is white.
        let mut source = vec![0_u8; 2 * 2 * CHANNELS];
        source[..CHANNELS].fill(255);
        let frames = rotations(&source, 2, 2);
        assert_eq!(frames.len(), FRAMES);
        let white = |frame: usize| {
            let bytes = frames[frame].as_bytes(0).expect("each copy has one frame");
            bytes
                .as_chunks::<CHANNELS>()
                .0
                .iter()
                .position(|pixel| pixel[0] > 200)
                .expect("the white pixel survives a quarter turn")
        };
        // Upright it is top-left; a quarter turn clockwise carries it top-right.
        assert_eq!(white(0), 0);
        assert_eq!(white(FRAMES / 4), 1);
    }

    #[test]
    fn right_angles_match_resampled_copies() {
        // An asymmetric 4x4 cover, so any wrong turn shows.
        let source: Vec<u8> = (0..4 * 4 * CHANNELS)
            .map(|byte| u8::try_from(byte * 3 % 251).expect("below 251"))
            .collect();
        let frames = rotations(&source, 4, 4);
        for frame in [FRAMES / 4, FRAMES / 2, FRAMES * 3 / 4, FRAMES / 4 + 7] {
            let exact = frames[frame].as_bytes(0).expect("each copy has one frame");
            let resampled = turn(&source, 4, 4, frame);
            let worst = exact
                .iter()
                .zip(&resampled)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap_or(0);
            assert!(worst <= 2, "copy {frame} differs by {worst}");
        }
    }

    #[test]
    fn rotations_reject_a_cover_of_the_wrong_size() {
        assert!(rotations(&[0; 7], 2, 2).is_empty());
        assert!(rotations(&[], 0, 2).is_empty());
    }
}
