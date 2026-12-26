//! The coverflow on the home page: flat covers on one baseline, the current one large.
//!
//! The scroll position is a float driven by critically damped springs,
//! stepped once per frame with the real frame time, and every cover's place
//! and size is a continuous function of its distance from that position.
//! Clicking the middle cover slides its tracklist out from behind it.

// Rust guideline compliant 2026-10-09

use std::{
    collections::VecDeque,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::kit::menu::ContextMenuExt as _;
use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, ParentElement as _, Pixels, Point, Render, ScrollDelta, ScrollEvent,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use overture_library::{AlbumId, Library};

use crate::{
    assets::{Icon, icon},
    components::{
        album_panel::{
            ACTION_EDGE, CLOSE_EDGE, CLOSE_GLYPH, CLOSE_INSET, Layout, OnPage, PanelSpec, ROW,
            ROW_GAP, album_panel, page_of,
        },
        artwork::{cover, cover_with},
        controls::inset_key,
        menus::album_menu,
        pointer::{Measured, capture, measure},
    },
    covers::{Quality, album_cover, preload},
    layout::{content_width, window_height},
    nav::{Route, Router},
    store::Store,
    theme::palette,
    tokens::{RADIUS_CARD, RADIUS_COVER},
};

/// How fast arrow keys glide.
const KEY_OMEGA: f32 = 14.0;
/// How fast the tracklist opens.
const DRAWER_OMEGA: f32 = 22.0;
/// Manual dismissal retracts the drawer faster than it opens.
const DRAWER_CLOSE_OMEGA: f32 = 60.0;
/// How fast a click or a release settles on an album.
const SNAP_OMEGA: f32 = 18.0;
/// How closely covers follow a touchpad.
const WHEEL_OMEGA: f32 = 16.0;
/// Rate a flick glides at; aiming it `v / omega` ahead makes it a pure slow-down.
const FLICK_OMEGA: f32 = 4.2;
/// Touchpad pixels per album.
const WHEEL_PIXELS: f32 = 100.0;
/// Quiet time after which a touchpad gesture settles on an album.
const WHEEL_IDLE: Duration = Duration::from_millis(140);
/// A scroll this large is one click of a mouse wheel and moves one album.
const NOTCH_PIXELS: f32 = 40.0;
/// How far arrow keys may run ahead of the covers.
const KEY_LEAD: f32 = 3.0;
/// Albums past the visible ones whose covers are decoded ahead.
const PRELOAD_AHEAD: usize = 12;
/// How far the tracklist tucks under its cover.
const OVERLAP: f32 = 18.0;
/// Margin kept between the tracklist and the stage edge.
const EDGE: f32 = 8.0;
/// Clear space between the big cover's edge and the drawer's own cover.
const DRAWER_ART_GAP: f32 = 16.0;
/// Maximum edge of the cover inside the drawer.
const DRAWER_ART: f32 = 72.0;
/// Track rows the drawer aims for: two columns of six fit twelve tracks.
const DRAWER_ROWS: usize = 6;
/// Shortest a drawer row gets before it shows fewer rows.
const DRAWER_ROW_MIN: f32 = 22.0;
/// Narrowest the drawer gets while it still has room for two columns.
const DRAWER_MIN: f32 = 400.0;
/// Scale of the first neighbor.
const NEAR: f32 = 0.62;
/// Scale of the covers past the first neighbor.
const FAR: f32 = 0.56;
/// Opacity of the shade over the farthest covers.
const SHADE: f32 = 0.42;
/// Device pixels per second below which the covers land on their album.
const SETTLE_SPEED: f32 = 24.0;
/// Longest frame a spring step accounts for, so a stall never jumps.
const MAX_FRAME: f32 = 1.0 / 30.0;
/// Pointer travel before a press becomes a drag.
const DRAG_SLOP: f32 = 5.0;
/// Window of pointer samples a flick's speed is measured over.
const FLICK_WINDOW: Duration = Duration::from_millis(100);
/// Albums per second above which a release is a flick.
const FLICK_SPEED: f32 = 1.5;
/// Past either end, covers follow this fraction of the pull.
const RUBBER_BAND: f32 = 1.0 / 3.0;
/// How far a touchpad gesture leans when it settles.
const WHEEL_LEAN: f32 = 0.35;
/// Corner radius of a full-size cover.
const RADIUS: f32 = 14.0;

/// A critically damped spring, solved exactly for any frame time.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spring {
    pub(crate) value: f32,
    pub(crate) velocity: f32,
    pub(crate) target: f32,
    pub(crate) omega: f32,
}

impl Spring {
    pub(crate) const fn new(omega: f32) -> Self {
        Self {
            value: 0.0,
            velocity: 0.0,
            target: 0.0,
            omega,
        }
    }

    pub(crate) fn step(&mut self, dt: f32) {
        let x = self.value - self.target;
        let decay = (-self.omega * dt).exp();
        let c = self.velocity + self.omega * x;
        self.value = self.target + (x + c * dt) * decay;
        self.velocity = (self.velocity - self.omega * c * dt) * decay;
    }

    /// Snaps to the target once motion is imperceptible; reports whether it has.
    pub(crate) fn settle(&mut self) -> bool {
        self.settle_within(5e-4, 5e-3)
    }

    /// Snaps to the target once it is within `distance` and slower than `speed`.
    fn settle_within(&mut self, distance: f32, speed: f32) -> bool {
        if (self.value - self.target).abs() > distance || self.velocity.abs() > speed {
            return false;
        }
        self.value = self.target;
        self.velocity = 0.0;
        true
    }

    // A critically damped spring can still cross its destination if its
    // initial speed exceeds omega times the remaining distance.
    fn release(&mut self, velocity: f32) {
        let limit = self.omega * (self.target - self.value);
        self.velocity = velocity.clamp(limit.min(0.0), limit.max(0.0));
    }

    pub(crate) fn jump(&mut self, to: f32) {
        self.value = to;
        self.target = to;
        self.velocity = 0.0;
    }
}

/// Flat at both ends, so the curves join the evenly spaced shelf without a kink.
fn smooth(u: f32) -> f32 {
    if u < 1.0 {
        u * u * (3.0 - 2.0 * u)
    } else {
        1.0
    }
}

/// Sizes of the stage for a given width and window height.
#[derive(Debug, Clone, Copy)]
struct Geometry {
    width: f32,
    size: f32,
    top: f32,
    caption_gap: f32,
    bottom: f32,
    first: f32,
    spacing: f32,
    side: usize,
    drawer: f32,
    shift: f32,
}

impl Geometry {
    fn new(width: f32, height: f32) -> Self {
        let size = (164.0 + (height - 520.0).max(0.0) * 0.125)
            .clamp(156.0, 344.0)
            .min((width * 0.36).max(128.0))
            .min((height * 0.34).max(128.0))
            .round();
        let top = (size * 0.05).clamp(8.0, 14.0).round();
        let caption_gap = (size * 0.045).clamp(8.0, 12.0).round();
        let bottom = caption_gap + (size * 0.16).clamp(44.0, 52.0).round();
        let gutter = (size * 0.07).max(12.0);
        // Whole pixels, so covers at rest still land on the pixel grid.
        let first = (size * (0.5 + NEAR / 2.0) + gutter).round();
        let spacing = (size * FAR + gutter).round();
        // Truncation is intended: a whole number of covers per side.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small positive count"
        )]
        let side = (((width / 2.0 - first) / spacing).ceil().max(0.0) as usize + 2).min(30);
        let drawer = 460.0_f32
            .min((size * 1.65).max(DRAWER_MIN))
            .min(width - 2.0 * EDGE);
        let shift =
            ((drawer - OVERLAP) / 2.0).max(size / 2.0 - OVERLAP + drawer + EDGE - width / 2.0);
        Self {
            width,
            size,
            top,
            caption_gap,
            bottom,
            first,
            spacing,
            side,
            drawer,
            shift,
        }
    }

    /// Horizontal shift from the middle and scale of a cover `offset` albums away.
    fn place(&self, offset: f32, open: f32) -> (f32, f32) {
        let way = offset.signum() * f32::from(offset != 0.0);
        let u = offset.abs();
        let bend = smooth(u);
        let beyond = smooth((u - 1.0).clamp(0.0, 1.0));
        // The open tracklist moves everything left by `shift`, and the covers
        // right of it on past the drawer; the push blends in across one album.
        let pushed = if way > 0.0 {
            bend * (self.drawer - OVERLAP)
        } else {
            0.0
        };
        let x = way * (self.spacing * u + (self.first - self.spacing) * bend) + open * pushed
            - open * self.shift;
        let scale = 1.0 - (1.0 - NEAR) * bend - (NEAR - FAR) * beyond;
        (x, scale)
    }

    fn height(&self) -> f32 {
        self.top + (self.size + self.bottom).max(self.size + EDGE)
    }
}

/// A press on the stage that may turn into a drag.
#[derive(Debug, Clone, Copy)]
struct Drag {
    x: f32,
    value: f32,
    active: bool,
}

/// The coverflow view.
pub struct Coverflow {
    store: Entity<Store>,
    router: Entity<Router>,
    scroll: Spring,
    open: Spring,
    current: usize,
    expanded: bool,
    drawer_index: usize,
    placed: bool,
    animating: bool,
    last_frame: Option<Instant>,
    drag: Option<Drag>,
    samples: VecDeque<(Instant, f32)>,
    swiped: bool,
    wheel_direction: f32,
    wheel_timer: Option<Task<()>>,
    preloaded: Option<(usize, u64, Quality)>,
    spacing: f32,
    panel: Measured,
    drawer_page: usize,
    /// Serial of the last [`crate::nav::Reveal`] handled.
    revealed: u64,
}

impl std::fmt::Debug for Coverflow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Coverflow")
            .field("current", &self.current)
            .field("expanded", &self.expanded)
            .field("scroll", &self.scroll)
            .finish_non_exhaustive()
    }
}

impl Coverflow {
    /// A coverflow of `store`'s albums.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            scroll: Spring::new(SNAP_OMEGA),
            open: Spring::new(DRAWER_OMEGA),
            current: 0,
            expanded: false,
            drawer_index: 0,
            placed: false,
            animating: false,
            last_frame: None,
            drag: None,
            samples: VecDeque::new(),
            swiped: false,
            wheel_direction: 0.0,
            wheel_timer: None,
            preloaded: None,
            spacing: 1.0,
            panel: Measured::default(),
            drawer_page: 0,
            revealed: 0,
        }
    }

    fn count(&self, cx: &gpui::App) -> usize {
        self.store.read(cx).library.albums.len()
    }

    fn last(&self, cx: &gpui::App) -> f32 {
        self.count(cx).saturating_sub(1) as f32
    }

    fn clamp(&self, index: f32, cx: &gpui::App) -> f32 {
        index.clamp(0.0, self.last(cx))
    }

    fn wake(&mut self, cx: &mut Context<Self>) {
        if !self.animating {
            self.animating = true;
            self.last_frame = Some(Instant::now());
        }
        cx.notify();
    }

    fn glide(&mut self, target: f32, omega: f32, cx: &mut Context<Self>) {
        self.dismiss_for_scroll(cx);
        self.scroll.target = self.clamp(target, cx);
        self.scroll.omega = omega;
        self.wheel_timer = None;
        self.wake(cx);
    }

    fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.expanded = expanded;
        self.open.target = if expanded { 1.0 } else { 0.0 };
        self.open.omega = if expanded {
            DRAWER_OMEGA
        } else {
            // Reverse an interrupted entrance immediately.
            self.open.velocity = self.open.velocity.min(0.0);
            DRAWER_CLOSE_OMEGA
        };
        if cx.reduce_motion() {
            self.open.jump(self.open.target);
        }
        self.wake(cx);
    }

    /// Clears the drawer before the covers or page move.
    pub(crate) fn dismiss_for_scroll(&mut self, cx: &mut Context<Self>) {
        if self.expanded || self.open.value > 0.0 {
            self.expanded = false;
            self.open.jump(0.0);
            cx.notify();
        }
    }

    /// Moves one album left (`-1`) or right (`1`), never far ahead of the covers.
    pub fn step(&mut self, direction: f32, cx: &mut Context<Self>) {
        let next = self.scroll.target.round() + direction;
        if (next - self.scroll.value).abs() > KEY_LEAD {
            return;
        }
        self.glide(next, KEY_OMEGA, cx);
    }

    /// Opens or closes the tracklist of the middle album.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.count(cx) == 0 {
            return;
        }
        if !self.expanded {
            self.drawer_index = self.current;
            self.drawer_page = 0;
        }
        self.set_expanded(!self.expanded, cx);
    }

    /// Glides to the album of a song picked in the search field and opens its tracklist.
    fn take_reveal(&mut self, cx: &mut Context<Self>) {
        let router = self.router.read(cx);
        let Some(reveal) = router
            .reveal
            .filter(|reveal| router.route == Route::Home && reveal.serial != self.revealed)
        else {
            return;
        };
        self.revealed = reveal.serial;
        let library = Arc::clone(&self.store.read(cx).library);
        let Some(index) = library.index_of(reveal.track) else {
            return;
        };
        let Some(&AlbumId(album)) = library.album_of.get(index) else {
            return;
        };
        self.glide(album as f32, SNAP_OMEGA, cx);
        self.drawer_index = album;
        self.drawer_page = page_of(&library, album, index);
        self.set_expanded(true, cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if self.expanded {
            self.set_expanded(false, cx);
        }
    }

    fn clicked(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.swiped {
            return;
        }
        if index == self.current && (self.scroll.target - index as f32).abs() < f32::EPSILON {
            self.toggle(cx);
        } else {
            self.glide(index as f32, SNAP_OMEGA, cx);
        }
    }

    fn scrolled(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.modifiers.control || self.drag.is_some_and(|drag| drag.active) {
            return;
        }
        // Leave vertical gestures for Home, even over an open drawer.
        let movement = event.delta.pixel_delta(px(1.0));
        if !event.modifiers.shift && movement.x.abs() <= movement.y.abs() {
            return;
        }
        // GPUI reports content movement; the web reports wheel movement, the opposite way.
        let (delta, notch) = match event.delta {
            ScrollDelta::Lines(lines) => {
                let delta = if lines.x.abs() > lines.y.abs() {
                    -lines.x
                } else {
                    -lines.y
                };
                (delta, true)
            }
            ScrollDelta::Pixels(pixels) => {
                let (x, y) = (f32::from(pixels.x), f32::from(pixels.y));
                let delta = if x.abs() > y.abs() { -x } else { -y };
                (delta, delta.abs() >= NOTCH_PIXELS)
            }
        };
        let direction = delta.signum() * f32::from(delta != 0.0);
        if direction == 0.0 {
            return;
        }
        self.dismiss_for_scroll(cx);
        let end = if direction < 0.0 { 0.0 } else { self.last(cx) };
        if (self.scroll.target - end).abs() < f32::EPSILON {
            return;
        }
        cx.stop_propagation();
        if notch {
            self.step(direction, cx);
            return;
        }
        self.wheel_direction = direction;
        self.glide(self.scroll.target + delta / WHEEL_PIXELS, WHEEL_OMEGA, cx);
        self.wheel_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WHEEL_IDLE).await;
            let _ = this.update(cx, |this, cx| {
                let target = (this.scroll.target + WHEEL_LEAN * this.wheel_direction).round();
                this.glide(target, SNAP_OMEGA, cx);
            });
        }));
    }

    fn pressed(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let in_panel = self.expanded && self.panel.get().contains(&event.position);
        self.drag = (!in_panel).then_some(Drag {
            x: f32::from(event.position.x),
            value: self.scroll.value,
            active: false,
        });
        self.swiped = false;
        cx.notify();
    }

    fn moved(&mut self, position: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let Some(mut drag) = self.drag else { return };
        let x = f32::from(position.x);
        if !drag.active {
            if (x - drag.x).abs() < DRAG_SLOP {
                return;
            }
            // Picks up wherever the covers are now, so grabbing them mid-glide catches them.
            drag = Drag {
                x,
                value: self.scroll.value,
                active: true,
            };
            self.samples.clear();
            self.swiped = true;
            self.wheel_timer = None;
            self.dismiss_for_scroll(cx);
        }
        self.drag = Some(drag);
        let raw = drag.value - (x - drag.x) / self.spacing;
        let last = self.last(cx);
        let value = if raw < 0.0 {
            raw * RUBBER_BAND
        } else if raw > last {
            last + (raw - last) * RUBBER_BAND
        } else {
            raw
        };
        self.scroll.jump(value);
        let now = Instant::now();
        self.samples.push_back((now, value));
        while self
            .samples
            .front()
            .is_some_and(|(time, _)| now.duration_since(*time) > FLICK_WINDOW)
        {
            self.samples.pop_front();
        }
        self.wake(cx);
    }

    fn released(&mut self, _: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        if !drag.active {
            return;
        }
        let now = Instant::now();
        let velocity = self
            .samples
            .iter()
            .find(|(time, _)| now.duration_since(*time) <= FLICK_WINDOW)
            .map_or(0.0, |&(time, value)| {
                let span = now.duration_since(time).as_secs_f32();
                if span > 0.0 {
                    (self.scroll.value - value) / span
                } else {
                    0.0
                }
            });
        if velocity.abs() > FLICK_SPEED {
            self.glide(
                (self.scroll.value + velocity / FLICK_OMEGA).round(),
                FLICK_OMEGA,
                cx,
            );
        } else {
            self.glide(self.scroll.value.round(), SNAP_OMEGA, cx);
        }
        self.scroll.release(velocity);
    }

    /// Advances the springs by the time since the last frame.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.animating {
            return;
        }
        let now = Instant::now();
        let dt = self
            .last_frame
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32())
            .min(MAX_FRAME);
        self.last_frame = Some(now);
        let dragging = self.drag.is_some_and(|drag| drag.active);
        if !dragging {
            self.scroll.step(dt);
        }
        self.open.step(dt);
        // Covers move in whole device pixels, so the last fraction of a pixel of
        // a spring's long tail shows only as a few slow, uneven hops. Land once
        // the rest is under half a pixel and the covers are crawling.
        let pixel = 1.0 / (self.spacing.max(1.0) * window.scale_factor());
        let scroll_done = !dragging && self.scroll.settle_within(0.5 * pixel, SETTLE_SPEED * pixel);
        self.current = nearest(self.scroll.value, self.last(cx));
        let open_done = self.open.settle();
        if scroll_done && open_done {
            self.animating = false;
            self.last_frame = None;
        } else {
            window.request_animation_frame();
        }
    }

    /// Puts the covers in the middle on first sight, or back in range after a rescan.
    fn place_start(&mut self, cx: &mut Context<Self>) {
        let last = self.last(cx);
        if self.placed && (self.scroll.target <= last || self.drag.is_some_and(|drag| drag.active))
        {
            return;
        }
        let start = if self.placed {
            last
        } else {
            (last / 2.0).floor()
        };
        self.placed = self.count(cx) > 0;
        self.scroll.jump(start);
        self.current = nearest(start, last);
        self.drawer_index = self.drawer_index.min(self.current);
    }

    /// Starts decoding covers around the middle once per album and library.
    ///
    /// The middle cover decodes at `quality` and the rest at `side_quality`.
    fn preload_around(
        &mut self,
        side: usize,
        quality: Quality,
        side_quality: Quality,
        library: &Library,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        if self.preloaded == Some((self.current, revision, quality)) {
            return;
        }
        self.preloaded = Some((self.current, revision, quality));
        // Covers preloaded past what stays decoded off screen would be evicted unseen.
        let reach = side + PRELOAD_AHEAD.min(side_quality.kept() / 2);
        let from = self.current.saturating_sub(reach);
        let to = (self.current + reach).min(library.albums.len().saturating_sub(1));
        for album in from..=to {
            let sharpness = if album == self.current {
                quality
            } else {
                side_quality
            };
            preload(library, album, sharpness, cx);
        }
    }

    fn drawer(
        &self,
        geometry: Geometry,
        library: &Arc<Library>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = palette(cx);
        let index = self.drawer_index;
        let (x, scale) = geometry.place(index as f32 - self.scroll.value, self.open.value);
        // Pinned to its cover's right edge, so the drawer leaves with it.
        let dx = x + (scale - 1.0) * (geometry.size / 2.0 - OVERLAP);
        let left = geometry.width / 2.0 + geometry.size / 2.0 - OVERLAP + dx;
        let drawer_pad = (geometry.size * 0.05).clamp(10.0, 14.0).round();
        let drawer_art = (geometry.size * 0.25).clamp(44.0, DRAWER_ART).round();
        let cover = cover_with(
            album_cover(
                library,
                index,
                Quality::for_physical_edge(drawer_art * window.scale_factor()),
                window,
                cx,
            ),
            Icon::Album,
            drawer_art,
            RADIUS_COVER,
            &palette,
        );
        // Tucked into the card's top-right corner, its circle concentric with the corner.
        let close = div()
            .absolute()
            .top(px(CLOSE_INSET))
            .right(px(CLOSE_INSET))
            .child(
                inset_key(
                    "drawer-close",
                    Icon::Close,
                    CLOSE_EDGE,
                    CLOSE_GLYPH,
                    false,
                    &palette,
                )
                .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            );
        let view = cx.entity();
        let on_page: OnPage = Rc::new(move |page, _, cx| {
            view.update(cx, |this, cx| {
                this.drawer_page = page;
                cx.notify();
            });
        });
        let (rows, row) = drawer_rows(geometry.size, drawer_art, drawer_pad);
        let spec = PanelSpec {
            layout: Layout::Stacked,
            art: drawer_art,
            columns: if geometry.drawer >= 380.0 { 2 } else { 1 },
            rows,
            row,
            page: self.drawer_page,
            title_route: Some(Route::Album(AlbumId(index))),
            roomy: false,
            scroll: None,
            wide_info: None,
        };
        // One card at one fixed height, exactly as tall as the cover beside it.
        let main = div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(geometry.size))
            .rounded(px(RADIUS_CARD))
            .bg(palette.bg2)
            .border_1()
            .border_color(palette.line)
            .overflow_hidden()
            // The drawer tucks under the big cover, so its own cover starts clear of it.
            .pl(px(OVERLAP + DRAWER_ART_GAP))
            .pr(px((drawer_pad - 4.0).max(8.0)))
            .pt(px(drawer_pad))
            .pb(px(drawer_pad))
            .child(album_panel(
                library,
                index,
                cover,
                spec,
                &on_page,
                None,
                &self.store,
                &self.router,
                cx,
            ))
            .child(close);
        div()
            .absolute()
            .left(px(left))
            .top(px(geometry.top))
            .w(px(geometry.drawer))
            .h(px(geometry.size))
            .overflow_hidden()
            .child(
                div()
                    .id("drawer")
                    .occlude()
                    .absolute()
                    .top_0()
                    .left(px((self.open.value - 1.0) * geometry.drawer))
                    .w(px(geometry.drawer))
                    .h_full()
                    .child(measure(&self.panel))
                    .child(main),
            )
            .into_any_element()
    }
}

/// Track rows and their height for a drawer whose main card is `size` tall,
/// the same as the big cover beside it.
fn drawer_rows(size: f32, art: f32, pad: f32) -> (usize, f32) {
    let gap = if art < 64.0 { 8.0 } else { 12.0 };
    // The card's 1 px border on both edges counts too.
    let fixed = pad + art + gap + ACTION_EDGE + gap + pad + 2.0;
    let room = (size - fixed).max(DRAWER_ROW_MIN) + ROW_GAP;
    let row = (room / DRAWER_ROWS as f32 - ROW_GAP).clamp(DRAWER_ROW_MIN, ROW);
    // Whole rows only; at least one.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a small positive count"
    )]
    let rows = ((room / (row + ROW_GAP)).floor() as usize).clamp(1, DRAWER_ROWS);
    (rows, row)
}

/// The album nearest to `value`, within the library.
fn nearest(value: f32, last: f32) -> usize {
    // Rounded and clamped to a valid index first.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to a valid index"
    )]
    let index = value.round().clamp(0.0, last) as usize;
    index
}

impl Render for Coverflow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let geometry = Geometry::new(
            content_width(window, self.router.read(cx)),
            window_height(window),
        );
        self.spacing = geometry.spacing;
        self.place_start(cx);
        self.take_reveal(cx);
        self.tick(window, cx);
        let store = self.store.read(cx);
        let library = Arc::clone(&store.library);
        let revision = store.revision;
        let count = library.albums.len();
        if count == 0 {
            return div().into_any_element();
        }
        // Give 1x displays modest supersampling so box-filtered covers keep sharp jacket detail.
        let decode_scale = window.scale_factor().max(1.4);
        let quality = Quality::for_physical_edge(geometry.size * decode_scale);
        // Covers off center are drawn at most NEAR of the center's size, so they
        // decode at that size: about 40% of the pixels of a center cover each.
        let side_quality = Quality::for_physical_edge(geometry.size * NEAR * decode_scale);
        self.preload_around(geometry.side, quality, side_quality, &library, revision, cx);

        let center = geometry.width / 2.0;
        let opened = self.open.value * geometry.shift;
        let from = self.current.saturating_sub(geometry.side + 1);
        let to = (self.current + geometry.side + 1).min(count - 1);
        let mut covers: Vec<(f32, usize)> = (from..=to)
            .map(|index| ((index as f32 - self.scroll.value).abs(), index))
            .collect();
        // Far covers first, so nearer ones paint over them.
        covers.sort_by(|a, b| b.0.total_cmp(&a.0));
        let drawer_visible = self.open.value > 0.0 && self.drawer_index < count;

        let mut stage = div()
            .id("coverflow")
            .relative()
            .w(px(geometry.width))
            .h(px(geometry.height()))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::pressed))
            .on_scroll(cx.listener(Self::scrolled))
            .child(capture(
                cx.entity(),
                // A quick click can release the button before the next frame.
                true,
                Self::moved,
                Self::released,
            ));
        if drawer_visible && !(from..=to).contains(&self.drawer_index) {
            stage = stage.child(self.drawer(geometry, &library, window, cx));
        }
        let dpr = window.scale_factor();
        for (distance, index) in covers {
            // Keep the closing drawer behind its own cover as it leaves the center.
            if drawer_visible && index == self.drawer_index {
                stage = stage.child(self.drawer(geometry, &library, window, cx));
            }
            let offset = index as f32 - self.scroll.value;
            let (x, scale) = geometry.place(offset, self.open.value);
            // GPUI snaps every edge to a device pixel. An edge that is an even
            // number of device pixels keeps a cover's width steady as it moves,
            // and gives every same-size cover the same sub-pixel phase, so the
            // row steps a pixel at a time in unison instead of shimmering.
            let edge = (geometry.size * scale * dpr / 2.0).round() * 2.0 / dpr;
            let bend = smooth(distance);
            let beyond = smooth((distance - 1.0).clamp(0.0, 1.0));
            let shade = SHADE * (0.6 * bend + 0.4 * beyond);
            let sharpness = if index == self.current {
                quality
            } else {
                side_quality
            };
            let image = album_cover(&library, index, sharpness, window, cx);
            let radius = RADIUS * scale;
            let store = self.store.clone();
            let router = self.router.clone();
            let play_tracks: Arc<[usize]> = library.albums[index].tracks.clone().into();
            let play_store = self.store.clone();
            let play_edge = (geometry.size * 0.15).clamp(28.0, 40.0).round();
            let play_icon = ((play_edge * 0.44) / 2.0).round() * 2.0;
            let play_inset = (geometry.size * 0.045).clamp(7.0, 12.0).round();
            let cover_element = div()
                .id(("cover", index))
                .absolute()
                .left(px(center + x - edge / 2.0))
                .top(px(geometry.top + geometry.size - edge))
                .size(px(edge))
                .rounded(px(radius))
                // Fade peripheral albums as they leave the stage.
                .opacity(((center - x.abs() + edge * 0.5) / edge).clamp(0.0, 1.0))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.clicked(index, cx)))
                .child(cover(image, edge, radius, &palette))
                .when(index == self.current, |element| {
                    element.child(
                        div()
                            .id("cover-play")
                            .absolute()
                            .right(px(play_inset))
                            .bottom(px(play_inset))
                            .size(px(play_edge))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(crate::theme::play_fill(cx))
                            .hover(move |style| style.opacity(0.85))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                play_store.update(cx, |store, cx| store.play(&play_tracks, 0, cx));
                            })
                            .child(icon(Icon::Play, play_icon, gpui::white())),
                    )
                })
                .when(shade > 0.0, |element| {
                    element.child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(px(radius))
                            .bg(palette.bg)
                            .opacity(shade),
                    )
                })
                .context_menu(move |popup, _, cx| {
                    let library = Arc::clone(&store.read(cx).library);
                    album_menu(popup, &store, &router, &library, AlbumId(index))
                });
            stage = stage.child(cover_element);
        }
        let album = &library.albums[self.current];
        stage
            .child(
                div()
                    .absolute()
                    .left(px(center - geometry.size * 0.75 - opened))
                    .w(px(geometry.size * 1.5))
                    .top(px(geometry.top + geometry.size + geometry.caption_gap))
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(crate::layout::font(18.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(crate::layout::font(22.0))
                            .child(SharedString::from(Arc::clone(&album.title))),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(crate::layout::font(14.0))
                            .text_color(palette.fg2)
                            .child(SharedString::from(Arc::clone(&album.artist))),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_approaches_the_jacket_without_reversing() {
        for (start, speed) in [(0.99, 12.), (1.01, -12.), (1., 5.), (0.7, -1.)] {
            let mut spring = Spring::new(SNAP_OMEGA);
            spring.value = start;
            spring.target = 1.;
            spring.release(speed);
            for _ in 0..120 {
                let before = spring.value - spring.target;
                spring.step(1. / 60.);
                let after = spring.value - spring.target;
                assert!(before * after >= 0. && after.abs() <= before.abs());
                if spring.settle() {
                    break;
                }
            }
            assert!(spring.settle());
        }
    }

    #[test]
    fn geometry_scales_proportionally_across_displays() {
        let small = Geometry::new(680., 520.);
        let hd = Geometry::new(1232., 720.);
        let fhd = Geometry::new(1876., 1080.);
        let qhd = Geometry::new(2504., 1440.);
        let uhd = Geometry::new(3768., 2160.);

        assert!(small.size >= 150. && small.size < hd.size);
        assert!(hd.size < fhd.size);
        assert!(fhd.size <= 240., "1080p coverflow stayed balanced: {}", fhd.size);
        assert!(fhd.size < qhd.size);
        assert!(qhd.size < uhd.size);
        assert!(uhd.size <= 350., "4K coverflow stayed balanced: {}", uhd.size);
        assert!(uhd.height() <= 435., "4K coverflow stage stayed compact: {}", uhd.height());
        for g in [small, hd, fhd, qhd, uhd] {
            let pad = (g.size * 0.05).clamp(10.0, 14.0).round();
            let art = (g.size * 0.25).clamp(44.0, DRAWER_ART).round();
            let (rows, row) = drawer_rows(g.size, art, pad);
            let gap = if art < 64.0 { 8.0 } else { 12.0 };
            let used = pad * 2.0
                + art
                + gap * 2.0
                + ACTION_EDGE
                + rows as f32 * row
                + (rows.saturating_sub(1)) as f32 * ROW_GAP
                + 2.0;
            assert!(used <= g.size + 1.0, "drawer overflowed at size={}: used={used}", g.size);
        }
    }
}
