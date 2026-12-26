//! The songs table: sortable, reorderable, resizable columns of tracks.
//!
//! The header cycles a column through ascending, descending, and library
//! order on click, moves a column when it is dragged onto another, and
//! shares width between neighbors when the gap between them is dragged.
//! Columns share the table width in proportion to their stored widths, so
//! the table always fills the page. Right-clicking the header shows or
//! hides columns.

// Rust guideline compliant 2026-10-09

use std::{cmp::Reverse, ops::Range, rc::Rc, sync::Arc, time::Duration};

use crate::kit::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui::{
    Animation, AnimationExt as _, AnyElement, App, AppContext as _, Context, DragMoveEvent,
    ElementId, Entity, FontWeight, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    ease_out_quint, prelude::FluentBuilder as _, px,
};
use overture_library::{Library, TrackId};
use overture_system::{ColumnLayout, MIN_COLUMN_WIDTH, SongColumn, SongSort, SongTable};

use crate::{
    assets::{Icon, icon},
    components::{
        artwork::cover,
        menus::{track_menu_in, track_target, tracks_menu},
        rating::{OnRate, stars},
        selection::{Pick, TableSelection},
        tracklist::{TABULAR_NUMBERS, duration},
    },
    covers::{Quality, preload, track_cover},
    nav::Router,
    store::Store,
    theme::{Palette, palette},
    tokens::{ICON_SMALL, TEXT_CAPTION, TEXT_SMALL},
};

/// Space between columns.
const GAP: f32 = 16.0;
/// Inner padding at both ends of a row.
const PAD_X: f32 = 14.0;

/// Space above and below each row card.
const ROW_INSET: f32 = 1.0;
/// Corner radius of a row card.
const ROW_RADIUS: f32 = 10.0;

/// Corner radius of the cover art in a row.
const ROW_COVER_RADIUS: f32 = 10.0;
/// Width of the number column, wide enough for the round play button.
const NUMBER: f32 = 32.0;
/// Edge of the round play button that replaces the number on hover.
const PLAY_DOT: f32 = 30.0;
/// Height of the header bar.
const HEADER_HEIGHT: f32 = 34.0;
/// Corner radius of the drop highlight and the drag ghost.
const DRAG_RADIUS: f32 = 7.0;
/// How far the drop highlight reaches past a cell into the gaps beside it.
const DROP_BLEED: f32 = 6.0;
/// Space between the drop highlight and the top and bottom of the header.
const DROP_INSET: f32 = 5.0;
/// How long the drag ghost takes to fade in.
const GHOST_FADE: Duration = Duration::from_millis(140);
/// Width of the favorite and menu buttons at the end of a row.
const ACTIONS: f32 = 68.0;
/// Width of the grab area between two header cells.
const HANDLE: f32 = 10.0;
/// Size of the sort caret.
const CARET: f32 = 12.0;
/// Edge of one star in the rating column.
const RATING_STAR: f32 = 14.0;

/// A header cell being dragged onto another.
#[derive(Debug, Clone, Copy)]
struct ColumnDrag {
    column: SongColumn,
}

/// The gap after `column` being dragged, sharing width with `next`.
#[derive(Debug, Clone, Copy)]
struct ColumnResize {
    column: SongColumn,
}

/// Playlist rows being dragged to a new place, by playlist position.
#[derive(Debug, Clone)]
struct RowDrag {
    positions: Arc<[usize]>,
}

/// What follows the pointer while playlist rows are dragged.
struct RowGhost {
    label: SharedString,
    fill: Hsla,
    text: Hsla,
}

impl Render for RowGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(HEADER_HEIGHT - DROP_INSET * 2.0))
            .max_w(px(320.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .rounded(px(DRAG_RADIUS))
            .bg(self.fill)
            .shadow_lg()
            .text_size(crate::layout::font(TEXT_CAPTION))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.text)
            .child(div().truncate().child(self.label.clone()))
    }
}

/// Where dropping `moving` onto the entry at `target` inserts them, before the move.
///
/// Rows dragged down land after the target, rows dragged up land before it.
fn drop_position(moving: &[usize], target: usize) -> usize {
    if moving.iter().all(|&position| position < target) {
        target + 1
    } else {
        target
    }
}

/// What follows the pointer while a header cell is dragged.
struct ColumnGhost {
    label: &'static str,
    fill: Hsla,
    text: Hsla,
}

impl Render for ColumnGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(HEADER_HEIGHT - DROP_INSET * 2.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .rounded(px(DRAG_RADIUS))
            .bg(self.fill)
            .shadow_lg()
            .text_size(crate::layout::font(TEXT_CAPTION))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.text)
            .child(self.label)
            .with_animation(
                "song-column-ghost",
                Animation::new(GHOST_FADE).with_easing(ease_out_quint()),
                |ghost, delta| ghost.opacity(0.6 + 0.4 * delta),
            )
    }
}

/// A cell that sizes itself from the column's share of the width.
fn share(width: f32) -> gpui::Div {
    div()
        .flex_grow(width)
        .flex_shrink(1.0)
        .flex_basis(px(0.0))
        .min_w_0()
}

/// The header row of the table.
pub fn header(
    rows: &SongRows,
    table: &SongTable,
    palette: &Palette,
    store: &Entity<Store>,
) -> impl IntoElement {
    let visible = &rows.columns;
    let cells = visible.iter().enumerate().map(|(position, layout)| {
        let next = visible.get(position + 1).copied();
        header_cell(*layout, next, table.sort, palette, store)
    });
    let menu_store = store.clone();
    let menu_table = table.clone();
    div()
        .id("song-table-header")
        .h(px(HEADER_HEIGHT))
        .px(px(PAD_X))
        .mt(px(4.0))
        .mb(px(3.0))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(GAP))
        .text_size(crate::layout::font(TEXT_CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.fg3)
        .child(
            div()
                .w(px(NUMBER))
                .flex_none()
                .flex()
                .justify_center()
                .child("#"),
        )
        .children(cells)
        .child(div().w(px(ACTIONS)).flex_none())
        .context_menu(move |popup, _, _| column_menu(popup, &menu_table, &menu_store))
}

/// One clickable, draggable, resizable header cell.
fn header_cell(
    layout: ColumnLayout,
    next: Option<ColumnLayout>,
    sort: Option<SongSort>,
    palette: &Palette,
    store: &Entity<Store>,
) -> AnyElement {
    let column = layout.column;
    let sorted = sort.filter(|sort| sort.column == column);
    let label = column.label();
    let (fill, text) = (palette.bg3, palette.fg);
    let hover = palette.fg;
    let target = palette.accent.opacity(0.18);
    let click_store = store.clone();
    let drop_store = store.clone();
    let caret = sorted.map(|sort| {
        icon(
            if sort.descending {
                Icon::CaretDown
            } else {
                Icon::CaretUp
            },
            CARET,
            palette.accent,
        )
    });
    let title = div()
        .min_w_0()
        .flex()
        .items_center()
        .gap(px(4.0))
        .when(sorted.is_some(), |title| title.text_color(palette.accent))
        .child(div().min_w_0().truncate().child(label))
        .children(caret);
    let mut cell = share(layout.width)
        .id(ElementId::Name(format!("song-column-{label}").into()))
        .relative()
        .h_full()
        .flex()
        .items_center()
        .gap(px(4.0))
        .when(column.numeric(), |cell| {
            cell.justify_end()
                .when(next.is_some(), |cell| cell.pr(px(4.0)))
        })
        .cursor_pointer()
        .hover(move |style| style.text_color(hover))
        .on_click(move |_, _, cx| {
            // The end of a resize also releases the button over a header cell.
            if cx.has_active_drag() {
                return;
            }
            click_store.update(cx, |store, cx| {
                store.update_songs_table(|table| table.cycle_sort(column), cx);
            });
        })
        .on_drag(ColumnDrag { column }, move |_, _, _, cx| {
            cx.new(|_| ColumnGhost { label, fill, text })
        })
        // A rounded highlight that reaches a little into the gaps, so the
        // drop target reads as a slot rather than a hard-edged cell.
        .child(
            div()
                .id(ElementId::Name(format!("song-drop-{label}").into()))
                .absolute()
                .top(px(DROP_INSET))
                .bottom(px(DROP_INSET))
                .left(px(-DROP_BLEED))
                .right(px(-DROP_BLEED))
                .rounded(px(DRAG_RADIUS))
                .drag_over::<ColumnDrag>(move |style, drag, _, _| {
                    if drag.column == column {
                        style
                    } else {
                        style.bg(target)
                    }
                })
                .on_drop(move |drag: &ColumnDrag, _, cx| {
                    let dragged = drag.column;
                    if dragged == column {
                        return;
                    }
                    drop_store.update(cx, |store, cx| {
                        store.update_songs_table(|table| table.move_column(dragged, column), cx);
                    });
                }),
        )
        .child(title);
    if let Some(next) = next {
        let resize_store = store.clone();
        let line = palette.accent;
        cell = cell
            .on_drag_move(move |event: &DragMoveEvent<ColumnResize>, _, cx| {
                if event.drag(cx).column != column {
                    return;
                }
                let bounds = event.bounds;
                let shown = f32::from(bounds.size.width).max(1.0);
                // Pixels per unit of stored width, the same for every column.
                let scale = shown / layout.width;
                let pair = shown + next.width * scale;
                // The pointer sits in the gap after the cell, half a gap past its edge.
                let wanted = f32::from(event.event.position.x - bounds.origin.x) - GAP / 2.0;
                let left = wanted.clamp(
                    MIN_COLUMN_WIDTH,
                    (pair - MIN_COLUMN_WIDTH).max(MIN_COLUMN_WIDTH),
                );
                resize_store.update(cx, |store, cx| {
                    store.update_songs_table(
                        |table| {
                            table.resize(
                                (column, left / scale),
                                (next.column, (pair - left) / scale),
                            )
                        },
                        cx,
                    );
                });
            })
            .child(
                div()
                    .id(ElementId::Name(format!("song-resize-{label}").into()))
                    .absolute()
                    .top(px(-4.0))
                    .bottom(px(-4.0))
                    .right(px(-GAP / 2.0 - HANDLE / 2.0))
                    .w(px(HANDLE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_col_resize()
                    .group("resize")
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .on_drag(ColumnResize { column }, |_, _, _, cx| {
                        cx.new(|_| gpui::EmptyView)
                    })
                    // The grip shows only under the pointer, so the header reads as plain labels.
                    .child(
                        div()
                            .absolute()
                            .w(px(2.0))
                            .h(px(16.0))
                            .rounded_full()
                            .bg(line)
                            .opacity(0.0)
                            .group_hover("resize", |style| style.opacity(1.0)),
                    ),
            );
    }
    cell.into_any_element()
}

/// The menu that shows or hides columns.
fn column_menu(popup: PopupMenu, table: &SongTable, store: &Entity<Store>) -> PopupMenu {
    let mut popup = popup.min_w(px(200.0)).label("Columns");
    for layout in &table.columns {
        let column = layout.column;
        let store = store.clone();
        popup = popup.item(
            PopupMenuItem::new(column.label())
                .checked(layout.visible)
                .disabled(column == SongColumn::Title)
                .on_click(move |_, _, cx| {
                    store.update(cx, |store, cx| {
                        store.update_songs_table(|table| table.toggle(column), cx);
                    });
                }),
        );
    }
    let reset = store.clone();
    popup.separator().item(
        PopupMenuItem::new("Reset columns")
            .icon(Icon::Sync.menu_icon())
            .on_click(move |_, _, cx| {
                reset.update(cx, |store, cx| {
                    store.update_songs_table(|table| *table = SongTable::default(), cx);
                });
            }),
    )
}

/// Sort key of one track for one column.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    /// Text compared without case; empty text sorts last.
    Text(bool, String),
    /// A number; a missing one sorts last.
    Number(bool, i64),
}

fn text(value: &str) -> Key {
    Key::Text(value.is_empty(), value.to_lowercase())
}

fn number(value: Option<i64>) -> Key {
    Key::Number(value.is_none(), value.unwrap_or_default())
}

/// The sort key of `index` for `column`.
fn key(library: &Library, index: usize, column: SongColumn) -> Key {
    let track = &library.tracks[index];
    match column {
        SongColumn::Title => text(&track.title),
        SongColumn::Artist => text(&track.artist),
        SongColumn::Album => text(&track.album),
        SongColumn::AlbumArtist => text(&track.album_artist),
        SongColumn::Genre => text(&track.genre),
        SongColumn::Year => number(track.year.map(i64::from)),
        SongColumn::Track => number(
            track
                .track_no
                .map(|no| i64::from(track.disc_no.unwrap_or(1)) * 10_000 + i64::from(no)),
        ),
        SongColumn::Duration => number(i64::try_from(track.duration.as_millis()).ok()),
        SongColumn::Plays => number(Some(i64::from(track.play_count))),
        SongColumn::Added => number(Some(track.added_at)),
        SongColumn::Rating => number(track.rating.map(i64::from)),
    }
}

/// `tracks` in the order of `sort`; ties keep their library order.
#[must_use]
pub fn sorted(library: &Library, tracks: &[usize], sort: Option<SongSort>) -> Arc<[usize]> {
    let mut order = tracks.to_vec();
    if let Some(sort) = sort {
        if sort.descending {
            order.sort_by_cached_key(|&index| Reverse(key(library, index, sort.column)));
        } else {
            order.sort_by_cached_key(|&index| key(library, index, sort.column));
        }
    }
    order.into()
}

/// `YYYY-MM-DD` of a time in seconds since the epoch, in UTC.
#[must_use]
pub fn date(seconds: i64) -> SharedString {
    // Howard Hinnant's days-to-civil conversion.
    let days = seconds.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year}-{month:02}-{day:02}").into()
}

/// What the rows of the table draw from, captured once per frame.
#[derive(Clone)]
pub struct SongRows {
    tracks: Arc<[usize]>,
    current: Option<TrackId>,
    columns: Arc<[ColumnLayout]>,
    row_height: f32,
    playlist_palette: Option<Palette>,
    store: Entity<Store>,
    router: Entity<Router>,
    selection: Option<Entity<TableSelection>>,
    playlist: Option<PlaylistRows>,
}

/// The playlist a table shows, for removing and reordering its entries.
#[derive(Clone)]
struct PlaylistRows {
    id: i64,
    /// Playlist position of each row.
    positions: Arc<[usize]>,
    /// Whether rows can be dragged, which needs the playlist's own order.
    reorder: bool,
}

impl std::fmt::Debug for SongRows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SongRows")
            .field("len", &self.tracks.len())
            .finish_non_exhaustive()
    }
}

// Keep the stored order and visibility intact so expanding the window restores columns.
fn fitted_columns(table: &SongTable, width: f32) -> Arc<[ColumnLayout]> {
    let mut visible: Vec<_> = table.visible().collect();
    use SongColumn::*;
    let mut budget = width - NUMBER - ACTIONS - 2. * PAD_X;
    let minimum = |column| {
        GAP + match column {
            Title => 210.,
            Artist | Album | AlbumArtist => 148.,
            Genre | Added | Rating => 120.,
            _ => 76.,
        }
    };
    budget -= visible.iter().map(|cell| minimum(cell.column)).sum::<f32>();
    for column in [
        Plays,
        Track,
        Added,
        AlbumArtist,
        Rating,
        Genre,
        Year,
        Album,
        Duration,
        Artist,
    ] {
        if budget >= 0. {
            break;
        }
        if let Some(i) = visible.iter().position(|l| l.column == column) {
            visible.remove(i);
            budget += minimum(column);
        }
    }
    visible.into()
}

impl SongRows {
    /// Rows of `tracks`, already in display order.
    pub fn new(
        tracks: Arc<[usize]>,
        window: &Window,
        store: &Entity<Store>,
        router: &Entity<Router>,
        cx: &App,
    ) -> Self {
        let state = store.read(cx);
        let metrics = crate::layout::LayoutMetrics::current(window, &state.config);
        Self {
            row_height: metrics.row,
            tracks,
            current: state.player.track,
            playlist_palette: None,
            columns: fitted_columns(
                &state.config.songs_table,
                crate::layout::content_width(window, router.read(cx)) * 13. / metrics.text,
            ),
            store: store.clone(),
            router: router.clone(),
            selection: None,
            playlist: None,
        }
    }

    /// Compact playlist columns share the same widths as the row cells.
    pub(crate) fn playlist_header(
        &mut self,
        palette: Palette,
        width: f32,
        sort: Option<SongSort>,
    ) -> AnyElement {
        self.playlist_palette = Some(palette);
        self.columns = [
            (SongColumn::Title, 46., true),
            (SongColumn::Album, 26., width >= 580.),
            (SongColumn::Added, 20., width >= 720.),
            (SongColumn::Duration, 12., width >= 440.),
        ]
        .into_iter()
        .filter(|v| v.2)
        .map(|(column, width, _)| ColumnLayout {
            column,
            width,
            visible: true,
        })
        .collect();
        div()
            .flex()
            .flex_none()
            .h(px(44.))
            .px(px(PAD_X))
            .gap(px(GAP))
            .items_center()
            .text_color(palette.fg2)
            .text_size(crate::layout::font(13.))
            .child(
                div()
                    .w(px(NUMBER))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .child("#"),
            )
            .children(self.columns.iter().map(|layout| {
                let store = self.store.clone();
                let column = layout.column;
                let label = column.label();
                share(layout.width)
                    .id(label)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .when(column.numeric(), |d| d.justify_end())
                    .hover(move |d| d.text_color(palette.fg))
                    .on_click(move |_, _, cx| {
                        store.update(cx, |s, cx| {
                            s.update_songs_table(|t| t.cycle_sort(column), cx)
                        })
                    })
                    .child(label)
                    .gap(px(4.0))
                    .children(sort.filter(|s| s.column == column).map(|s| {
                        let arrow = if s.descending {
                            Icon::CaretDown
                        } else {
                            Icon::CaretUp
                        };
                        icon(arrow, 12.0, palette.fg2)
                    }))
            }))
            .child(div().w(px(ACTIONS)).flex_none())
            .into_any_element()
    }

    /// Lets Shift and Ctrl (Cmd on macOS) clicks select rows for bulk actions.
    #[must_use]
    pub fn selection(mut self, selection: &Entity<TableSelection>) -> Self {
        self.selection = Some(selection.clone());
        self
    }

    /// Marks the rows as entries of playlist `id`, at `positions` row by row.
    ///
    /// Their menus then offer "Remove from this playlist", and with `reorder`
    /// rows can be dragged to a new place.
    #[must_use]
    pub fn playlist(mut self, id: i64, positions: Arc<[usize]>, reorder: bool) -> Self {
        self.playlist = Some(PlaylistRows {
            id,
            positions,
            reorder,
        });
        self
    }

    /// The selected rows, as long as `position` is one of several.
    fn bulk(&self, position: usize, cx: &App) -> Option<Vec<usize>> {
        let selection = &self.selection.as_ref()?.read(cx).selection;
        (selection.len() > 1 && selection.contains(position)).then(|| {
            selection
                .rows()
                .into_iter()
                .filter(|&row| row < self.tracks.len())
                .collect()
        })
    }

    /// The playlist positions of `rows`.
    fn positions(&self, rows: &[usize]) -> Option<(i64, Vec<usize>)> {
        let playlist = self.playlist.as_ref()?;
        let positions = rows
            .iter()
            .filter_map(|&row| playlist.positions.get(row).copied())
            .collect();
        Some((playlist.id, positions))
    }

    /// The right-click menu of row `position`: bulk actions over a selection.
    fn menu(
        &self,
        position: usize,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let rows = self.clone();
        move |popup, window, cx| {
            if let Some(selected) = rows.bulk(position, cx) {
                let tracks = selected.iter().map(|&row| rows.tracks[row]).collect();
                let playlist = rows.positions(&selected);
                return tracks_menu(popup, &rows.store, tracks, playlist, window, cx);
            }
            let index = rows.tracks[position];
            let playlist = rows
                .positions(&[position])
                .and_then(|(id, positions)| Some((id, *positions.first()?)));
            let target = {
                let library = &rows.store.read(cx).library;
                track_target(library, index, playlist)
            };
            track_menu_in(popup, &rows.store, &rows.router, target, window, cx)
        }
    }

    /// Makes row `position` draggable onto other rows of `playlist`.
    fn draggable(
        &self,
        card: gpui::Stateful<gpui::Div>,
        position: usize,
        playlist: &PlaylistRows,
        title: &str,
        palette: &Palette,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let Some(&target) = playlist.positions.get(position) else {
            return card;
        };
        // Dragging a selected row carries the whole selection along.
        let rows = self.bulk(position, cx).unwrap_or_else(|| vec![position]);
        let moving: Arc<[usize]> = rows
            .iter()
            .filter_map(|&row| playlist.positions.get(row).copied())
            .collect();
        let label: SharedString = if moving.len() > 1 {
            format!("{} songs", moving.len()).into()
        } else {
            SharedString::from(title.to_owned())
        };
        let (fill, text) = (palette.bg3, palette.fg);
        let over = palette.accent.alpha(0.22);
        let (store, id) = (self.store.clone(), playlist.id);
        card.on_drag(RowDrag { positions: moving }, move |_, _, _, cx| {
            cx.new(|_| RowGhost {
                label: label.clone(),
                fill,
                text,
            })
        })
        .drag_over::<RowDrag>(move |style, drag, _, _| {
            if drag.positions.contains(&target) {
                style
            } else {
                style.bg(over)
            }
        })
        .on_drop(move |drag: &RowDrag, _, cx| {
            if drag.positions.contains(&target) {
                return;
            }
            let to = drop_position(&drag.positions, target);
            store.update(cx, |store, cx| {
                store.move_in_playlist(id, &drag.positions, to, cx);
            });
        })
    }

    /// The rows in `range`, for `uniform_list`.
    pub fn render(
        &self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let library = Arc::clone(&self.store.read(cx).library);
        let library_row = self.playlist_palette.is_none();
        let edge = (self.row_height - if library_row { 14. } else { 10. }).min(64.);
        let quality = Quality::for_physical_edge(edge * window.scale_factor());
        let ahead_end = (range.end + 8).min(self.tracks.len());
        for &index in &self.tracks[range.end.min(self.tracks.len())..ahead_end] {
            if let Some(album) = library.album_of.get(index) {
                preload(&library, album.0, quality, cx);
            }
        }
        range
            .map(|position| self.row(&library, position, window, cx))
            .collect()
    }

    /// Row `position` of the table.
    fn row(&self, library: &Library, position: usize, window: &mut Window, cx: &mut App) -> AnyElement {
        let palette = self.playlist_palette.unwrap_or_else(|| palette(cx));
        let height = self.row_height;
        let library_row = self.playlist_palette.is_none();
        let edge = (height - if library_row { 14. } else { 10. }).min(64.);
        let index = self.tracks[position];
        let track = &library.tracks[index];
        let id = track.id;
        let playing = self.current == Some(id);
        let group: SharedString = format!("song-row-{position}").into();
        let play_tracks = Arc::clone(&self.tracks);
        let store = self.store.clone();
        let click_selection = self.selection.clone();
        let artist_shown = self
            .columns
            .iter()
            .any(|layout| layout.column == SongColumn::Artist);
        let cells: Vec<AnyElement> = self
            .columns
            .iter()
            .map(|layout| {
                let cell = share(layout.width).flex().items_center();
                let value: Option<SharedString> = match layout.column {
                    SongColumn::Title => {
                        return cell
                            .gap(px(14.0))
                            .child(cover(
                                track_cover(
                                    library,
                                    index,
                                    Quality::for_physical_edge(edge * window.scale_factor()),
                                    window,
                                    cx,
                                ),
                                edge,
                                ROW_COVER_RADIUS,
                                &palette,
                            ))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(if playing {
                                                palette.accent
                                            } else {
                                                palette.fg
                                            })
                                            .child(SharedString::from(Arc::clone(&track.title))),
                                    )
                                    .when(!artist_shown, |column| {
                                        column.child(
                                            div()
                                                .truncate()
                                                .text_size(crate::layout::font(TEXT_SMALL))
                                                .text_color(palette.fg2)
                                                .child(SharedString::from(Arc::clone(
                                                    &track.artist,
                                                ))),
                                        )
                                    }),
                            )
                            .into_any_element();
                    }
                    SongColumn::Artist => Some(Arc::clone(&track.artist).into()),
                    SongColumn::Album => Some(Arc::clone(&track.album).into()),
                    SongColumn::AlbumArtist => Some(Arc::clone(&track.album_artist).into()),
                    SongColumn::Genre => Some(Arc::clone(&track.genre).into()),
                    SongColumn::Year => track.year.map(|year| year.to_string().into()),
                    SongColumn::Track => track.track_no.map(|no| match track.disc_no {
                        Some(disc) if disc > 1 => format!("{disc}-{no}").into(),
                        _ => no.to_string().into(),
                    }),
                    SongColumn::Duration => Some(duration(track.duration)),
                    SongColumn::Plays => Some(track.play_count.to_string().into()),
                    SongColumn::Added => Some(date(track.added_at)),
                    SongColumn::Rating => {
                        let rate = self.store.clone();
                        let on_rate: OnRate = Rc::new(move |rating, _, cx| {
                            rate.update(cx, |store, cx| store.set_rating(id, rating, cx));
                        });
                        return cell
                            .child(stars(
                                ElementId::NamedInteger("song-rating".into(), position as u64),
                                track.rating,
                                RATING_STAR,
                                Some(on_rate),
                                &palette,
                                window,
                                cx,
                            ))
                            .into_any_element();
                    }
                };
                let numeric = layout.column.numeric();
                cell.when(numeric, |cell| {
                    cell.justify_end()
                        .font_features(TABULAR_NUMBERS.clone())
                        .text_size(crate::layout::font(TEXT_SMALL))
                })
                .text_color(if numeric { palette.fg3 } else { palette.fg2 })
                .child(div().min_w_0().truncate().children(value))
                .into_any_element()
            })
            .collect();
        let favorite = track.favorite;
        let heart_store = self.store.clone();
        let heart_hover = palette.bg4;
        let actions = div()
            .w(px(ACTIONS))
            .flex_none()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(4.0))
            .child(
                div()
                    .id("favorite")
                    .size(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .hover(move |style| style.bg(heart_hover))
                    .when(!favorite, |heart| {
                        heart
                            .opacity(0.0)
                            .group_hover(group.clone(), |style| style.opacity(1.0))
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        heart_store.update(cx, |store, cx| store.toggle_favorite(id, cx));
                    })
                    .child(if favorite {
                        icon(Icon::Heart, ICON_SMALL, palette.accent)
                    } else {
                        icon(Icon::HeartOutline, ICON_SMALL, palette.fg2)
                    }),
            )
            .child(
                div()
                    .opacity(0.0)
                    .group_hover(group.clone(), |style| style.opacity(1.0))
                    .child(
                        div()
                            .id("more")
                            .role(Role::Button)
                            .aria_label("More actions")
                            .cursor_pointer()
                            .size(px(26.0))
                            .rounded(px(6.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(move |style| style.bg(palette.bg3))
                            .child(icon(Icon::More, ICON_SMALL, palette.fg2))
                            .dropdown_menu({
                                let menu = self.menu(position);
                                move |popup, window, cx| menu(popup, window, cx)
                            }),
                    ),
            );
        let menu = self.menu(position);
        let selected = self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.read(cx).selection.contains(position));
        // Keep the playlist's artwork visible through its rows.
        let surface = if library_row && position.is_multiple_of(2) {
            palette.fg.alpha(0.035)
        } else {
            gpui::transparent_black()
        };
        // The playing row keeps the highlight's shape and strength but takes
        // its color from the cover.
        let tint = if playing {
            super::visualizer::cover_tint(&self.store, &palette, cx)
        } else {
            palette.accent
        };
        // It also keeps that color under the pointer, where other rows change.
        let (rest, hover) = match (selected, playing) {
            (true, true) => (tint.alpha(0.2), tint.alpha(0.2)),
            (true, false) => (tint.alpha(0.2), tint.alpha(0.26)),
            (false, true) => (tint.alpha(0.12), tint.alpha(0.12)),
            (false, false) => (surface, palette.bg3),
        };
        let marker = div()
            .text_size(crate::layout::font(TEXT_SMALL))
            .text_color(palette.fg3)
            .child(SharedString::from((position + 1).to_string()))
            .into_any_element();
        let card = div()
            .id(ElementId::NamedInteger("song-row".into(), position as u64))
            .group(group.clone())
            .relative()
            .size_full()
            .px(px(PAD_X))
            .flex()
            .items_center()
            .gap(px(GAP))
            .rounded(px(ROW_RADIUS))
            .bg(rest)
            .hover(move |style| style.bg(hover))
            .cursor_pointer()
            // Under everything else in the row, so the text stays readable.
            .when(playing, |card| {
                card.children(super::visualizer::TrackDots::active(
                    &self.store,
                    "song-row-dots",
                    &palette,
                    cx,
                ))
            })
            .on_click(move |event, window, cx| {
                // Dropping dragged rows also releases the button over a row.
                if cx.has_active_drag() {
                    return;
                }
                let pick = Pick::from_modifiers(event.modifiers(), cx);
                if let Some(selection) = &click_selection {
                    let focus = selection.read(cx).focus.clone();
                    window.focus(&focus, cx);
                    selection.update(cx, |table, cx| {
                        if pick == Pick::Only {
                            table.selection.anchor_at(position);
                        } else {
                            table.selection.click(position, pick);
                        }
                        cx.notify();
                    });
                }
                if pick == Pick::Only {
                    store.update(cx, |store, cx| store.play(&play_tracks, position, cx));
                }
            })
            .child(
                div()
                    .w(px(NUMBER))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .relative()
                    .font_features(TABULAR_NUMBERS.clone())
                    .child(
                        div()
                            .group_hover(group.clone(), |style| style.opacity(0.0))
                            .child(marker),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.0)
                            .group_hover(group, |style| style.opacity(1.0))
                            .child(
                                div()
                                    .size(px(PLAY_DOT))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(palette.accent)
                                    .shadow_sm()
                                    .child(icon(Icon::Play, 14.0, palette.on_accent)),
                            ),
                    ),
            )
            .children(cells)
            .child(actions);
        let card = match &self.playlist {
            Some(playlist) if playlist.reorder => {
                self.draggable(card, position, playlist, &track.title, &palette, cx)
            }
            _ => card,
        }
        .context_menu(move |popup, window, cx| menu(popup, window, cx));
        div()
            .h(px(height))
            .w_full()
            .py(px(ROW_INSET))
            .child(card)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fitting_columns_restores_the_saved_order() {
        let table = SongTable::default();
        let saved: Vec<_> = table.visible().map(|c| c.column).collect();
        let narrow = fitted_columns(&table, 460.);
        assert_eq!(narrow.len(), 1);
        assert_eq!(narrow[0].column, SongColumn::Title);
        assert_eq!(
            fitted_columns(&table, 3840.)
                .iter()
                .map(|c| c.column)
                .collect::<Vec<_>>(),
            saved
        );
    }

    #[test]
    fn dates_are_civil_days_in_utc() {
        assert_eq!(date(0).as_ref(), "1970-01-01");
        assert_eq!(date(951_782_400).as_ref(), "2000-02-29");
        assert_eq!(date(1_767_225_599).as_ref(), "2025-12-31");
    }

    #[test]
    fn dragged_rows_land_after_targets_below_and_before_targets_above() {
        assert_eq!(drop_position(&[1], 4), 5);
        assert_eq!(drop_position(&[6], 2), 2);
        assert_eq!(drop_position(&[1, 7], 4), 4);
    }

    #[test]
    fn missing_values_sort_after_present_ones() {
        assert!(number(Some(1999)) < number(None));
        assert!(text("b") < text(""));
        assert!(text("Alpha") < text("beta"));
    }
}
