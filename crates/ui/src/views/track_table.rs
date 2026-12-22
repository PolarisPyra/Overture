//! A songs table with its sort cache, scroll position and row selection.
//!
//! Every page that lists tracks in the songs table keeps one [`TrackTable`],
//! so sorting, multi-select and playlist editing behave the same everywhere.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    ScrollStrategy, Styled as _, UniformListScrollHandle, div, px, uniform_list,
};
use overture_library::Library;
use overture_system::SongSort;

use crate::{
    components::{
        selection::{TableSelection, on_keys},
        song_table::{self, SongRows},
    },
    nav::Router,
    store::Store,
    theme::palette,
    tokens::PAGE_BOTTOM,
    views::page::list_scroll_area,
};

/// What a table lists: library indices, and playlist positions when it shows a playlist.
#[derive(Debug, Clone)]
pub struct TrackSource {
    /// Library indices in their own order.
    pub tracks: Arc<[usize]>,
    /// The playlist and the position of each track in it.
    pub playlist: Option<(i64, Arc<[usize]>)>,
}

impl TrackSource {
    /// Plain tracks, outside any playlist.
    #[must_use]
    pub fn tracks(tracks: impl Into<Arc<[usize]>>) -> Self {
        Self {
            tracks: tracks.into(),
            playlist: None,
        }
    }

    /// The entries of playlist `id` as `(library index, position)` pairs.
    #[must_use]
    pub fn playlist(id: i64, entries: &[(usize, usize)]) -> Self {
        Self {
            tracks: entries.iter().map(|&(index, _)| index).collect(),
            playlist: Some((id, entries.iter().map(|&(_, position)| position).collect())),
        }
    }
}

/// A source in table order, kept until the source, sort or library changes.
struct Sorted {
    source: Arc<[usize]>,
    source_positions: Option<Arc<[usize]>>,
    sort: Option<SongSort>,
    revision: u64,
    tracks: Arc<[usize]>,
    /// Playlist positions in table order.
    positions: Option<Arc<[usize]>>,
}

/// One page's songs table state.
pub struct TrackTable {
    pub(super) playlist_layout: Option<(crate::theme::Palette, f32)>,
    list: UniformListScrollHandle,
    selection: Entity<TableSelection>,
    sorted: Option<Sorted>,
    /// Serial of the last [`crate::nav::Reveal`] scrolled into view.
    revealed: u64,
}

impl std::fmt::Debug for TrackTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackTable").finish_non_exhaustive()
    }
}

impl TrackTable {
    /// A table whose selection changes redraw the view `cx` belongs to.
    pub fn new<V: 'static>(cx: &mut Context<V>) -> Self {
        let selection = TableSelection::entity(cx);
        cx.observe(&selection, |_, _, cx| cx.notify()).detach();
        Self {
            list: UniformListScrollHandle::new(),
            selection,
            sorted: None,
            revealed: 0,
            playlist_layout: None,
        }
    }

    /// Replaces the scroll handle (returning the old one) and clears row selection,
    /// allowing multi-route views such as Playlists to preserve scroll per playlist.
    pub fn swap_scroll(
        &mut self,
        handle: UniformListScrollHandle,
        cx: &mut App,
    ) -> UniformListScrollHandle {
        self.selection
            .update(cx, |table, _| table.selection.clear());
        std::mem::replace(&mut self.list, handle)
    }

    /// Scrolls back to the top, for a new page.
    pub fn reset(&mut self, cx: &mut App) {
        self.list = UniformListScrollHandle::new();
        self.selection
            .update(cx, |table, _| table.selection.clear());
    }

    /// The scroll handle of the rows.
    #[must_use]
    pub const fn scroll(&self) -> &UniformListScrollHandle {
        &self.list
    }

    /// `source` in the order the songs table is sorted by.
    pub fn ordered(&mut self, source: &TrackSource, store: &Store) -> Arc<[usize]> {
        let sort = store.config.songs_table.sort;
        let fresh = self.sorted.as_ref().is_some_and(|sorted| {
            sorted.sort == sort
                && sorted.revision == store.revision
                && (Arc::ptr_eq(&sorted.source, &source.tracks)
                    || *sorted.source == *source.tracks)
                && match (&sorted.source_positions, &source.playlist) {
                    (None, None) => true,
                    (Some(cached), Some((_, positions))) => {
                        Arc::ptr_eq(cached, positions) || **cached == **positions
                    }
                    _ => false,
                }
        });
        if !fresh {
            let tracks = song_table::sorted(&store.library, &source.tracks, sort);
            let positions = source
                .playlist
                .as_ref()
                .map(|(_, positions)| follow_order(&source.tracks, &tracks, positions));
            self.sorted = Some(Sorted {
                source: Arc::clone(&source.tracks),
                source_positions: source
                    .playlist
                    .as_ref()
                    .map(|(_, positions)| Arc::clone(positions)),
                sort,
                revision: store.revision,
                tracks,
                positions,
            });
        }
        self.sorted.as_ref().map_or_else(
            || Arc::clone(&source.tracks),
            |sorted| Arc::clone(&sorted.tracks),
        )
    }

    /// The column header and rows of `source`, filling the space left.
    pub fn render(
        &mut self,
        id: &'static str,
        window: &gpui::Window,
        source: &TrackSource,
        store: &Entity<Store>,
        router: &Entity<Router>,
        cx: &mut App,
    ) -> AnyElement {
        let state = store.read(cx);
        let ordered = self.ordered(source, state);
        if let Some(reveal) = router
            .read(cx)
            .reveal
            .filter(|reveal| reveal.serial != self.revealed)
        {
            self.revealed = reveal.serial;
            let position = state
                .library
                .index_of(reveal.track)
                .and_then(|index| ordered.iter().position(|&shown| shown == index));
            if let Some(position) = position {
                self.list.scroll_to_item(position, ScrollStrategy::Center);
            }
        }
        let table = state.config.songs_table.clone();
        let unsorted = table.sort.is_none();
        self.selection
            .update(cx, |selection, _| selection.selection.follow(&ordered));
        let mut rows = SongRows::new(Arc::clone(&ordered), window, store, router, cx)
            .selection(&self.selection);
        if let (Some((playlist, _)), Some(positions)) = (
            &source.playlist,
            self.sorted
                .as_ref()
                .and_then(|sorted| sorted.positions.clone()),
        ) {
            rows = rows.playlist(*playlist, positions, unsorted);
        }
        let palette = palette(cx);
        let focus = self.selection.read(cx).focus.clone();
        let count = ordered.len();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(if let Some((colors, width)) = self.playlist_layout {
                rows.playlist_header(colors, width, table.sort)
            } else {
                song_table::header(&rows, &table, &palette, store).into_any_element()
            })
            .child(
                list_scroll_area(
                    uniform_list(id, count, move |range, window, cx| {
                        rows.render(range, window, cx)
                    })
                    .track_scroll(router.read(cx).scroll.bind(&self.list))
                    .size_full()
                    .pb(px(PAGE_BOTTOM)),
                )
                .track_focus(&focus)
                .on_key_down(on_keys(&self.selection, count)),
            )
            .into_any_element()
    }
}

/// `positions` (one per entry of `source`) reordered the way `ordered` reorders `source`.
///
/// A track listed twice keeps its entries in their original order.
fn follow_order(source: &[usize], ordered: &[usize], positions: &[usize]) -> Arc<[usize]> {
    let mut entries: HashMap<usize, VecDeque<usize>> = HashMap::new();
    for (&index, &position) in source.iter().zip(positions) {
        entries.entry(index).or_default().push_back(position);
    }
    ordered
        .iter()
        .filter_map(|index| entries.get_mut(index)?.pop_front())
        .collect()
}

/// Library indices of every track in `library`.
#[must_use]
pub fn all_tracks(library: &Library) -> Arc<[usize]> {
    (0..library.tracks.len()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_follow_the_sorted_tracks() {
        let order = follow_order(&[7, 3, 5], &[3, 5, 7], &[0, 1, 2]);
        assert_eq!(&*order, &[1, 2, 0]);
    }

    #[test]
    fn repeated_tracks_keep_their_entries_in_order() {
        let order = follow_order(&[4, 2, 4], &[2, 4, 4], &[0, 1, 2]);
        assert_eq!(&*order, &[1, 0, 2]);
    }
}
