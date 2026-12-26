//! Layout shared by pages: headers, heroes and card grids.

// Rust guideline compliant 2026-10-09

use std::{collections::HashSet, sync::Arc, time::Duration};

use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, InteractiveElement as _,
    IntoElement, ParentElement as _, Role, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div, px,
    uniform_list,
};
use overture_library::{AlbumId, Library, TrackId};

use crate::{
    assets::{Icon, icon},
    components::{
        artwork::{Card, CardHandler, card, card_height},
        controls::{WEIGHT_HEADING, action, empty, h1},
        menus::album_menu,
    },
    covers::{Quality, album_artwork, preload},
    kit::{
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
        scroll::{Scrollbar, ScrollbarMode},
    },
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{
        ACTION, GRID_GAP_X, GRID_GAP_Y, ICON, ICON_SMALL, PAGE_BOTTOM, PAGE_TOP, PAGE_X,
        RADIUS_CARD, RADIUS_COVER, RADIUS_ROW, TEXT, TEXT_CAPTION, TEXT_H1, TEXT_HERO, TEXT_SMALL,
    },
    views::mixes::mosaic,
};

/// How far cards reach past the content edge, so their covers align with it.
pub const CARD_BLEED: f32 = 10.0;
/// How far track rows reach past the content edge, so their text aligns with it.
pub const ROW_BLEED: f32 = 12.0;
/// Space between a page header and what follows.
const HEADER_GAP: f32 = 20.0;
/// Space between a hero and what follows.
const HERO_GAP: f32 = 24.0;
/// Space between hero art and hero text.
const HERO_ART_GAP: f32 = 28.0;
/// Narrowest a card gets in a grid at maximum density.
const COLUMN_CARD_MIN: f32 = 72.0;
/// Weight of the kicker above hero titles.
const KICKER_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
/// Dedicated lane width reserved beside scrollable content for the vertical scrollbar.
pub const SCROLLBAR_LANE: f32 = 10.0;
/// Space between the right edge of page content and the vertical scrollbar lane.
const SCROLLBAR_GAP: f32 = PAGE_X - SCROLLBAR_LANE;

/// A scrolling side panel with a separate scrollbar lane.
pub(crate) fn rail(id: &'static str, scroll: &ScrollHandle, body: Div) -> Div {
    div()
        .flex()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(scroll)
                .child(body),
        )
        .child(
            div()
                .relative()
                .w(px(SCROLLBAR_LANE))
                .flex_none()
                .h_full()
                .child(
                    Scrollbar::vertical(scroll)
                        .viewport_from_layout()
                        .mode(ScrollbarMode::Always),
                ),
        )
}

/// Standard full-height padded column shell shared by every library page.
#[must_use]
pub fn page_frame(window: &Window) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .pt(px(PAGE_TOP))
        .px(px(crate::layout::page_padding(window)))
}

/// Scrollable vertical body with a dedicated scrollbar lane beside the content.
#[must_use]
pub fn scroll_area(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    content: impl IntoElement,
) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .ml(px(-ROW_BLEED))
        .mr(px(-PAGE_X))
        .child(
            div()
                .id(id)
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_y_scroll()
                .restrict_scroll_to_axis()
                .track_scroll(scroll)
                .pl(px(ROW_BLEED))
                .pr(px(SCROLLBAR_GAP))
                .pb(px(PAGE_BOTTOM))
                .child(content),
        )
        .pr(px(SCROLLBAR_LANE))
}

/// Container around a virtualized `uniform_list` with a dedicated scrollbar lane beside it.
#[must_use]
pub fn list_scroll_area(list: impl IntoElement) -> Div {
    list_scroll_area_bleed(0.0, list)
}

/// Container around a virtualized `uniform_list` whose rows bleed `bleed` px into the page margin,
/// keeping the vertical scrollbar in a separate lane beside the content.
#[must_use]
pub fn list_scroll_area_bleed(bleed: f32, list: impl IntoElement) -> Div {
    let bleed = bleed.clamp(0.0, SCROLLBAR_GAP);
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .ml(px(-bleed))
        .mr(px(-PAGE_X))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .pr(px(SCROLLBAR_GAP - bleed))
                .child(list),
        )
        .pr(px(SCROLLBAR_LANE))
}

/// Columns of a card grid and the width of each card.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    /// Cards per row.
    pub columns: usize,
    /// Outer width of each card.
    pub card: f32,
    text: f32,
}

impl Grid {
    /// Use `columns` albums per row, or scale automatically with width when `columns == 0`.
    #[must_use]
    pub(crate) fn albums(width: f32, columns: u8, metrics: crate::layout::LayoutMetrics) -> Self {
        let requested = if columns == 0 {
            let pitch = metrics.cover + 2. * CARD_BLEED + GRID_GAP_X;
            (width / pitch).round().max(1.0)
        } else {
            f32::from(columns)
        };
        let width = width + 2.0 * CARD_BLEED;
        // Truncation is intended: whole columns only.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small positive count"
        )]
        let fit = ((width + GRID_GAP_X) / (COLUMN_CARD_MIN + GRID_GAP_X))
            .floor()
            .min(requested)
            .max(1.0) as usize;
        Self::fill(width, fit, metrics.text)
    }

    /// `columns` cards across `width`, bleed included.
    fn fill(width: f32, columns: usize, text: f32) -> Self {
        let card = (width - (columns - 1) as f32 * GRID_GAP_X) / columns as f32;
        Self {
            columns,
            card,
            text,
        }
    }

    /// Height of one row of cards, with the gap below it.
    #[must_use]
    pub fn row_height(&self) -> f32 {
        card_height(self.card, self.text) + GRID_GAP_Y
    }

    /// Rows needed for `count` cards.
    #[must_use]
    pub fn rows(&self, count: usize) -> usize {
        count.div_ceil(self.columns)
    }
}

/// One row of a card grid.
pub fn grid_row(cards: Vec<AnyElement>, grid: Grid) -> Div {
    div()
        .h(px(grid.row_height()))
        .flex()
        // Cards keep their own height; the row's extra height is the gap below them.
        .items_start()
        .gap(px(GRID_GAP_X))
        .mx(px(-CARD_BLEED))
        .children(cards)
}

/// A wrapping grid of every card, for short lists that need no virtualizing.
pub fn grid_all(cards: Vec<AnyElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x(px(GRID_GAP_X))
        .gap_y(px(GRID_GAP_Y))
        .mx(px(-CARD_BLEED))
        .children(cards)
}

/// A page title with a subtitle and actions on the right.
pub fn header(
    title: impl Into<SharedString>,
    sub: Option<SharedString>,
    actions: impl IntoElement,
    palette: &Palette,
) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_end()
        .gap_x(px(16.0))
        .gap_y(px(10.0))
        .mb(px(HEADER_GAP))
        .child(
            div()
                .flex_1()
                .min_w(px(140.0))
                .child(div().truncate().child(h1(title)))
                .children(sub.map(|sub| {
                    div()
                        .truncate()
                        .mt(px(4.0))
                        .text_color(palette.fg2)
                        .child(sub)
                })),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .flex_none()
                .items_center()
                .gap(px(8.0))
                .child(actions),
        )
}

/// What a hero shows beside its art.
#[derive(Debug)]
pub struct Hero {
    /// Small accent label above the title, such as "Album".
    pub kicker: &'static str,
    /// The big title.
    pub title: SharedString,
}

/// A big header: art, kicker, title, subtitle lines and actions.
pub fn hero(
    art: AnyElement,
    hero: Hero,
    lines: Vec<AnyElement>,
    actions: impl IntoElement,
    palette: &Palette,
) -> Div {
    hero_layout(art, hero, lines, actions, palette, false)
}

/// Shared layout behind [`hero`] and [`compact_hero`].
fn hero_layout(
    art: AnyElement,
    hero: Hero,
    lines: Vec<AnyElement>,
    actions: impl IntoElement,
    palette: &Palette,
    compact: bool,
) -> Div {
    let (title_size, title_line, body_gap, line_mt, actions_mt, row_gap, row_mb) = if compact {
        (
            TEXT_H1 + 4.0,
            (TEXT_H1 + 4.0) * 1.15,
            3.0,
            2.0,
            12.0,
            22.0,
            20.0,
        )
    } else {
        (
            TEXT_HERO,
            TEXT_HERO * 1.1,
            4.0,
            4.0,
            14.0,
            HERO_ART_GAP,
            HERO_GAP,
        )
    };
    let mut body = div()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(body_gap))
        .child(
            div()
                .text_size(crate::layout::font(TEXT_CAPTION))
                .font_weight(KICKER_WEIGHT)
                .text_color(palette.accent)
                .child(hero.kicker),
        )
        .child(
            div()
                .text_size(crate::layout::font(title_size))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(crate::layout::font(title_line))
                .line_clamp(2)
                .child(hero.title),
        )
        .children(lines.into_iter().map(move |line| {
            let item = div().mt(px(line_mt)).text_color(palette.fg2).child(line);
            if compact {
                item.text_size(crate::layout::font(TEXT_SMALL))
            } else {
                item
            }
        }))
        .child(
            div()
                .mt(px(actions_mt))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(actions),
        );
    if compact {
        body = body.flex_1();
    }
    let row = div().flex().gap(px(row_gap)).mb(px(row_mb));
    let row = if compact {
        row.items_center()
    } else {
        row.items_end()
    };
    row.child(art).child(body)
}

/// "1 album" or "12 albums".
#[must_use]
pub fn albums(count: usize) -> String {
    count_label(count, "album", "albums")
}

/// "1 item" or "12 items" with custom singular and plural nouns.
#[must_use]
pub fn count_label(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

/// Total duration of `tracks` in `library`.
#[must_use]
pub fn total_duration(library: &Library, tracks: &[usize]) -> Duration {
    tracks
        .iter()
        .filter_map(|&index| library.tracks.get(index))
        .map(|track| track.duration)
        .sum()
}

/// Unique album indices referenced by `tracks`, in order of first appearance.
#[must_use]
pub fn albums_of_tracks(library: &Library, tracks: &[usize]) -> Vec<usize> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &index in tracks {
        if let Some(album) = library.album_of.get(index)
            && seen.insert(album.0)
        {
            out.push(album.0);
        }
    }
    out
}

/// Track IDs corresponding to `tracks` in `library`, skipping out-of-range indices.
#[must_use]
pub fn track_ids(library: &Library, tracks: &[usize]) -> Vec<TrackId> {
    tracks
        .iter()
        .filter_map(|&index| library.tracks.get(index))
        .map(|track| track.id)
        .collect()
}

/// A compact hero for collection and detail pages that sit above a track table.
pub fn compact_hero(
    art: AnyElement,
    hero: Hero,
    lines: Vec<AnyElement>,
    actions: impl IntoElement,
    palette: &Palette,
) -> Div {
    hero_layout(art, hero, lines, actions, palette, true)
}

/// Round overflow (`…`) dropdown button placed beside hero actions.
pub fn more_menu_button(
    id: impl Into<ElementId>,
    palette: &Palette,
    _cx: &mut App,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> impl IntoElement {
    let hover_bg = palette.bg4;
    div()
        .id(id)
        .role(Role::Button)
        .aria_label("More actions")
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.bg3)
        .text_color(palette.fg)
        .hover(move |style| style.bg(hover_bg))
        .active(move |style| style.bg(hover_bg))
        .border_1()
        .border_color(palette.line)
        .size(px(ACTION))
        .rounded_full()
        .child(icon(Icon::More, ICON_SMALL, palette.fg))
        .dropdown_menu(build)
}

/// Appends "Play next" and "Add to queue" actions for `ids` to a popup menu.
#[must_use]
pub fn queue_menu_items(menu: PopupMenu, store: &Entity<Store>, ids: Vec<TrackId>) -> PopupMenu {
    let next_store = store.clone();
    let queue_store = store.clone();
    let next_ids = ids.clone();
    menu.item(
        PopupMenuItem::new("Play next")
            .icon(Icon::Next.menu_icon())
            .on_click(move |_, _, cx| {
                next_store.update(cx, |store, cx| store.play_next(&next_ids, cx));
            }),
    )
    .item(
        PopupMenuItem::new("Add to queue")
            .icon(Icon::Queue.menu_icon())
            .on_click(move |_, _, cx| {
                queue_store.update(cx, |store, cx| store.enqueue(&ids, cx));
            }),
    )
}

/// Standard collection playback popup menu: Play, Shuffle, Play next, and Add to queue.
#[must_use]
pub fn playback_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    tracks: &Arc<[usize]>,
    ids: Vec<TrackId>,
) -> PopupMenu {
    let play = store.clone();
    let shuffle = store.clone();
    let play_tracks = Arc::clone(tracks);
    let shuffle_tracks = Arc::clone(tracks);
    queue_menu_items(
        popup
            .min_w(px(200.0))
            .item(
                PopupMenuItem::new("Play")
                    .icon(Icon::Play.menu_icon())
                    .on_click(move |_, _, cx| {
                        play.update(cx, |store, cx| store.play(&play_tracks, 0, cx));
                    }),
            )
            .item(
                PopupMenuItem::new("Shuffle")
                    .icon(Icon::Shuffle.menu_icon())
                    .on_click(move |_, _, cx| {
                        shuffle.update(cx, |store, cx| store.shuffle_play(&shuffle_tracks, cx));
                    }),
            )
            .separator(),
        store,
        ids,
    )
}

/// Overflow dropdown button offering "Play next" and "Add to queue" for a track list.
pub fn queue_more_button(
    id: impl Into<ElementId>,
    store: Entity<Store>,
    ids: Vec<TrackId>,
    palette: &Palette,
    cx: &mut App,
) -> impl IntoElement {
    more_menu_button(id, palette, cx, move |menu, _, _| {
        queue_menu_items(menu.min_w(px(180.0)), &store, ids.clone())
    })
}

/// A subtle back navigation pill placed above detail headers.
pub fn back_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    target: Route,
    router: &Entity<Router>,
    palette: &Palette,
) -> impl IntoElement {
    let hover_bg = palette.bg3;
    let hover_fg = palette.fg;
    let router = router.clone();
    div().mb(px(12.0)).flex().child(
        div()
            .id(id)
            .h(px(30.0))
            .px(px(10.0))
            .ml(px(-10.0))
            .rounded_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(crate::layout::font(TEXT_SMALL))
            .font_weight(FontWeight::MEDIUM)
            .text_color(palette.fg2)
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
            .on_click(move |_, _, cx| router.update(cx, |router, cx| router.go(target, cx)))
            .child(icon(Icon::Back, 15.0, palette.fg2))
            .child(label.into()),
    )
}

/// The Play pill and Shuffle round action for any track list.
pub fn play_actions(
    id_prefix: &'static str,
    tracks: &Arc<[usize]>,
    store: &Entity<Store>,
    palette: &Palette,
) -> Div {
    let accent_hover = palette.accent.alpha(0.85);
    let (play_store, play_tracks) = (store.clone(), Arc::clone(tracks));
    let (shuffle_store, shuffle_tracks) = (store.clone(), Arc::clone(tracks));
    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .id(ElementId::Name(format!("{id_prefix}-play").into()))
                .h(px(ACTION))
                .px(px(20.0))
                .rounded_full()
                .bg(palette.accent)
                .flex()
                .items_center()
                .gap(px(8.0))
                .cursor_pointer()
                .hover(move |style| style.bg(accent_hover))
                .child(icon(Icon::Play, ICON_SMALL, palette.on_accent))
                .child(
                    div()
                        .text_size(crate::layout::font(TEXT))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.on_accent)
                        .child("Play"),
                )
                .on_click(move |_, _, cx| {
                    play_store.update(cx, |store, cx| store.play(&play_tracks, 0, cx));
                }),
        )
        .child(
            action(
                ElementId::Name(format!("{id_prefix}-shuffle").into()),
                Icon::Shuffle,
                false,
                palette,
            )
            .on_click(move |_, _, cx| {
                shuffle_store.update(cx, |store, cx| store.shuffle_play(&shuffle_tracks, cx));
            }),
        )
}

/// A secondary pill button with a leading icon and label, matching header controls.
pub fn icon_pill(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: impl Into<SharedString>,
    primary: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let (bg, fg, hover) = if primary {
        (
            palette.accent,
            palette.on_accent,
            palette.accent.alpha(0.88),
        )
    } else {
        (palette.bg3, palette.fg, palette.bg4)
    };
    let base = div()
        .id(id)
        .h(px(40.0))
        .px(px(15.0))
        .rounded_full()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(7.0))
        .bg(bg)
        .text_color(fg)
        .text_size(crate::layout::font(TEXT_SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icon(glyph, 16.0, fg))
        .child(label.into());
    if primary {
        base
    } else {
        base.border_1().border_color(palette.line)
    }
}

/// A sort dropdown styled as a bordered rounded rectangle.
pub fn sort_dropdown<T: Copy + PartialEq + 'static, U: Fn(T, &mut App) + Clone + 'static>(
    id: &'static str,
    current: T,
    options: &'static [(&'static str, T)],
    on_select: U,
    palette: &Palette,
    _cx: &mut App,
) -> impl IntoElement + use<T, U> {
    let label = options
        .iter()
        .find(|(_, option)| *option == current)
        .map_or("", |(label, _)| *label);
    let hover_bg = palette.bg4;
    div()
        .id(id)
        .role(Role::Button)
        .bg(palette.bg3)
        .text_color(palette.fg)
        .hover(move |style| style.bg(hover_bg))
        .active(move |style| style.bg(hover_bg))
        .h(px(34.0))
        .p_0()
        .rounded(px(RADIUS_ROW))
        .cursor_pointer()
        .child(
            div()
                .h_full()
                .px(px(12.0))
                .flex()
                .items_center()
                .gap(px(10.0))
                .rounded(px(RADIUS_ROW))
                .border_1()
                .border_color(palette.line)
                .text_size(crate::layout::font(TEXT_SMALL))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(div().text_color(palette.fg2).child("Sort:"))
                        .child(
                            div()
                                .text_color(palette.fg)
                                .font_weight(FontWeight::MEDIUM)
                                .child(label),
                        ),
                )
                .child(icon(Icon::CaretDown, 13.0, palette.fg2)),
        )
        .dropdown_menu(move |mut menu, _, _| {
            for &(option_label, option) in options {
                let on_select = on_select.clone();
                menu = menu.item(
                    PopupMenuItem::new(option_label)
                        .checked(option == current)
                        .on_click(move |_, _, cx| on_select(option, cx)),
                );
            }
            menu
        })
}

/// An ascending/descending toggle styled to match [`sort_dropdown`].
pub fn direction_button(
    id: impl Into<ElementId>,
    descending: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let hover = palette.bg4;
    div()
        .id(id)
        .h(px(34.0))
        .px(px(12.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .rounded(px(RADIUS_ROW))
        .bg(palette.bg3)
        .border_1()
        .border_color(palette.line)
        .text_size(crate::layout::font(TEXT_SMALL))
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.fg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icon(
            if descending {
                Icon::SortDescending
            } else {
                Icon::SortAscending
            },
            15.0,
            palette.fg2,
        ))
        .child(if descending {
            "Descending"
        } else {
            "Ascending"
        })
}

/// A clean album card that opens `Route::Album(album)` on click and plays on FAB click.
#[expect(
    clippy::too_many_arguments,
    reason = "an album card needs its data, handlers and frame"
)]
pub fn album_grid_card(
    id_prefix: &'static str,
    library: &Library,
    album: usize,
    width: f32,
    subtitle: SharedString,
    store: &Entity<Store>,
    router: &Entity<Router>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let entry = &library.albums[album];
    let id = AlbumId(album);
    let open = router.clone();
    let play = store.clone();
    let tracks: Arc<[usize]> = entry.tracks.clone().into();
    let (menu_store, menu_router) = (store.clone(), router.clone());
    let art_edge = (width - 2.0 * CARD_BLEED).max(40.0);
    card(
        Card {
            id: ElementId::NamedInteger(id_prefix.into(), album as u64),
            artwork: album_artwork(
                library,
                album,
                Quality::for_physical_edge(art_edge * window.scale_factor()),
                window,
                cx,
            ),
            placeholder: Icon::Album,
            title: SharedString::from(Arc::clone(&entry.title)),
            subtitle,
            width,
            round: false,
            selected: false,
            on_open: Box::new(move |_, _, cx| {
                open.update(cx, |router, cx| router.go(Route::Album(id), cx));
            }),
            on_play: Some(Box::new(move |_, _, cx| {
                play.update(cx, |store, cx| store.play(&tracks, 0, cx));
            })),
        },
        &palette(cx),
    )
    .context_menu(move |popup, _, cx| {
        let library = Arc::clone(&menu_store.read(cx).library);
        album_menu(popup, &menu_store, &menu_router, &library, id)
    })
    .into_any_element()
}

/// A clean segmented pill bar for switching between tabs or periods.
pub fn segmented_pills<T: Copy + PartialEq + 'static>(
    id_prefix: &'static str,
    items: &[(SharedString, T)],
    active: T,
    on_select: impl Fn(T, &mut App) + Clone + 'static,
    palette: &Palette,
) -> Div {
    let hover = palette.bg3;
    let fg = palette.fg;
    div()
        .p(px(3.0))
        .rounded_full()
        .bg(palette.bg2)
        .border_1()
        .border_color(palette.line)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(2.0))
        .children(items.iter().enumerate().map(|(index, (label, value))| {
            let value = *value;
            let selected = value == active;
            let on_select = on_select.clone();
            let mut item = div()
                .id(ElementId::NamedInteger(id_prefix.into(), index as u64))
                .h(px(30.0))
                .px(px(13.0))
                .rounded_full()
                .flex()
                .items_center()
                .text_size(crate::layout::font(TEXT_SMALL))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .cursor_pointer()
                .child(label.clone())
                .on_click(move |_, _, cx| on_select(value, cx));
            if selected {
                item = item.bg(palette.accent).text_color(palette.on_accent);
            } else {
                item = item
                    .text_color(palette.fg2)
                    .hover(move |style| style.bg(hover).text_color(fg));
            }
            item
        }))
}

/// Inner padding of a collection card, matching [`crate::components::artwork::card`].
const COLLECTION_CARD_PADDING: f32 = 10.0;
/// Space between a collection card's cover and its title.
const COLLECTION_TITLE_GAP: f32 = 10.0;
/// Inset of the hover play button from the cover's corner.
const COLLECTION_FAB_INSET: f32 = 8.0;

/// What a collection card (genre, playlist, smart playlist) shows and does.
pub struct CollectionCard {
    /// Element id, unique among its siblings.
    pub id: ElementId,
    /// Rendered square artwork of edge `width - 20`.
    pub art: AnyElement,
    /// Optional small badge drawn in the top-left corner of the cover.
    pub badge: Option<AnyElement>,
    /// Card title.
    pub title: SharedString,
    /// Card subtitle.
    pub subtitle: SharedString,
    /// Outer width, matching [`Grid::card`].
    pub width: f32,
    /// Opens what the card represents.
    pub on_open: Box<CardHandler>,
    /// Plays it when non-empty.
    pub on_play: Option<Box<CardHandler>>,
}

impl std::fmt::Debug for CollectionCard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollectionCard")
            .field("id", &self.id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// Cover edge length inside a [`collection_card`] of outer width `width`.
#[must_use]
pub fn collection_art_edge(width: f32) -> f32 {
    (width - 2.0 * COLLECTION_CARD_PADDING).max(40.0)
}

/// Horizontal wrapping row for hero action buttons.
#[must_use]
pub fn action_bar() -> Div {
    div().flex().flex_wrap().items_center().gap(px(8.0))
}

/// Standard tab bar spacing wrapper around [`segmented_pills`].
pub fn tab_bar<T: Copy + Eq + 'static>(
    id: &'static str,
    items: &[(SharedString, T)],
    active: T,
    on_change: impl Fn(T, &mut App) + Clone + 'static,
    palette: &Palette,
) -> Div {
    div()
        .mb(px(16.0))
        .flex()
        .items_center()
        .child(segmented_pills(id, items, active, on_change, palette))
}

/// Full-flex empty state element used when a page or detail view has no items.
pub fn empty_state(
    glyph: Icon,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    palette: &Palette,
) -> AnyElement {
    empty(glyph, title, detail, palette)
        .flex_1()
        .into_any_element()
}

/// Edge length of the square art in a compact hero.
const COMPACT_HERO_ART: f32 = 176.0;

/// Hero-sized cover mosaic (or single cover / placeholder) for a track collection.
pub fn hero_mosaic(
    library: &Library,
    tracks: impl IntoIterator<Item = usize>,
    placeholder: Icon,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let edge = (crate::layout::window_height(window) * 0.18)
        .clamp(96.0, COMPACT_HERO_ART)
        .round();
    mosaic(
        library,
        tracks,
        placeholder,
        edge,
        RADIUS_COVER,
        palette,
        window,
        cx,
    )
}

/// Builds a list of album cards for a responsive grid with a per-album subtitle.
#[expect(
    clippy::too_many_arguments,
    reason = "grid cards need library, indices, width, subtitle builder, store, router, window and app"
)]
pub fn album_grid_cards(
    prefix: &'static str,
    library: &Library,
    album_indices: &[usize],
    width: f32,
    mut subtitle: impl FnMut(&overture_library::Album) -> SharedString,
    store: &Entity<Store>,
    router: &Entity<Router>,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    album_indices
        .iter()
        .map(|&album| {
            let sub = subtitle(&library.albums[album]);
            album_grid_card(
                prefix, library, album, width, sub, store, router, window, cx,
            )
        })
        .collect()
}

/// Virtualized album card grid backed by `uniform_list`, with 2-row lookahead cover prefetch.
#[expect(
    clippy::too_many_arguments,
    reason = "virtualized album grid needs ids, list, layout, subtitle, scroll, store, router and app"
)]
pub fn virtual_album_grid(
    list_id: &'static str,
    card_prefix: &'static str,
    album_indices: Arc<[usize]>,
    grid: Grid,
    subtitle: impl Fn(&overture_library::Album) -> SharedString + 'static,
    scroll: &UniformListScrollHandle,
    store: &Entity<Store>,
    router: &Entity<Router>,
    cx: &mut App,
) -> AnyElement {
    let total_rows = grid.rows(album_indices.len());
    let store = store.clone();
    let router_handle = router.clone();
    list_scroll_area_bleed(
        CARD_BLEED,
        uniform_list(list_id, total_rows, move |range, window, cx| {
            let library = Arc::clone(&store.read(cx).library);
            // Prefetch 2 rows ahead so scrolling reveals warm covers on the first frame.
            let art_edge = (grid.card - 2.0 * CARD_BLEED).max(40.0);
            let quality = Quality::for_physical_edge(art_edge * window.scale_factor());
            let ahead_from = (range.end * grid.columns).min(album_indices.len());
            let ahead_to = ((range.end + 2) * grid.columns).min(album_indices.len());
            for &album in &album_indices[ahead_from..ahead_to] {
                preload(&library, album, quality, cx);
            }
            range
                .map(|row| {
                    let from = row * grid.columns;
                    let to = (from + grid.columns).min(album_indices.len());
                    let cards = album_indices[from..to]
                        .iter()
                        .filter_map(|&album| {
                            let entry = library.albums.get(album)?;
                            let sub = subtitle(entry);
                            Some(album_grid_card(
                                card_prefix,
                                &library,
                                album,
                                grid.card,
                                sub,
                                &store,
                                &router_handle,
                                window,
                                cx,
                            ))
                        })
                        .collect();
                    grid_row(cards, grid).into_any_element()
                })
                .collect()
        })
        .track_scroll(router.read(cx).scroll.bind(scroll))
        .size_full()
        .px(px(CARD_BLEED))
        .pb(px(PAGE_BOTTOM)),
    )
    .into_any_element()
}

/// A collection card whose geometry matches [`crate::components::artwork::card`].
pub fn collection_card(card: CollectionCard, palette: &Palette) -> Stateful<Div> {
    let CollectionCard {
        id,
        art,
        badge,
        title,
        subtitle,
        width,
        on_open,
        on_play,
    } = card;
    let edge = collection_art_edge(width);
    let hover = palette.bg3;
    let group: SharedString = format!("collection-{id:?}").into();
    let fab = on_play.map(|on_play| {
        let accent_hover = palette.accent.alpha(0.85);
        let fab_size = (edge * 0.34).clamp(28.0, ACTION).round();
        let fab_icon = ((fab_size * (ICON / ACTION)) / 2.0).round() * 2.0;
        let fab_inset = (edge * 0.06).clamp(5.0, COLLECTION_FAB_INSET).round();
        div()
            .id("play")
            .absolute()
            .right(px(fab_inset))
            .bottom(px(fab_inset))
            .size(px(fab_size))
            .rounded_full()
            .bg(palette.accent)
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .group_hover(group.clone(), |style| style.opacity(1.0))
            .hover(move |style| style.bg(accent_hover))
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_play(event, window, cx);
            })
            .child(icon(Icon::Play, fab_icon, palette.on_accent))
    });
    div()
        .id(id)
        .group(group)
        .w(px(width))
        .flex_none()
        .p(px(COLLECTION_CARD_PADDING))
        .rounded(px(RADIUS_CARD))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(on_open)
        .child(
            div()
                .relative()
                .size(px(edge))
                .child(art)
                .children(badge)
                .children(fab),
        )
        .child(
            div()
                .mt(px(COLLECTION_TITLE_GAP))
                .h(crate::layout::font(20.))
                .font_weight(WEIGHT_HEADING)
                .truncate()
                .child(title),
        )
        .child(
            div()
                .h(crate::layout::font(20.))
                .text_size(crate::layout::font(TEXT_SMALL))
                .text_color(palette.fg2)
                .truncate()
                .child(subtitle),
        )
}

#[cfg(test)]
mod album_grid_tests {
    use super::*;

    #[test]
    fn desktop_density_tracks_available_width() {
        for (width, height, expected) in
            [(1920., 1080., 12), (2560., 1440., 14), (3840., 2160., 19)]
        {
            let metrics = crate::layout::LayoutMetrics::new(width, height, &Default::default());
            let area = width - crate::tokens::PANEL_INSET - 2. * crate::layout::padding_for(width);
            let grid = Grid::albums(area, 0, metrics);
            assert_eq!(grid.columns, expected);
            assert!((grid.card - 2. * CARD_BLEED - metrics.cover).abs() < 14.);
            assert_eq!(Grid::albums(area, 8, metrics).columns, 8);
            assert_eq!(Grid::albums(area, 16, metrics).columns, 16);
            assert!(
                Grid::albums(area - crate::layout::panel_for(width), 0, metrics).columns
                    < grid.columns
            );
        }
        let metrics = crate::layout::LayoutMetrics::new(1280., 720., &Default::default());
        assert_eq!(Grid::albums(200., 0, metrics).columns, 1);
        assert_eq!(Grid::albums(100., 5, metrics).columns, 1);
        assert!(Grid::albums(1280., 24, metrics).card >= COLUMN_CARD_MIN);
    }
}
