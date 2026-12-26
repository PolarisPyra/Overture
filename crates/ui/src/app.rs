//! Main window shell and application startup.

// Rust guideline compliant 2026-10-09

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use overture_library::Library;

use crate::kit::{
    InteractiveElementExt as _, TitleBar,
    input::{Input, InputEvent, InputState},
    scroll::{Scrollbar, ScrollbarMode},
};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    ParentElement as _, QuitMode, Render, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, Window, WindowOptions, div, point, px,
};

/// Width of the search pill, widening as its results open.
///
/// The closed pill stays compact; at full `progress` it widens without
/// crowding the navigation links on narrow windows.
fn search_width_for(viewport: f32, progress: f32) -> f32 {
    let nav_budget = (viewport - 436.).max(140.);
    let closed = (viewport * 0.14)
        .clamp(130., 280.)
        .min(nav_budget.max(110.));
    let open = (viewport * 0.28).clamp(240., 640.).min(nav_budget);
    closed + (open - closed) * progress
}

fn search_width(window: &Window, progress: f32) -> f32 {
    search_width_for(f32::from(crate::layout::viewport(window).width), progress)
}

/// Width of the results dropdown hanging below the pill.
///
/// Matches the open pill on wide windows and keeps enough room for song titles
/// and footer actions when the pill itself is constrained by a narrow header.
fn search_dropdown_width(window: &Window, progress: f32) -> f32 {
    let viewport = f32::from(crate::layout::viewport(window).width);
    let pill = search_width_for(viewport, progress) - 12. * progress;
    pill.max(300.0_f32.min((viewport - 24.0).max(200.0)))
}

const SEARCH_LIMIT: usize = 20;
const SEARCH_ROW_HEIGHT: f32 = 60.0;
const SEARCH_MAX_HEIGHT: f32 = 400.0;
const HEADER_GAP: f32 = 10.0;
const SEARCH_PADDING: f32 = 8.0;
/// Height of the bar under the search results with the count and actions.
const SEARCH_FOOTER: f32 = 40.0;
/// Extra height the search field gains while its results are open.
const SEARCH_OPEN_GROWTH: f32 = 4.0;

/// Uniform height shared by the nav track, search field, and settings button.
fn nav_control_height(nav: f32) -> f32 {
    (nav - 16.0).clamp(32.0, 38.0).round()
}

/// Horizontal inset for the navbar.
fn nav_padding_x(compact: bool) -> f32 {
    if compact { 8.0 } else { 12.0 }
}

struct SearchMatches {
    query: String,
    revision: u64,
    tracks: Arc<[usize]>,
}

use overture_system::{
    instance::{Instance, LaunchAction, LaunchArgs, acquire as acquire_instance},
    keymap::Action,
};

use crate::{
    assets::{Assets, Icon, icon, load_fonts},
    components::{artwork::cover, coverflow::Coverflow, player::Player, pointer::capture, top_nav},
    covers::{Quality, track_cover},
    nav::{Panel, Route, Router},
    shortcuts,
    store::{LaunchInbox, Store, StoreEvent},
    theme::{self, palette},
    tokens::{CAPTION, RADIUS_ROW},
    views::{
        AlbumsView, ArtistsView, ComposersView, FavoritesView, FoldersView, GenresView, HealthView,
        HomePage, LibraryPage, LyricsView, PlaylistsView, StatsView, YearsView,
    },
};

/// The complete Overture window.
pub struct AppView {
    store: Entity<Store>,
    router: Entity<Router>,
    player: Entity<Player>,
    home: Entity<HomePage>,
    pages: Entity<LibraryPage>,
    albums: Entity<AlbumsView>,
    artists: Entity<ArtistsView>,
    favorites: Entity<FavoritesView>,
    genres: Entity<GenresView>,
    composers: Entity<ComposersView>,
    folders: Entity<FoldersView>,
    years: Entity<YearsView>,
    stats: Entity<StatsView>,
    health: Entity<HealthView>,
    playlists: Entity<PlaylistsView>,
    /// The lyrics panel, resizable on the right or expanded over the page.
    lyrics: Entity<LyricsView>,
    /// Whether the user is currently dragging the lyrics panel's left resize edge.
    lyrics_dragging: bool,
    route: Route,
    shortcut_focus: gpui::FocusHandle,
    search: Entity<InputState>,
    search_open: bool,
    search_selection: Option<usize>,
    search_scroll: ScrollHandle,
    /// The queue side panel.
    queue_panel: Entity<crate::components::queue_panel::QueuePanel>,
    search_matches: Option<SearchMatches>,
    search_transition: f32,
    search_frame: Option<Instant>,
    /// A left press landed on empty space in the navigation row, so moving
    /// the pointer starts a window move.
    #[cfg(not(target_os = "windows"))]
    nav_press: bool,
    /// The first render has run, for the startup trace.
    rendered: bool,
}

impl std::fmt::Debug for AppView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppView").finish_non_exhaustive()
    }
}

impl AppView {
    /// Creates the window's child views backed by the long-lived `store` and `router`.
    pub fn new(
        store: Entity<Store>,
        router: Entity<Router>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::startup::mark("window open, building views");
        let player = cx.new(|cx| Player::new(store.clone(), router.clone(), cx));
        let coverflow = cx.new(|cx| Coverflow::new(store.clone(), router.clone(), cx));
        let home = cx.new(|cx| HomePage::new(store.clone(), router.clone(), coverflow.clone(), cx));
        let pages = cx.new(|cx| LibraryPage::new(store.clone(), router.clone(), cx));
        let albums = cx.new(|cx| AlbumsView::new(store.clone(), router.clone(), cx));
        let artists = cx.new(|cx| ArtistsView::new(store.clone(), router.clone(), cx));
        let favorites = cx.new(|cx| FavoritesView::new(store.clone(), router.clone(), cx));
        let genres = cx.new(|cx| GenresView::new(store.clone(), router.clone(), cx));
        let composers = cx.new(|cx| ComposersView::new(store.clone(), router.clone(), cx));
        let folders = cx.new(|cx| FoldersView::new(store.clone(), router.clone(), cx));
        let years = cx.new(|cx| YearsView::new(store.clone(), router.clone(), cx));
        let stats = cx.new(|cx| StatsView::new(store.clone(), router.clone(), cx));
        let health = cx.new(|cx| HealthView::new(store.clone(), router.clone(), cx));
        let playlists = cx.new(|cx| PlaylistsView::new(store.clone(), router.clone(), cx));
        let lyrics = cx.new(|cx| LyricsView::new(store.clone(), router.clone(), cx));
        cx.observe_window_bounds(window, |this, window, cx| {
            // Repaint the title bar immediately when maximize/restore or
            // fullscreen state changes so the caption icon and corner radii
            // stay in sync even when geometry persistence is disabled.
            cx.notify();
            let (bounds, maximized) = match window.window_bounds() {
                gpui::WindowBounds::Windowed(bounds) => (bounds, false),
                gpui::WindowBounds::Maximized(bounds) => (bounds, true),
                // Fullscreen is left by the time Overture starts again.
                gpui::WindowBounds::Fullscreen(_) => return,
            };
            let geometry = overture_system::settings::Geometry {
                x: bounds.origin.x.into(),
                y: bounds.origin.y.into(),
                width: bounds.size.width.into(),
                height: bounds.size.height.into(),
                maximized,
            };
            this.store
                .update(cx, |store, cx| store.remember_window(geometry, cx));
        })
        .detach();
        // Repaint the title bar when window focus changes so Windows caption
        // buttons update between active and inactive colors immediately.
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search for a song"));
        let search_store = store.clone();
        cx.subscribe_in(
            &search,
            window,
            move |this, input, event: &InputEvent, _, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    search_store.update(cx, |store, cx| store.set_search_query(query, cx));
                    this.search_open = true;
                    this.search_selection = None;
                    cx.notify();
                }
                InputEvent::Focus => {
                    this.search_open = true;
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.search_open = false;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {}
            },
        )
        .detach();
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        let queue_panel = cx.new(|cx| {
            crate::components::queue_panel::QueuePanel::new(store.clone(), router.clone(), cx)
        });
        Self {
            store,
            router,
            shortcut_focus: cx.focus_handle(),
            player,
            home,
            pages,
            albums,
            artists,
            favorites,
            genres,
            composers,
            folders,
            years,
            stats,
            health,
            playlists,
            lyrics,
            lyrics_dragging: false,
            route: Route::Home,
            search,
            search_open: false,
            #[cfg(not(target_os = "windows"))]
            nav_press: false,
            search_selection: None,
            search_scroll: ScrollHandle::new(),
            queue_panel,
            search_matches: None,
            search_transition: 0.0,
            search_frame: None,
            rendered: false,
        }
    }

    fn search_progress(&self) -> f32 {
        let t = self.search_transition;
        t * t * (3.0 - 2.0 * t)
    }

    fn search_height(&self, window: &Window, cx: &Context<Self>) -> f32 {
        let metrics = crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config);
        let viewport_h = f32::from(crate::layout::viewport(window).height);
        let max_height = (viewport_h - metrics.chrome() - SEARCH_FOOTER - 24.0)
            .clamp(140.0, SEARCH_MAX_HEIGHT);
        self.search_matches.as_ref().map_or(0.0, |matches| {
            // The result cap fits exactly in an f32.
            let rows = matches.tracks.len().clamp(1, SEARCH_LIMIT) as f32;
            (rows * SEARCH_ROW_HEIGHT + 2.0 * SEARCH_PADDING).min(max_height)
        })
    }

    fn update_search(&mut self, window: &Window, cx: &Context<Self>) {
        let store = self.store.read(cx);
        let query = store.search_query.trim();
        let open = self.search_open && !query.is_empty();
        if self
            .search_matches
            .as_ref()
            .is_some_and(|matches| matches.revision != store.revision)
        {
            self.search_matches = None;
            self.search_selection = None;
        }
        if open
            && self
                .search_matches
                .as_ref()
                .is_none_or(|matches| matches.query != query)
        {
            self.search_matches = Some(SearchMatches {
                query: query.to_owned(),
                revision: store.revision,
                tracks: overture_library::search_tracks(&store.library, query).into(),
            });
            self.search_scroll.set_offset(point(px(0.0), px(0.0)));
        }

        let target = if open { 1.0 } else { 0.0 };
        if cx.reduce_motion() {
            self.search_transition = target;
        }
        if self.search_transition == target {
            self.search_frame = None;
        } else {
            let now = Instant::now();
            let elapsed = self
                .search_frame
                .replace(now)
                .map_or(0.0, |last| now.duration_since(last).as_secs_f32());
            let step = elapsed / if open { 0.22 } else { 0.18 };
            self.search_transition = if open {
                (self.search_transition + step).min(target)
            } else {
                (self.search_transition - step).max(target)
            };
            if self.search_transition == target {
                self.search_frame = None;
            } else {
                window.request_animation_frame();
            }
        }
        if !open && self.search_transition == 0.0 {
            self.search_matches = None;
        }
    }

    /// Shows library track `index` where the current page keeps it.
    ///
    /// Home opens it in the coverflow, the album pages open its album, and
    /// favorites or a playlist that hold it scroll to it. Anywhere else, and
    /// when the list does not hold it, the songs table scrolls to it.
    fn reveal(&mut self, index: usize, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(track) = store.library.tracks.get(index) else {
            return;
        };
        let id = track.id;
        let current = self.router.read(cx).route;
        let route = reveal_route(
            current,
            &store.library,
            &store.playlists,
            &store.collections.smart,
            index,
        );
        self.router
            .update(cx, |router, cx| router.reveal_song(route, id, cx));
    }

    /// Gives `action` the keys just pressed, while Settings records a shortcut.
    ///
    /// Escape leaves the shortcut as it was and Backspace or Delete removes it;
    /// a key that cannot be bound keeps the recording going.
    fn record_shortcut(&self, action: Action, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let bare = !event.keystroke.modifiers.modified();
        let stroke = match event.keystroke.key.as_str() {
            "escape" if bare => {
                self.store
                    .update(cx, |store, cx| store.record_shortcut(None, cx));
                return;
            }
            "backspace" | "delete" if bare => None,
            _ => match shortcuts::keystroke(&event.keystroke) {
                Some(stroke) => Some(stroke),
                None => return,
            },
        };
        self.store.update(cx, |store, cx| {
            store.set_shortcut(action, stroke, cx);
            store.record_shortcut(None, cx);
        });
    }

    /// Runs the shortcut bound to `keystroke` and stops it reaching anything else.
    ///
    /// Open dialogs keep every key, and the search field keeps the keys that
    /// edit its text, so Space still types a space there.
    fn run_shortcut(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if crate::components::dialog::is_open(cx) {
            return;
        }
        if let Some(action) = self.store.read(cx).recording_shortcut() {
            cx.stop_propagation();
            self.record_shortcut(action, event, cx);
            return;
        }
        let Some(stroke) = shortcuts::keystroke(&event.keystroke) else {
            return;
        };
        let search_focus = self.search.read(cx).focus_handle(cx);
        if search_focus.is_focused(window) && shortcuts::edits_text(&stroke) {
            return;
        }
        let Some(action) = self.store.read(cx).keymap().action(&stroke) else {
            return;
        };
        cx.stop_propagation();
        if !shortcuts::should_run(action, event.is_held) {
            return;
        }
        if action == Action::Search {
            window.focus(&search_focus, cx);
            self.search_open = true;
            cx.notify();
        } else {
            shortcuts::perform(action, &self.store, &self.router, cx);
        }
    }

    fn mouse_navigation(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let MouseButton::Navigate(direction) = event.button else {
            return;
        };
        if crate::components::dialog::is_open(cx) {
            return;
        }
        let router = self.router.read(cx);
        let action = match direction {
            gpui::NavigationDirection::Back if router.can_back() => Action::Back,
            gpui::NavigationDirection::Forward if router.can_forward() => Action::Forward,
            _ => return,
        };
        window.prevent_default();
        cx.stop_propagation();
        if self.search_open {
            self.dismiss_search(window, cx);
        }
        shortcuts::perform(action, &self.store, &self.router, cx);
    }

    fn dismiss_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.search_selection = None;
        window.blur(cx);
        cx.notify();
    }

    fn header(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let progress = self.search_progress();
        let metrics = crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config);
        let compact = f32::from(crate::layout::viewport(window).width) < 900. * metrics.scale;
        let control_h = nav_control_height(metrics.nav);
        let pad_x = nav_padding_x(compact);
        let nav_gap = if compact { 6.0 } else { HEADER_GAP };
        let search_shortcut = (!compact && progress == 0.0)
            .then(|| {
                let keymap = self.store.read(cx).keymap();
                keymap
                    .binding(Action::Search)
                    .map(|stroke| stroke.label(keymap.platform()))
            })
            .flatten();
        let bar = div()
            .id("nav-row")
            .cursor_default()
            .w_full()
            .h(px(metrics.nav))
            .flex_none()
            .relative()
            .bg(palette.bg);
        // On Windows, empty space in the navigation row uses native Win32
        // caption hit-testing (`WindowControlArea::Drag`), while interactive
        // children call `.occlude()` so they capture clicks instead of drags.
        #[cfg(target_os = "windows")]
        let bar = bar.window_control_area(gpui::WindowControlArea::Drag);
        #[cfg(not(target_os = "windows"))]
        let bar = bar
            // Empty space here moves the window like the title bar does;
            // the links and the search field prevent or stop the press.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| this.nav_press = !window.default_prevented()),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.nav_press = false),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, _| {
                    if this.nav_press && event.pressed_button == Some(MouseButton::Left) {
                        this.nav_press = false;
                        window.start_window_move();
                    }
                }),
            )
            .on_double_click(|_, window, _| {
                if cfg!(target_os = "macos") {
                    window.titlebar_double_click();
                } else {
                    window.zoom_window();
                }
            });
        let bar = bar
            .flex()
            .items_center()
            .gap(px(nav_gap))
            // The page below starts a panel inset under the bar, so the same
            // inset on top keeps the gaps above and below the controls even.
            .pt(px(crate::tokens::PANEL_INSET))
            .px(px(pad_x))
            .child(
                div()
                    .h(px(control_h))
                    .occlude()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(if compact { 2. } else { 4. }))
                    .children(top_nav::LINKS.into_iter().map(|(label, route)| {
                        let selected = top_nav::is_link_active(self.router.read(cx).route, route);
                        let router = self.router.clone();
                        let active_bg = palette.fg.alpha(0.14);
                        let hover_bg = if selected {
                            active_bg
                        } else {
                            palette.fg.alpha(0.07)
                        };
                        div()
                            .id(label)
                            .on_mouse_down(MouseButton::Left, |_, window, _| {
                                window.prevent_default()
                            })
                            .on_double_click(|_, _, cx| cx.stop_propagation())
                            .h_full()
                            .flex()
                            .items_center()
                            .rounded(px(RADIUS_ROW))
                            .px(px(if compact { 7. } else { 12. }))
                            .text_size(px(metrics.text.min(if compact { 13. } else { 15. })))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.fg)
                            .when(selected, |d| d.bg(active_bg))
                            .hover(move |d| d.bg(hover_bg))
                            .cursor_pointer()
                            .child(label)
                            .on_click(move |_, _, cx| router.update(cx, |r, cx| r.go(route, cx)))
                    })),
            )
            .child(
                div()
                    .id("search-nav")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_double_click(|_, _, cx| cx.stop_propagation())
                    .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        if event.button == MouseButton::Left
                            && this.search.read(cx).focus_handle(cx).is_focused(window)
                        {
                            let mut bounds = this.search_scroll.bounds();
                            bounds.size.width += px(crate::views::page::SCROLLBAR_LANE);
                            let in_results = this.search_open
                                && !this.store.read(cx).search_query.trim().is_empty()
                                && bounds.contains(&event.position)
                                && event.position.y - bounds.origin.y
                                    < px((this.search_height(window, cx) + SEARCH_FOOTER)
                                        * this.search_progress());
                            if !in_results {
                                this.dismiss_search(window, cx);
                            }
                        }
                    }))
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if !this.search.read(cx).focus_handle(cx).is_focused(window) {
                            return;
                        }
                        if event.keystroke.key == "escape" {
                            this.dismiss_search(window, cx);
                            cx.stop_propagation();
                        } else if this.search_open
                            && !this.store.read(cx).search_query.trim().is_empty()
                        {
                            let store = this.store.read(cx);
                            let Some(matches) = this.search_matches.as_ref().filter(|matches| {
                                matches.revision == store.revision
                                    && matches.query == store.search_query.trim()
                            }) else {
                                return;
                            };
                            let count = matches.tracks.len().min(SEARCH_LIMIT);
                            match event.keystroke.key.as_str() {
                                "down" | "up" if count > 0 => {
                                    let selected =
                                        match (this.search_selection, event.keystroke.key.as_str())
                                        {
                                            (Some(current), "down") => (current + 1).min(count - 1),
                                            (Some(current), _) => current.saturating_sub(1),
                                            (None, "up") => count - 1,
                                            (None, _) => 0,
                                        };
                                    this.search_selection = Some(selected);
                                    this.search_scroll.scroll_to_item(selected);
                                    cx.notify();
                                    cx.stop_propagation();
                                }
                                "enter" if this.search_selection.is_some() => {
                                    let position = this.search_selection.unwrap_or(0);
                                    if position < count {
                                        let tracks = Arc::clone(&matches.tracks);
                                        this.store.update(cx, |store, cx| {
                                            store.play(&tracks, position, cx)
                                        });
                                        this.reveal(tracks[position], cx);
                                        this.dismiss_search(window, cx);
                                        cx.stop_propagation();
                                    }
                                }
                                _ => {}
                            }
                        }
                    }))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(12.0))
                    .w(px(search_width(window, progress)))
                    .min_w(px(0.0))
                    .max_w(px(search_width(window, progress) - 12. * progress))
                    .mx(px(6. * progress))
                    // Right-aligned, just before the settings button. The auto
                    // margin comes after `mx` so it wins the left margin.
                    .ml_auto()
                    // Matches the nav track and settings button height, growing
                    // slightly as the results open.
                    .h(px(control_h + SEARCH_OPEN_GROWTH * progress))
                    // The bottom corners square off as the results open, so
                    // the border runs straight down into the dropdown's.
                    .rounded_t(px(RADIUS_ROW))
                    .rounded_b(px(RADIUS_ROW * (1. - progress)))
                    .bg(palette.bg2)
                    .border_1()
                    .border_color(if self.search_open {
                        palette.fg3
                    } else {
                        palette.line
                    })
                    .hover(move |style| style.bg(palette.bg3.alpha(0.7)))
                    .text_size(px(metrics.text.min(if compact { 13. } else { 15. })))
                    .text_color(palette.fg2)
                    .child(icon(
                        Icon::Search,
                        15.0,
                        if self.search_open {
                            palette.fg2
                        } else {
                            palette.fg3
                        },
                    ))
                    .child(
                        Input::new(&self.search)
                            .appearance(false)
                            .px_0()
                            .py_0()
                            .h_full()
                            .aria_label("Search your library"),
                    )
                    .when_some(search_shortcut, |field, shortcut| {
                        field.child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(5.0))
                                .bg(palette.bg3.alpha(0.75))
                                .border_1()
                                .border_color(palette.line.alpha(0.7))
                                .text_size(px(11.0))
                                .text_color(palette.fg3)
                                .child(shortcut),
                        )
                    })
                    .when(progress > 0.0, |field| {
                        field.child(
                            div()
                                .id("close-search")
                                .w(px(24.0 * progress))
                                .h(px(24.0))
                                .flex_none()
                                .overflow_hidden()
                                .opacity(progress)
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.0))
                                .cursor_pointer()
                                .hover(|style| style.bg(palette.fg.alpha(0.08)))
                                .child(icon(Icon::Close, 14.0, palette.fg2))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.dismiss_search(window, cx);
                                })),
                        )
                    }),
            )
            .child({
                let selected = self.router.read(cx).route == Route::Settings;
                let router = self.router.clone();
                let active_bg = palette.fg.alpha(0.14);
                let hover_bg = if selected {
                    active_bg
                } else {
                    palette.fg.alpha(0.07)
                };
                div()
                    .id("nav-settings")
                    .occlude()
                    // Fixed size: the search field absorbs any overflow on
                    // narrow windows, so the gear must never shrink.
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_double_click(|_, _, cx| cx.stop_propagation())
                    .size(px(control_h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(RADIUS_ROW))
                    .when(selected, |d| d.bg(active_bg))
                    .hover(move |d| d.bg(hover_bg))
                    .cursor_pointer()
                    .child(crate::assets::icon(
                        crate::assets::Icon::Settings,
                        crate::tokens::ICON_SMALL,
                        if selected { palette.fg } else { palette.fg2 },
                    ))
                    .on_click(move |_, _, cx| router.update(cx, |r, cx| r.go(Route::Settings, cx)))
            })
            .children(self.search_results(window, cx).map(gpui::deferred));
        // The window buttons sit in their own title bar row above the
        // navigation.
        let caption = TitleBar::new()
            .h(px(CAPTION))
            .bg(palette.bg)
            // A hairline divides the window buttons from the navigation.
            .border_color(palette.line)
            .child(div().flex_1().h_full().cursor_default());
        div()
            .flex()
            .flex_col()
            .flex_none()
            .child(caption)
            .child(bar)
    }

    fn search_results(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let matches = self.search_matches.as_ref()?;
        let progress = self.search_progress();
        if progress == 0.0 {
            return None;
        }
        let store = self.store.read(cx);
        let active = self.search_open && !store.search_query.trim().is_empty();
        let palette = palette(cx);
        let indices = Arc::clone(&matches.tracks);
        let library = Arc::clone(&store.library);
        let metrics = crate::layout::LayoutMetrics::current(window, &store.config);
        let nav = metrics.nav;
        let compact = f32::from(crate::layout::viewport(window).width) < 900. * metrics.scale;
        let control_h = nav_control_height(nav);
        let pad_x = nav_padding_x(compact);
        let nav_gap = if compact { 6.0 } else { HEADER_GAP };
        let search_bottom = crate::tokens::PANEL_INSET
            + (nav - crate::tokens::PANEL_INSET + control_h + SEARCH_OPEN_GROWTH * progress) / 2.0;
        let height = self.search_height(window, cx);
        let pill_w = search_width(window, progress) - 12. * progress;
        let dropdown_w = search_dropdown_width(window, progress);
        let extends_left = dropdown_w > pill_w + 1.0;
        let mut list = div()
            .id("search-results-list")
            .flex_1()
            .min_w_0()
            .h(px(height))
            .overflow_y_scroll()
            .track_scroll(&self.search_scroll)
            .p(px(SEARCH_PADDING))
            .on_scroll(|_, _, cx| cx.stop_propagation());
        if indices.is_empty() {
            list = list.child(
                div()
                    .h(px(SEARCH_ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .p(px(12.0))
                    .text_color(palette.fg2)
                    .child("No songs found"),
            );
        }
        for (position, &index) in indices.iter().take(SEARCH_LIMIT).enumerate() {
            let track = &library.tracks[index];
            let player = self.store.clone();
            let queue = Arc::clone(&indices);
            let image = track_cover(&library, index, Quality::fit(40.0, window), window, cx);
            list = list.child(
                div()
                    .id(("search-song", index))
                    .h(px(SEARCH_ROW_HEIGHT))
                    .p(px(10.0))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .rounded(px(6.0))
                    .when(self.search_selection == Some(position), |row| {
                        row.bg(palette.bg4)
                    })
                    .text_color(palette.fg)
                    .child(cover(image, 40.0, 6.0, &palette))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .child(div().truncate().child(track.title.to_string()))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(12.0))
                                    .text_color(palette.fg2)
                                    .child(track.artist.to_string()),
                            ),
                    )
                    .when(active, |row| {
                        row.cursor_pointer()
                            .hover(|style| style.bg(palette.bg4))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                player.update(cx, |store, cx| store.play(&queue, position, cx));
                                this.reveal(queue[position], cx);
                                this.dismiss_search(window, cx);
                            }))
                    }),
            );
        }
        Some(
            div()
                .id("search-results")
                .absolute()
                // Starts flush against the bottom border of the search field.
                .top(px(search_bottom))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                // Hangs from the open search field: same right inset and width,
                // so the side borders line up cleanly.
                .right(px(pad_x + control_h + nav_gap + 6. * progress))
                .w(px(dropdown_w))
                .h(px((height + SEARCH_FOOTER) * progress))
                .opacity(progress)
                .overflow_hidden()
                .rounded_b(px(RADIUS_ROW))
                .when(extends_left, |drop| drop.rounded_tl(px(RADIUS_ROW)))
                .bg(palette.bg2)
                .border_1()
                .when(!extends_left, |drop| drop.border_t_0())
                .border_color(palette.line)
                .shadow(vec![gpui::BoxShadow {
                    // A soft shadow that falls only below the dropdown, so none of it
                    // spills up over the search field.
                    color: gpui::hsla(0.0, 0.0, 0.0, 0.18),
                    offset: point(px(0.0), px(10.0)),
                    blur_radius: px(14.0),
                    spread_radius: px(-6.0),
                    inset: false,
                }])
                .occlude()
                .flex()
                .flex_col()
                .child(
                    div().flex().flex_none().h(px(height)).child(list).child(
                        div()
                            .relative()
                            .w(px(crate::views::page::SCROLLBAR_LANE))
                            .h_full()
                            .flex_none()
                            .child(
                                Scrollbar::vertical(&self.search_scroll)
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                    ),
                )
                .child(self.search_footer(indices.len(), active, cx))
                .into_any_element(),
        )
    }

    /// The bar under the search results: how many songs match, the syntax
    /// help, and saving the query as a smart playlist.
    fn search_footer(
        &self,
        count: usize,
        active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let palette = palette(cx);
        let query = self.store.read(cx).search_query.trim().to_owned();
        let savable = active && overture_library::query_definition(&query).is_some();
        let link = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .px(px(10.0))
                .h(px(28.0))
                .flex()
                .items_center()
                .rounded(px(6.0))
                .text_size(crate::layout::font(12.5))
                .text_color(palette.fg)
                .when(active, |link| {
                    link.cursor_pointer().hover(|style| style.bg(palette.bg4))
                })
                .child(label)
        };
        div()
            .h(px(SEARCH_FOOTER))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(SEARCH_PADDING + 4.0))
            .border_t_1()
            .border_color(palette.line)
            .child(
                div()
                    .truncate()
                    .text_size(crate::layout::font(12.5))
                    .text_color(palette.fg2)
                    .child(match count {
                        0 => "No songs".to_owned(),
                        1 => "1 song".to_owned(),
                        count if count > SEARCH_LIMIT => {
                            format!("Top {SEARCH_LIMIT} of {count} songs")
                        }
                        count => format!("{count} songs"),
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(4.0))
                    .child(link("search-syntax", "Syntax").when(active, |link| {
                        link.on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_search(window, cx);
                            crate::components::search_help::SearchHelp::open(window, cx);
                        }))
                    }))
                    .when(savable, |row| {
                        row.child(link("search-save", "Save as smart playlist").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.dismiss_search(window, cx);
                                this.save_search(query.clone(), window, cx);
                            }),
                        ))
                    }),
            )
            .into_any_element()
    }

    /// Asks for a name and saves `query` as a smart playlist, then opens it.
    fn save_search(&self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(definition) = overture_library::query_definition(&query) else {
            return;
        };
        let store = self.store.clone();
        let router = self.router.clone();
        crate::components::dialog::PromptDialog::open(
            crate::components::dialog::Prompt {
                title: "Save search as smart playlist".into(),
                confirm: "Save".into(),
                name: query,
                description: None,
                on_submit: std::rc::Rc::new(move |name, _, _, cx| {
                    let created = store.update(cx, |store, cx| {
                        store.create_smart_playlist(&name, &definition, cx)
                    });
                    if let Some(id) = created {
                        router.update(cx, |router, cx| router.go(Route::SmartPlaylist(id), cx));
                    }
                }),
            },
            window,
            cx,
        );
    }

    fn lyrics_resize_move(
        &mut self,
        position: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.lyrics_dragging {
            return;
        }
        let right_inset = match window.window_decorations() {
            gpui::Decorations::Client { tiling } => {
                let border = if cfg!(target_os = "linux") {
                    f32::from(!tiling.right)
                } else {
                    0.0
                };
                f32::from(crate::kit::window_paddings(window).right) + border
            }
            gpui::Decorations::Server => 0.0,
        };
        let right_edge = f32::from(window.viewport_size().width) - right_inset;
        let desired = right_edge - f32::from(position.x);
        let width = crate::layout::lyrics_panel_width(window, Some(desired));
        self.router
            .update(cx, |router, cx| router.set_lyrics_width(Some(width), cx));
    }

    fn lyrics_resize_up(
        &mut self,
        _: gpui::Point<gpui::Pixels>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lyrics_dragging {
            self.lyrics_dragging = false;
            cx.notify();
        }
    }

    fn side_panel(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let router = self.router.read(cx);
        let panel = router.panel?;
        let lyrics_expanded = router.lyrics_expanded;
        // The same width every page subtracts, so a page never runs under the panel.
        let side_width = crate::layout::side_panel_width(window, router);
        let palette = palette(cx);
        let content = match panel {
            Panel::Queue => self.queue_panel.clone().into_any_element(),
            Panel::Lyrics => {
                // The lyrics draw their own backdrop, so the panel only holds them.
                if lyrics_expanded {
                    return Some(
                        div()
                            .absolute()
                            .top(px(crate::tokens::PANEL_INSET))
                            .right_0()
                            .bottom_0()
                            .left_0()
                            .overflow_hidden()
                            .child(self.lyrics.clone())
                            .into_any_element(),
                    );
                }
                let width = side_width;
                let dragging = self.lyrics_dragging;
                return Some(
                    div()
                        .w(px(width))
                        .mt(px(crate::tokens::PANEL_INSET))
                        .flex_none()
                        .relative()
                        .overflow_hidden()
                        .child(self.lyrics.clone())
                        .child(
                            div()
                                .id("lyrics-resize-handle")
                                .absolute()
                                .left_0()
                                .top_0()
                                .bottom_0()
                                .w(px(6.0))
                                .cursor_col_resize()
                                .bg(if dragging {
                                    gpui::hsla(0.0, 0.0, 1.0, 0.28)
                                } else {
                                    gpui::hsla(0.0, 0.0, 1.0, 0.0)
                                })
                                .hover(|style| style.bg(gpui::hsla(0.0, 0.0, 1.0, 0.18)))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        if event.click_count >= 2 {
                                            this.lyrics_dragging = false;
                                            this.router.update(cx, |router, cx| {
                                                router.set_lyrics_width(None, cx);
                                            });
                                        } else {
                                            this.lyrics_dragging = true;
                                            cx.notify();
                                        }
                                    }),
                                ),
                        )
                        .into_any_element(),
                );
            }
        };
        Some(
            div()
                .w(px(side_width))
                .mt(px(crate::tokens::PANEL_INSET))
                .flex_none()
                .flex()
                .flex_col()
                .p(px(18.0))
                .bg(palette.bg2)
                .child(content)
                .into_any_element(),
        )
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.rendered {
            self.rendered = true;
            crate::startup::mark("first render");
            window.on_next_frame(|_, _| crate::startup::mark("first frame drawn"));
        }
        if crate::startup::frame() {
            window.request_animation_frame();
        }
        if window.focused(cx).is_none() && !crate::components::dialog::is_open(cx) {
            window.focus(&self.shortcut_focus, cx);
        }
        let metrics = crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config);
        window.set_rem_size(px(metrics.text));
        self.update_search(window, cx);
        let palette = palette(cx);
        let route = self.router.read(cx).route;
        self.route = route;
        let scroll = self.router.read(cx).scroll.clone();
        scroll.clear();
        let inset = crate::tokens::PANEL_INSET;
        let track_height = crate::layout::viewport(window).height - px(metrics.chrome());
        // A right-hand album dock covers the window edge, so the bar moves to the grid's edge.
        let (dock_inset, dock_top, dock_bottom) = if page_for_route(route) == PageView::Albums {
            self.albums.read(cx).scrollbar_insets(window, cx)
        } else {
            (0.0, 0.0, 0.0)
        };
        // The thumb travels the track as drawn, which a top or bottom dock shortens.
        let track = crate::nav::MainTrack(scroll, track_height - px(dock_top + dock_bottom));
        let main = match page_for_route(route) {
            PageView::Home => self.home.clone().into_any_element(),
            PageView::Albums => self.albums.clone().into_any_element(),
            PageView::Artists => self.artists.clone().into_any_element(),
            PageView::Favorites => self.favorites.clone().into_any_element(),
            PageView::Genres => self.genres.clone().into_any_element(),
            PageView::Composers => self.composers.clone().into_any_element(),
            PageView::Folders => self.folders.clone().into_any_element(),
            PageView::Years => self.years.clone().into_any_element(),
            PageView::Stats => self.stats.clone().into_any_element(),
            PageView::Health => self.health.clone().into_any_element(),
            PageView::Playlists => self.playlists.clone().into_any_element(),
            PageView::Library => self.pages.clone().into_any_element(),
        };
        // The surfaces follow the window's rounded corners; GPUI clips only to rectangles.
        let radii = crate::kit::window_corner_radii(window, cx);
        div()
            .size_full()
            .track_focus(&self.shortcut_focus)
            .capture_key_down(cx.listener(Self::run_shortcut))
            .capture_any_mouse_down(cx.listener(Self::mouse_navigation))
            .relative()
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .font(theme::font())
            .text_color(palette.fg)
            .text_size(px(metrics.text))
            .flex()
            .flex_col()
            .bg(palette.bg)
            .child(self.header(window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    // Playlists' directory runs to the window bottom, beside the player bar.
                    .children((page_for_route(route) == PageView::Playlists).then(|| {
                        self.playlists
                            .update(cx, |view, cx| view.directory_column(window, cx))
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_h_0()
                                    .relative()
                                    // Playlists draws its own directory on the window background.
                                    .when(page_for_route(route) != PageView::Playlists, |body| {
                                        body.child(
                                            div()
                                                .absolute()
                                                .top(px(inset))
                                                .right_0()
                                                .bottom_0()
                                                .left_0()
                                                .bg(palette.bg2),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .relative()
                                            .child(
                                                div()
                                                    .absolute()
                                                    .inset_0()
                                                    .when(
                                                        page_for_route(route)
                                                            != PageView::Playlists,
                                                        |page| {
                                                            // Albums leaves the gaps under the top bar and
                                                            // at the right edge to itself, so an attached
                                                            // dock can run flush to the window's edges.
                                                            page.when(
                                                                page_for_route(route)
                                                                    != PageView::Albums,
                                                                |page| {
                                                                    page.mt(px(inset)).mr(px(inset))
                                                                },
                                                            )
                                                            .overflow_hidden()
                                                        },
                                                    )
                                                    .child(main)
                                                    .when(
                                                        !matches!(
                                                            page_for_route(route),
                                                            PageView::Albums | PageView::Playlists
                                                        ),
                                                        |page| {
                                                            page.child(
                                                                div()
                                                                    .absolute()
                                                                    .left_0()
                                                                    .right_0()
                                                                    .bottom_0()
                                                                    .h(px(
                                                                        crate::tokens::PAGE_BOTTOM,
                                                                    ))
                                                                    .bg(gpui::linear_gradient(
                                                                        180.,
                                                                        gpui::linear_color_stop(
                                                                            palette.bg2.alpha(0.),
                                                                            0.,
                                                                        ),
                                                                        gpui::linear_color_stop(
                                                                            palette.bg2,
                                                                            1.,
                                                                        ),
                                                                    )),
                                                            )
                                                        },
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    // GPUI centers its thumb 6 px from the track’s right edge.
                                                    .right(px((crate::views::page::SCROLLBAR_LANE
                                                        + inset)
                                                        * 0.5
                                                        - 6.0
                                                        + dock_inset))
                                                    .top(px(inset + dock_top))
                                                    .w(px(crate::views::page::SCROLLBAR_LANE))
                                                    .h(track_height - px(dock_top + dock_bottom))
                                                    .child(
                                                        Scrollbar::vertical(&track)
                                                            .id("main-scrollbar")
                                                            .viewport_from_layout()
                                                            .mode(ScrollbarMode::Always),
                                                    ),
                                            ),
                                    )
                                    .children(self.side_panel(window, cx)),
                            )
                            .child(self.player.clone()),
                    ),
            )
            .children(crate::components::toast::overlay(cx))
            .children(crate::components::dialog::overlay(cx))
            .child(capture(
                cx.entity(),
                self.lyrics_dragging,
                Self::lyrics_resize_move,
                Self::lyrics_resize_up,
            ))
    }
}

/// Narrowest the interface is laid out for, in pixels.
const MIN_WIDTH: f32 = 720.0;
/// Shortest the interface is laid out for, in pixels.
const MIN_HEIGHT: f32 = 520.0;

/// The font weights the interface draws with.
fn interface_weights() -> [gpui::FontWeight; 5] {
    [
        gpui::FontWeight::NORMAL,
        gpui::FontWeight::MEDIUM,
        gpui::FontWeight::SEMIBOLD,
        gpui::FontWeight::BOLD,
        gpui::FontWeight::EXTRA_BOLD,
    ]
}

/// Resolves every face the interface draws with on a background thread.
///
/// Matching a face the first time takes cosmic-text about 20 ms, which would
/// otherwise stall the first frame that shows a new weight, such as a dock
/// pager label appearing mid-animation.
fn prewarm_fonts(cx: &mut App) {
    let weights = interface_weights();
    let tabular = gpui::FontFeatures::new([(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)]);
    let fonts: Vec<gpui::Font> = weights
        .into_iter()
        .flat_map(|weight| {
            [gpui::FontFeatures::default(), tabular.clone()]
                .into_iter()
                .map(move |features| gpui::Font {
                    weight,
                    features,
                    ..theme::font()
                })
        })
        .collect();
    let text_system = Arc::clone(cx.text_system());
    cx.background_executor()
        .spawn(async move { text_system.prewarm_fonts(&fonts) })
        .detach();
}

/// The bounds the main window had last time, when they are to be restored.
///
/// Bounds smaller than the smallest layout are ignored, so a damaged setting
/// cannot open a window too small to use.
fn remembered_bounds(
    window: &overture_system::settings::WindowSettings,
) -> Option<gpui::WindowBounds> {
    let geometry = window.geometry.filter(|_| window.remember_geometry)?;
    if geometry.width < MIN_WIDTH || geometry.height < MIN_HEIGHT {
        return None;
    }
    let bounds = gpui::Bounds::new(
        gpui::point(px(geometry.x), px(geometry.y)),
        gpui::size(px(geometry.width), px(geometry.height)),
    );
    Some(if geometry.maximized {
        gpui::WindowBounds::Maximized(bounds)
    } else {
        gpui::WindowBounds::Windowed(bounds)
    })
}

/// Opens the main window, or raises it if already open.
fn open_or_raise_main_window(
    store: &Entity<Store>,
    router: &Entity<Router>,
    main_window: &Rc<RefCell<Option<AnyWindowHandle>>>,
    opening_window: &Rc<Cell<bool>>,
    quit_on_error: bool,
    cx: &mut App,
) {
    // The borrow ends with this statement, so the stale-handle branch below
    // can take the mutable one; holding it across the `if let` panics.
    let stored = *main_window.borrow();
    if let Some(handle) = stored {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
        // The stored window is gone; forget it so a new one opens below.
        *main_window.borrow_mut() = None;
    }
    if opening_window.get() {
        return;
    }
    opening_window.set(true);
    let options = WindowOptions {
        // Matches the installed desktop entry (StartupWMClass) so the
        // compositor shows the Overture icon for this window.
        app_id: Some("overture".to_owned()),
        // The narrowest layout: the sidebar plus a two-column albums
        // grid over the player bar.
        window_min_size: Some(gpui::size(px(MIN_WIDTH), px(MIN_HEIGHT))),
        window_decorations: Some(gpui::WindowDecorations::Client),
        window_bounds: remembered_bounds(&store.read(cx).config.interface.window),
        #[cfg(target_os = "linux")]
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        // GPUI draws an unfocused window at half rate by default, which makes
        // the spinning disc and the play button's glow stutter whenever
        // another window has focus. A music player mostly sits in the
        // background, so it keeps the display's full rate there too.
        inactive_frame_interval: None,
        ..TitleBar::window_options()
    };
    let store = store.clone();
    let router = router.clone();
    let opening = crate::kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| AppView::new(store, router, window, cx))
    });
    let main_window = Rc::clone(main_window);
    let opening_window = Rc::clone(opening_window);
    cx.spawn(async move |cx| {
        match opening.await {
            Ok((handle, _)) => {
                *main_window.borrow_mut() = Some(handle);
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            Err(error) => {
                eprintln!("Cannot open the Overture window: {error:#}");
                if quit_on_error {
                    cx.update(|cx| cx.quit());
                }
            }
        }
        opening_window.set(false);
    })
    .detach();
}

/// Invalidates GPUI's text layout cache once deferred system fonts arrive.
fn watch_deferred_system_fonts(cx: &mut App) {
    let text_system = Arc::clone(cx.text_system());
    cx.spawn(async move |cx| {
        for _ in 0..40 {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let count = cx
                .background_executor()
                .spawn({
                    let text_system = Arc::clone(&text_system);
                    async move { text_system.all_font_names().len() }
                })
                .await;
            if count > 1 {
                cx.update(|cx| {
                    let _ = cx.text_system().add_fonts(Vec::new());
                    cx.refresh_windows();
                });
                break;
            }
        }
    })
    .detach();
}

/// Starts the desktop application.
pub fn run() {
    // Both before any thread starts: one sets an environment variable, the
    // other must shape the allocator before other threads create arenas.
    crate::gpu::skip_software_vulkan();
    overture_system::memory::limit_heap();
    crate::startup::mark("main entered");
    crate::startup::install_logger();
    let single_instance = std::env::var_os("OVERTURE_TRACE_STARTUP").is_none()
        && std::env::var_os("OVERTURE_NEW_INSTANCE").is_none();
    let (launch_inbox, start_hidden) = if single_instance {
        let cwd = std::env::current_dir().unwrap_or_default();
        let args = LaunchArgs::parse(std::env::args().skip(1), &cwd);
        let hidden = args.background && !args.show;
        let only_quit = args.actions.contains(&LaunchAction::Quit);
        match acquire_instance(&args, || {}) {
            Ok(Instance::Secondary) => return,
            Ok(Instance::Primary(_)) if only_quit => return,
            Ok(Instance::Primary(primary)) => (
                Some(LaunchInbox {
                    primary: Some(primary),
                    first: Some(args),
                }),
                hidden,
            ),
            Err(error) => {
                if only_quit {
                    return;
                }
                log::warn!("single-instance unavailable: {error}");
                (
                    Some(LaunchInbox {
                        primary: None,
                        first: Some(args),
                    }),
                    hidden,
                )
            }
        }
    } else {
        (None, false)
    };
    let mut launch_inbox = launch_inbox;
    let quit_mode = if single_instance {
        QuitMode::Explicit
    } else {
        QuitMode::LastWindowClosed
    };
    gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(quit_mode)
        .run(move |cx: &mut App| {
            crate::startup::mark("event loop running");
            if let Some(inbox) = launch_inbox.take() {
                cx.set_global(inbox);
            }
            // Register embedded fonts before `kit::init` so initial font
            // probes resolve immediately without triggering a full system font scan.
            if let Err(error) = load_fonts(cx) {
                eprintln!("Cannot load Overture fonts: {error}");
            }
            crate::kit::init(cx);
            crate::startup::mark("gpui initialized");
            prewarm_fonts(cx);
            crate::startup::mark("fonts loaded");
            // Create the store before opening the window so SQLite library loading
            // runs on background threads in parallel with Vulkan initialization.
            let config = overture_system::Config::load();
            theme::apply(config.theme, config.accent, cx);
            crate::startup::mark("config and theme");
            let store = cx.new(|cx| Store::new(config, cx));
            crate::startup::mark("store ready");
            crate::updater::start(cx);
            let router = cx.new(|_| Router::default());
            watch_deferred_system_fonts(cx);
            let main_window = Rc::new(RefCell::new(None));
            let opening_window = Rc::new(Cell::new(false));
            cx.subscribe(&store, {
                let store = store.clone();
                let router = router.clone();
                let main_window = Rc::clone(&main_window);
                let opening_window = Rc::clone(&opening_window);
                move |_, event: &StoreEvent, cx| {
                    if matches!(event, StoreEvent::Raise) {
                        open_or_raise_main_window(
                            &store,
                            &router,
                            &main_window,
                            &opening_window,
                            false,
                            cx,
                        );
                    }
                }
            })
            .detach();
            // Closing the main window quits, which stops playback, unless the
            // user chose to keep Overture running in the tray.
            cx.on_window_closed({
                let store = store.clone();
                let main_window = Rc::clone(&main_window);
                move |cx, closed| {
                    let is_main =
                        (*main_window.borrow()).is_some_and(|handle| handle.window_id() == closed);
                    if !is_main {
                        return;
                    }
                    if store.read(cx).config.interface.window.close_to_tray {
                        // Nothing is on screen in the tray: free the covers with
                        // the window, whose GPU device goes with its renderer.
                        crate::covers::release_all(cx);
                    } else {
                        cx.quit();
                    }
                }
            })
            .detach();
            // Without the single instance nothing could show the window later.
            let start_hidden = start_hidden
                || (single_instance && store.read(cx).config.interface.window.start_minimized);
            if !start_hidden {
                open_or_raise_main_window(&store, &router, &main_window, &opening_window, true, cx);
            }
        });
}

/// Which top-level page view handles a given [`Route`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageView {
    Home,
    Albums,
    Artists,
    Favorites,
    Genres,
    Composers,
    Folders,
    Years,
    Stats,
    Health,
    Playlists,
    Library,
}

/// Maps every [`Route`] to its dedicated page view.
const fn page_for_route(route: Route) -> PageView {
    match route {
        Route::Home => PageView::Home,
        Route::Albums | Route::Album(_) => PageView::Albums,
        Route::Artists | Route::Artist(_) => PageView::Artists,
        Route::Favorites => PageView::Favorites,
        Route::Genres | Route::Genre(_) => PageView::Genres,
        Route::Composers | Route::Composer(_) => PageView::Composers,
        Route::Folders | Route::Folder(_) => PageView::Folders,
        Route::Years | Route::Decade(_) => PageView::Years,
        Route::Stats => PageView::Stats,
        Route::Health => PageView::Health,
        Route::Playlists | Route::Playlist(_) | Route::SmartPlaylist(_) => PageView::Playlists,
        Route::Songs | Route::Search | Route::Settings | Route::NowPlaying => PageView::Library,
    }
}

/// Picks the route that should reveal library track `index` from `current`.
fn reveal_route(
    current: Route,
    library: &Library,
    playlists: &[crate::store::Playlist],
    smart_playlists: &[overture_library::StoredSmartPlaylist],
    index: usize,
) -> Route {
    let Some(track) = library.tracks.get(index) else {
        return Route::Songs;
    };
    let id = track.id;
    match current {
        Route::Home => Route::Home,
        Route::Albums | Route::Album(_) => library
            .album_of
            .get(index)
            .map_or(Route::Songs, |&album| Route::Album(album)),
        Route::Favorites if track.favorite => Route::Favorites,
        Route::Playlist(playlist)
            if playlists
                .iter()
                .any(|list| list.id == playlist && list.tracks.contains(&id)) =>
        {
            Route::Playlist(playlist)
        }
        Route::SmartPlaylist(playlist)
            if smart_playlists.iter().any(|list| {
                let context = overture_library::smart::Context {
                    now: crate::store::now(),
                    offline: None,
                    seed: playlist.unsigned_abs().wrapping_add(1),
                };
                list.id == playlist && list.definition.evaluate(library, &context).contains(&id)
            }) =>
        {
            Route::SmartPlaylist(playlist)
        }
        _ => Route::Songs,
    }
}

#[cfg(test)]
mod tests {
    use overture_library::{
        AlbumId, StoredSmartPlaylist, Track, TrackId,
        smart::{Field, Group, Operator, Rule, SmartPlaylist},
    };

    use super::*;

    #[test]
    fn every_page_and_detail_route_dispatches_to_its_dedicated_view() {
        let mut router = Router::default();
        let genre = router.intern("Electronic");
        let composer = router.intern("Hisaishi");
        let folder = router.intern("/music/ost");

        assert_eq!(page_for_route(Route::Home), PageView::Home);
        assert_eq!(page_for_route(Route::Albums), PageView::Albums);
        assert_eq!(page_for_route(Route::Album(AlbumId(0))), PageView::Albums);
        assert_eq!(page_for_route(Route::Artists), PageView::Artists);
        assert_eq!(page_for_route(Route::Artist(0)), PageView::Artists);
        assert_eq!(page_for_route(Route::Favorites), PageView::Favorites);
        assert_eq!(page_for_route(Route::Genres), PageView::Genres);
        assert_eq!(page_for_route(Route::Genre(genre)), PageView::Genres);
        assert_eq!(page_for_route(Route::Composers), PageView::Composers);
        assert_eq!(
            page_for_route(Route::Composer(composer)),
            PageView::Composers
        );
        assert_eq!(page_for_route(Route::Folders), PageView::Folders);
        assert_eq!(page_for_route(Route::Folder(folder)), PageView::Folders);
        assert_eq!(page_for_route(Route::Years), PageView::Years);
        assert_eq!(page_for_route(Route::Decade(1990)), PageView::Years);
        assert_eq!(page_for_route(Route::Stats), PageView::Stats);
        assert_eq!(page_for_route(Route::Health), PageView::Health);
        assert_eq!(page_for_route(Route::Playlists), PageView::Playlists);
        assert_eq!(page_for_route(Route::Playlist(1)), PageView::Playlists);
        assert_eq!(page_for_route(Route::SmartPlaylist(2)), PageView::Playlists);
        assert_eq!(page_for_route(Route::Songs), PageView::Library);
        assert_eq!(page_for_route(Route::Search), PageView::Library);
        assert_eq!(page_for_route(Route::Settings), PageView::Library);
    }

    #[test]
    fn reveal_route_keeps_favorites_playlists_and_smart_playlists_when_matching() {
        let library = Library::new(vec![
            Track {
                id: TrackId(1),
                title: "Fav".into(),
                artist: "A".into(),
                album: "Alb".into(),
                album_artist: "A".into(),
                track_no: Some(1),
                favorite: true,
                ..Track::default()
            },
            Track {
                id: TrackId(2),
                title: "Plain".into(),
                artist: "A".into(),
                album: "Alb".into(),
                album_artist: "A".into(),
                track_no: Some(2),
                favorite: false,
                ..Track::default()
            },
        ]);
        let fav_idx = library.index_of(TrackId(1)).expect("fav track exists");
        let plain_idx = library.index_of(TrackId(2)).expect("plain track exists");
        let playlists = vec![crate::store::Playlist {
            id: 7,
            name: "Mix".into(),
            tracks: vec![TrackId(1)],
        }];
        let smart = vec![StoredSmartPlaylist {
            id: 9,
            name: "Loved".to_owned(),
            definition: SmartPlaylist {
                rules: Group::all(vec![Rule::new(Field::Favorite, Operator::IsTrue).into()]),
                sort: None,
                limit: None,
            },
            created_at: 0,
            updated_at: 0,
        }];

        assert_eq!(
            reveal_route(Route::Favorites, &library, &playlists, &smart, fav_idx),
            Route::Favorites
        );
        assert_eq!(
            reveal_route(Route::Favorites, &library, &playlists, &smart, plain_idx),
            Route::Songs
        );
        assert_eq!(
            reveal_route(Route::Playlist(7), &library, &playlists, &smart, fav_idx),
            Route::Playlist(7)
        );
        assert_eq!(
            reveal_route(
                Route::SmartPlaylist(9),
                &library,
                &playlists,
                &smart,
                fav_idx
            ),
            Route::SmartPlaylist(9)
        );
        assert_eq!(
            reveal_route(
                Route::SmartPlaylist(9),
                &library,
                &playlists,
                &smart,
                plain_idx
            ),
            Route::Songs
        );
    }

    #[test]
    fn search_width_stays_within_header_budget_on_narrow_windows() {
        for viewport in [720., 800., 1024., 1280., 1366., 1920., 2560., 3840.] {
            let closed = search_width_for(viewport, 0.0);
            let open = search_width_for(viewport, 1.0);
            assert!(closed >= 110. && closed <= open);
            assert!(
                open <= (viewport - 436.).max(140.),
                "open search ({open}) crowded nav at {viewport}"
            );
        }
    }
}
