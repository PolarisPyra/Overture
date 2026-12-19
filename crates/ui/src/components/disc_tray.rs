//! The disc picker of the album panel: a tray of small compact discs, one for
//! each disc of the album, with the one on show lit.
//!
//! GPUI has no conic gradients, so a disc's face, with the two wedges of light
//! a real one catches, is shaded by hand into an image.

// Rust guideline compliant 2026-10-09

use std::{f32::consts::PI, rc::Rc, sync::Arc};

use gpui::{
    App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, RenderImage, RenderOnce,
    Rgba, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};
use image::{Frame, RgbaImage};

use crate::{components::glass, theme::palette};

/// Space between the discs and the tray's edge.
const PAD: f32 = 4.0;
/// Space between discs lying side by side.
const GAP: f32 = 8.0;
/// Most discs that lie side by side.
///
/// An album with more draws them closer, and once even touching discs would
/// not fit, fans them out like a stack, each tucked under the next, so the
/// tray never outgrows the column it sits in.
const SIDE_BY_SIDE: f32 = 6.0;
/// Least of a tucked disc that shows, so each can still be told apart and clicked.
const PEEK: f32 = 6.0;
/// How much of the lit face shows over a resting disc under the pointer.
const HOVER: f32 = 0.3;

/// Height of a tray of discs `disc` pixels wide.
pub(super) const fn tray_height(disc: f32) -> f32 {
    disc + 2.0 * PAD
}

/// Bytes in a pixel of a face.
const CHANNELS: usize = 4;
/// Radius of the center hole, in disc radii.
const HOLE: f32 = 0.13;
/// Radius of the clear hub around the hole, in disc radii.
const HUB: f32 = 0.33;
/// Where the middle of one wedge of light lies: toward the upper left.
///
/// The other wedge lies opposite it, as on a real disc under one lamp.
const GLINT: f32 = -0.75 * PI;
/// How narrow the wedges are: higher keeps the light closer to their middle.
const GLINT_FOCUS: f32 = 5.0;
/// The silver of the face out of the light, and in it.
const SILVER: ([f32; 3], [f32; 3]) = ([0.58, 0.59, 0.67], [1.0, 1.0, 1.0]);
/// The pink and the blue a disc splits light into, one on each flank of a wedge.
const RAINBOW: ([f32; 3], [f32; 3]) = ([1.0, 0.6, 0.9], [0.5, 0.88, 1.0]);
/// Strength of those colors at the rim; they fade toward the hub.
const RAINBOW_ALPHA: f32 = 0.54;
/// The clear plastic of the hub, and how much of it hides the tray under it.
const HUB_TONE: ([f32; 3], f32) = ([0.93, 0.94, 0.98], 0.5);
/// Strength of the dark hairline around the rim and the hub.
const HAIRLINE: f32 = 0.3;
/// Brightness of a disc that is not the one on show.
const RESTING: f32 = 0.76;

/// Called with the index of the disc that was clicked.
pub(super) type OnPick = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// Which disc a face is for.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Face {
    /// One of the other discs: dimmed, with a clear hub.
    Resting,
    /// The disc on show: bright, its hub in this color.
    Shown([f32; 3]),
}

/// A disc's face as a straight-alpha BGRA image, `pixels` wide.
fn shade(pixels: usize, face: Face) -> Vec<u8> {
    #[expect(
        clippy::cast_precision_loss,
        reason = "image sizes are far below f32's exact range"
    )]
    let half = pixels as f32 / 2.0;
    let mut out = vec![0_u8; pixels * pixels * CHANNELS];
    for (index, pixel) in out.as_chunks_mut::<CHANNELS>().0.iter_mut().enumerate() {
        #[expect(
            clippy::cast_precision_loss,
            reason = "image sizes are far below f32's exact range"
        )]
        let (x, y) = (
            ((index % pixels) as f32 + 0.5 - half) / half,
            ((index / pixels) as f32 + 0.5 - half) / half,
        );
        let radius = x.hypot(y);
        // Antialiased over one physical pixel at the rim and around the hole.
        let coverage = ((1.0 - radius) * half + 0.5).clamp(0.0, 1.0)
            * ((radius - HOLE) * half + 0.5).clamp(0.0, 1.0);
        if coverage <= 0.0 {
            continue;
        }
        let (color, alpha) = if radius < HUB {
            hub(face, y)
        } else {
            (surface(x, y, radius), 1.0)
        };
        // One physical pixel of shade just inside the rim and where the hub starts.
        let line = |at: f32| (1.0 - (radius - at).abs() * half).clamp(0.0, 1.0);
        let color = mix(color, [1.0; 3], 0.52 * line(0.91).max(line(HOLE + 0.035)));
        let hairline = HAIRLINE * line(1.0 - 0.5 / half).max(line(HUB));
        let brightness = match face {
            Face::Resting => RESTING,
            Face::Shown(_) => 1.0,
        };
        *pixel = bgra(
            color.map(|channel| channel * (1.0 - hairline) * brightness),
            alpha * coverage,
        );
    }
    out
}

/// The silver of the face at `(x, y)`, `radius` disc radii from the center.
fn surface(x: f32, y: f32, radius: f32) -> [f32; 3] {
    // Twice the angle, so the light comes round twice in one turn.
    let turn = 2.0 * (y.atan2(x) - GLINT);
    let lit = (0.5 + 0.5 * turn.cos()).powf(GLINT_FOCUS);
    let reflection = 0.23 * (3.0 * turn).cos().max(0.0).powi(4);
    let silver = mix(SILVER.0, SILVER.1, lit + reflection * (1.0 - lit));
    let flank = turn.sin();
    let tint = if flank > 0.0 { RAINBOW.0 } else { RAINBOW.1 };
    let outward = ((radius - HUB) / (1.0 - HUB)).clamp(0.0, 1.0);
    mix(
        silver,
        tint,
        RAINBOW_ALPHA * flank * flank * (0.35 + 0.65 * outward),
    )
}

/// The hub's color and opacity `y` disc radii below the center.
fn hub(face: Face, y: f32) -> ([f32; 3], f32) {
    match face {
        Face::Resting => HUB_TONE,
        // A touch lighter toward the top, so the colored hub reads as domed.
        Face::Shown(color) => (mix(color, [1.0; 3], 0.14 * (0.5 - 0.5 * y / HUB)), 1.0),
    }
}

/// `from` with `share` of `to` mixed in.
fn mix(from: [f32; 3], to: [f32; 3], share: f32) -> [f32; 3] {
    let share = share.clamp(0.0, 1.0);
    std::array::from_fn(|channel| from[channel] + (to[channel] - from[channel]) * share)
}

/// Most room discs `disc` pixels wide take in the tray.
fn spread(disc: f32) -> f32 {
    SIDE_BY_SIDE * disc + (SIDE_BY_SIDE - 1.0) * GAP
}

/// Distance between the left edges of neighboring discs when `count` share the tray.
fn step(count: usize, disc: f32) -> f32 {
    let side_by_side = disc + GAP;
    if count < 2 {
        return side_by_side;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "an album has far fewer discs than f32 counts exactly"
    )]
    let fitted = ((spread(disc) - disc) / (count - 1) as f32).floor();
    fitted.clamp(PEEK, side_by_side)
}

/// The order to paint `count` discs in, so that `shown` lies on top of a fanned stack.
///
/// The discs before it each cover the one to their left, and those after it
/// each cover the one to their right, so the stack rises to the disc on show.
fn stacking(count: usize, shown: usize) -> Vec<usize> {
    let shown = shown.min(count.saturating_sub(1));
    (0..shown)
        .chain((shown + 1..count).rev())
        .chain((count > 0).then_some(shown))
        .collect()
}

/// The shaded faces of a tray's discs, kept between frames.
#[derive(Default)]
struct Faces {
    /// The diameter in physical pixels and the accent the faces were shaded for.
    made: Option<(u32, Hsla)>,
    resting: Option<Arc<RenderImage>>,
    shown: Option<Arc<RenderImage>>,
    /// Faces of an earlier size or accent, to remove from the sprite atlas.
    stale: Vec<Arc<RenderImage>>,
}

impl Faces {
    /// Shades the faces again if the size or the accent changed.
    fn ensure(&mut self, pixels: u32, accent: Hsla) {
        if self.made == Some((pixels, accent)) {
            return;
        }
        self.made = Some((pixels, accent));
        self.stale.extend(self.resting.take());
        self.stale.extend(self.shown.take());
        let Rgba { r, g, b, .. } = accent.into();
        let image = |face: Face| {
            let bytes = shade(pixels as usize, face);
            let image = RgbaImage::from_raw(pixels, pixels, bytes)?;
            Some(Arc::new(RenderImage::new([Frame::new(image)])))
        };
        self.resting = image(Face::Resting);
        self.shown = image(Face::Shown([r, g, b]));
    }
}

/// A sunk tray of small discs, one for each disc of an album.
///
/// The disc on show is bright and wears the accent on its hub; clicking
/// another one turns to it.
#[derive(IntoElement)]
pub(super) struct DiscTray {
    id: SharedString,
    count: usize,
    shown: usize,
    /// Diameter of each disc.
    disc: f32,
    on_pick: OnPick,
}

impl std::fmt::Debug for DiscTray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscTray")
            .field("id", &self.id)
            .field("count", &self.count)
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}

impl DiscTray {
    /// A tray of `count` discs `disc` pixels wide, with disc `shown` on show.
    ///
    /// Discs count from zero. `on_pick` is called with the index of a disc
    /// that is clicked.
    pub(super) fn new(
        id: impl Into<SharedString>,
        count: usize,
        shown: usize,
        disc: f32,
        on_pick: OnPick,
    ) -> Self {
        Self {
            id: id.into(),
            count,
            shown,
            disc,
            on_pick,
        }
    }
}

impl RenderOnce for DiscTray {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = palette(cx);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a disc's diameter is a small positive number of pixels"
        )]
        let pixels = (self.disc * window.scale_factor()).ceil().max(1.0) as u32;
        let faces = window.use_keyed_state(self.id.clone(), cx, |_, _| Faces::default());
        let (resting, shown, stale) = faces.update(cx, |faces, _| {
            faces.ensure(pixels, palette.accent);
            (
                faces.resting.clone(),
                faces.shown.clone(),
                std::mem::take(&mut faces.stale),
            )
        });
        for image in stale {
            let _ = window.drop_image(image);
        }
        let edge = self.disc;
        let step = step(self.count, edge);
        #[expect(
            clippy::cast_precision_loss,
            reason = "an album has far fewer discs than f32 counts exactly"
        )]
        let width = edge + step * self.count.saturating_sub(1) as f32;
        let mut row = div().relative().flex_none().w(px(width)).h(px(edge));
        for index in stacking(self.count, self.shown) {
            let on_show = index == self.shown;
            let group = SharedString::from(format!("{}-{index}", self.id));
            let face = if on_show { &shown } else { &resting };
            #[expect(
                clippy::cast_precision_loss,
                reason = "an album has far fewer discs than f32 counts exactly"
            )]
            let left = step * index as f32;
            let mut disc = div()
                .id(group.clone())
                .group(group.clone())
                .absolute()
                .top_0()
                .left(px(left))
                .size(px(edge))
                .rounded_full()
                .children(face.clone().map(|face| img(face).absolute().size(px(edge))));
            if !on_show {
                let on_pick = Rc::clone(&self.on_pick);
                disc = disc
                    .cursor_pointer()
                    // The lit face fades in over the resting one under the pointer.
                    .children(shown.clone().map(|face| {
                        div()
                            .absolute()
                            .inset_0()
                            .opacity(0.0)
                            .group_hover(group, |style| style.opacity(HOVER))
                            .child(img(face).size(px(edge)))
                    }))
                    .on_click(move |_, window, cx| on_pick(index, window, cx));
            }
            row = row.child(disc);
        }
        glass::sunk(
            div().flex_none().p(px(PAD)).rounded_full(),
            glass::is_light(&palette),
        )
        .child(row)
    }
}

fn bgra(color: [f32; 3], alpha: f32) -> [u8; CHANNELS] {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "values are clamped to 0..=255"
    )]
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    [byte(color[2]), byte(color[1]), byte(color[0]), byte(alpha)]
}
#[cfg(test)]
mod tests {
    use super::*;

    /// Width of the faces the tests shade.
    const SIDE: usize = 64;
    /// Diameter of the discs the tests lay out.
    const DISC: f32 = 26.0;

    /// The pixel of `face` at `(x, y)` disc radii from its center, as BGRA.
    fn at(face: &[u8], x: f32, y: f32) -> [u8; CHANNELS] {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "the tests ask for points inside the image"
        )]
        let cell = |value: f32| ((value + 1.0) / 2.0 * SIDE as f32) as usize;
        let index = (cell(y).min(SIDE - 1) * SIDE + cell(x).min(SIDE - 1)) * CHANNELS;
        [
            face[index],
            face[index + 1],
            face[index + 2],
            face[index + 3],
        ]
    }

    /// Brightness of a pixel: the sum of its color channels.
    fn brightness(pixel: [u8; CHANNELS]) -> u32 {
        pixel[..3].iter().map(|&channel| u32::from(channel)).sum()
    }

    #[test]
    fn a_disc_is_round_with_a_hole_through_it() {
        for face in [Face::Resting, Face::Shown([1.0, 0.4, 0.7])] {
            let shaded = shade(SIDE, face);
            assert_eq!(at(&shaded, -0.98, -0.98)[3], 0, "clear outside the rim");
            assert_eq!(at(&shaded, 0.0, 0.0)[3], 0, "clear through the hole");
            assert_eq!(at(&shaded, 0.7, 0.0)[3], 255, "solid across the face");
        }
    }

    #[test]
    fn light_falls_in_two_opposite_wedges() {
        let shaded = shade(SIDE, Face::Shown([1.0, 0.4, 0.7]));
        let (sin, cos) = GLINT.sin_cos();
        let lit = brightness(at(&shaded, 0.7 * cos, 0.7 * sin));
        let opposite = brightness(at(&shaded, -0.7 * cos, -0.7 * sin));
        // A quarter turn round from the light, the face is at its darkest.
        let across = brightness(at(&shaded, -0.7 * sin, 0.7 * cos));
        assert!(lit > across + 150, "{lit} against {across}");
        assert!(opposite > across + 150, "{opposite} against {across}");
    }

    #[test]
    fn only_the_disc_on_show_is_bright_and_wears_the_accent() {
        let resting = shade(SIDE, Face::Resting);
        let shown = shade(SIDE, Face::Shown([1.0, 0.0, 0.0]));
        let (sin, cos) = GLINT.sin_cos();
        let face = |shaded: &[u8]| brightness(at(shaded, 0.7 * cos, 0.7 * sin));
        assert!(face(&shown) > face(&resting) + 100, "the others are dimmed");
        let [blue, green, red, alpha] = at(&shown, 0.3, 0.0);
        assert!(red > 200 && green < 80 && blue < 80, "an accent hub");
        assert_eq!(alpha, 255);
        let clear = at(&resting, 0.3, 0.0)[3];
        assert!(clear > 0 && clear < 255, "a clear hub shows the tray");
    }

    #[test]
    fn discs_fan_out_once_they_no_longer_fit() {
        for count in 2..=6 {
            assert!((step(count, DISC) - (DISC + GAP)).abs() < f32::EPSILON);
        }
        for count in 7..=24_u8 {
            let step = step(usize::from(count), DISC);
            assert!(step < DISC + GAP, "{count} discs draw closer");
            if DISC * f32::from(count) > spread(DISC) {
                assert!(step < DISC, "{count} discs overlap");
            }
            assert!(step >= PEEK, "each still shows");
            let width = DISC + step * f32::from(count - 1);
            assert!(width <= spread(DISC), "{count} discs take {width}");
        }
    }

    #[test]
    fn the_disc_on_show_lies_on_top_of_its_neighbors() {
        assert_eq!(stacking(5, 2), [0, 1, 4, 3, 2]);
        assert_eq!(stacking(3, 0), [2, 1, 0]);
        assert_eq!(stacking(3, 2), [0, 1, 2]);
        // A page past the end still paints every disc once.
        assert_eq!(stacking(2, 9), [0, 1]);
        assert!(stacking(0, 0).is_empty());
    }
}
