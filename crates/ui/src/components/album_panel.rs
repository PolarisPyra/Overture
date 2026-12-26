//! The album detail panel shared by the coverflow drawer and the album dock:
//! cover, facts, playback actions and a paged, multi-column numbered track list.
//!
//! Long track lists scroll at the same row height as short lists. Albums with
//! several discs show a tray of them to pick from.

// Rust guideline compliant 2026-12-10

use std::{
    rc::Rc,
    sync::{Arc, LazyLock},
};

use crate::kit::menu::{ContextMenuExt as _, PopupMenu};
use gpui::{
    AnyElement, App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use overture_library::{Album, AlbumId, Library, TrackId};

use crate::{
    assets::Icon,
    components::{
        controls::inset_key,
        disc_tray::{DiscTray, tray_height},
        glass,
        menus::track_menu,
        tracklist::{duration, long_duration},
    },
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{RADIUS_CARD, RADIUS_COVER, RADIUS_ROW},
};

/// Keeps duration digits the same width, so adjacent times share a clean edge.
static TABULAR_NUMBERS: LazyLock<gpui::FontFeatures> =
    LazyLock::new(|| gpui::FontFeatures::new([(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)]));

/// Height of a numbered row in the track list.
pub const ROW: f32 = 26.0;
/// Space between numbered rows.
pub const ROW_GAP: f32 = 2.0;
/// Edge of each album action.
pub const ACTION_EDGE: f32 = 34.0;
/// Space between track columns.
const COLUMN_GAP: f32 = 12.0;
/// How strongly the cover's color tones the playing track's highlight.
///
/// Enough to tell whose jacket it is while the highlight stays the quiet,
/// solid gray it was.
const NOW_TINT: f32 = 0.3;
/// Width of the title and actions column in the wide layout.
pub const WIDE_INFO: f32 = 280.0;
/// Width of that column in the roomier panel.
pub const WIDE_INFO_ROOMY: f32 = 340.0;
/// Diameter of the discs in the tray an album with several discs shows.
const DISC: f32 = 24.0;
/// Their diameter in the roomier panel.
const ROOMY_DISC: f32 = 30.0;
/// Height of that tray in the roomier panel.
pub const ROOMY_PAGER: f32 = tray_height(ROOMY_DISC);
/// Share of a round action's edge that its engraved glyph takes.
const ACTION_GLYPH: f32 = 0.5;
/// Edge of the round close button in a card's top-right corner.
pub const CLOSE_EDGE: f32 = 24.0;
/// Glyph size inside the close button.
pub const CLOSE_GLYPH: f32 = 14.0;
/// Inset of the close button from the card's top and right edges: its circle
/// shares the centre of the card's rounded corner.
pub const CLOSE_INSET: f32 = RADIUS_CARD - CLOSE_EDGE / 2.0;
/// Height of a numbered row in the roomier panel of the album docks.
pub const ROOMY_ROW: f32 = 34.0;
/// Edge of each album action in the roomier panel.
pub const ROOMY_ACTION_EDGE: f32 = 40.0;

/// Type and control sizes of one panel density.
#[derive(Debug, Clone, Copy)]
struct Sizes {
    /// Track titles, numbers and lengths.
    text: f32,
    /// Shared width for right-aligned track numbers on this disc.
    number: f32,
    /// Album title and its line height.
    title: (f32, f32),
    /// The artist and facts line.
    facts: f32,
    /// Edge of each album action.
    action: f32,
    /// Space between the cover and the facts beside it.
    cover_gap: f32,
    /// Horizontal gap between sections in the wide band layout.
    wide_gap: f32,
    /// Diameter of the discs in the tray.
    disc: f32,
}

/// Horizontal gap between sections in the wide band layout for `row` and `roomy`.
#[must_use]
pub const fn wide_gap_for(row: f32, roomy: bool) -> f32 {
    if !roomy && row <= 24.5 {
        12.0
    } else if !roomy || row <= 27.5 {
        14.0
    } else if row <= 31.5 {
        16.0
    } else {
        20.0
    }
}

impl Sizes {
    const fn for_spec(row: f32, roomy: bool) -> Self {
        if !roomy && row <= 24.5 {
            Self {
                text: 12.5,
                number: 8.5,
                title: (16.5, 20.0),
                facts: 12.0,
                action: 28.0,
                cover_gap: 12.0,
                wide_gap: 12.0,
                disc: 22.0,
            }
        } else if !roomy || row <= 27.5 {
            Self {
                text: 13.0,
                number: 9.0,
                title: (18.0, 22.0),
                facts: 12.5,
                action: 30.0,
                cover_gap: 14.0,
                wide_gap: 14.0,
                disc: DISC,
            }
        } else if row <= 31.5 {
            Self {
                text: 13.5,
                number: 9.5,
                title: (20.0, 25.0),
                facts: 13.0,
                action: 36.0,
                cover_gap: 16.0,
                wide_gap: 16.0,
                disc: 28.0,
            }
        } else {
            Self {
                text: 15.0,
                number: 10.0,
                title: (24.0, 30.0),
                facts: 14.5,
                action: ROOMY_ACTION_EDGE,
                cover_gap: 18.0,
                wide_gap: 20.0,
                disc: ROOMY_DISC,
            }
        }
    }
}

/// Height of a track list `rows` rows tall.
#[must_use]
pub fn tracks_height(rows: usize) -> f32 {
    list_height(rows, ROW)
}

/// Height of `rows` rows of height `row`.
#[must_use]
pub fn list_height(rows: usize, row: f32) -> f32 {
    let rows = rows.max(1) as f32;
    rows * row + (rows - 1.0) * ROW_GAP
}

/// How the panel arranges its parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// Cover and facts on top, actions under them, tracks below: the drawer and side dock.
    Stacked,
    /// Cover, facts and tracks side by side in one band: the top and bottom docks.
    Wide,
}

/// What the panel shows and how large.
#[derive(Debug, Clone)]
pub struct PanelSpec {
    /// The arrangement.
    pub layout: Layout,
    /// Edge of the cover.
    pub art: f32,
    /// Track columns.
    pub columns: usize,
    /// Track rows per column at height `row`; the list is always this tall.
    pub rows: usize,
    /// Height of a track row.
    pub row: f32,
    /// The page of tracks shown.
    pub page: usize,
    /// Where clicking the title goes.
    pub title_route: Option<Route>,
    /// Larger type and controls, for the album docks.
    pub roomy: bool,
    /// Override width of the title and actions column in the wide layout.
    pub wide_info: Option<f32>,
    /// When set, the list fills the height left and scrolls with a visible bar,
    /// at full row height, instead of fitting `rows` rows.
    pub scroll: Option<ScrollHandle>,
}

/// Turns to another page of tracks.
pub type OnPage = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// One disc's tracks, each as position in album, library index and number on its disc.
#[derive(Debug, Clone)]
struct Page {
    disc: Option<u32>,
    tracks: Vec<(usize, usize, usize)>,
}

/// Contiguous runs of the same disc, in album order.
fn discs(library: &Library, album: &Album) -> Vec<(Option<u32>, Vec<usize>)> {
    let mut groups: Vec<(Option<u32>, Vec<usize>)> = Vec::new();
    for &index in &album.tracks {
        let disc = library.tracks[index].disc_no;
        match groups.last_mut() {
            Some(group) if group.0 == disc => group.1.push(index),
            _ => groups.push((disc, vec![index])),
        }
    }
    groups
}

/// The page of album `album` that lists library track `track`.
#[must_use]
pub fn page_of(library: &Library, album: usize, track: usize) -> usize {
    discs(library, &library.albums[album])
        .iter()
        .position(|(_, tracks)| tracks.contains(&track))
        .unwrap_or(0)
}

/// How many discs the album spans.
#[must_use]
pub fn disc_count(library: &Library, album: usize) -> usize {
    discs(library, &library.albums[album]).len()
}

/// The album split into one page per disc.
fn pages(library: &Library, album: &Album) -> Vec<Page> {
    let mut out = Vec::new();
    let mut position = 0;
    for (disc, group) in discs(library, album) {
        let tracks = group
            .iter()
            .enumerate()
            .map(|(offset, &index)| {
                let entry = (position, index, offset + 1);
                position += 1;
                entry
            })
            .collect();
        out.push(Page { disc, tracks });
    }
    out
}

/// "1 track" or "18 tracks", as the facts line under the title shows.
fn track_count(count: usize) -> String {
    if count == 1 {
        "1 Track".to_owned()
    } else {
        format!("{count} Tracks")
    }
}

/// The facts after the artist: year, track count and total length, dot separated.
fn facts(album: &Album) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(year) = album.year {
        parts.push(year.to_string());
    }
    parts.push(track_count(album.tracks.len()));
    parts.push(long_duration(album.duration));
    parts.join(" · ")
}

#[expect(
    clippy::too_many_arguments,
    reason = "a row needs the library, its place in the album and the frame"
)]
fn track_row(
    library: &Library,
    all: Arc<[usize]>,
    (position, index, number): (usize, usize, usize),
    id: &str,
    store: &Entity<Store>,
    router: &Entity<Router>,
    album_route: Route,
    artist_route: Option<Route>,
    current: Option<TrackId>,
    height: f32,
    sizes: Sizes,
    palette: &Palette,
    cx: &App,
) -> AnyElement {
    let track = &library.tracks[index];
    let title = SharedString::from(Arc::clone(&track.title));
    let duration = duration(track.duration);
    let now = current == Some(track.id);
    let number = number.to_string();
    let (play, menu_store, menu_router) = (store.clone(), store.clone(), router.clone());
    // The track in the transport keeps its highlight, toned by the cover, and
    // keeps that color under the pointer too.
    let lit = now.then(|| {
        let tint = super::visualizer::cover_tint(store, palette, cx);
        palette.bg3.blend(tint.alpha(NOW_TINT))
    });
    let hover = lit.unwrap_or(palette.bg4);
    let track_id = track.id;
    let mut row = div()
        .id(format!("{id}-row-{position}"))
        .flex()
        .items_center()
        .gap(px(8.0))
        .h(px(height))
        .flex_none()
        .text_size(px(sizes.text))
        .line_height(px(height.min(sizes.text + 7.0)))
        .px(px(8.0))
        .rounded(px((height * 0.2).min(RADIUS_ROW)))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |_, _, cx| play.update(cx, |store, cx| store.play(&all, position, cx)));
    if let Some(lit) = lit {
        // The dots drift under the row's text.
        row = row
            .relative()
            .bg(lit)
            .children(super::visualizer::TrackDots::active(
                store,
                "album-row-dots",
                palette,
                cx,
            ));
    }
    let row = row
        .child(
            div()
                .w(px(sizes.number))
                .flex_none()
                .flex()
                .justify_end()
                .text_color(palette.fg2)
                .font_features(TABULAR_NUMBERS.clone())
                .child(number),
        )
        .child(div().flex_1().min_w(px(0.0)).truncate().child(title));
    let row = row.child(
        div()
            .flex_none()
            .text_color(palette.fg2)
            .font_features(TABULAR_NUMBERS.clone())
            .child(duration),
    );
    let menu = move |popup: PopupMenu, window: &mut Window, cx: &mut gpui::Context<PopupMenu>| {
        track_menu(
            popup,
            &menu_store,
            &menu_router,
            track_id,
            Some(album_route),
            artist_route,
            window,
            cx,
        )
    };
    row.context_menu(menu).into_any_element()
}

/// The tracks of one disc in balanced columns, always `rows` rows of `row` tall.
///
/// Longer discs scroll without reducing the padding around each title.
#[expect(
    clippy::too_many_arguments,
    reason = "the list needs the library, its page and the frame"
)]
fn track_columns(
    library: &Arc<Library>,
    album: usize,
    page: &Page,
    spec: &PanelSpec,
    id: &str,
    store: &Entity<Store>,
    router: &Entity<Router>,
    cx: &mut App,
) -> AnyElement {
    let palette = palette(cx);
    let current = store.read(cx).player.track;
    let entry = &library.albums[album];
    let tracks: Arc<[usize]> = entry.tracks.clone().into();
    let artist = library
        .artists
        .iter()
        .position(|artist| artist.name == entry.artist);
    let album_route = Route::Album(AlbumId(album));
    let artist_route = artist.map(Route::Artist);
    // Fill whole columns first, so a short disc doesn't spread thin across them.
    let columns = spec
        .columns
        .min(page.tracks.len().div_ceil(spec.rows.max(1)))
        .max(1);
    let per = page.tracks.len().div_ceil(columns).max(1);
    // Reserve only as many tabular digits as the longest number needs.
    let mut sizes = Sizes::for_spec(spec.row, spec.roomy);
    let largest = page.tracks.iter().map(|track| track.2).max().unwrap_or(1);
    sizes.number *= (largest.max(1).ilog10() + 1) as f32;
    let height = list_height(spec.rows, spec.row);
    let overflows = page.tracks.len() > spec.rows * columns;
    let mut row = div()
        .flex()
        .items_start()
        .gap(px(COLUMN_GAP))
        .w_full()
        .min_w(px(0.0))
        .flex_none();
    for column in 0..columns {
        let mut list = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(ROW_GAP));
        for &track in page.tracks.iter().skip(column * per).take(per) {
            list = list.child(track_row(
                library,
                Arc::clone(&tracks),
                track,
                id,
                store,
                router,
                album_route,
                artist_route,
                current,
                spec.row,
                sizes,
                &palette,
                cx,
            ));
        }
        row = row.child(list);
    }
    if let Some(scroll) = &spec.scroll {
        if spec.layout == Layout::Wide {
            if overflows {
                return div()
                    .w_full()
                    .min_w(px(0.0))
                    .h(px(height))
                    .flex()
                    .flex_none()
                    .child(crate::views::page::rail(
                        "album-panel-tracks",
                        scroll,
                        div().pb(px(ROW_GAP)).child(row),
                    ))
                    .into_any_element();
            }
            return div()
                .w_full()
                .min_w(px(0.0))
                .h(px(height))
                .flex_none()
                .overflow_hidden()
                .child(row)
                .into_any_element();
        }
        return crate::views::page::rail(
            "album-panel-tracks",
            scroll,
            div().pb(px(ROW_GAP)).child(row),
        )
        .w_full()
        .min_w(px(0.0))
        .into_any_element();
    }
    // Each disc keeps its own scroll position.
    div()
        .id(format!("{id}-tracks-{}", page.disc.unwrap_or(0)))
        .w_full()
        .min_w(px(0.0))
        .h(px(height))
        .flex_none()
        .overflow_y_scroll()
        .child(row)
        .into_any_element()
}

/// "Disc 2 of 3".
fn page_label(page: &Page, index: usize, discs: usize) -> String {
    let disc = page.disc.map_or(index + 1, |disc| disc as usize);
    format!("Disc {disc} of {discs}")
}

/// The tray of discs, with the one on show named beside it.
fn pager(
    id: &str,
    page: usize,
    count: usize,
    label: String,
    disc: f32,
    on_page: &OnPage,
    palette: &Palette,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(9.0))
        .min_w(px(0.0))
        .child(DiscTray::new(
            format!("{id}-discs"),
            count,
            page,
            disc,
            Rc::clone(on_page),
        ))
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .text_size(crate::layout::font(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.fg2)
                .font_features(TABULAR_NUMBERS.clone())
                .child(label),
        )
        .into_any_element()
}

/// The album detail panel, laid out by `spec`, filling its parent.
///
/// `close` sits in the panel's own header row, so it never covers a track.
#[expect(
    clippy::too_many_arguments,
    reason = "the panel needs its data, its handlers and the frame"
)]
pub fn album_panel(
    library: &Arc<Library>,
    album: usize,
    cover: AnyElement,
    spec: PanelSpec,
    on_page: &OnPage,
    close: Option<AnyElement>,
    store: &Entity<Store>,
    router: &Entity<Router>,
    cx: &mut App,
) -> AnyElement {
    let palette = palette(cx);
    let entry = &library.albums[album];
    let tracks: Arc<[usize]> = entry.tracks.clone().into();
    let title = SharedString::from(Arc::clone(&entry.title));
    let artist = library
        .artists
        .iter()
        .position(|artist| artist.name == entry.artist);
    let (shuffle, heart) = (store.clone(), store.clone());
    let heart_ids: Vec<TrackId> = tracks
        .iter()
        .map(|&index| library.tracks[index].id)
        .collect();
    let favored = !tracks.is_empty() && tracks.iter().all(|&index| library.tracks[index].favorite);
    let id = format!("album-panel-{album}");
    let light = glass::is_light(&palette);
    let disc_total = disc_count(library, album);
    let pages = pages(library, entry);
    let page_index = spec.page.min(pages.len().saturating_sub(1));
    let sizes = Sizes::for_spec(spec.row, spec.roomy);

    let title_line = div()
        .id(format!("{id}-title"))
        .flex_none()
        .text_size(px(sizes.title.0))
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(px(sizes.title.1))
        .truncate()
        .max_w_full()
        .when_some(spec.title_route, |title, route| {
            let router = router.clone();
            title
                .cursor_pointer()
                .hover(|style| style.underline())
                .on_click(move |_, _, cx| router.update(cx, |router, cx| router.go(route, cx)))
        })
        .child(title);
    let facts_line = div()
        .flex()
        .flex_none()
        .items_center()
        .min_w(px(0.0))
        .max_w_full()
        .overflow_hidden()
        .text_size(px(sizes.facts))
        .text_color(palette.fg2)
        .child(
            div()
                .id(format!("{id}-artist"))
                .min_w(px(0.0))
                .max_w(gpui::relative(0.62))
                .truncate()
                .when_some(artist.map(Route::Artist), |line, route| {
                    let router = router.clone();
                    line.text_color(palette.fg)
                        .cursor_pointer()
                        .hover(move |style| style.underline())
                        .on_click(move |_, _, cx| {
                            router.update(cx, |router, cx| router.go(route, cx))
                        })
                })
                .child(SharedString::from(Arc::clone(&entry.artist))),
        )
        .child(
            div()
                .min_w(px(0.0))
                .truncate()
                .child(SharedString::from(format!(" · {}", facts(entry)))),
        );
    let key = |suffix: &str, glyph: Icon, on: bool| {
        inset_key(
            format!("{id}-{suffix}"),
            glyph,
            sizes.action,
            (sizes.action * ACTION_GLYPH).round(),
            on,
            &palette,
        )
    };
    let actions = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .ml(px(-sizes.action * (1.0 - ACTION_GLYPH) / 2.0))
        .flex_none()
        .child(
            key("shuffle", Icon::Shuffle, false).on_click(move |_, _, cx| {
                shuffle.update(cx, |store, cx| store.shuffle_play(&tracks, cx));
            }),
        )
        .child(
            key(
                "heart",
                if favored {
                    Icon::Heart
                } else {
                    Icon::HeartOutline
                },
                favored,
            )
            .on_click(move |_, _, cx| {
                let set = !favored;
                heart.update(cx, |store, cx| {
                    for &id in &heart_ids {
                        if let Some(index) = store.library.index_of(id)
                            && store.library.tracks[index].favorite != set
                        {
                            store.toggle_favorite(id, cx);
                        }
                    }
                });
            }),
        );
    let pager = (pages.len() > 1).then(|| {
        let page = &pages[page_index];
        pager(
            &id,
            page_index,
            pages.len(),
            page_label(page, page_index, disc_total),
            sizes.disc,
            on_page,
            &palette,
        )
    });
    let list = pages.get(page_index).map_or_else(
        || {
            div()
                .h(px(list_height(spec.rows, spec.row)))
                .into_any_element()
        },
        |page| track_columns(library, album, page, &spec, &id, store, router, cx),
    );
    let cover_box = glass::seated(
        div()
            .size(px(spec.art))
            .flex_none()
            .rounded(px(RADIUS_COVER))
            .overflow_hidden(),
        light,
    )
    .child(cover);
    let close = close.map(|close| div().flex_none().child(close));

    // One narrow column has no room for the pager beside the actions.
    let pager_below = spec.columns == 1;
    let (pager_beside, pager_footer) = if pager_below {
        (None, pager)
    } else {
        (pager, None)
    };

    match spec.layout {
        Layout::Stacked => {
            let stack_gap = if spec.art < 64.0 { 8.0 } else { 12.0 };
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(stack_gap))
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(sizes.cover_gap))
                        .child(cover_box)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .h(px(spec.art))
                                .flex()
                                .flex_col()
                                .justify_end()
                                .gap(px(4.0))
                                .pb(px(2.0))
                                .child(title_line)
                                .child(facts_line),
                        )
                        .children(close),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(actions)
                        .children(pager_beside),
                )
                .child(list)
                .children(pager_footer.map(|pager| div().flex().justify_center().child(pager)))
                .into_any_element()
        }
        Layout::Wide => {
            let info_w = spec.wide_info.unwrap_or(if spec.roomy {
                WIDE_INFO_ROOMY
            } else {
                WIDE_INFO
            });
            let wide_pager = pager_beside.or(pager_footer);
            let inline_pager = wide_pager.is_some() && spec.art < 126.0;
            let (pager_row, pager_bottom) = if inline_pager {
                (wide_pager, None)
            } else {
                (None, wide_pager)
            };
            let info_block = div()
                .flex()
                .flex_col()
                .gap(px(if spec.row <= 24.5 { 3.0 } else { 4.0 }))
                .child(title_line)
                .child(facts_line)
                .child(
                    div()
                        .mt(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(actions)
                        .children(pager_row),
                );
            div()
                .size_full()
                .flex()
                .items_start()
                .gap(px(sizes.wide_gap))
                .child(cover_box)
                .child(
                    div()
                        .w(px(info_w))
                        .flex_none()
                        .h(px(spec.art))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_h(px(0.0))
                                .flex()
                                .flex_col()
                                .justify_center()
                                .child(info_block),
                        )
                        .children(pager_bottom),
                )
                .child(glass::groove(light).h(px(spec.art)))
                .child(div().flex_1().min_w(px(0.0)).child(list))
                .children(close)
                .into_any_element()
        }
    }
}
