//! The album grid and inline album details.

// Rust guideline compliant 2026-10-09

use std::{cmp::Reverse, rc::Rc, sync::Arc, time::Instant};

use gpui::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ListAlignment,
    ListOffset, ListState, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div, list,
    phi, prelude::FluentBuilder as _, px,
};
use overture_library::{AlbumId, Library};
use overture_system::DockSide;

use crate::{
    assets::{Icon, icon},
    components::{
        album_panel::{
            ACTION_EDGE, CLOSE_EDGE, CLOSE_GLYPH, CLOSE_INSET, Layout, OnPage, PanelSpec,
            ROOMY_ACTION_EDGE, ROOMY_PAGER, ROOMY_ROW, ROW_GAP, album_panel, list_height, page_of,
            wide_gap_for,
        },
        artwork::{Card, card, card_skeleton, cover_with},
        controls::{empty, inset_key},
        coverflow::Spring,
        menus::album_menu,
        pointer::{Measured, capture, measure},
    },
    covers::{Quality, album_artwork, album_cover},
    layout::{content_width, window_height},
    nav::{Route, Router},
    store::Store,
    theme::palette,
    tokens::{PAGE_BOTTOM, PAGE_TOP, RADIUS_CARD, RADIUS_COVER, TEXT},
    views::page::{Grid, albums, grid_row, header},
};

/// A card for album `album` with `subtitle` under its title.
#[expect(
    clippy::too_many_arguments,
    reason = "a card needs its data, its handlers and the frame"
)]
pub fn album_card(
    library: &Arc<Library>,
    album: usize,
    width: f32,
    subtitle: SharedString,
    store: &Entity<Store>,
    router: &Entity<Router>,
    view: &Entity<AlbumsView>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let entry = &library.albums[album];
    let id = AlbumId(album);
    let open = view.clone();
    let pressed = view.clone();
    let open_router = router.clone();
    let play = store.clone();
    let tracks: Arc<[usize]> = entry.tracks.clone().into();
    let open_tracks = Arc::clone(&tracks);
    let open_store = store.clone();
    let (menu_store, menu_router, menu_library) =
        (store.clone(), router.clone(), Arc::clone(library));
    card(
        Card {
            id: ("album", album).into(),
            artwork: album_artwork(
                library,
                album,
                // Sharp at any column count and interface size, no larger than needed.
                Quality::for_physical_edge(width * window.scale_factor()),
                window,
                cx,
            ),
            placeholder: Icon::Album,
            title: SharedString::from(Arc::clone(&entry.title)),
            subtitle,
            width,
            round: false,
            selected: view.read(cx).shown == Some(id),
            on_open: Box::new(move |event, _, cx| {
                let double = event.click_count() >= 2;
                if double && !open_tracks.is_empty() {
                    open_store.update(cx, |store, cx| store.play(&open_tracks, 0, cx));
                }
                open.update(cx, |view, cx| {
                    view.pending_open = None;
                    if !double
                        && view.shown.is_none()
                        && matches!(view.router.read(cx).route, Route::Albums)
                    {
                        // Keep the card under the pointer through a quick second press.
                        const CLICK_GRACE: std::time::Duration =
                            std::time::Duration::from_millis(180);
                        view.pending_open = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(CLICK_GRACE).await;
                            let _ = this.update(cx, |view, cx| {
                                if view.shown.is_none()
                                    && matches!(view.router.read(cx).route, Route::Albums)
                                {
                                    view.shown = Some(id);
                                    cx.notify();
                                }
                            });
                        }));
                        return;
                    }
                    if view.shown != Some(id) {
                        view.shown = Some(id);
                        cx.notify();
                    }
                });
                // On an album's own route the route names the docked album and
                // `render` reopens it every frame, so the route has to follow.
                open_router.update(cx, |router, cx| {
                    if matches!(router.route, Route::Album(_)) && router.route != Route::Album(id) {
                        router.go(Route::Album(id), cx);
                    }
                });
            }),
            on_play: Some(Box::new(move |_, _, cx| {
                play.update(cx, |store, cx| store.play(&tracks, 0, cx))
            })),
        },
        &palette(cx),
    )
    // Tells the page this press landed on an album, so it keeps the dock open.
    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
        pressed.update(cx, |view, _| {
            view.card_pressed = true;
            view.pending_open = None;
        });
    })
    .context_menu(move |popup, _, _| {
        album_menu(popup, &menu_store, &menu_router, &menu_library, id)
    })
    .into_any_element()
}

/// Responsive geometry of the wide (top/bottom) album dock for an area `(width, height)`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WideDock {
    rows: usize,
    row: f32,
    pad: f32,
    handle: f32,
    art: f32,
    height: f32,
    info_width: f32,
    columns: usize,
    roomy: bool,
}

impl WideDock {
    fn for_area((width, height): (f32, f32)) -> Self {
        let (rows, row, pad, handle) = if height >= 1400.0 {
            (DOCK_ROWS, 29.0, 14.0, 20.0)
        } else if height >= 980.0 {
            (5, 27.0, 13.0, 18.0)
        } else if height >= 640.0 {
            (5, 25.0, 12.0, 17.0)
        } else if height >= 440.0 {
            (4, 25.0, 11.0, 16.0)
        } else {
            (4, 23.0, 10.0, 15.0)
        };
        let roomy = false;
        let list_h = list_height(rows, row);
        let art = list_h.min((width * 0.20).max(80.0)).round();
        let dock_h = handle + list_h + pad;
        let wide_gap = wide_gap_for(row, roomy);
        let info_width = (width * 0.19).clamp(160.0, 270.0).round();
        let right_pad = pad.max(32.0);
        let tracks = width - pad - right_pad - art - info_width - 2.0 - 3.0 * wide_gap;
        let max_cols = if width >= 2200.0 { 4.0 } else { 3.0 };
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small positive count"
        )]
        let columns = (tracks / COLUMN_MIN).floor().clamp(1.0, max_cols) as usize;
        Self {
            rows,
            row,
            pad,
            handle,
            art,
            height: dock_h,
            info_width,
            columns,
            roomy,
        }
    }
}

/// Narrowest the grid is laid out for beside a side dock.
const GRID_MIN: f32 = 200.0;
/// Track rows in the tallest wide dock (4K+ screens).
const DOCK_ROWS: usize = 5;
/// Height of the strip at the top of the side dock that holds the grab handle.
const HANDLE_ROW: f32 = 22.0;
/// Padding inside the side dock.
const DOCK_PAD: f32 = 18.0;
/// Grid scroll over which the page title shrinks to its compact size.
const HEADER_SHRINK: f32 = 80.0;
/// Pixels a wheel line scrolls, as the grid list itself counts them.
const WHEEL_LINE: f32 = 20.0;
/// Height of the sort buttons beside the title.
const ACTIONS_EDGE: f32 = 40.0;
/// Title size once the grid has scrolled.
const TITLE_COMPACT: f32 = 20.0;
/// Height of the count line under the title, its gap included.
const SUBTITLE_ROW: f32 = 22.0;
/// Gap under the title before the grid, full and compact.
const TITLE_GAP: (f32, f32) = (20.0, 12.0);
/// Gap between a top dock's separator and the start of the page scrollbar.
const SCROLLBAR_CLEAR: f32 = 8.0;
/// Cover edge in the side dock.
const DOCK_ART_SIDE: f32 = 150.0;
/// Width of the dock along a side edge until the user resizes it.
const DOCK_SIDE: f32 = 460.0;
/// Narrowest a side dock can be dragged.
const DOCK_SIDE_MIN: f32 = 260.0;
/// Widest a side dock can be dragged.
const DOCK_SIDE_MAX: f32 = 960.0;
/// Width of the grab strip on a side dock's inner edge.
const RESIZE_GRIP: f32 = 8.0;
/// Widest the dock gets while it is carried.
const DOCK_FLOAT: f32 = 920.0;
/// How fast the dock settles into place: about a quarter second.
const DOCK_OMEGA: f32 = 24.0;
/// How closely a carried dock follows the pointer.
const DOCK_FOLLOW: f32 = 42.0;
/// How fast the drop preview moves between edges.
const PREVIEW_OMEGA: f32 = 30.0;
/// Pointer travel before a press on the handle lifts the dock.
const DOCK_SLOP: f32 = 4.0;
/// Fraction of the width from either side edge that docks to that side.
const SIDE_ZONE: f32 = 0.22;
/// Longest frame a spring step accounts for, so a stall never jumps.
const MAX_FRAME: f32 = 1.0 / 30.0;
/// Narrowest a track column in the wide dock gets before it drops a column.
const COLUMN_MIN: f32 = 240.0;

/// A rectangle whose edges glide on springs.
#[derive(Debug, Clone, Copy)]
struct RectSpring {
    x: Spring,
    y: Spring,
    w: Spring,
    h: Spring,
}

impl RectSpring {
    const fn new(omega: f32) -> Self {
        Self {
            x: Spring::new(omega),
            y: Spring::new(omega),
            w: Spring::new(omega),
            h: Spring::new(omega),
        }
    }

    fn springs(&mut self) -> [&mut Spring; 4] {
        [&mut self.x, &mut self.y, &mut self.w, &mut self.h]
    }

    fn aim(&mut self, [x, y, w, h]: [f32; 4], omega: f32) {
        for (spring, to) in self.springs().into_iter().zip([x, y, w, h]) {
            spring.target = to;
            spring.omega = omega;
        }
    }

    fn jump(&mut self, rect: [f32; 4]) {
        for (spring, to) in self.springs().into_iter().zip(rect) {
            spring.jump(to);
        }
    }

    fn step(&mut self, dt: f32) {
        for spring in self.springs() {
            spring.step(dt);
        }
    }

    /// Snaps every edge that has stopped; reports whether all have.
    fn settle(&mut self) -> bool {
        // Every edge snaps, so no short-circuiting.
        let mut done = true;
        for spring in self.springs() {
            done &= spring.settle();
        }
        done
    }

    fn rect(&self) -> [f32; 4] {
        [self.x.value, self.y.value, self.w.value, self.h.value]
    }

    fn target(&self) -> [f32; 4] {
        [self.x.target, self.y.target, self.w.target, self.h.target]
    }
}

/// A press on the dock's handle that lifts the dock once it moves.
#[derive(Debug, Clone, Copy)]
struct DockDrag {
    start: Point<Pixels>,
    /// Where the pointer holds the carried dock, from its top left corner.
    grip: (f32, f32),
    active: bool,
}

/// A press on a side dock's inner edge that changes its width.
#[derive(Debug, Clone, Copy)]
struct DockResize {
    start_x: f32,
    start_width: f32,
}

/// The album grid with the album dock attached to one of its edges.
pub struct AlbumsView {
    store: Entity<Store>,
    router: Entity<Router>,
    list: ListState,
    grid: Option<Grid>,
    order: Arc<[usize]>,
    ordered_by: Option<(u64, AlbumSort, bool)>,
    last_route: Route,
    shown: Option<AlbumId>,
    pending_open: Option<gpui::Task<()>>,
    sort: AlbumSort,
    descending: bool,
    dock_side: DockSide,
    dock_target: DockSide,
    dock_rect: RectSpring,
    preview: RectSpring,
    /// Room the grid leaves above itself for a top dock, eased so the grid glides with it.
    top_room: Spring,
    dock_drag: Option<DockDrag>,
    /// Width of the dock along a side edge, as the user last left it.
    side_width: f32,
    dock_resize: Option<DockResize>,
    dock_area: Measured,
    dock_frame: Option<Instant>,
    dock_animating: bool,
    dock_page: usize,
    /// Scroll position of the side dock's track list.
    dock_scroll: ScrollHandle,
    paged_album: Option<AlbumId>,
    dock_was_shown: bool,
    /// Set by an album card on mouse down, before the page sees the same press.
    card_pressed: bool,
    /// Serial of the last [`crate::nav::Reveal`] handled.
    revealed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AlbumSort {
    Artist,
    Title,
    Year,
    Added,
    Played,
}

fn sort_albums<K: Ord>(order: &mut [usize], descending: bool, key: impl Fn(usize) -> K) {
    if descending {
        order.sort_by_cached_key(|&index| Reverse(key(index)));
    } else {
        order.sort_by_cached_key(|&index| key(index));
    }
}

impl std::fmt::Debug for AlbumsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlbumsView")
            .field("shown", &self.shown)
            .finish_non_exhaustive()
    }
}
impl AlbumsView {
    /// The albums of `store`, navigated through `router`.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        let side_width = store.read(cx).config.album_dock_width;
        let dock_side = store.read(cx).config.album_dock_side;
        Self {
            store,
            router,
            // Measure one extra card edge for artwork that is about to scroll into view.
            list: ListState::new(0, ListAlignment::Top, px(crate::tokens::GRID)),
            grid: None,
            order: Arc::default(),
            ordered_by: None,
            last_route: Route::Home,
            shown: None,
            pending_open: None,
            sort: AlbumSort::Artist,
            descending: false,
            dock_side,
            dock_target: dock_side,
            dock_rect: RectSpring::new(DOCK_OMEGA),
            preview: RectSpring::new(PREVIEW_OMEGA),
            top_room: Spring::new(DOCK_OMEGA),
            dock_drag: None,
            side_width,
            dock_resize: None,
            dock_area: Measured::default(),
            dock_frame: None,
            dock_animating: false,
            dock_page: 0,
            dock_scroll: ScrollHandle::new(),
            paged_album: None,
            dock_was_shown: false,
            card_pressed: false,
            revealed: 0,
        }
    }

    /// Room the dock takes from the page scrollbar's track: right, top and bottom.
    ///
    /// A right-hand dock also clears its resize strip, so the two never fight over a drag.
    pub(crate) fn scrollbar_insets(&self, window: &Window, cx: &App) -> (f32, f32, f32) {
        let area = self.dock_area_size(window, cx);
        let wide_h = WideDock::for_area(area).height;
        let (_, right, _, bottom) = self.dock_insets(area);
        let top = self.top_room.value;
        // The track starts clear of a top dock's separator, easing in with the dock.
        let top = top + SCROLLBAR_CLEAR * (top / wide_h.max(1.0)).min(1.0);
        let right = if right > 0.0 {
            right + RESIZE_GRIP / 2.0
        } else {
            0.0
        };
        (right, top, bottom)
    }

    /// Width and height of the page area the dock lives in, from the window.
    fn dock_area_size(&self, window: &Window, cx: &App) -> (f32, f32) {
        let width =
            content_width(window, self.router.read(cx)) + 2.0 * crate::layout::page_padding(window);
        let metrics = crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config);
        let height = (window_height(window) - metrics.chrome()).max(160.0);
        (width, height)
    }

    /// The window position of the page area's top left corner.
    fn dock_origin(&self, window: &Window, cx: &App) -> (f32, f32) {
        let bounds = self.dock_area.get();
        if bounds.size.width > px(0.0) {
            (f32::from(bounds.origin.x), f32::from(bounds.origin.y))
        } else {
            (
                0.0,
                crate::tokens::CAPTION
                    + crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config)
                        .nav
                    + crate::tokens::PANEL_INSET,
            )
        }
    }

    /// Width of a side dock in an area `width` wide, leaving the grid room.
    fn side_width_in(&self, width: f32) -> f32 {
        let padding = crate::layout::padding_for(width);
        let widest = DOCK_SIDE_MAX.min(width - GRID_MIN - 2.0 * padding);
        self.side_width
            .clamp(DOCK_SIDE_MIN, widest.max(DOCK_SIDE_MIN))
            .min(width)
    }

    /// Where the dock sits when attached to `side` of an area `width` by `height`.
    fn docked_rect(&self, side: DockSide, (width, height): (f32, f32)) -> [f32; 4] {
        // Every attached dock but the left one also covers the gap at the
        // window's right edge, so it runs flush to the frame.
        let gap = crate::tokens::PANEL_INSET;
        let wide_h = WideDock::for_area((width, height)).height;
        match side {
            DockSide::Bottom => [0.0, height - wide_h, width + gap, wide_h],
            // Reaches up over the gap under the top bar, so it meets the bar.
            DockSide::Top => [0.0, -gap, width + gap, wide_h + gap],
            DockSide::Left => [0.0, 0.0, self.side_width_in(width), height],
            DockSide::Right => {
                let side = self.side_width_in(width);
                [width - side, 0.0, side + gap, height]
            }
        }
    }

    /// Size of the dock while it is carried.
    fn float_size((width, height): (f32, f32)) -> (f32, f32) {
        let float_w = DOCK_FLOAT.min(width - 48.0).max(320.0);
        let wide_h = WideDock::for_area((float_w, height)).height;
        (float_w, wide_h)
    }

    /// The edge a dock dropped at `(x, y)` attaches to.
    fn side_at((x, y): (f32, f32), (width, height): (f32, f32)) -> DockSide {
        if x < width * SIDE_ZONE {
            DockSide::Left
        } else if x > width * (1.0 - SIDE_ZONE) {
            DockSide::Right
        } else if y < height / 2.0 {
            DockSide::Top
        } else {
            DockSide::Bottom
        }
    }

    /// Room the grid leaves for the dock: left, right, top and bottom.
    fn dock_insets(&self, area: (f32, f32)) -> (f32, f32, f32, f32) {
        if self.shown.is_none() {
            return (0.0, 0.0, 0.0, 0.0);
        }
        let side = self.side_width_in(area.0);
        let wide_h = WideDock::for_area(area).height;
        match self.dock_side {
            DockSide::Left => (side, 0.0, 0.0, 0.0),
            DockSide::Right => (0.0, side, 0.0, 0.0),
            DockSide::Top => (0.0, 0.0, wide_h, 0.0),
            DockSide::Bottom => {
                if self.dock_drag.is_some_and(|drag| drag.active) {
                    return (0.0, 0.0, 0.0, wide_h);
                }
                let visible = (area.1 - self.dock_rect.rect()[1]).clamp(0.0, wide_h);
                (0.0, 0.0, 0.0, visible)
            }
        }
    }

    fn wake_dock(&mut self, cx: &mut Context<Self>) {
        if !self.dock_animating {
            self.dock_animating = true;
            self.dock_frame = Some(Instant::now());
        }
        cx.notify();
    }

    /// Advances the dock and preview springs by the time since the last frame.
    fn tick_dock(&mut self, area: (f32, f32), window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown.is_some();
        if shown && !self.dock_was_shown {
            // Slide in from the edge it docks to.
            let rect = self.docked_rect(self.dock_side, area);
            let from = match self.dock_side {
                DockSide::Bottom => [rect[0], area.1, rect[2], rect[3]],
                DockSide::Top => [rect[0], -rect[3], rect[2], rect[3]],
                DockSide::Left => [-rect[2], rect[1], rect[2], rect[3]],
                DockSide::Right => [area.0, rect[1], rect[2], rect[3]],
            };
            if cx.reduce_motion() {
                self.dock_rect.jump(rect);
            } else {
                self.dock_rect.jump(from);
                self.dock_rect.aim(rect, DOCK_OMEGA);
                self.wake_dock(cx);
            }
        }
        self.dock_was_shown = shown;
        if !shown {
            self.dock_drag = None;
            self.dock_animating = false;
            self.dock_frame = None;
            self.top_room.jump(0.0);
            return;
        }
        let room = self.dock_insets(area).2;
        if self.top_room.target != room {
            if cx.reduce_motion() {
                self.top_room.jump(room);
            } else {
                self.top_room.target = room;
                self.wake_dock(cx);
            }
        }
        let lifted = self.dock_drag.is_some_and(|drag| drag.active);
        if !lifted {
            let rect = self.docked_rect(self.dock_side, area);
            if self.dock_animating && self.dock_resize.is_none() {
                // Follows a resize mid-flight.
                if self.dock_rect.target() != rect {
                    self.dock_rect.aim(rect, self.dock_rect.x.omega);
                }
            } else {
                self.dock_rect.jump(rect);
            }
        }
        if !self.dock_animating {
            return;
        }
        let now = Instant::now();
        let dt = self
            .dock_frame
            .map_or(0.0, |last| now.duration_since(last).as_secs_f32())
            .min(MAX_FRAME);
        self.dock_frame = Some(now);
        self.dock_rect.step(dt);
        self.preview.step(dt);
        self.top_room.step(dt);
        let settled = self.dock_rect.settle() & self.preview.settle() & self.top_room.settle();
        if settled && !lifted {
            self.dock_animating = false;
            self.dock_frame = None;
        } else {
            window.request_animation_frame();
        }
    }

    fn handle_pressed(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (ox, oy) = self.dock_origin(window, cx);
        let [x, y, ..] = self.dock_rect.rect();
        self.dock_drag = Some(DockDrag {
            start: event.position,
            grip: (
                f32::from(event.position.x) - ox - x,
                f32::from(event.position.y) - oy - y,
            ),
            active: false,
        });
        cx.notify();
    }

    fn resize_pressed(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        let area = self.dock_area_size(window, cx);
        if event.click_count >= 2 {
            // Double-click puts the dock back at its usual width.
            self.side_width = DOCK_SIDE;
            self.store
                .update(cx, |store, cx| store.set_album_dock_width(DOCK_SIDE, cx));
            cx.notify();
            return;
        }
        self.dock_resize = Some(DockResize {
            start_x: f32::from(event.position.x),
            start_width: self.side_width_in(area.0),
        });
        cx.notify();
    }

    fn dock_moved(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(resize) = self.dock_resize {
            let travel = f32::from(position.x) - resize.start_x;
            let grown = match self.dock_side {
                DockSide::Right => -travel,
                _ => travel,
            };
            self.side_width = resize.start_width + grown;
            // Store what the edge can actually reach, so it never sticks past a limit.
            let area = self.dock_area_size(window, cx);
            self.side_width = self.side_width_in(area.0);
            cx.notify();
            return;
        }
        let Some(mut drag) = self.dock_drag else {
            return;
        };
        let area = self.dock_area_size(window, cx);
        let (ox, oy) = self.dock_origin(window, cx);
        let (px_, py) = (f32::from(position.x) - ox, f32::from(position.y) - oy);
        let (float_w, float_h) = Self::float_size(area);
        if !drag.active {
            let travel = (position.x - drag.start.x)
                .abs()
                .max((position.y - drag.start.y).abs());
            if f32::from(travel) < DOCK_SLOP {
                return;
            }
            // Keep the same spot of the handle under the pointer as the dock
            // shrinks or grows to its carried size.
            let [_, _, w, _] = self.dock_rect.rect();
            let along = if w > 0.0 { drag.grip.0 / w } else { 0.5 };
            drag.grip = (along * float_w, drag.grip.1.clamp(0.0, HANDLE_ROW));
            drag.active = true;
            self.dock_target = self.dock_side;
            self.preview.jump(self.docked_rect(self.dock_side, area));
        }
        self.dock_drag = Some(drag);
        let x = (px_ - drag.grip.0).clamp(0.0, (area.0 - float_w).max(0.0));
        let y = (py - drag.grip.1).clamp(0.0, (area.1 - float_h).max(0.0));
        self.dock_rect.aim([x, y, float_w, float_h], DOCK_FOLLOW);
        let target = Self::side_at((px_, py), area);
        if target != self.dock_target {
            self.dock_target = target;
        }
        self.preview
            .aim(self.docked_rect(self.dock_target, area), PREVIEW_OMEGA);
        if cx.reduce_motion() {
            self.dock_rect.jump(self.dock_rect.target());
            self.preview.jump(self.preview.target());
        }
        self.wake_dock(cx);
    }

    fn dock_released(&mut self, _: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.dock_resize.take().is_some() {
            let width = self.side_width;
            self.store
                .update(cx, |store, cx| store.set_album_dock_width(width, cx));
            cx.notify();
            return;
        }
        let Some(drag) = self.dock_drag.take() else {
            return;
        };
        if !drag.active {
            cx.notify();
            return;
        }
        let area = self.dock_area_size(window, cx);
        self.dock_side = self.dock_target;
        let side = self.dock_side;
        self.store
            .update(cx, |store, cx| store.set_album_dock_side(side, cx));
        self.dock_rect
            .aim(self.docked_rect(self.dock_side, area), DOCK_OMEGA);
        if cx.reduce_motion() {
            self.dock_rect.jump(self.dock_rect.target());
        }
        self.wake_dock(cx);
    }

    fn update_order(&mut self, library: &Library, revision: u64) {
        let sort = self.sort;
        let descending = self.descending;
        let cache_key = (revision, sort, descending);
        if self.ordered_by == Some(cache_key) {
            return;
        }
        let mut order: Vec<_> = (0..library.albums.len()).collect();
        let entry = |index: usize| &library.albums[index];
        match sort {
            // The library already uses this order.
            AlbumSort::Artist if !descending => {}
            AlbumSort::Artist => sort_albums(&mut order, descending, |index| {
                (
                    entry(index).artist.to_lowercase(),
                    entry(index).title.to_lowercase(),
                )
            }),
            AlbumSort::Title => {
                sort_albums(&mut order, descending, |index| {
                    entry(index).title.to_lowercase()
                });
            }
            AlbumSort::Year => {
                sort_albums(&mut order, descending, |index| {
                    (entry(index).year, &entry(index).title)
                });
            }
            AlbumSort::Added => sort_albums(&mut order, descending, |index| entry(index).added_at),
            AlbumSort::Played => sort_albums(&mut order, descending, |index| {
                entry(index)
                    .tracks
                    .iter()
                    .filter_map(|&i| library.tracks[i].last_played)
                    .max()
            }),
        }
        self.order = order.into();
        self.ordered_by = Some(cache_key);
    }

    fn sync_rows(&mut self, grid: Grid, count: usize) {
        let rows = grid.rows(count);
        if self.grid != Some(grid) || self.list.item_count() != rows {
            let mut top = self.list.logical_scroll_top();
            if let Some(previous) = self.grid {
                top.item_ix = top.item_ix * previous.columns / grid.columns;
            }
            self.list
                .reset_with_uniform_height(rows, px(grid.row_height()));
            self.list.scroll_to(top);
            self.grid = Some(grid);
        }
    }

    /// Opens the album of a song picked in the search field at its disc,
    /// with the album's card scrolled into view.
    fn take_reveal(&mut self, library: &Library, grid: Grid, cx: &App) {
        let router = self.router.read(cx);
        let Some(reveal) = router.reveal.filter(|reveal| {
            matches!(router.route, Route::Albums | Route::Album(_))
                && reveal.serial != self.revealed
        }) else {
            return;
        };
        self.revealed = reveal.serial;
        let Some(index) = library.index_of(reveal.track) else {
            return;
        };
        let Some(&id) = library.album_of.get(index) else {
            return;
        };
        self.pending_open = None;
        self.shown = Some(id);
        self.paged_album = Some(id);
        self.dock_page = page_of(library, id.0, index);
        self.dock_scroll.set_offset(Point::default());
        if let Some(position) = self.order.iter().position(|&album| album == id.0) {
            self.list
                .scroll_to_reveal_item(position / grid.columns.max(1));
        }
    }

    fn grid(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let revision = state.revision;
        let count = library.albums.len();
        let router = self.router.read(cx);
        let route = router.route;
        let area = self.dock_area_size(window, cx);
        let (inset_left, inset_right, _, _) = self.dock_insets(area);
        let grid = Grid::albums(
            (content_width(window, router) - inset_left - inset_right).max(GRID_MIN),
            state.config.album_columns,
            crate::layout::LayoutMetrics::current(window, &state.config),
        );
        if count == 0 {
            if state.loading_library || state.scan.is_some() {
                // Two rows communicate the grid structure without filling a tall window artificially.
                return div()
                    .size_full()
                    .pt(px(PAGE_TOP))
                    .px(px(crate::layout::page_padding(window)))
                    .overflow_hidden()
                    .child(header("Albums", None, div(), &palette))
                    .children((0..2).map(|_| {
                        grid_row(
                            (0..grid.columns)
                                .map(|_| card_skeleton(grid.card, &palette))
                                .collect(),
                            grid,
                        )
                    }))
                    .into_any_element();
            }
            return empty(
                Icon::Album,
                "No albums yet",
                "Albums appear here once your music folder is scanned.",
                &palette,
            )
            .size_full()
            .into_any_element();
        }
        self.update_order(&library, revision);
        self.sync_rows(grid, count);
        self.take_reveal(&library, grid, cx);
        self.last_route = route;
        let sort = self.sort;
        let descending = self.descending;
        let sort_label = match sort {
            AlbumSort::Artist => "Artist",
            AlbumSort::Title => "Title",
            AlbumSort::Year => "Year",
            AlbumSort::Added => "Recently added",
            AlbumSort::Played => "Recently played",
        };
        let sort_view = cx.entity();
        // Styled like the direction pill beside it: same fill, padding, type and icon size.
        let sort_button = Button::new("albums-sort")
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(palette.fg)
                    .hover(palette.bg4)
                    .active(palette.bg4),
            )
            .bg(palette.bg3)
            .h_auto()
            .px(px(14.0))
            .py(px(9.0))
            .rounded_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(crate::layout::font(TEXT))
                    .line_height(phi())
                    .child(icon(Icon::CaretDown, 16.0, palette.fg))
                    .child(format!("Sort: {sort_label}")),
            )
            .dropdown_menu(move |mut menu, _, _| {
                for (label, option) in [
                    ("Artist", AlbumSort::Artist),
                    ("Title", AlbumSort::Title),
                    ("Year", AlbumSort::Year),
                    ("Recently added", AlbumSort::Added),
                    ("Recently played", AlbumSort::Played),
                ] {
                    let view = sort_view.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(option == sort).on_click(
                        move |_, _, cx| {
                            view.update(cx, |view, cx| {
                                view.sort = option;
                                view.list.scroll_to(ListOffset::default());
                                cx.notify();
                            })
                        },
                    ));
                }
                menu
            });
        let direction_view = cx.entity();
        let direction_button = div()
            .id("albums-sort-direction")
            .px(px(14.0))
            .py(px(9.0))
            .flex()
            .items_center()
            .gap(px(8.0))
            .rounded_full()
            .bg(palette.bg3)
            .text_color(palette.fg)
            .cursor_pointer()
            .hover(|style| style.bg(palette.bg4))
            .on_click(move |_, _, cx| {
                direction_view.update(cx, |view, cx| {
                    view.descending = !view.descending;
                    view.list.scroll_to(ListOffset::default());
                    cx.notify();
                })
            })
            .child(icon(
                if descending {
                    Icon::SortDescending
                } else {
                    Icon::SortAscending
                },
                16.0,
                palette.fg,
            ))
            .child(if descending {
                "Descending"
            } else {
                "Ascending"
            });
        let (store, router) = (self.store.clone(), self.router.clone());
        let view = cx.entity();
        let order = Arc::clone(&self.order);
        let rows = list(self.list.clone(), move |row, window, cx| {
            let from = row * grid.columns;
            let to = (from + grid.columns).min(count);
            let cards = (from..to)
                .map(|position| {
                    let album = order[position];
                    let artist = SharedString::from(Arc::clone(&library.albums[album].artist));
                    album_card(
                        &library, album, grid.card, artist, &store, &router, &view, window, cx,
                    )
                })
                .collect();
            grid_row(cards, grid).into_any_element()
        });
        self.router.read(cx).scroll.bind(&self.list);
        self.tick_dock(area, window, cx);
        let inset_top = self.top_room.value;
        let inset_bottom = self.dock_insets(area).3;
        let dock = self.shown.map(|id| self.dock(id, area, window, cx));
        let preview = self
            .dock_drag
            .is_some_and(|drag| drag.active)
            .then(|| self.drop_preview(cx));
        // The title tightens as the grid scrolls, giving the grid more room.
        let scrolled = -f32::from(self.list.scroll_px_offset_for_scrollbar().y);
        let shrink = (scrolled / HEADER_SHRINK).clamp(0.0, 1.0);
        // The grid starts below the gap under the top bar and stops short of the
        // gap at the right edge; only an attached dock reaches into them.
        let page = div()
            .absolute()
            .top(px(crate::tokens::PANEL_INSET))
            .left_0()
            .right(px(crate::tokens::PANEL_INSET))
            .bottom_0()
            .flex()
            .flex_col()
            .pl(px(inset_left))
            .pr(px(inset_right))
            .pb(px(inset_bottom))
            .pt(px(PAGE_TOP * (1.0 - 0.5 * shrink) + inset_top))
            // A wheel over the title or margins scrolls the grid as well.
            .on_scroll(cx.listener(|view, event: &gpui::ScrollEvent, _, cx| {
                if view.list.viewport_bounds().contains(&event.position) {
                    return;
                }
                let delta = event.delta.pixel_delta(px(WHEEL_LINE)).y;
                let top = -view.list.scroll_px_offset_for_scrollbar().y;
                let max = view.list.max_offset_for_scrollbar().y;
                let to = (top - delta).max(px(0.0)).min(max);
                view.list.scroll_by(to - top);
                cx.notify();
            }))
            // A press anywhere but an album card or the dock (which occludes
            // the page) puts the dock away.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, window, cx| {
                    // Decided once the whole press has been dispatched, so an album
                    // card's own handler has marked it whichever runs first; closing
                    // here first would restart the dock's slide on every double-click.
                    cx.defer_in(window, |view, _, cx| {
                        if !std::mem::take(&mut view.card_pressed) {
                            view.close_dock(cx);
                        }
                    });
                }),
            )
            .child(measure(&self.dock_area))
            .child(capture(
                cx.entity(),
                self.dock_drag.is_some() || self.dock_resize.is_some(),
                Self::dock_moved,
                Self::dock_released,
            ))
            .child(
                div()
                    .px(px(crate::layout::page_padding(window)))
                    .child(shrinking_header(
                        "Albums",
                        albums(count).into(),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(sort_button)
                            .child(direction_button),
                        &palette,
                        shrink,
                    )),
            )
            .child(
                rows.flex_1()
                    .min_h(px(0.0))
                    .px(px(crate::layout::page_padding(window)))
                    .pb(px(PAGE_BOTTOM)),
            )
            .child(keep_row_heights(self.list.clone(), grid))
            .children(preview)
            .children(dock)
            // Keeps the resize cursor while the pointer runs ahead of the edge.
            .when(self.dock_resize.is_some(), |page| {
                page.child(div().absolute().inset_0().cursor_col_resize())
            });
        div().size_full().relative().child(page).into_any_element()
    }

    /// Puts the dock away, leaving an album's own route for the grid.
    fn close_dock(&mut self, cx: &mut Context<Self>) {
        self.pending_open = None;
        let Some(id) = self.shown.take() else {
            return;
        };
        cx.notify();
        self.router.update(cx, |router, cx| {
            if router.route == Route::Album(id) {
                router.go(Route::Albums, cx);
            }
        });
    }

    /// Where the dock will land if released now: a soft outline of that edge.
    fn drop_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        let [x, y, w, h] = self.preview.rect();
        div()
            .absolute()
            .left(px(x + 6.0))
            .top(px(y + 6.0))
            .w(px((w - 12.0).max(0.0)))
            .h(px((h - 12.0).max(0.0)))
            .rounded(px(RADIUS_CARD))
            .bg(palette.accent.alpha(0.07))
            .border_2()
            .border_color(palette.accent.alpha(0.55))
            .into_any_element()
    }

    /// The album dock: grab handle and close button in its top strip, then the album panel.
    fn dock(
        &mut self,
        id: AlbumId,
        area: (f32, f32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = palette(cx);
        let library = Arc::clone(&self.store.read(cx).library);
        if id.0 >= library.albums.len() {
            return div().into_any_element();
        }
        if self.paged_album != Some(id) {
            self.paged_album = Some(id);
            self.dock_page = 0;
            self.dock_scroll.set_offset(Point::default());
        }
        let [x, y, w, h] = self.dock_rect.rect();
        let lifted = self.dock_drag.is_some_and(|drag| drag.active);
        let docked = self.docked_rect(self.dock_side, area);
        // Attached once it is back against its edge; carried or in flight it is a card.
        let attached = !lifted
            && self
                .dock_rect
                .rect()
                .iter()
                .zip(docked)
                .all(|(now, to)| (now - to).abs() < 1.5);
        let side = !lifted && matches!(self.dock_side, DockSide::Left | DockSide::Right);
        // Lay the content out for where the dock is going, not the size it has
        // mid-flight, so rows and pages don't reflow on every animation frame.
        let [_, _, layout_w, layout_h] = if lifted {
            self.dock_rect.rect()
        } else {
            docked
        };
        let (spec, dock_pad, handle_row) = if side {
            let side_roomy = layout_w >= 340.0 && layout_h >= 720.0;
            let side_pad = if side_roomy { DOCK_PAD } else { 14.0 };
            let side_handle = if side_roomy { HANDLE_ROW } else { 22.0 };
            let side_row = if side_roomy { ROOMY_ROW } else { 28.0 };
            let side_action = if side_roomy {
                ROOMY_ACTION_EDGE
            } else {
                ACTION_EDGE
            };
            // Handle, cover, actions, list, then the pager under the list.
            // A narrow dock shrinks the cover, so the title keeps room beside it.
            let art = ((layout_w - 2.0 * side_pad - 20.0) * 0.5).clamp(72.0, DOCK_ART_SIDE);
            let fixed =
                side_handle + art + 12.0 + side_action + 12.0 + 12.0 + ROOMY_PAGER + side_pad;
            // Whole rows only.
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a small positive count"
            )]
            let rows = ((layout_h - fixed + ROW_GAP) / (side_row + ROW_GAP))
                .floor()
                .max(4.0) as usize;
            (
                PanelSpec {
                    layout: Layout::Stacked,
                    art,
                    columns: 1,
                    rows,
                    row: side_row,
                    page: self.dock_page,
                    title_route: None,
                    roomy: side_roomy,
                    wide_info: None,
                    scroll: Some(self.dock_scroll.clone()),
                },
                side_pad,
                side_handle,
            )
        } else {
            let wide = WideDock::for_area((layout_w, area.1));
            (
                PanelSpec {
                    layout: Layout::Wide,
                    art: wide.art,
                    columns: wide.columns,
                    rows: wide.rows,
                    row: wide.row,
                    page: self.dock_page,
                    title_route: None,
                    roomy: wide.roomy,
                    wide_info: Some(wide.info_width),
                    scroll: Some(self.dock_scroll.clone()),
                },
                wide.pad,
                wide.handle,
            )
        };
        let view = cx.entity();
        let cover = div()
            .id("album-dock-cover")
            .size_full()
            .child(cover_with(
                album_cover(&library, id.0, Quality::fit(spec.art, window), window, cx),
                Icon::Album,
                spec.art,
                RADIUS_COVER,
                &palette,
            ))
            .into_any_element();
        let close = inset_key(
            "album-dock-close",
            Icon::Close,
            CLOSE_EDGE,
            CLOSE_GLYPH,
            false,
            &palette,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| view.update(cx, |view, cx| view.close_dock(cx)));
        let page_view = cx.entity();
        let on_page: OnPage = Rc::new(move |page, _, cx| {
            page_view.update(cx, |view, cx| {
                view.dock_page = page;
                view.dock_scroll.set_offset(Point::default());
                cx.notify();
            });
        });
        let grip = palette.fg2.alpha(if lifted { 0.75 } else { 0.4 });
        let grip_hover = palette.fg2.alpha(0.7);
        let handle = div()
            .id("album-dock-handle")
            .relative()
            .h(px(handle_row))
            .flex_none()
            .w_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_grab()
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_pressed))
            .child(
                div()
                    .id("album-dock-grip")
                    .w(px(36.0))
                    .h(px(4.0))
                    .rounded_full()
                    .bg(grip)
                    .hover(move |style| style.bg(grip_hover)),
            );
        // Docked under the top bar, the handle sits at the bottom, by the grid it drags over.
        // Set from release on, not only once attached, so nothing jumps as it lands.
        let to_top = !lifted && self.dock_side == DockSide::Top;
        let grip_below = to_top;
        let (handle_above, handle_below) = if grip_below {
            (None, Some(handle))
        } else {
            (Some(handle), None)
        };
        let panel = album_panel(
            &library,
            id.0,
            cover,
            spec,
            &on_page,
            None,
            &self.store,
            &self.router,
            cx,
        );
        let mut shell = div()
            .id("album-dock")
            .occlude()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w.max(0.0)))
            .h(px(h.max(0.0)))
            .flex()
            .flex_col()
            .overflow_hidden()
            // Heading for the top bar, it takes the bar's surface from release on.
            .bg(if to_top { palette.bg } else { palette.bg2 })
            .border_color(palette.line)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .children(handle_above)
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .pl(px(dock_pad))
                    .pr(px(if side { dock_pad } else { dock_pad.max(32.0) }))
                    .when(grip_below, |body| {
                        body.pt(px(dock_pad + crate::tokens::PANEL_INSET))
                    })
                    .when(!grip_below, |body| body.pb(px(dock_pad)))
                    .child(panel),
            )
            .children(handle_below)
            // In the corner clear of the track list's right padding.
            .child(
                div()
                    .absolute()
                    .when(grip_below, |slot| slot.bottom(px(4.0)))
                    .when(!grip_below, |slot| slot.top(px(4.0)))
                    .right(px(CLOSE_INSET))
                    .child(close),
            );
        shell = match (attached, self.dock_side) {
            // Seamless with the transport bar below it: only the top corners round.
            (true, DockSide::Bottom) => shell
                .rounded_tl(px(RADIUS_CARD))
                .rounded_tr(px(RADIUS_CARD))
                .border_t_1(),
            // Seamless with the top bar above it: only the bottom corners round.
            // It takes the bar's darker surface, as the bottom dock takes the transport's.
            // A lit edge separates it from the grid that scrolls under it.
            (true, DockSide::Top) => shell
                .rounded_bl(px(RADIUS_CARD))
                .rounded_br(px(RADIUS_CARD))
                .border_b_1()
                .border_color(palette.fg.alpha(0.16)),
            (true, DockSide::Left) => shell.border_r_1(),
            (true, DockSide::Right) => shell.border_l_1(),
            (false, _) => shell.rounded(px(RADIUS_CARD)).border_1().shadow_lg(),
        };
        if !attached || !side {
            return shell.into_any_element();
        }
        // A strip over the inner edge, like a sidebar's, that drags the width.
        let resizing = self.dock_resize.is_some();
        let edge = if self.dock_side == DockSide::Left {
            x + w - RESIZE_GRIP / 2.0
        } else {
            x - RESIZE_GRIP / 2.0
        };
        let line = palette.accent;
        let grip = div()
            .id("album-dock-resize")
            .occlude()
            .absolute()
            .left(px(edge))
            .top(px(y))
            .w(px(RESIZE_GRIP))
            .h(px(h.max(0.0)))
            .flex()
            .justify_center()
            .cursor_col_resize()
            .group("album-dock-resize")
            .on_mouse_down(MouseButton::Left, cx.listener(Self::resize_pressed))
            .child(
                div()
                    .w(px(2.0))
                    .h_full()
                    .when(resizing, |bar| bar.bg(line))
                    .group_hover("album-dock-resize", |bar| bar.bg(line.alpha(0.7))),
            );
        div()
            .absolute()
            .inset_0()
            .child(shell)
            .child(grip)
            .into_any_element()
    }
}

impl Render for AlbumsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Route::Album(id) = self.router.read(cx).route {
            self.pending_open = None;
            self.shown = Some(id);
        }
        self.grid(window, cx)
    }
}

/// The page title, its count and actions, tightening as the grid under it scrolls.
///
/// Puts the grid's row height back on rows the list has forgotten.
///
/// GPUI's list drops every row height, hints included, on its first layout
/// and whenever its width changes. Rows not drawn since then count as zero
/// height, so the scrollbar thumb starts too long and shrinks and jumps back
/// as rows scroll into view. This empty element is laid out after the list,
/// so the heights are back before the scrollbar reads them in the same frame.
fn keep_row_heights(rows: ListState, grid: Grid) -> impl IntoElement {
    gpui::canvas(
        move |_, _, _| {
            // Unknown only when some row has no height at all; a list too short to
            // scroll also answers "unknown", and re-hinting a few rows costs nothing.
            if rows.is_scrolled_to_end().is_none() {
                drop(rows.with_uniform_item_height(px(grid.row_height())));
            }
        },
        |_, (), _, _| {},
    )
    .absolute()
    .size_0()
}

/// At `shrink` 0 it matches the other page headers; at 1 the title is compact,
/// the count line has folded away and a hairline marks where the grid slides under.
fn shrinking_header(
    title: &'static str,
    sub: SharedString,
    actions: impl IntoElement,
    palette: &crate::theme::Palette,
    shrink: f32,
) -> impl IntoElement {
    let lerp = |from: f32, to: f32| from + (to - from) * shrink;
    let size = lerp(crate::tokens::TEXT_H1, TITLE_COMPACT);
    let gap = lerp(TITLE_GAP.0, TITLE_GAP.1);
    div()
        .flex()
        .flex_wrap()
        .items_end()
        .gap_x(px(16.0))
        .gap_y(px(8.0))
        // Half the gap above the hairline, half below it.
        .mb(px(gap / 2.0))
        .pb(px(gap / 2.0))
        .border_b_1()
        .border_color(palette.fg.alpha(0.10 * shrink))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                // As tall as the buttons at least, so the compact title centers on them.
                .min_h(px(ACTIONS_EDGE))
                .flex()
                .flex_col()
                .justify_center()
                .child(
                    div()
                        .truncate()
                        .text_size(crate::layout::font(size))
                        .font_weight(crate::components::controls::WEIGHT_PAGE)
                        .line_height(crate::layout::font(size * 1.2))
                        .child(title),
                )
                .child(
                    div()
                        .h(crate::layout::font(SUBTITLE_ROW * (1.0 - shrink)))
                        .overflow_hidden()
                        .opacity(1.0 - shrink)
                        .child(
                            div()
                                .truncate()
                                .mt(px(4.0))
                                .text_color(palette.fg2)
                                .child(sub),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .child(actions),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_dock_scales_down_on_shorter_screens_and_keeps_grid_room() {
        let cases = [
            (720.0, 360.0),
            (1280.0, 560.0),
            (1366.0, 600.0),
            (1440.0, 720.0),
            (1920.0, 900.0),
            (2560.0, 1240.0),
            (3840.0, 1920.0),
        ];
        let mut prev_height = 0.0_f32;
        for (w, h) in cases {
            let dock = WideDock::for_area((w, h));
            assert!(dock.height >= prev_height, "monotonic dock height at {w}x{h}");
            assert!(
                dock.height <= h * 0.35,
                "dock ({}) leaves enough grid room at {w}x{h}",
                dock.height
            );
            assert!((1..=4).contains(&dock.columns));
            assert!(dock.art >= 80.0);
            prev_height = dock.height;
        }
        assert_eq!(WideDock::for_area((720.0, 360.0)).columns, 1);
        assert_eq!(WideDock::for_area((720.0, 360.0)).rows, 4);
        assert_eq!(WideDock::for_area((1920.0, 900.0)).rows, 5);
        assert!(WideDock::for_area((1920.0, 900.0)).height <= 165.0);
        assert_eq!(WideDock::for_area((2560.0, 1240.0)).rows, 5);
        assert!(WideDock::for_area((2560.0, 1240.0)).height <= 180.0);
        assert_eq!(WideDock::for_area((3840.0, 1920.0)).rows, 5);
        assert!(WideDock::for_area((3840.0, 1920.0)).height <= 190.0);
    }
}
