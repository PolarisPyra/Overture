//! Lyrics in the side panel, in the style of Apple Music.
//!
//! The active line sits near the upper fifth of the list in bright white while
//! surrounding lines soften into the drifting album-art gradient behind them.
//! The scroll container glides on a closed-form critically damped spring (zero
//! overshoot, zero layout thrashing), the active line sweeps smoothly word by
//! word, and pause dots are vector-painted with subpixel precision. Scrolling
//! by hand pauses auto-follow for a few seconds; clicking a line jumps straight
//! to it.

// Rust guideline compliant 2026-10-09

use std::{
    f32::consts::TAU,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, Bounds, BoxShadow, ContentMask, Context, Corners, Div, Entity, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, PathBuilder, Render, ScrollEvent,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, canvas,
    div, hsla, point, prelude::FluentBuilder as _, px, relative, size, svg,
};
use overture_library::TrackId;
use overture_system::settings::{LyricsAlignment, LyricsSettings};

use crate::{
    components::{
        backdrop::Backdrop,
        pointer::{Measured, measure},
    },
    nav::Router,
    store::{LyricLine, LyricsSource, LyricsStatus, Store, TrackLyrics},
    theme::palette,
};

/// Where the active line sits, as a share of the list's height from the top.
const ANCHOR: f32 = 0.19;
/// How long scrolling by hand pauses auto-follow.
const BROWSE_HOLD: Duration = Duration::from_millis(3_500);
/// Small anticipation so the line glide lands as the vocal begins.
const LEAD: Duration = Duration::from_millis(120);
/// Natural frequency of the critically damped scroll spring (rad/s; ~0.5s settle, zero bounce).
const SCROLL_OMEGA: f32 = 9.5;
/// Exponential rate at which line opacity eases toward its target, per second.
const BRIGHTNESS_RATE: f32 = 12.0;
/// How long the backdrop of a new cover takes to fade in, in seconds.
const BACKDROP_FADE: f32 = 1.1;
/// Opacity of the active line.
const ACTIVE_ALPHA: f32 = 1.0;
/// Opacity of the line immediately after the active line.
const NEXT_ALPHA: f32 = 0.48;
/// Opacity of the second line after the active line.
const SOON_ALPHA: f32 = 0.36;
/// Opacity of further upcoming lines.
const FAR_ALPHA: f32 = 0.28;
/// Opacity of lines already sung above the active line.
const PAST_ALPHA: f32 = 0.32;
/// Opacity of upcoming words inside the active synced line.
const UPCOMING_WORD_ALPHA: f32 = 0.38;
/// Opacity of inactive lines while scrolling by hand.
const BROWSE_ALPHA: f32 = 0.68;
/// Opacity of unsynced lyrics.
const PLAIN_ALPHA: f32 = 0.88;
/// Maximum top edge fade height, in pixels.
const EDGE_FADE_TOP: f32 = 64.0;
/// Bottom edge fade height, in pixels.
const EDGE_FADE_BOTTOM: f32 = 110.0;
/// Space between the panel's edges and the header/lyrics text, in pixels.
const PAD: f32 = 22.0;
/// Horizontal padding inside each hoverable line pill, in pixels.
const LINE_PAD_X: f32 = 10.0;
/// Maximum readable width of the lyrics column when the panel is expanded, in pixels.
const EXPANDED_MAX_WIDTH: f32 = 760.0;
/// Segments per vector circle when painting the breathing pause dots.
const DOT_SEGMENTS: u16 = 28;

/// Interpolates audio-buffer playback timestamps to display refresh rate (120Hz+).
#[derive(Debug, Default, Clone, Copy)]
struct SmoothPosition {
    raw: Duration,
    shown: Duration,
    at: Option<Instant>,
}

impl SmoothPosition {
    /// Advances smoothly with wall-clock time while tracking audio callbacks without steps.
    fn sample(
        &mut self,
        position: Duration,
        duration: Duration,
        playing: bool,
        now: Instant,
    ) -> Duration {
        if !playing {
            self.raw = position;
            self.shown = position;
            self.at = None;
            return position;
        }
        let Some(prev) = self.at else {
            self.raw = position;
            self.shown = position;
            self.at = Some(now);
            return position;
        };
        let dt = now
            .saturating_duration_since(prev)
            .min(Duration::from_millis(100));
        self.at = Some(now);
        let mut est = self.shown + dt;
        if position != self.raw {
            self.raw = position;
            let diff = est.abs_diff(position);
            if diff > Duration::from_millis(120) {
                est = position;
            } else if position > est {
                est += diff.mul_f32(0.35);
            } else {
                est = est.saturating_sub(diff.mul_f32(0.18));
            }
        }
        // Never drift far ahead of the last confirmed audio callback if audio stalls briefly.
        est = est.min(self.raw + Duration::from_millis(80));
        if !duration.is_zero() {
            est = est.min(duration);
        }
        self.shown = est;
        est
    }

    fn reset(&mut self) {
        *self = Self::default();
    }
}

/// Closed-form critically damped spring for frame-rate-independent scroll motion.
#[derive(Debug, Default, Clone, Copy)]
struct ScrollSpring {
    value: f32,
    velocity: f32,
    target: f32,
}

impl ScrollSpring {
    /// Teleports immediately to `to` with zero velocity.
    fn snap(&mut self, to: f32) {
        self.value = to;
        self.target = to;
        self.velocity = 0.0;
    }

    /// Updates the destination while preserving current position and momentum.
    fn set_target(&mut self, to: f32) {
        self.target = to;
    }

    /// Advances by `dt` seconds using the exact analytical solution; returns whether still moving.
    fn step(&mut self, dt: f32, still: bool) -> bool {
        let x = self.value - self.target;
        if still || (x.abs() < 0.08 && self.velocity.abs() < 0.8) {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        let decay = (-SCROLL_OMEGA * dt).exp();
        let b = self.velocity + SCROLL_OMEGA * x;
        let next_x = (x + b * dt) * decay;
        self.value = self.target + next_x;
        self.velocity = (self.velocity - SCROLL_OMEGA * b * dt) * decay;
        true
    }
}

/// Target opacity for line `index` given the current active line and view mode.
fn target_alpha(index: usize, current: Option<usize>, synced: bool, browsing: bool) -> f32 {
    if !synced {
        return PLAIN_ALPHA;
    }
    if browsing {
        return if current == Some(index) {
            ACTIVE_ALPHA
        } else {
            BROWSE_ALPHA
        };
    }
    let Some(active) = current else {
        return NEXT_ALPHA;
    };
    if index == active {
        ACTIVE_ALPHA
    } else if index < active {
        PAST_ALPHA
    } else {
        match index - active {
            1 => NEXT_ALPHA,
            2 => SOON_ALPHA,
            _ => FAR_ALPHA,
        }
    }
}

/// What the backdrop is made from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BackdropKey {
    /// The cover of the track at this path.
    Cover(PathBuf),
    /// A color, when nothing plays.
    Color(u32),
}

/// The backdrop shown now and the one it fades in over.
#[derive(Default)]
struct BackdropState {
    /// What the shown or loading backdrop is made from.
    key: Option<BackdropKey>,
    /// The backdrop fading in or shown.
    current: Option<Arc<Backdrop>>,
    /// The backdrop fading out.
    previous: Option<Arc<Backdrop>>,
    /// Superseded backdrops whose GPU textures still need to be released on paint.
    stale: Vec<Arc<Backdrop>>,
    /// When the current backdrop arrived.
    shown_at: Option<Instant>,
    /// The backdrop being made.
    loading: Option<Task<()>>,
}

/// The lyrics view.
pub struct LyricsView {
    store: Entity<Store>,
    router: Entity<Router>,
    scroll: ScrollHandle,
    /// Measured outer bounds of the lyrics panel so the backdrop fills any width seamlessly.
    panel_bounds: Measured,
    /// The track the list belongs to.
    track: Option<TrackId>,
    /// Smoothly interpolated 120fps playback position.
    position: SmoothPosition,
    /// Critically damped scroll offset spring (`<= 0.0`).
    scroll_spring: ScrollSpring,
    /// Per-line eased opacity, by line index.
    alphas: Vec<f32>,
    /// The line index we last targeted.
    active_line: Option<usize>,
    /// Whether the list has been placed on the current line after layout.
    placed: bool,
    /// True until GPUI completes one layout pass at the current viewport size.
    need_layout: bool,
    /// Whether the user was manually browsing on the previous frame.
    was_browsing: bool,
    /// Last `(viewport_width, viewport_height, text_px)` used for layout.
    last_layout: (f32, f32, f32),
    /// Spacer height used on the last rendered frame, so initial measurement re-anchors cleanly.
    rendered_list_height: f32,
    /// Until when hand scrolling holds auto-follow paused.
    browsing_until: Option<Instant>,
    /// When the last frame was drawn.
    last_frame: Instant,
    /// The start of the backdrop's motion.
    clock: Instant,
    backdrop: BackdropState,
}

impl std::fmt::Debug for LyricsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LyricsView")
            .field("track", &self.track)
            .finish_non_exhaustive()
    }
}

impl LyricsView {
    /// Creates the view for the lyrics of the track `store` plays.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            scroll: ScrollHandle::new(),
            panel_bounds: Measured::default(),
            track: None,
            position: SmoothPosition::default(),
            scroll_spring: ScrollSpring::default(),
            alphas: Vec::new(),
            active_line: None,
            placed: false,
            need_layout: true,
            was_browsing: false,
            last_layout: (0.0, 0.0, 0.0),
            rendered_list_height: 0.0,
            browsing_until: None,
            last_frame: Instant::now(),
            clock: Instant::now(),
            backdrop: BackdropState::default(),
        }
    }

    /// Whether the list is currently being scrolled by hand.
    fn browsing(&self) -> bool {
        self.browsing_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Starts making the backdrop for `key` unless it is shown or being made.
    fn want_backdrop(&mut self, key: BackdropKey, fallback: u32, cx: &mut Context<Self>) {
        if self.backdrop.key.as_ref() == Some(&key) {
            return;
        }
        self.backdrop.key = Some(key.clone());
        let making = cx.background_executor().spawn(async move {
            match key {
                BackdropKey::Cover(path) => {
                    Backdrop::for_cover(&path).unwrap_or_else(|| Backdrop::for_color(fallback))
                }
                BackdropKey::Color(rgb) => Backdrop::for_color(rgb),
            }
        });
        self.backdrop.loading = Some(cx.spawn(async move |this, cx| {
            let made = Arc::new(making.await);
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.backdrop;
                // A backdrop that never finished fading in is released on the next paint rather
                // than leaked in the sprite atlas.
                if state.previous.is_none() {
                    state.previous = state.current.take();
                } else if let Some(old) = state.current.take() {
                    state.stale.push(old);
                }
                state.current = Some(made);
                state.shown_at = Some(Instant::now());
                state.loading = None;
                cx.notify();
            });
        }));
    }

    /// Computes the desired scroll offset for `target`, returning `None` if not laid out yet.
    fn target_offset(&self, target: usize) -> Option<(f32, f32, f32)> {
        let item = self.scroll.bounds_for_item(target + 1)?;
        let view = self.scroll.bounds();
        let width = f32::from(view.size.width);
        let height = f32::from(view.size.height);
        if height <= 0.0 {
            return None;
        }
        let max = f32::from(self.scroll.max_offset().y).max(0.0);
        let wanted =
            (f32::from(view.top()) + height * ANCHOR - f32::from(item.top())).clamp(-max, 0.0);
        Some((wanted, width, height))
    }

    /// Computes the desired scroll offset for `target` and updates the scroll spring.
    fn follow(&mut self, target: usize, text_px: f32, smooth_move: bool) {
        let Some((wanted, width, height)) = self.target_offset(target) else {
            return;
        };

        self.placed = true;
        self.active_line = Some(target);
        self.last_layout = (width, height, text_px);

        let distance = (wanted - self.scroll_spring.value).abs();
        if smooth_move && distance < height * 2.5 {
            self.scroll_spring.set_target(wanted);
        } else {
            self.scroll_spring.snap(wanted);
            self.scroll.set_offset(point(px(0.0), px(wanted)));
        }
    }

    /// Paints the drifting multi-color mesh layers via GPU canvases with zero layout cost.
    fn backdrop_layers(&mut self, window: &mut Window, base: Hsla, still: bool) -> Div {
        let time = if still {
            0.0
        } else {
            self.clock.elapsed().as_secs_f32()
        };
        let fade = self.backdrop.shown_at.map_or(1.0, |at| {
            (at.elapsed().as_secs_f32() / BACKDROP_FADE).min(1.0)
        });
        for old in self.backdrop.stale.drain(..) {
            for layer in &old.layers {
                let _ = window.drop_image(Arc::clone(layer));
            }
        }
        if fade >= 1.0
            && let Some(previous) = self.backdrop.previous.take()
        {
            for layer in &previous.layers {
                let _ = window.drop_image(Arc::clone(layer));
            }
        }
        let fade = smooth(fade);
        let mut root = div().absolute().inset_0().overflow_hidden().bg(base);
        let sets = [
            (self.backdrop.previous.clone(), 1.0 - fade),
            (self.backdrop.current.clone(), fade),
        ];
        struct LayerMotion {
            base_scale: f32,
            scale_amp: f32,
            reach: f32,
            speed_x: f32,
            speed_y: f32,
            phase: f32,
            base_alpha: f32,
            pulse_amp: f32,
        }
        // Compound Lissajous drift + breathing aspect scale per layer.
        // Minimum scale is 2.28 - 0.18 = 2.10 (half-overflow 0.55) while max reach is <= 0.36,
        // so all four texture edges stay >= 0.19x outside the panel (zero GPU atlas seams).
        let paths = [
            LayerMotion {
                base_scale: 2.26,
                scale_amp: 0.12,
                reach: 0.30,
                speed_x: 0.34,
                speed_y: 0.27,
                phase: 0.0,
                base_alpha: 1.00,
                pulse_amp: 0.00,
            },
            LayerMotion {
                base_scale: 2.28,
                scale_amp: 0.18,
                reach: 0.35,
                speed_x: 0.54,
                speed_y: 0.43,
                phase: 1.4,
                base_alpha: 0.88,
                pulse_amp: 0.14,
            },
            LayerMotion {
                base_scale: 2.30,
                scale_amp: 0.18,
                reach: 0.35,
                speed_x: -0.47,
                speed_y: 0.58,
                phase: 3.3,
                base_alpha: 0.84,
                pulse_amp: 0.16,
            },
            LayerMotion {
                base_scale: 2.32,
                scale_amp: 0.16,
                reach: 0.36,
                speed_x: 0.66,
                speed_y: -0.51,
                phase: 5.1,
                base_alpha: 0.72,
                pulse_amp: 0.20,
            },
        ];
        for (backdrop, set_opacity) in sets {
            let Some(backdrop) = backdrop else { continue };
            if set_opacity <= 0.0 {
                continue;
            }
            for (layer, m) in backdrop.layers.iter().zip(&paths) {
                let pulse =
                    1.0 - m.pulse_amp + m.pulse_amp * (0.5 + 0.5 * (time * 0.75 + m.phase).sin());
                let alpha = (m.base_alpha * pulse * set_opacity).clamp(0.0, 1.0);
                if alpha <= 0.002 {
                    continue;
                }
                let image = Arc::clone(layer);
                let sx = m.base_scale + m.scale_amp * (time * 0.48 + m.phase).sin();
                let sy = m.base_scale + m.scale_amp * (time * 0.41 + m.phase + 1.9).cos();
                let ox = m.reach
                    * (0.68 * (time * m.speed_x + m.phase).sin()
                        + 0.32 * (time * m.speed_x * 1.63 + m.phase * 0.7).cos());
                let oy = m.reach
                    * (0.68 * (time * m.speed_y + m.phase * 1.3).cos()
                        + 0.32 * (time * m.speed_y * 1.57 + m.phase * 0.9).sin());
                root = root.child(
                    div().absolute().inset_0().opacity(alpha).child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, (), window, _| {
                                let w = f32::from(bounds.size.width);
                                let h = f32::from(bounds.size.height);
                                if w <= 0.0 || h <= 0.0 {
                                    return;
                                }
                                let lw = w * sx;
                                let lh = h * sy;
                                let left = f32::from(bounds.origin.x) + w * 0.5 - lw * 0.5 + w * ox;
                                let top = f32::from(bounds.origin.y) + h * 0.5 - lh * 0.5 + h * oy;
                                let image_bounds =
                                    Bounds::new(point(px(left), px(top)), size(px(lw), px(lh)));
                                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                                    // Pass `image_bounds` as both bounds so GPUI maps the
                                    // full texture with bilinear GPU filtering (no integer
                                    // texel sub-tile rounding) and clips to `ContentMask`.
                                    let _ = window.paint_image(
                                        image_bounds,
                                        image_bounds,
                                        Corners::default(),
                                        Arc::clone(&image),
                                        0,
                                        false,
                                    );
                                });
                            },
                        )
                        .size_full(),
                    ),
                );
            }
        }
        root.child(div().absolute().inset_0().bg(hsla(0.0, 0.0, 0.0, 0.12)))
    }

    /// The lines of synced or plain lyrics, with top and bottom breathing space.
    #[expect(
        clippy::too_many_lines,
        reason = "builds the scrolling line list top to bottom"
    )]
    fn lines(
        &mut self,
        lyrics: &Arc<TrackLyrics>,
        at: Duration,
        settings: &LyricsSettings,
        text_px: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let synced = lyrics.synced && settings.show_synced;
        let current = if synced { lyrics.line_at(at) } else { None };
        let browsing = self.browsing();
        let view = self.scroll.bounds();
        let view_top = f32::from(view.top());
        let view_height = f32::from(view.size.height);
        let offset = f32::from(self.scroll.offset().y);
        let white = hsla(0.0, 0.0, 1.0, 1.0);
        // Never dim the active line at the anchor even on short windows.
        let fade_top = (view_height * ANCHOR * 0.85).clamp(24.0, EDGE_FADE_TOP);
        let fade_bottom = (view_height * 0.25).clamp(32.0, EDGE_FADE_BOTTOM);

        let lines = lyrics.lines.iter().enumerate().map(|(index, line)| {
            let item_bounds = self.scroll.bounds_for_item(index + 1);
            let alpha = self
                .alphas
                .get(index)
                .copied()
                .unwrap_or_else(|| target_alpha(index, current, synced, browsing));
            let is_current = current == Some(index);

            let edge = item_bounds.map_or(1.0, |item| {
                if view_height <= 0.0 {
                    1.0
                } else {
                    let shift = offset - view_top;
                    let top_ref =
                        (f32::from(item.top()) * 0.45 + f32::from(item.center().y) * 0.55) + shift;
                    let bot_ref = (f32::from(item.center().y) * 0.35
                        + f32::from(item.bottom()) * 0.65)
                        + shift;
                    smooth((top_ref / fade_top).clamp(0.0, 1.0))
                        * smooth(((view_height - bot_ref) / fade_bottom).clamp(0.0, 1.0))
                }
            });

            let body = if line.is_gap() {
                gap_dots(line, is_current, at, text_px, settings.alignment)
            } else if synced && is_current && !browsing && !line.words.is_empty() {
                // Sweep cleanly word by word as the line is sung (real enhanced LRC
                // timestamps when available, otherwise estimated from line length).
                let dim = white.opacity(UPCOMING_WORD_ALPHA);
                let mut row = div()
                    .flex()
                    .flex_wrap()
                    .w_full()
                    .map(|row| align(row, settings.alignment));
                let last = line.words.len().saturating_sub(1);
                for (word_index, word) in line.words.iter().enumerate() {
                    let mut el = sung_word(word.text.clone(), word.progress(at), dim, white);
                    if word.space_after && word_index < last {
                        el = el.mr(px(text_px * 0.24));
                    }
                    row = row.child(el);
                }
                row.into_any_element()
            } else {
                // Inactive or plain lyrics: crisp native text with smooth opacity.
                div()
                    .w_full()
                    .map(|row| text_align(row, settings.alignment))
                    .text_color(white.opacity(alpha))
                    .child(line.text.clone())
                    .into_any_element()
            };

            let start = line.start;
            div()
                .id(gpui::ElementId::NamedInteger(
                    "lyric-line".into(),
                    index as u64,
                ))
                .flex_none()
                .w_full()
                .opacity(edge)
                .px(px(LINE_PAD_X))
                .py(px(text_px * 0.44))
                .rounded(px(10.0))
                .child(body)
                .when(synced && !line.is_gap(), |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(hsla(0.0, 0.0, 1.0, 0.08)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.browsing_until = None;
                            // Trigger a smooth glide even if clicking the already-active line.
                            this.was_browsing = true;
                            this.store.update(cx, |store, cx| store.seek(start, cx));
                        }))
                })
                .into_any_element()
        });

        let list_height = if view_height > 0.0 {
            view_height
        } else {
            600.0
        };
        self.rendered_list_height = list_height;
        let credit = (lyrics.source == LyricsSource::Lrclib).then(|| {
            div()
                .px(px(LINE_PAD_X))
                .pt(px(text_px))
                .text_size(crate::layout::font(12.0))
                .text_color(white.opacity(0.45))
                .child("Lyrics from LRCLIB")
        });

        div()
            .id("lyrics-list")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .on_scroll(cx.listener(|this, _: &ScrollEvent, _, _| {
                this.browsing_until = Some(Instant::now() + BROWSE_HOLD);
                this.was_browsing = true;
                this.scroll_spring.snap(f32::from(this.scroll.offset().y));
            }))
            .child(div().flex_none().h(px(if synced {
                list_height * ANCHOR
            } else {
                text_px * 1.2
            })))
            .children(lines)
            .child(
                div()
                    .flex_none()
                    .h(px(list_height * (1.0 - ANCHOR)))
                    .children(credit),
            )
            .into_any_element()
    }
}

impl Render for LyricsView {
    #[expect(clippy::too_many_lines, reason = "the layout reads top to bottom")]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        let still = cx.reduce_motion();
        let colors = palette(cx);

        let store = self.store.read(cx);
        let live = store.live();
        let settings = store.config.lyrics;
        let fallback = store.cover_accent().unwrap_or(store.config.accent);
        let cover = store
            .playing_cover_source()
            .map(std::path::Path::to_path_buf);
        let status = live.track.map(|id| store.lyrics_status(id));
        let library = Arc::clone(&store.library);
        let index = store.current_index();
        let key = cover.map_or(BackdropKey::Color(fallback), BackdropKey::Cover);
        if let (Some(id), Some(LyricsStatus::Loading | LyricsStatus::Missing)) =
            (live.track, &status)
        {
            // Starts the lookup if nothing did yet, or retries one that failed a while ago.
            self.store.update(cx, |store, cx| store.load_lyrics(id, cx));
        }
        self.want_backdrop(key, fallback, cx);

        if live.track != self.track {
            self.track = live.track;
            self.position.reset();
            self.scroll_spring.snap(0.0);
            self.alphas.clear();
            self.active_line = None;
            self.placed = false;
            self.need_layout = true;
            self.was_browsing = false;
            self.last_layout = (0.0, 0.0, 0.0);
            self.rendered_list_height = 0.0;
            self.browsing_until = None;
            self.scroll.set_offset(point(px(0.0), px(0.0)));
        }

        let expanded = self.router.read(cx).lyrics_expanded;
        let panel_size = self.panel_bounds.get().size;
        let panel_w = f32::from(panel_size.width);
        let panel_h = f32::from(panel_size.height);
        let wide_expanded = expanded && panel_w > 680.0;
        let scale = f32::from(window.rem_size()) / crate::tokens::TEXT;
        let text_px = (settings.font_size() * if wide_expanded { 1.45 } else { 1.25 } * scale).round();
        let smooth_pos = self
            .position
            .sample(live.position, live.duration, live.playing, now);
        let at = smooth_pos + LEAD;
        let white = hsla(0.0, 0.0, 1.0, 1.0);

        let mut animating = (!still && live.playing)
            || matches!(status, Some(LyricsStatus::Loading))
            || self
                .backdrop
                .shown_at
                .is_some_and(|at| at.elapsed().as_secs_f32() < BACKDROP_FADE);
        let lyrics = match &status {
            Some(LyricsStatus::Ready(lyrics)) => Some(Arc::clone(lyrics)),
            _ => None,
        };
        if let Some(lyrics) = &lyrics {
            let synced = lyrics.synced && settings.show_synced;
            let current = if synced { lyrics.line_at(at) } else { None };
            let browsing = self.browsing();

            let view_size = self.scroll.bounds().size;
            let view_w = f32::from(view_size.width);
            let view_h = f32::from(view_size.height);
            let layout_changed = view_w > 0.0
                && view_h > 0.0
                && ((view_w - self.last_layout.0).abs() > 0.5
                    || (view_h - self.last_layout.1).abs() > 1.0
                    || (view_h - self.rendered_list_height).abs() > 1.0
                    || (text_px - self.last_layout.2).abs() > 0.1);

            if self.alphas.len() != lyrics.lines.len() {
                self.alphas = (0..lyrics.lines.len())
                    .map(|idx| target_alpha(idx, current, synced, browsing))
                    .collect();
                self.placed = false;
                self.need_layout = true;
                self.active_line = None;
            } else if layout_changed {
                // Viewport, font, or spacer height changed: wait one layout frame before re-anchoring.
                self.placed = false;
                self.need_layout = true;
                self.last_layout = (view_w, view_h, text_px);
            }

            let layout_ready = !self.need_layout && view_w > 0.0 && view_h > 0.0;
            if self.need_layout && view_w > 0.0 && view_h > 0.0 {
                // This frame renders at `(view_w, view_h)`; next frame's item bounds are fresh.
                self.last_layout = (view_w, view_h, text_px);
                self.need_layout = false;
                animating = true;
            }

            if synced && settings.auto_scroll && !browsing {
                if layout_ready {
                    let returned = self.was_browsing;
                    self.was_browsing = false;
                    self.browsing_until = None;
                    if returned {
                        self.scroll_spring.snap(f32::from(self.scroll.offset().y));
                    }
                    let target = current.unwrap_or(0);
                    if !self.placed {
                        self.follow(target, text_px, false);
                    } else if self.active_line != Some(target) || returned {
                        self.follow(target, text_px, !still);
                    } else if let Some((wanted, _, _)) = self.target_offset(target)
                        && (wanted - self.scroll_spring.target).abs() > 1.0
                    {
                        // Keep the anchor exact if word-wrap height nudged after activating a line.
                        self.scroll_spring.set_target(wanted);
                    }
                    if self.placed {
                        let moving = self.scroll_spring.step(dt, still);
                        if moving {
                            self.scroll
                                .set_offset(point(px(0.0), px(self.scroll_spring.value)));
                            animating = true;
                        } else if (f32::from(self.scroll.offset().y) - self.scroll_spring.value)
                            .abs()
                            > 0.1
                        {
                            self.scroll
                                .set_offset(point(px(0.0), px(self.scroll_spring.value)));
                        }
                    }
                }
                animating |= !self.placed;
            } else if browsing {
                self.was_browsing = true;
                self.scroll_spring.snap(f32::from(self.scroll.offset().y));
            }

            let alpha_factor = 1.0 - (-dt * BRIGHTNESS_RATE).exp();
            for (idx, alpha) in self.alphas.iter_mut().enumerate() {
                let goal = target_alpha(idx, current, synced, browsing);
                let diff = goal - *alpha;
                if still || diff.abs() < 0.003 {
                    *alpha = goal;
                } else {
                    *alpha += diff * alpha_factor;
                    animating = true;
                }
            }
            animating |= synced && live.playing;
        }
        if animating {
            window.request_animation_frame();
        }

        let message = |title: &'static str, detail: Option<SharedString>| {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .px(px(LINE_PAD_X))
                .child(
                    div()
                        .text_size(crate::layout::font(24.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(white.opacity(0.9))
                        .child(title),
                )
                .children(detail.map(|detail| {
                    div()
                        .text_center()
                        .text_size(crate::layout::font(14.0))
                        .text_color(white.opacity(0.65))
                        .child(detail)
                }))
        };
        let body: AnyElement = match (&status, &lyrics) {
            (_, Some(lyrics)) => self.lines(lyrics, at, &settings, text_px, cx),
            (None, _) => message(
                "Nothing playing",
                Some("Play a song to see its lyrics.".into()),
            )
            .into_any_element(),
            (Some(LyricsStatus::Loading), _) => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(breathing_dots(
                    text_px,
                    self.clock.elapsed().as_secs_f32(),
                    1.0,
                    None,
                ))
                .into_any_element(),
            (Some(LyricsStatus::Instrumental), _) => {
                message("Instrumental", None).into_any_element()
            }
            (Some(_), _) => message(
                "No lyrics found",
                Some("Nothing was found in this song's files or on LRCLIB.".into()),
            )
            .into_any_element(),
        };

        let toggle_icon = if expanded {
            "icons/minimize.svg"
        } else {
            "icons/maximize.svg"
        };
        let expand_button = div()
            .id("lyrics-expand-toggle")
            .flex_none()
            .size(px(28.0))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0.0, 0.0, 1.0, 0.14))
            .hover(|style| style.bg(hsla(0.0, 0.0, 1.0, 0.24)))
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.router
                    .update(cx, |router, cx| router.toggle_lyrics_expanded(cx));
            }))
            .child(
                svg()
                    .path(toggle_icon)
                    .size(px(14.0))
                    .text_color(white.opacity(0.9)),
            );

        let track = index.and_then(|index| library.tracks.get(index).map(|track| (index, track)));
        let lyrics_pane = div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .when(wide_expanded, |d| d.h_full())
            .overflow_hidden()
            .flex()
            .justify_center()
            .px(px(PAD - LINE_PAD_X))
            .text_size(px(text_px))
            .line_height(relative(1.18))
            .font_weight(FontWeight::BOLD)
            .text_color(white)
            .child(
                div()
                    .w_full()
                    .h_full()
                    .min_h_0()
                    .overflow_hidden()
                    .when(wide_expanded, |col| col.max_w(px(EXPANDED_MAX_WIDTH)))
                    .child(body),
            );

        let foreground = if wide_expanded {
            let max_from_h = if panel_h > 0.0 {
                (panel_h - 170.0).max(160.0)
            } else {
                380.0
            };
            let art_edge = (panel_w * 0.30).clamp(220.0, 380.0).min(max_from_h);
            let showcase = track.map(|(index, track)| {
                let quality =
                    crate::covers::Quality::for_physical_edge(art_edge * window.scale_factor());
                let image = crate::covers::track_cover(&library, index, quality, window, cx);
                div()
                    .flex_none()
                    .w(px(art_edge + PAD * 2.0))
                    .h_full()
                    .px(px(PAD))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(18.0))
                    .child(
                        div()
                            .flex_none()
                            .rounded(px(14.0))
                            .shadow(vec![BoxShadow {
                                color: hsla(0.0, 0.0, 0.0, 0.42),
                                offset: point(px(0.0), px(14.0)),
                                blur_radius: px(36.0),
                                spread_radius: px(0.0),
                                inset: false,
                            }])
                            .child(crate::components::artwork::cover(
                                image, art_edge, 14.0, &colors,
                            )),
                    )
                    .child(
                        div()
                            .w(px(art_edge))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(20.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(white)
                                    .child(SharedString::from(Arc::clone(&track.title))),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(15.0))
                                    .text_color(white.opacity(0.72))
                                    .child(SharedString::from(Arc::clone(&track.artist))),
                            ),
                    )
            });
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .gap(px(12.0))
                .px(px(PAD))
                .children(showcase)
                .child(lyrics_pane)
                .child(
                    div()
                        .absolute()
                        .top(px(PAD))
                        .right(px(PAD))
                        .child(expand_button),
                )
        } else {
            let edge = if panel_w > 0.0 {
                (panel_w * 0.28).clamp(76.0, 116.0)
            } else {
                88.0
            };
            let track_info = track.map(|(index, track)| {
                let quality =
                    crate::covers::Quality::for_physical_edge(edge * window.scale_factor());
                let image = crate::covers::track_cover(&library, index, quality, window, cx);
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        div()
                            .flex_none()
                            .rounded(px(10.0))
                            .shadow(vec![BoxShadow {
                                color: hsla(0.0, 0.0, 0.0, 0.36),
                                offset: point(px(0.0), px(8.0)),
                                blur_radius: px(20.0),
                                spread_radius: px(0.0),
                                inset: false,
                            }])
                            .child(crate::components::artwork::cover(
                                image, edge, 10.0, &colors,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(16.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(white)
                                    .child(SharedString::from(Arc::clone(&track.title))),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(13.5))
                                    .text_color(white.opacity(0.72))
                                    .child(SharedString::from(Arc::clone(&track.artist))),
                            ),
                    )
            });
            let header = div()
                .flex_none()
                .flex()
                .items_start()
                .justify_end()
                .gap(px(10.0))
                .px(px(PAD))
                .pt(px(PAD))
                .pb(px(10.0))
                .children(track_info)
                .child(expand_button);
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .child(header)
                .child(lyrics_pane)
        };

        let base = hsla(0.0, 0.0, 0.06, 1.0);
        div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(base)
            .child(measure(&self.panel_bounds))
            .child(self.backdrop_layers(window, base, still))
            .child(foreground)
    }
}

/// `row` with its flex items placed for `alignment`.
fn align(row: Div, alignment: LyricsAlignment) -> Div {
    match alignment {
        LyricsAlignment::Left => row.justify_start(),
        LyricsAlignment::Center => row.justify_center(),
        LyricsAlignment::Right => row.justify_end(),
    }
}

/// `row` with its text aligned for `alignment`.
fn text_align(row: Div, alignment: LyricsAlignment) -> Div {
    match alignment {
        LyricsAlignment::Left => row.text_left(),
        LyricsAlignment::Center => row.text_center(),
        LyricsAlignment::Right => row.text_right(),
    }
}

/// A word filled with `bright` from the left up to `progress`, with a soft edge.
fn sung_word(text: SharedString, progress: f32, dim: Hsla, bright: Hsla) -> Div {
    let shell = div().flex_none().whitespace_nowrap();
    if progress >= 0.999 {
        return shell.text_color(bright).child(text);
    }
    if progress <= 0.001 {
        return shell.text_color(dim).child(text);
    }
    // Three clipped copies, each a little wider and fainter, soften the edge of the fill.
    let fill = |width: f32, alpha: f32| {
        div()
            .absolute()
            .top_0()
            .left_0()
            .bottom_0()
            .w(relative(width.min(1.0)))
            .overflow_hidden()
            .child(
                div()
                    .whitespace_nowrap()
                    .text_color(bright.opacity(alpha))
                    .child(text.clone()),
            )
    };
    shell.child(
        div()
            .relative()
            .whitespace_nowrap()
            .text_color(dim)
            .child(text.clone())
            .child(fill(progress + 0.14, 0.3))
            .child(fill(progress + 0.07, 0.55))
            .child(fill(progress, 1.0)),
    )
}

/// The breathing dots of a pause, filling as it passes, keeping constant height so layout never jumps.
fn gap_dots(
    line: &LyricLine,
    current: bool,
    at: Duration,
    text_px: f32,
    alignment: LyricsAlignment,
) -> AnyElement {
    let slot_height = text_px * 1.2;
    if !current {
        return div().h(px(slot_height)).into_any_element();
    }
    let length = line.end.saturating_sub(line.start).as_secs_f32().max(0.1);
    let passed = at.saturating_sub(line.start).as_secs_f32();
    // The dots grow in, then shrink away just before the singing starts again.
    let left = (length - passed).max(0.0);
    let size = smooth((left / 0.55).min(1.0)) * smooth((passed / 0.35).min(1.0));
    let fill = (passed / (length - 0.55).max(0.1)).min(1.0);
    div()
        .flex()
        .w_full()
        .h(px(slot_height))
        .items_center()
        .map(|row| align(row, alignment))
        .child(breathing_dots(text_px, passed, size, Some(fill)))
        .into_any_element()
}

/// Three vector-painted dots that breathe smoothly with subpixel precision (no layout snapping).
///
/// With `fill`, the dots light up one after another as it goes from 0 to 1;
/// without, a soft wave runs through them.
fn breathing_dots(text_px: f32, time: f32, size_scale: f32, fill: Option<f32>) -> Div {
    let dot = text_px * 0.34;
    let spacing = dot * 1.72;
    let box_w = spacing * 2.0 + dot * 1.6;
    let box_h = text_px * 1.2;
    div().flex_none().w(px(box_w)).h(px(box_h)).child(
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                if size_scale <= 0.005 {
                    return;
                }
                let start_x = f32::from(bounds.origin.x) + dot * 0.8;
                let cy = f32::from(bounds.center().y);
                for index in 0..3_u8 {
                    let step = f32::from(index);
                    let wave = (time * TAU / 2.1 - step * 0.65).sin();
                    let (light, focus_scale) = match fill {
                        Some(fill) => {
                            let lit = smooth((fill * 3.0 - step).clamp(0.0, 1.0));
                            (lit, 0.82 + 0.22 * lit)
                        }
                        None => {
                            let lit = 0.5 + 0.5 * wave;
                            (lit, 0.86 + 0.16 * lit)
                        }
                    };
                    let breath = 1.0 + 0.15 * wave;
                    let radius = dot * 0.5 * breath * focus_scale * size_scale;
                    if radius <= 0.2 {
                        continue;
                    }
                    let cx = start_x + step * spacing;
                    if let Some(circle) = build_circle(cx, cy, radius) {
                        window.paint_path(circle, hsla(0.0, 0.0, 1.0, 0.28 + 0.72 * light));
                    }
                }
            },
        )
        .size_full(),
    )
}

/// Builds a smooth anti-aliased vector circle path centered at `(cx, cy)` with floating-point `radius`.
fn build_circle(cx: f32, cy: f32, radius: f32) -> Option<gpui::Path> {
    let mut path = PathBuilder::fill();
    for step in 0..DOT_SEGMENTS {
        let angle = TAU * f32::from(step) / f32::from(DOT_SEGMENTS);
        let p = point(px(cx + radius * angle.cos()), px(cy + radius * angle.sin()));
        if step == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
    path.close();
    path.build().ok()
}

/// Smoothstep easing of `t` from 0 to 1.
fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_spring_glides_without_overshoot_at_120fps() {
        for (start, target) in [(0.0_f32, -120.0), (-240.0, -80.0)] {
            let mut spring = ScrollSpring::default();
            spring.snap(start);
            spring.set_target(target);
            for _ in 0..180 {
                spring.step(1.0 / 120.0, false);
                if target < start {
                    assert!(
                        spring.value >= target - 0.001,
                        "overshot downward: {} < {}",
                        spring.value,
                        target
                    );
                } else {
                    assert!(
                        spring.value <= target + 0.001,
                        "overshot upward: {} > {}",
                        spring.value,
                        target
                    );
                }
            }
            assert!((spring.value - target).abs() < 0.1);
            assert_eq!(spring.velocity, 0.0);
        }
    }

    #[test]
    fn scroll_spring_retargets_smoothly_preserving_momentum() {
        let mut spring = ScrollSpring::default();
        spring.snap(0.0);
        spring.set_target(-60.0);
        for _ in 0..20 {
            spring.step(1.0 / 120.0, false);
        }
        let vel_before = spring.velocity;
        let pos_before = spring.value;
        assert!(vel_before < -50.0);
        // Rapid consecutive line changes target without resetting position or velocity.
        spring.set_target(-120.0);
        assert_eq!(spring.value, pos_before);
        assert_eq!(spring.velocity, vel_before);
        spring.step(1.0 / 120.0, false);
        assert!(spring.value < pos_before);
    }

    #[test]
    fn smooth_position_interpolates_between_audio_buffers() {
        let mut clock = SmoothPosition::default();
        let t0 = Instant::now();
        let dur = Duration::from_secs(180);
        let p0 = clock.sample(Duration::from_secs(10), dur, true, t0);
        assert_eq!(p0, Duration::from_secs(10));
        // 8.3ms later (120fps frame) before next audio buffer arrives:
        let p1 = clock.sample(
            Duration::from_secs(10),
            dur,
            true,
            t0 + Duration::from_micros(8_333),
        );
        assert!(p1 > p0);
        // Large seek snaps immediately:
        let p2 = clock.sample(
            Duration::from_secs(60),
            dur,
            true,
            t0 + Duration::from_millis(16),
        );
        assert_eq!(p2, Duration::from_secs(60));
        // Stalled audio cannot drift more than 80ms ahead of the last reported sample:
        let p_stall = clock.sample(
            Duration::from_secs(60),
            dur,
            true,
            t0 + Duration::from_millis(500),
        );
        assert!(p_stall <= Duration::from_millis(60_080));
    }

    #[test]
    fn build_circle_succeeds_for_positive_radius() {
        assert!(build_circle(12.3, 18.7, 4.25).is_some());
    }
}
