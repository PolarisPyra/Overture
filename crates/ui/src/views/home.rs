//! The home page: album coverflow, genre filters, popular songs, and new albums.

// Rust guideline compliant 2026-10-09

use std::{
    cmp::Reverse,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, Window, div, point,
    prelude::FluentBuilder as _, px,
};
use overture_library::{AlbumId, Library};

use crate::{
    assets::{Icon, icon},
    components::{artwork::cover, coverflow::Coverflow},
    covers::{Quality, album_cover, track_cover},
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::PAGE_BOTTOM,
};

fn shelf_width(window: &Window, config: &overture_system::Config) -> f32 {
    (crate::layout::LayoutMetrics::current(window, config).cover + 2.0 * SHELF_INSET).round()
}
/// Cover inset inside a home shelf card.
const SHELF_INSET: f32 = 8.0;
/// How many popular tracks the home shelf shows.
const POPULAR_COUNT: usize = 32;
/// How many recently added albums the home shelf shows.
const RECENT_COUNT: usize = 36;
/// Space between items in a home row.
const ROW_GAP: f32 = 12.0;
/// How long a chevron click takes to slide its row.
const GLIDE: Duration = Duration::from_millis(340);
/// Diameter of the back and forward buttons beside each row title.
const PAGER_BUTTON: f32 = 32.0;
/// Space between the back and forward buttons.
const PAGER_GAP: f32 = 8.0;

/// Visible card range and leading/trailing padding for a uniform-width shelf.
fn visible_shelf_range(
    scrolled: f32,
    viewport_w: f32,
    pitch: f32,
    total: usize,
) -> (std::ops::Range<usize>, f32, f32) {
    if total == 0 || pitch <= 0.0 {
        return (0..0, 0.0, 0.0);
    }
    const OVERSCAN: usize = 2;
    let scrolled = scrolled.max(0.0);
    let visible = viewport_w.max(pitch);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to small non-negative item indices"
    )]
    let start = ((scrolled / pitch).floor() as usize)
        .saturating_sub(OVERSCAN)
        .min(total - 1);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to small non-negative item indices"
    )]
    let end = ((((scrolled + visible) / pitch).ceil() as usize) + OVERSCAN)
        .min(total)
        .max(start + 1);
    (start..end, start as f32 * pitch, (total - end) as f32 * pitch)
}

/// The horizontally scrolling rows of the home page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    Categories,
    Popular,
    Recent,
}

impl Row {
    const ALL: [Self; 3] = [Self::Categories, Self::Popular, Self::Recent];

    /// Distance between the starts of neighboring items, when they share a width.
    fn pitch(self, card: f32) -> Option<f32> {
        match self {
            Self::Categories => None,
            Self::Popular | Self::Recent => Some(card + ROW_GAP),
        }
    }
}

/// An eased slide of a row's scroll position, started by a chevron.
#[derive(Debug, Clone, Copy)]
struct Glide {
    from: f32,
    to: f32,
    start: Instant,
    /// Position the glide last set, to notice the user scrolling over it.
    last: f32,
}

/// Where a row scrolled `base` far lands one page forward or back.
///
/// `width` is the visible width and `limit` the furthest scroll. With a `pitch`,
/// the row moves by the whole items that fit and lands with an item at its left edge.
/// A page that would stop within half a page of either end goes to that end, so no
/// click is spent on a sliver.
fn page_target(base: f32, width: f32, limit: f32, forward: bool, pitch: Option<f32>) -> f32 {
    let step = pitch.map_or(width * 0.75, |pitch| {
        (width / pitch).floor().max(1.0) * pitch
    });
    let to = if forward { base + step } else { base - step };
    if to <= step * 0.5 {
        0.0
    } else if to >= limit - step * 0.5 {
        limit.max(0.0)
    } else {
        pitch.map_or(to, |pitch| (to / pitch).round() * pitch)
    }
}

/// Scroll state of one home row.
#[derive(Default)]
struct RowScroll {
    handle: ScrollHandle,
    glide: Option<Glide>,
}

impl RowScroll {
    /// How far the row is scrolled from its start, in logical pixels.
    fn scrolled(&self) -> f32 {
        -f32::from(self.handle.offset().x)
    }

    /// How far the row can scroll, known after its first layout.
    fn limit(&self) -> f32 {
        f32::from(self.handle.max_offset().x).abs()
    }

    /// Whether items are hidden before the start and past the end of the row.
    fn edges(&self) -> (bool, bool) {
        let scrolled = self.scrolled();
        (scrolled > 0.5, scrolled < self.limit() - 0.5)
    }

    /// Starts sliding the row a page forward or back.
    ///
    /// Rows of equal cards move by the whole cards that fit and stop with a card at
    /// the left edge. Clicks during a slide add to where it was heading.
    fn page(&mut self, forward: bool, pitch: Option<f32>) {
        let width = f32::from(self.handle.bounds().size.width);
        let from = self.scrolled();
        let base = self.glide.map_or(from, |glide| glide.to);
        self.glide = Some(Glide {
            from,
            to: page_target(base, width, self.limit(), forward, pitch),
            start: Instant::now(),
            last: from,
        });
    }

    /// Moves a running slide to this frame's position; true while it needs more frames.
    ///
    /// A wheel or touchpad scroll during the slide cancels it.
    fn advance(&mut self) -> bool {
        let scrolled = self.scrolled();
        let Some(glide) = &mut self.glide else {
            return false;
        };
        if (scrolled - glide.last).abs() > 0.5 {
            self.glide = None;
            return false;
        }
        let progress = (glide.start.elapsed().as_secs_f32() / GLIDE.as_secs_f32()).min(1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        let position = glide.from + (glide.to - glide.from) * eased;
        glide.last = position;
        self.handle
            .set_offset(point(px(-position), self.handle.offset().y));
        if progress >= 1.0 {
            self.glide = None;
            return false;
        }
        true
    }
}

#[derive(Default)]
struct Shelves {
    key: Option<(u64, Option<String>)>,
    genres: Vec<String>,
    recent: Vec<usize>,
    popular: Vec<usize>,
}

/// The scrollable home page around the coverflow.
pub struct HomePage {
    store: Entity<Store>,
    router: Entity<Router>,
    coverflow: Entity<Coverflow>,
    selected_genre: Option<String>,
    shelves: Shelves,
    /// Scroll state of each row, indexed by [`Row`].
    rows: [RowScroll; 3],
    /// Which row edges hid items in the last render.
    shown_edges: [(bool, bool); 3],
    /// Vertical scroll of the whole page.
    scroll: ScrollHandle,
    /// Serial of the last [`crate::nav::Reveal`] handled.
    revealed: u64,
}

impl std::fmt::Debug for HomePage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HomePage")
            .field("selected_genre", &self.selected_genre)
            .finish_non_exhaustive()
    }
}

impl HomePage {
    /// Builds home shelves over the shared library and coverflow.
    pub fn new(
        store: Entity<Store>,
        router: Entity<Router>,
        coverflow: Entity<Coverflow>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            coverflow,
            selected_genre: None,
            shelves: Shelves::default(),
            rows: Default::default(),
            shown_edges: [(false, false); 3],
            scroll: ScrollHandle::new(),
            revealed: 0,
        }
    }

    fn row(&self, row: Row) -> &RowScroll {
        &self.rows[row as usize]
    }

    fn row_edges(&self) -> [(bool, bool); 3] {
        Row::ALL.map(|row| self.row(row).edges())
    }

    fn scroll_row(
        &self,
        row: Row,
        id: &'static str,
        items: Vec<gpui::AnyElement>,
    ) -> gpui::AnyElement {
        div()
            .id(id)
            .flex()
            .gap(px(ROW_GAP))
            .track_scroll(&self.row(row).handle)
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .children(items)
            .into_any_element()
    }

    fn virtual_scroll_row(
        &self,
        row: Row,
        id: &'static str,
        left_pad: f32,
        right_pad: f32,
        items: Vec<gpui::AnyElement>,
    ) -> gpui::AnyElement {
        div()
            .id(id)
            .flex()
            .track_scroll(&self.row(row).handle)
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(ROW_GAP))
                    .pl(px(left_pad))
                    .pr(px(right_pad))
                    .children(items),
            )
            .into_any_element()
    }

    fn shelf_viewport_width(&self, row: Row, window: &Window, cx: &gpui::App) -> f32 {
        let measured = f32::from(self.row(row).handle.bounds().size.width);
        if measured > 1.0 {
            measured
        } else {
            crate::layout::content_width(window, self.router.read(cx))
        }
    }

    fn genre_matches(&self, genre: &str) -> bool {
        self.selected_genre.as_deref().is_none_or(|selected| {
            genre
                .split(';')
                .any(|tag| selected.eq_ignore_ascii_case(tag.trim()))
        })
    }

    fn refresh_shelves(&mut self, library: &Library, revision: u64) {
        if let Some((previous_revision, genre)) = &self.shelves.key
            && *previous_revision == revision
            && *genre == self.selected_genre
        {
            return;
        }

        if self
            .shelves
            .key
            .as_ref()
            .is_none_or(|(previous, _)| *previous != revision)
        {
            let mut genres: Vec<String> = library
                .tracks
                .iter()
                .flat_map(|track| track.genre.split(';'))
                .map(|tag| tag.trim().to_owned())
                .filter(|genre| !genre.is_empty())
                .collect();
            genres.sort_by_cached_key(|genre| genre.to_lowercase());
            genres.dedup_by(|left, right| left.eq_ignore_ascii_case(right));
            self.shelves.genres = genres;
        }
        let mut albums: Vec<usize> = (0..library.albums.len())
            .filter(|&index| {
                let album = &library.albums[index];
                self.genre_matches(&album.genre)
            })
            .collect();
        albums.sort_by_key(|&index| Reverse(library.albums[index].added_at));

        albums.truncate(RECENT_COUNT);
        let mut indices: Vec<usize> = (0..library.tracks.len())
            .filter(|&index| self.genre_matches(&library.tracks[index].genre))
            .collect();
        indices.sort_by_key(|&index| {
            let track = &library.tracks[index];
            (
                Reverse(track.play_count),
                Reverse(track.last_played),
                Reverse(track.added_at),
                track.id,
            )
        });
        let mut seen_albums = vec![false; library.albums.len()];
        let mut diversified = Vec::with_capacity(indices.len().min(POPULAR_COUNT));
        for &index in &indices {
            let album = library.album_of[index].0;
            if !seen_albums[album] {
                seen_albums[album] = true;
                diversified.push(index);
            }
            if diversified.len() == POPULAR_COUNT {
                break;
            }
        }
        if diversified.len() < POPULAR_COUNT {
            for index in indices {
                if !diversified.contains(&index) {
                    diversified.push(index);
                    if diversified.len() == POPULAR_COUNT {
                        break;
                    }
                }
            }
        }

        self.shelves.recent = albums;
        self.shelves.popular = diversified;
        self.shelves.key = Some((revision, self.selected_genre.clone()));
    }

    fn album_shelf(
        &self,
        library: &Library,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (f32, f32, Vec<gpui::AnyElement>) {
        let palette = palette(cx);
        let card = shelf_width(window, &self.store.read(cx).config);
        let art = card - 2.0 * SHELF_INSET;
        let fab_size = (art * 0.25).clamp(26.0, 38.0).round();
        let fab_icon = ((fab_size * 0.45) / 2.0).round() * 2.0;
        let fab_inset = (art * 0.06).clamp(5.0, 8.0).round();
        let pitch = card + ROW_GAP;
        let (range, left_pad, right_pad) = visible_shelf_range(
            self.row(Row::Recent).scrolled(),
            self.shelf_viewport_width(Row::Recent, window, cx),
            pitch,
            self.shelves.recent.len(),
        );
        let items = self.shelves.recent[range]
            .iter()
            .copied()
            .map(|index| {
                let album = &library.albums[index];
                let album_id = AlbumId(index);
                let album_title = album.title.to_string();
                let album_artist = album.artist.to_string();
                let image = album_cover(
                    library,
                    index,
                    Quality::for_physical_edge(card * window.scale_factor()),
                    window,
                    cx,
                );
                let router = self.router.clone();
                let store = self.store.clone();
                let tracks: Arc<[usize]> = album.tracks.clone().into();
                div()
                    .id(gpui::ElementId::NamedInteger(
                        "home-recent-album".into(),
                        index as u64,
                    ))
                    .w(px(card))
                    .flex_none()
                    .group("recent-album")
                    .bg(palette.bg2.alpha(0.62))
                    .hover(|style| style.bg(palette.bg3))
                    .p(px(SHELF_INSET))
                    .rounded(px(12.0))
                    .cursor_pointer()
                    .on_click({
                        let router = router.clone();
                        move |_, _, cx| {
                            router.update(cx, |router, cx| router.go(Route::Album(album_id), cx))
                        }
                    })
                    .child(
                        div()
                            .relative()
                            .size(px(art))
                            .child(cover(image, art, 10.0, &palette))
                            .child(
                                div()
                                    .id("play-recent-album")
                                    .absolute()
                                    .right(px(fab_inset))
                                    .bottom(px(fab_inset))
                                    .size(px(fab_size))
                                    .rounded_full()
                                    .bg(crate::theme::play_fill(cx))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .opacity(0.0)
                                    .group_hover("recent-album", |style| style.opacity(1.0))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        store.update(cx, |store, cx| store.play(&tracks, 0, cx));
                                    })
                                    .child(icon(Icon::Play, fab_icon, crate::theme::color(0xffffff))),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .h(crate::layout::font(20.))
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(album_title),
                    )
                    .child(
                        div()
                            .h(crate::layout::font(20.))
                            .truncate()
                            .text_size(crate::layout::font(12.0))
                            .text_color(palette.fg2)
                            .child(album_artist),
                    )
                    .into_any_element()
            })
            .collect();
        (left_pad, right_pad, items)
    }

    fn popular_shelf(
        &self,
        library: &Library,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (f32, f32, Vec<gpui::AnyElement>) {
        let palette = palette(cx);
        let card = shelf_width(window, &self.store.read(cx).config);
        let art = card - 2.0 * SHELF_INSET;
        let fab_size = (art * 0.25).clamp(26.0, 38.0).round();
        let fab_icon = ((fab_size * 0.45) / 2.0).round() * 2.0;
        let fab_inset = (art * 0.06).clamp(5.0, 8.0).round();
        let pitch = card + ROW_GAP;
        let (range, left_pad, right_pad) = visible_shelf_range(
            self.row(Row::Popular).scrolled(),
            self.shelf_viewport_width(Row::Popular, window, cx),
            pitch,
            self.shelves.popular.len(),
        );
        let items = self.shelves.popular[range]
            .iter()
            .copied()
            .map(|index| {
                let track = &library.tracks[index];
                let title = track.title.to_string();
                let artist = track.artist.to_string();
                let image = track_cover(
                    library,
                    index,
                    Quality::for_physical_edge(card * window.scale_factor()),
                    window,
                    cx,
                );
                let store = self.store.clone();
                let tracks: Arc<[usize]> = Arc::from([index]);
                let id = track.id.0;
                div()
                    .id(gpui::ElementId::NamedInteger(
                        "home-popular-song".into(),
                        id as u64,
                    ))
                    .w(px(card))
                    .flex_none()
                    .group("popular-song")
                    .bg(palette.bg2.alpha(0.62))
                    .hover(|style| style.bg(palette.bg3))
                    .p(px(SHELF_INSET))
                    .rounded(px(12.0))
                    .cursor_pointer()
                    .on_click({
                        let store = store.clone();
                        let tracks = Arc::clone(&tracks);
                        move |_, _, cx| store.update(cx, |store, cx| store.play(&tracks, 0, cx))
                    })
                    .child(
                        div()
                            .relative()
                            .size(px(art))
                            .child(cover(image, art, 10.0, &palette))
                            .child(
                                div()
                                    .id("play-popular-song")
                                    .absolute()
                                    .right(px(fab_inset))
                                    .bottom(px(fab_inset))
                                    .size(px(fab_size))
                                    .rounded_full()
                                    .bg(crate::theme::play_fill(cx))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .opacity(0.0)
                                    .group_hover("popular-song", |style| style.opacity(1.0))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        store.update(cx, |store, cx| store.play(&tracks, 0, cx));
                                    })
                                    .child(icon(Icon::Play, fab_icon, crate::theme::color(0xffffff))),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(8.0))
                            .h(crate::layout::font(20.))
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .h(crate::layout::font(20.))
                            .truncate()
                            .text_size(crate::layout::font(12.0))
                            .text_color(palette.fg2)
                            .child(artist),
                    )
                    .into_any_element()
            })
            .collect();
        (left_pad, right_pad, items)
    }
}

/// Back and forward buttons for a row, side by side, shown when the row overflows.
///
/// A button with nothing past its edge is dimmed and ignores clicks.
fn row_pager(
    row: Row,
    (back, forward): (bool, bool),
    palette: &Palette,
    cx: &mut Context<HomePage>,
) -> Option<gpui::AnyElement> {
    if !back && !forward {
        return None;
    }
    let button = |name: &'static str, glyph: Icon, enabled: bool, forward: bool| {
        div()
            .id(gpui::ElementId::NamedInteger(name.into(), row as u64))
            .size(px(PAGER_BUTTON))
            .flex_none()
            .rounded_full()
            .bg(palette.bg2)
            .border_1()
            .border_color(palette.line)
            .flex()
            .items_center()
            .justify_center()
            .map(|this| {
                if enabled {
                    this.cursor_pointer()
                        .hover(|style| style.bg(palette.bg3))
                        .on_click(cx.listener(move |page, _, window, cx| {
                            let card = shelf_width(window, &page.store.read(cx).config);
                            page.rows[row as usize].page(forward, row.pitch(card));
                            cx.notify();
                        }))
                } else {
                    this.opacity(0.4)
                }
            })
            .child(icon(glyph, (PAGER_BUTTON * 0.44).round(), palette.fg))
    };
    let back = button("home-row-back", Icon::Back, back, false);
    let forward = button("home-row-forward", Icon::Forward, forward, true);
    Some(
        div()
            .flex()
            .flex_none()
            .gap(px(PAGER_GAP))
            .child(back)
            .child(forward)
            .into_any_element(),
    )
}

impl Render for HomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        // A song picked from the search field opens in the coverflow, so bring it into view.
        if let Some(reveal) = self
            .router
            .read(cx)
            .reveal
            .filter(|reveal| reveal.serial != self.revealed)
        {
            self.revealed = reveal.serial;
            self.scroll.set_offset(point(px(0.0), px(0.0)));
        }
        let mut gliding = false;
        for row in &mut self.rows {
            gliding |= row.advance();
        }
        if gliding {
            window.request_animation_frame();
        }
        // Edges follow the last layout; check them again once this frame has laid
        // the rows out, since a resize or new items can change what they hide.
        self.shown_edges = self.row_edges();
        cx.on_next_frame(window, |page, _, cx| {
            if page.row_edges() != page.shown_edges {
                cx.notify();
            }
        });
        let library = Arc::clone(&self.store.read(cx).library);
        let revision = self.store.read(cx).revision;
        self.refresh_shelves(&library, revision);
        let selected = self.selected_genre.clone();
        let genre_buttons = std::iter::once(None)
            .chain(self.shelves.genres.iter().cloned().map(Some))
            .enumerate()
            .map(|(index, genre)| {
                let active = match (&selected, &genre) {
                    (None, None) => true,
                    (Some(selected), Some(genre)) => selected.eq_ignore_ascii_case(genre),
                    _ => false,
                };
                let title = genre.as_deref().unwrap_or("All").to_owned();
                let selected_genre = genre.clone();
                let page = cx.entity();
                div()
                    .id(gpui::ElementId::NamedInteger(
                        "home-genre".into(),
                        index as u64,
                    ))
                    .flex_none()
                    .px(px(16.0))
                    .py(px(7.0))
                    .text_size(crate::layout::font(14.))
                    .rounded(px(9.))
                    .bg(if active { palette.fg } else { palette.bg3 })
                    .text_color(if active { palette.bg } else { palette.fg2 })
                    .cursor_pointer()
                    .hover(|style| style.bg(if active { palette.fg } else { palette.bg4 }))
                    .on_click(move |_, _, cx| {
                        page.update(cx, |page, cx| {
                            page.selected_genre = selected_genre.clone();
                            cx.notify();
                        })
                    })
                    .child(title)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        let (popular_left, popular_right, popular) = self.popular_shelf(&library, window, cx);
        let (recent_left, recent_right, recent) = self.album_shelf(&library, window, cx);
        let categories = self.scroll_row(Row::Categories, "categories-scroll", genre_buttons);
        let popular = self.virtual_scroll_row(
            Row::Popular,
            "popular-songs-scroll",
            popular_left,
            popular_right,
            popular,
        );
        let recent = self.virtual_scroll_row(
            Row::Recent,
            "recently-added-scroll",
            recent_left,
            recent_right,
            recent,
        );
        // A row title with the row's back and forward buttons at its right end.
        let heading = |title: &'static str, pager: Option<gpui::AnyElement>| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .min_h(px(PAGER_BUTTON))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(crate::layout::font(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .children(pager)
        };
        let pagers =
            Row::ALL.map(|row| row_pager(row, self.shown_edges[row as usize], &palette, cx));
        let [categories_pager, popular_pager, recent_pager] = pagers;
        let section = |title: &'static str, pager, row: gpui::AnyElement| {
            div()
                .mt(px(22.0))
                .child(heading(title, pager).mb(px(10.0)))
                .child(row)
        };
        let body = div()
            .on_scroll(cx.listener(|this, event: &gpui::ScrollEvent, _, cx| {
                if !event.modifiers.control {
                    this.coverflow.update(cx, Coverflow::dismiss_for_scroll);
                }
            }))
            .pb(px(PAGE_BOTTOM))
            .pt(px(10.0))
            .child(self.coverflow.clone())
            .child(
                div()
                    .pl(px(crate::layout::page_padding(window)))
                    .pr(px(
                        crate::layout::page_padding(window) - super::page::SCROLLBAR_LANE
                    ))
                    .child(
                        heading("Categories", categories_pager)
                            .mt(px(12.0))
                            .mb(px(10.0)),
                    )
                    .child(categories)
                    .child(section("Popular songs", popular_pager, popular))
                    .child(section("Recently added", recent_pager, recent)),
            );
        div()
            .id("home-page")
            .size_full()
            .overflow_y_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(self.router.read(cx).scroll.bind(&self.scroll))
            .pr(px(super::page::SCROLLBAR_LANE))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PITCH: f32 = 148.0 + ROW_GAP;

    #[test]
    fn shelf_pages_by_whole_cards_and_stops_at_the_ends() {
        // 10.5 cards fit, so a page is 10 cards.
        let width = PITCH * 10.5;
        let limit = PITCH * 30.0 - ROW_GAP - width;
        let first = page_target(0.0, width, limit, true, Some(PITCH));
        assert_eq!(first, PITCH * 10.0);
        // The second page would pass the end, so it stops there.
        assert_eq!(page_target(first, width, limit, true, Some(PITCH)), limit);
        // Back from the end lands on a card edge, then at the start.
        let back = page_target(limit, width, limit, false, Some(PITCH));
        assert_eq!(back % PITCH, 0.0);
        assert_eq!(page_target(back, width, limit, false, Some(PITCH)), 0.0);
    }

    #[test]
    fn a_page_ending_near_the_start_goes_all_the_way() {
        // Seven cards fit; back from the end of 16 cards leaves a card and a half.
        let width = PITCH * 7.5;
        let limit = PITCH * 16.0 - ROW_GAP - width;
        assert_eq!(page_target(limit, width, limit, false, Some(PITCH)), 0.0);
    }

    #[test]
    fn rows_of_mixed_widths_page_by_most_of_the_view() {
        assert_eq!(page_target(0.0, 800.0, 2000.0, true, None), 600.0);
        assert_eq!(page_target(100.0, 800.0, 2000.0, false, None), 0.0);
    }

    #[test]
    fn virtual_shelf_preserves_total_track_width() {
        let card = 148.0;
        let total = 36;
        let expected = total as f32 * card + (total - 1) as f32 * ROW_GAP;
        for scrolled in [0.0, 320.0, 1800.0, 5000.0] {
            let (range, left, right) = visible_shelf_range(scrolled, 1000.0, PITCH, total);
            assert!(!range.is_empty());
            let count = range.len();
            let width = left + count as f32 * card + (count - 1) as f32 * ROW_GAP + right;
            assert!((width - expected).abs() < 0.01, "at scroll {scrolled}");
        }
    }
}
