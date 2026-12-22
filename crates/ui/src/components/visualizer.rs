//! What follows the music as it is heard: the spectrum under the now-playing
//! cover, and the dots drifting across the playing song's row.

// Rust guideline compliant 2026-10-09

use std::{f32::consts::TAU, sync::LazyLock, time::Instant};

use gpui::{
    App, Context, Entity, Hsla, IntoElement, ParentElement as _, Render, Styled as _, Window, div,
    px, relative,
};
use overture_audio::{Scope, Spectrum};

use crate::{
    components::glass,
    store::Store,
    theme::{Palette, palette},
};

/// Number of bars.
const BARS: usize = 56;
/// Samples analyzed per frame: about 43 ms at 48 kHz, fine enough for the low bands.
const BLOCK: usize = 2048;
/// How fast a bar falls, in bar heights per second.
const FALL: f32 = 1.8;
/// How fast a peak marker falls once its hold ends, in bar heights per second.
const PEAK_FALL: f32 = 0.6;
/// How long a peak marker stays put, in seconds.
const PEAK_HOLD: f32 = 0.45;
/// Longest frame gap counted, so a stalled window does not drop bars in one jump.
const MAX_STEP: f32 = 0.1;
/// Levels below this count as silence, ending the animation.
const QUIET: f32 = 0.002;
/// Space between bars.
const GAP: f32 = 3.0;
/// Height of a peak marker.
const PEAK_MARK: f32 = 2.0;
/// How far a bar's tips are washed toward white on a dark surface.
///
/// Each bar is the accent at its middle and pearl at its tips, the way the
/// play button's color thins toward its rim.
const TIP_PALE: f32 = 0.72;
/// The same on a light surface, where white tips would vanish.
const TIP_PALE_LIGHT: f32 = 0.3;

/// A level that jumps up at once and falls smoothly, with a peak marker above it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Bar {
    level: f32,
    peak: f32,
    /// Seconds the peak marker has left before it starts falling.
    hold: f32,
}

impl Bar {
    /// Moves toward the measured `target` over `step` seconds.
    fn update(&mut self, target: f32, step: f32) {
        self.level = target.max(self.level - FALL * step).max(0.0);
        if self.level >= self.peak {
            self.peak = self.level;
            self.hold = PEAK_HOLD;
        } else if self.hold > 0.0 {
            self.hold -= step;
        } else {
            self.peak = (self.peak - PEAK_FALL * step).max(self.level);
        }
    }

    fn is_quiet(self) -> bool {
        self.peak < QUIET
    }
}

/// Spectrum bars drawn from the engine's [`Scope`].
pub struct Visualizer {
    store: Entity<Store>,
    scope: Scope,
    spectrum: Spectrum,
    samples: Vec<f32>,
    targets: Vec<f32>,
    bars: Vec<Bar>,
    last_frame: Option<Instant>,
}

impl std::fmt::Debug for Visualizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Visualizer").finish_non_exhaustive()
    }
}

impl Visualizer {
    /// Creates bars following what `store`'s engine plays.
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let scope = store.read(cx).scope();
        let spectrum = Spectrum::new(BLOCK);
        Self {
            store,
            scope,
            samples: vec![0.0; spectrum.size()],
            spectrum,
            targets: vec![0.0; BARS],
            bars: vec![Bar::default(); BARS],
            last_frame: None,
        }
    }

    /// Measures the newest frames and moves the bars; returns whether anything still moves.
    fn advance(&mut self, playing: bool) -> bool {
        let now = Instant::now();
        let step = self.last_frame.map_or(0.0, |last| {
            now.duration_since(last).as_secs_f32().min(MAX_STEP)
        });
        self.last_frame = Some(now);
        if playing {
            self.scope.latest(&mut self.samples);
            self.spectrum
                .analyze(&self.samples, self.scope.sample_rate(), &mut self.targets);
        } else {
            self.targets.fill(0.0);
        }
        for (bar, &target) in self.bars.iter_mut().zip(&self.targets) {
            bar.update(target, step);
        }
        playing || self.bars.iter().any(|bar| !bar.is_quiet())
    }
}

impl Render for Visualizer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.store.read(cx).player.playing;
        if self.advance(playing) {
            window.request_animation_frame();
        } else {
            self.last_frame = None;
        }
        let palette = palette(cx);
        let accent = palette.accent;
        let tip = accent.blend(gpui::white().alpha(if glass::is_light(&palette) {
            TIP_PALE_LIGHT
        } else {
            TIP_PALE
        }));
        // `from` at the top of an element running down to `to`.
        let down = |from: gpui::Hsla, to: gpui::Hsla| {
            gpui::linear_gradient(
                180.,
                gpui::linear_color_stop(from, 0.),
                gpui::linear_color_stop(to, 1.),
            )
        };
        div()
            .size_full()
            .flex()
            .items_end()
            .gap(px(GAP))
            .children(self.bars.iter().map(|bar| {
                div()
                    .flex_1()
                    .h_full()
                    .relative()
                    .child(
                        div()
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(relative(bar.level))
                            .rounded_t(px(2.0))
                            .opacity(0.45 + 0.55 * bar.level)
                            .bg(down(tip, accent)),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom(relative(bar.peak))
                            .h(px(PEAK_MARK))
                            .rounded(px(1.0))
                            .bg(tip.alpha(if bar.is_quiet() { 0.0 } else { 0.85 })),
                    )
            }))
    }
}

/// Most dots drifting across one row.
const DOTS: u32 = 96;
/// Row width per dot, which keeps them as sparse on a wide row as on a narrow one.
const DOT_SPACING: f32 = 13.0;
/// Radius of the smallest and the largest dot.
const DOT_RADII: (f32, f32) = (0.8, 2.3);
/// Sides of the polygon drawn for a dot; round enough at these sizes.
const DOT_SIDES: usize = 10;
/// Unit-circle vertices for a dot polygon, computed once.
static DOT_UNIT: LazyLock<[(f32, f32); DOT_SIDES]> = LazyLock::new(|| {
    std::array::from_fn(|side| {
        #[expect(clippy::cast_precision_loss, reason = "DOT_SIDES is tiny")]
        let angle = TAU * side as f32 / DOT_SIDES as f32;
        (angle.cos(), angle.sin())
    })
});
/// Drift in pixels per second in silence, and what the loudest music adds to it.
const DRIFT: (f32, f32) = (16.0, 72.0);
/// Seconds the drift takes to follow a change, so pausing glides the dots to a halt.
const DRIFT_EASE: f32 = 0.35;
/// Drift below this many pixels per second counts as standing still.
const STILL: f32 = 0.5;
/// Width at each end of the row over which dots fade in and out.
///
/// It also keeps them clear of the highlight's rounded corners.
const DOT_FADE: f32 = 28.0;
/// Room kept between the dots and the row's top and bottom edges.
const DOT_INSET: f32 = 3.0;
/// How far a dot bobs up and down as it drifts.
const DOT_BOB: f32 = 1.5;
/// Samples measured per frame for the loudness: about 21 ms at 48 kHz.
const LOUDNESS_BLOCK: usize = 1024;
/// RMS level that counts as the loudest music.
const LOUD: f32 = 0.3;

/// One dot of the playing row at a moment of its drift, in pixels from the row's corner.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Dot {
    x: f32,
    y: f32,
    radius: f32,
    alpha: f32,
}

/// A repeatable value in `0.0..1.0` for trait `salt` of dot `index`.
fn scatter(index: u32, salt: u32) -> f32 {
    let mut bits = index.wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    bits ^= bits >> 16;
    bits = bits.wrapping_mul(0x7FEB_352D);
    bits ^= bits >> 15;
    bits = bits.wrapping_mul(0x846C_A68B);
    bits ^= bits >> 16;
    // The top 24 bits fit a float exactly.
    #[expect(clippy::cast_precision_loss, reason = "24 bits fit an f32 exactly")]
    let unit = (bits >> 8) as f32 / (1_u32 << 24) as f32;
    unit
}

/// Rises smoothly from 0 to 1 as `t` does.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How many dots a row `width` pixels wide carries.
fn dot_count(width: f32) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to a small positive count"
    )]
    let count = (width / DOT_SPACING).clamp(0.0, DOTS as f32) as u32;
    count
}

/// Dot `index` of a row of `size` after `travel` pixels of drift, at loudness `level`.
///
/// Every dot keeps its own lane, size and pace, so the same `travel` always
/// gives the same picture and the dots wrap around the row for ever.
fn dot(index: u32, travel: f64, level: f32, (width, height): (f32, f32)) -> Dot {
    let size = scatter(index, 1);
    // Squared, so most dots are small and a few stand out.
    let radius = (DOT_RADII.0 + (DOT_RADII.1 - DOT_RADII.0) * size * size) * (1.0 + 0.2 * level);
    // Larger dots read as nearer, so they pass faster.
    let pace = f64::from(0.55 + 0.45 * scatter(index, 2) + 0.4 * size);
    let along = f64::from(scatter(index, 3) * width) + travel * pace;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "wrapped to the row's width, which fits an f32"
    )]
    let x = along.rem_euclid(f64::from(width.max(1.0))) as f32;
    #[expect(clippy::cast_possible_truncation, reason = "a sine is within -1..=1")]
    let bob = DOT_BOB * (along * 0.06 + f64::from(scatter(index, 5) * TAU)).sin() as f32;
    let margin = DOT_INSET + DOT_RADII.1 * 1.2 + DOT_BOB;
    let lane = margin + (height - 2.0 * margin).max(0.0) * scatter(index, 4);
    let ends = ease(x / DOT_FADE) * ease((width - x) / DOT_FADE);
    Dot {
        x,
        y: lane + bob,
        radius,
        // Quiet passages dim the dots; loud ones light them.
        alpha: (0.3 + 0.6 * scatter(index, 6)) * (0.55 + 0.45 * level) * ends,
    }
}

/// How far the dots have drifted and how loud the music driving them is.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Drift {
    /// Smoothed loudness, 0 to 1.
    level: f32,
    /// Speed now, in pixels per second.
    rate: f32,
    /// Pixels drifted so far; a double, so hours of playing stay smooth.
    travel: f64,
}

impl Drift {
    /// Moves on by `step` seconds of music at `loudness`; returns whether the dots still move.
    fn advance(&mut self, loudness: f32, playing: bool, step: f32) -> bool {
        // Quick to rise with a beat, slower to fall, so beats read as pulses.
        let seconds = if loudness > self.level { 0.05 } else { 0.3 };
        self.level += (loudness - self.level) * (1.0 - (-step / seconds).exp());
        let target = if playing {
            DRIFT.0 + DRIFT.1 * self.level
        } else {
            0.0
        };
        self.rate += (target - self.rate) * (1.0 - (-step / DRIFT_EASE).exp());
        self.travel += f64::from(self.rate * step);
        playing || self.rate > STILL
    }
}

/// Dots drifting from left to right across the playing song's row.
///
/// This is the row's visualizer: the dots speed up, swell and brighten with
/// the loudness of what is heard, and glide to a halt when playback pauses.
pub struct Dots {
    store: Entity<Store>,
    scope: Scope,
    samples: Vec<f32>,
    drift: Drift,
    color: Hsla,
    last_frame: Option<Instant>,
}

impl std::fmt::Debug for Dots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dots")
            .field("drift", &self.drift)
            .finish_non_exhaustive()
    }
}

impl Dots {
    /// Dots following what `store`'s engine plays.
    fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        // Pausing and resuming must wake the dots even when the row is not redrawn.
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        let scope = store.read(cx).scope();
        Self {
            store,
            scope,
            samples: vec![0.0; LOUDNESS_BLOCK],
            drift: Drift::default(),
            color: gpui::white(),
            last_frame: None,
        }
    }

    /// Measures the newest frames and moves the dots; returns whether they still move.
    fn advance(&mut self, playing: bool) -> bool {
        let now = Instant::now();
        let step = self.last_frame.map_or(0.0, |last| {
            now.duration_since(last).as_secs_f32().min(MAX_STEP)
        });
        self.last_frame = Some(now);
        let loudness = if playing {
            self.scope.latest(&mut self.samples);
            let squares: f32 = self.samples.iter().map(|sample| sample * sample).sum();
            #[expect(clippy::cast_precision_loss, reason = "the block is small")]
            let rms = (squares / self.samples.len() as f32).sqrt();
            (rms / LOUD).min(1.0)
        } else {
            0.0
        };
        self.drift.advance(loudness, playing, step)
    }
}

impl Render for Dots {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.store.read(cx).player.playing;
        if self.advance(playing) {
            window.request_animation_frame();
        } else {
            self.last_frame = None;
        }
        let (drift, color) = (self.drift, self.color);
        // Paths, not quads: quads snap to whole pixels, which makes a slow drift step.
        gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let size = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let unit = &*DOT_UNIT;
                let mut corners = [gpui::point(px(0.), px(0.)); DOT_SIDES];
                for index in 0..dot_count(size.0) {
                    let dot = dot(index, drift.travel, drift.level, size);
                    if dot.alpha < 0.02 {
                        continue;
                    }
                    for (slot, &(cos, sin)) in corners.iter_mut().zip(unit) {
                        *slot = bounds.origin
                            + gpui::point(px(dot.x + dot.radius * cos), px(dot.y + dot.radius * sin));
                    }
                    let mut path = gpui::PathBuilder::fill();
                    path.add_polygon(&corners, true);
                    if let Ok(path) = path.build() {
                        window.paint_path(path, color.opacity(dot.alpha));
                    }
                }
            },
        )
        .size_full()
    }
}

/// The playing cover's color, or the accent while it has none.
///
/// The playing song's row is highlighted in it.
pub(super) fn cover_tint(store: &Entity<Store>, palette: &Palette, cx: &App) -> Hsla {
    store
        .read(cx)
        .cover_accent()
        .map_or(palette.accent, |rgb| Hsla::from(gpui::rgb(rgb)))
}

/// The layer of drifting dots under the playing song's row.
///
/// It fills its parent, which must be `relative`, and goes in as the first
/// child so the row's text is drawn over the dots.
#[derive(IntoElement)]
pub(super) struct TrackDots {
    store: Entity<Store>,
    /// Tells the dots of one list from another's on the same screen.
    key: &'static str,
    color: Hsla,
}

impl TrackDots {
    /// The dots for a row on `palette`, when the visualizer is switched on.
    ///
    /// They are white, as bubbles are; on a light surface white would vanish,
    /// so there they take the cover's color instead.
    pub(super) fn active(
        store: &Entity<Store>,
        key: &'static str,
        palette: &Palette,
        cx: &App,
    ) -> Option<Self> {
        let color = if palette.bg.l > 0.5 {
            cover_tint(store, palette, cx)
        } else {
            gpui::white()
        };
        store.read(cx).config.interface.visualizer.then(|| Self {
            store: store.clone(),
            key,
            color,
        })
    }
}

impl gpui::RenderOnce for TrackDots {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let dots = window.use_keyed_state(self.key, cx, |_, cx| Dots::new(self.store, cx));
        dots.update(cx, |dots, _| dots.color = self.color);
        div().absolute().inset_0().child(dots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bars_jump_up_and_fall_smoothly() {
        let mut bar = Bar::default();
        bar.update(0.8, 0.016);
        assert!((bar.level - 0.8).abs() < f32::EPSILON, "rises at once");
        assert!((bar.peak - 0.8).abs() < f32::EPSILON);
        bar.update(0.0, 0.1);
        assert!(
            (bar.level - (0.8 - FALL * 0.1)).abs() < 1e-5,
            "falls at FALL per second"
        );
        assert!((bar.peak - 0.8).abs() < f32::EPSILON, "the peak holds");
        for _ in 0..40 {
            bar.update(0.0, 0.1);
        }
        assert!(bar.is_quiet(), "everything settles to silence");
    }

    #[test]
    fn dots_stay_inside_the_row_and_fade_at_its_ends() {
        let size = (640.0, 44.0);
        for step in 0..400_u32 {
            let travel = f64::from(step) * 7.3;
            for index in 0..dot_count(size.0) {
                let dot = dot(index, travel, 1.0, size);
                assert!((0.0..size.0).contains(&dot.x));
                assert!(dot.y - dot.radius >= DOT_INSET - 0.01, "clear of the top");
                assert!(dot.y + dot.radius <= size.1 - DOT_INSET + 0.01);
                assert!((0.0..=1.0).contains(&dot.alpha));
                if dot.x < 1.0 || dot.x > size.0 - 1.0 {
                    assert!(dot.alpha < 0.01, "gone before the rounded corners");
                }
            }
        }
    }

    #[test]
    fn dots_drift_to_the_right() {
        let size = (640.0, 44.0);
        for index in 0..dot_count(size.0) {
            let (from, to) = (dot(index, 100.0, 0.5, size), dot(index, 101.0, 0.5, size));
            // A dot only goes left when it wraps around to the start.
            assert!(to.x > from.x || from.x - to.x > size.0 / 2.0);
        }
        assert!(dot_count(100_000.0) <= DOTS, "wide rows stay cheap to draw");
    }

    #[test]
    fn drift_follows_the_music_and_stops_when_paused() {
        let frame = 1.0 / 60.0;
        let (mut quiet, mut loud) = (Drift::default(), Drift::default());
        for _ in 0..240 {
            assert!(quiet.advance(0.0, true, frame));
            assert!(loud.advance(1.0, true, frame));
        }
        assert!(quiet.travel > 0.0, "dots drift even in silence");
        assert!(
            loud.travel > 2.0 * quiet.travel,
            "and faster when it is loud"
        );
        let mut moving = true;
        for _ in 0..600 {
            moving = loud.advance(0.0, false, frame);
        }
        assert!(!moving, "pausing brings the dots to rest");
        let rested = loud.travel;
        loud.advance(0.0, false, frame);
        assert!((loud.travel - rested).abs() < 0.01);
    }
}
