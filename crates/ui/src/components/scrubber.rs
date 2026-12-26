//! The seek bar: elapsed time, a draggable rail and the length.
//!
//! A flat seek rail with cover-colored waves over the played portion.
//!
//! It is its own view so that only it redraws while a track plays; it reads
//! the position from the store each frame and, while the position advances,
//! wakes again on the shared [`crate::beat`].

// Rust guideline compliant 2026-10-09

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels,
    Point, Render, SharedString, Styled as _, Task, Window, div, prelude::FluentBuilder as _, px,
    relative,
};

/// Keeps elapsed and remaining digits from shifting as playback advances.
static TABULAR_NUMBERS: LazyLock<gpui::FontFeatures> =
    LazyLock::new(|| gpui::FontFeatures::new([(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)]));

use crate::{
    components::{
        pointer::{Measured, capture, fraction, measure},
        tracklist::duration,
    },
    store::Store,
    theme::palette,
};

/// Height of the rail's hit area, much taller than the rail itself.
const HIT: f32 = 14.0;
/// Space above the seek thumb.
const RAIL_TOP: f32 = 2.0;
/// Keep the timestamps just below the knob.
const LABEL_TOP: f32 = RAIL_TOP + (HIT + KNOB) / 2.0 + 2.0;
/// Height of the elapsed and remaining times.
const LABEL_HEIGHT: f32 = 13.0;
/// Height of the seek bar: the rail with the times beneath it.
pub const SCRUBBER_HEIGHT: f32 = LABEL_TOP + LABEL_HEIGHT;
/// How far past the rail the pointer may stray and still drag the knob.
///
/// Small, so the knob follows only while the pointer is over the bar; past
/// it the knob holds still until the pointer comes back or the button lifts.
const NEAR: f32 = 12.0;
/// How close the engine's position must come to a seek's target to count as there.
const SETTLED: Duration = Duration::from_millis(400);
/// Longest a seek's target is held while playing, in case the engine never reports it.
const SETTLE_LIMIT: Duration = Duration::from_secs(3);
/// Thickness of the rail.
const RAIL: f32 = 5.0;
/// Diameter of the knob: large enough to find at a glance and to grab.
const KNOB: f32 = 14.0;
/// Size of the elapsed and remaining times.
const TIME_TEXT: f32 = 11.5;
/// Size of the source-format badge between the times.
const FORMAT_TEXT: f32 = 10.5;
/// Height of the A and B ticks on the rail.
const MARKER: f32 = 12.0;
/// Width of the A and B ticks.
const MARKER_WIDTH: f32 = 2.0;
/// How far the A-B band reaches past the rail on each side.
const LOOP_SPREAD: f32 = 2.0;
/// Width reserved for each time so the rail does not move as digits change.
const TIME_WIDTH: f32 = 44.0;

/// The seek bar of the player.
pub struct Scrubber {
    store: Entity<Store>,
    rail: Measured,
    /// Fraction under the pointer while dragging; seeking waits for the release.
    drag: Option<f32>,
    /// A seek the engine has not reached yet; the knob shows it meanwhile.
    pending: Option<Pending>,
    /// Last audio-buffer position and smooth estimate between reports.
    raw_position: Duration,
    smooth_position: Duration,
    last_sample: Option<Instant>,
    /// Wakes the bar on the next beat while the position advances.
    ticker: Option<Task<()>>,
}

/// A seek in flight: where it goes, on which track, and when it was asked for.
///
/// The engine keeps reporting the old position until audio from the new one
/// is heard, and never while paused, so without this the knob would snap back.
#[derive(Debug, Clone, Copy)]
struct Pending {
    target: Duration,
    track: Option<overture_library::TrackId>,
    at: Instant,
}

impl Pending {
    /// Whether the engine has caught up with this seek, or it no longer applies.
    fn done(
        self,
        position: Duration,
        track: Option<overture_library::TrackId>,
        playing: bool,
    ) -> bool {
        let arrived = position.abs_diff(self.expected(playing)) <= SETTLED;
        let expired = playing && self.at.elapsed() > SETTLE_LIMIT;
        self.track != track || arrived || expired
    }

    /// Where the track should be now, given it started from `target`.
    fn expected(self, playing: bool) -> Duration {
        if playing {
            self.target + self.at.elapsed()
        } else {
            self.target
        }
    }
}

/// Whether `position` is over `rail` or within [`NEAR`] of it.
fn near(rail: gpui::Bounds<Pixels>, position: Point<Pixels>) -> bool {
    let near = px(NEAR);
    position.x >= rail.left() - near
        && position.x <= rail.right() + near
        && position.y >= rail.top() - near
        && position.y <= rail.bottom() + near
}

impl std::fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scrubber")
            .field("drag", &self.drag)
            .finish_non_exhaustive()
    }
}

impl Scrubber {
    /// A seek bar for the store's player.
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            rail: Measured::default(),
            drag: None,
            pending: None,
            raw_position: Duration::ZERO,
            smooth_position: Duration::ZERO,
            last_sample: None,
            ticker: None,
        }
    }

    fn smooth_position(
        &mut self,
        position: Duration,
        duration: Duration,
        playing: bool,
    ) -> Duration {
        let now = Instant::now();
        if !playing {
            self.raw_position = position;
            self.smooth_position = position;
            self.last_sample = None;
            return position;
        }
        let Some(prev) = self.last_sample else {
            self.raw_position = position;
            self.smooth_position = position;
            self.last_sample = Some(now);
            return position;
        };
        let dt = now
            .saturating_duration_since(prev)
            .min(Duration::from_millis(100));
        self.last_sample = Some(now);
        let mut est = self.smooth_position + dt;
        if position != self.raw_position {
            self.raw_position = position;
            let diff = est.abs_diff(position);
            if diff > Duration::from_millis(120) {
                est = position;
            } else if position > est {
                est += diff.mul_f32(0.35);
            } else {
                est = est.saturating_sub(diff.mul_f32(0.18));
            }
        }
        if !duration.is_zero() {
            est = est.min(duration);
        }
        self.smooth_position = est;
        est
    }

    fn moved(&mut self, position: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let rail = self.rail.get();
        if self.drag.is_some() && !near(rail, position) {
            return;
        }
        self.drag = Some(fraction(rail, position, false));
        cx.notify();
    }

    fn released(&mut self, _: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.drag.take() else {
            return;
        };
        let (target, track) = self.store.update(cx, |store, cx| {
            let live = store.live();
            let target = live.duration.mul_f32(at);
            store.seek(target, cx);
            (target, live.track)
        });
        self.pending = Some(Pending {
            target,
            track,
            at: Instant::now(),
        });
        self.raw_position = target;
        self.smooth_position = target;
        self.last_sample = None;
        cx.notify();
    }

    /// The position to show: a pending seek's target until the engine catches up.
    fn reported(
        &mut self,
        position: Duration,
        track: Option<overture_library::TrackId>,
        playing: bool,
    ) -> Duration {
        let Some(pending) = self.pending else {
            return position;
        };
        let expected = pending.expected(playing);
        if pending.done(position, track, playing) {
            self.pending = None;
            return position;
        }
        expected
    }
}

impl Render for Scrubber {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let live = self.store.read(cx).live();
        if live.playing {
            // Every display frame would redraw the window at the display's
            // rate for a knob that moves a fraction of a pixel per frame.
            if self.ticker.is_none() {
                self.ticker = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(crate::beat::until_next())
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.ticker = None;
                        cx.notify();
                    });
                }));
            }
        } else {
            self.ticker = None;
        }
        let length = live.duration;
        let format = {
            let store = self.store.read(cx);
            store
                .current_index()
                .map(|index| store.library.tracks[index].format_label())
                .filter(|label| !label.is_empty())
        };
        // The A-B loop's stretch of the rail, while it belongs to this track.
        let ab = self
            .store
            .read(cx)
            .ab_loop()
            .filter(|ab| Some(ab.track) == live.track && !length.is_zero())
            .map(|ab| {
                let at =
                    |point: Duration| (point.as_secs_f32() / length.as_secs_f32()).clamp(0.0, 1.0);
                (at(ab.a), ab.b.map(at))
            });
        let reported = self.reported(live.position, live.track, live.playing);
        if self.pending.is_some() {
            // Keep checking for the engine's arrival even while paused.
            window.request_animation_frame();
        }
        let smooth_pos = self.smooth_position(reported, length, live.playing);
        let progress = self.drag.unwrap_or_else(|| {
            if length.is_zero() {
                0.0
            } else {
                (smooth_pos.as_secs_f32() / length.as_secs_f32()).clamp(0.0, 1.0)
            }
        });
        let shown = if self.drag.is_some() {
            length.mul_f32(progress)
        } else {
            reported
        };
        let color = super::visualizer::cover_tint(&self.store, &palette, cx);
        let phase = smooth_pos.as_secs_f32() * 2.4;
        let gap = if live.track.is_some() {
            KNOB / 2.0 + 5.0
        } else {
            0.0
        };
        let waves = gpui::canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let width = f32::from(bounds.size.width) * progress;
                if width < 1.0 {
                    return;
                }
                let base = bounds.origin;
                let amplitude = (width / 60.0).min(1.0);
                for (offset, alpha, lift) in
                    [(0.0, 0.34, 1.0), (2.1, 0.48, 0.84), (4.2, 0.72, 0.64)]
                {
                    let tint = color.blend(gpui::white().alpha(0.55 * lift));
                    let mut path = gpui::PathBuilder::fill();
                    path.move_to(base);
                    for step in 0..=96_u16 {
                        let t = f32::from(step) / 96.0;
                        let envelope = (std::f32::consts::PI * t).sin();
                        let ripple = (t * 14.0 + phase + offset).sin()
                            + 0.5 * (t * 23.0 - phase * 1.4 + offset * 0.5).sin();
                        let height = envelope * (8.0 + 3.0 * ripple) * lift * amplitude;
                        path.line_to(gpui::point(base.x + px(width * t), base.y - px(height)));
                    }
                    path.close();
                    if let Ok(path) = path.build() {
                        window.paint_path(path, tint.alpha(alpha));
                    }
                }
            },
        )
        .absolute()
        .inset_0();
        let time = |value: Duration, align_end: bool| {
            div()
                .w(px(TIME_WIDTH))
                .flex_none()
                .flex()
                .when(align_end, |time| time.justify_end())
                .text_size(px(TIME_TEXT))
                .line_height(px(LABEL_HEIGHT))
                .font_features(TABULAR_NUMBERS.clone())
                .text_color(palette.fg2)
                .child(if live.track.is_some() {
                    duration(value)
                } else {
                    SharedString::new_static("-:--")
                })
        };
        let rail = div()
            .id("rail")
            .group("rail")
            .relative()
            .flex_1()
            .min_w(px(0.0))
            .h(px(HIT))
            .flex()
            .items_center()
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .top(px((HIT - KNOB) / 2.0))
                    .left(px(KNOB / 2.0))
                    .right(px(KNOB / 2.0))
                    .h(px(KNOB))
                    .child(measure(&self.rail))
                    .child(
                        div()
                            .absolute()
                            .top(px((KNOB - RAIL) / 2.0))
                            .w_full()
                            .h(px(RAIL))
                            .rounded_full()
                            .child(
                                div()
                                    .absolute()
                                    .left(relative(progress))
                                    .right_0()
                                    .h_full()
                                    .overflow_hidden()
                                    .child(
                                        div().ml(px(gap)).h_full().rounded_full().bg(palette.bg4),
                                    ),
                            )
                            .child(waves)
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(progress))
                                    .rounded_full()
                                    .bg(color),
                            ),
                    )
                    .when_some(ab, |rail, (a, b)| {
                        let marker = |at: f32| {
                            div()
                                .absolute()
                                .top(px((KNOB - MARKER) / 2.0))
                                .left(relative(at))
                                .ml(px(-MARKER_WIDTH / 2.0))
                                .w(px(MARKER_WIDTH))
                                .h(px(MARKER))
                                .rounded_full()
                                .bg(palette.fg)
                        };
                        rail.when_some(b, |rail, b| {
                            rail.child(
                                div()
                                    .absolute()
                                    .top(px((KNOB - RAIL) / 2.0 - LOOP_SPREAD))
                                    .left(relative(a))
                                    .w(relative(b - a))
                                    .h(px(RAIL + 2.0 * LOOP_SPREAD))
                                    .rounded_full()
                                    .bg(color.alpha(0.28)),
                            )
                            .child(marker(b))
                        })
                        .child(marker(a))
                    })
                    .child(
                        div()
                            .size(px(KNOB))
                            .rounded_full()
                            .border(px(3.0))
                            .border_color(gpui::white())
                            .bg(color)
                            .absolute()
                            .left(relative(progress))
                            .ml(px(-KNOB / 2.0))
                            .when(live.track.is_none(), |thumb| thumb.opacity(0.0)),
                    ),
            )
            .when(live.track.is_some(), |rail| {
                rail.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.moved(event.position, window, cx);
                    }),
                )
                // A click released before the next frame starts the capture below.
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                        this.released(event.position, window, cx);
                    }),
                )
            });
        // Follows the pointer anywhere in the window while dragging, not just
        // over the rail's thin hit area, and seeks once on release.
        let tracking = capture(
            cx.entity(),
            self.drag.is_some(),
            Self::moved,
            Self::released,
        );
        div()
            .relative()
            .w_full()
            .h(px(SCRUBBER_HEIGHT))
            .min_w(px(0.0))
            .child(tracking)
            .child(rail.absolute().left_0().right_0().top(px(RAIL_TOP)))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(LABEL_TOP))
                    .h(px(LABEL_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(time(shown, false))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .justify_center()
                            .overflow_hidden()
                            .children(format.map(|label| {
                                div()
                                    .truncate()
                                    .text_size(px(FORMAT_TEXT))
                                    .line_height(px(LABEL_HEIGHT))
                                    .text_color(palette.fg2.alpha(0.8))
                                    .child(SharedString::from(label))
                            })),
                    )
                    .child(time(length, true)),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use overture_library::TrackId;

    #[test]
    fn a_seek_holds_until_the_engine_arrives() {
        let pending = Pending {
            target: Duration::from_secs(60),
            track: Some(TrackId(1)),
            at: Instant::now(),
        };
        let old = Duration::from_secs(10);
        assert!(
            !pending.done(old, Some(TrackId(1)), false),
            "paused: the old spot is stale"
        );
        assert!(
            !pending.done(old, Some(TrackId(1)), true),
            "playing: still catching up"
        );
        assert!(pending.done(Duration::from_secs(60), Some(TrackId(1)), false));
        assert!(pending.done(Duration::from_millis(60_200), Some(TrackId(1)), true));
        assert!(
            pending.done(old, Some(TrackId(2)), true),
            "a new track drops the hold"
        );
    }

    #[test]
    fn dragging_follows_only_near_the_rail() {
        let rail = gpui::Bounds::new(
            gpui::point(px(100.0), px(50.0)),
            gpui::size(px(400.0), px(14.0)),
        );
        assert!(near(rail, gpui::point(px(300.0), px(57.0))), "on the rail");
        assert!(
            near(rail, gpui::point(px(95.0), px(40.0))),
            "just past an end"
        );
        assert!(
            !near(rail, gpui::point(px(300.0), px(120.0))),
            "well below the bar"
        );
        assert!(
            !near(rail, gpui::point(px(600.0), px(57.0))),
            "far past the end"
        );
    }

    #[test]
    fn an_unanswered_seek_expires_while_playing() {
        let pending = Pending {
            target: Duration::from_secs(60),
            track: None,
            at: Instant::now() - SETTLE_LIMIT - Duration::from_millis(10),
        };
        assert!(pending.done(Duration::ZERO, None, true));
        assert!(
            !pending.done(Duration::ZERO, None, false),
            "paused seeks wait for play"
        );
    }
}
