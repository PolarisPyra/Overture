//! Genres directory and genre detail pages.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement as _, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window,
    component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    div, px, uniform_list,
};
use overture_library::{Library, TrackId, browse};

use crate::{
    assets::Icon,
    components::{
        artwork::{CardHandler, card_skeleton},
        tracklist::{long_duration, songs},
    },
    layout::content_width,
    nav::{Name, Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{PAGE_BOTTOM, RADIUS_COVER},
    views::{
        mixes::mosaic,
        page::{
            CARD_BLEED, CollectionCard, Grid, Hero, action_bar, album_grid_cards, albums,
            albums_of_tracks, back_link, collection_art_edge, collection_card, compact_hero,
            count_label, direction_button, empty_state, grid_all, grid_row, header, hero_mosaic,
            icon_pill, list_scroll_area_bleed, page_frame, play_actions, scroll_area,
            sort_dropdown, tab_bar, total_duration,
        },
        track_table::{TrackSource, TrackTable},
    },
};

/// How the genres grid can be ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenreSort {
    Name,
    Songs,
    Albums,
}

const SORT_OPTIONS: [(&str, GenreSort); 3] = [
    ("Name", GenreSort::Name),
    ("Songs", GenreSort::Songs),
    ("Albums", GenreSort::Albums),
];

/// Active tab on a genre detail page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenreTab {
    Songs,
    Albums,
}

/// Precomputed summary of one genre for fast virtualized rendering.
#[derive(Debug, Clone)]
struct GenreEntry {
    name: Arc<str>,
    track_count: usize,
    album_count: usize,
    /// Up to four tracks from distinct albums, for the card's mosaic cover.
    preview_tracks: Arc<[usize]>,
}

/// Cached sorted genre directory.
struct DirectoryCache {
    revision: u64,
    sort: GenreSort,
    descending: bool,
    entries: Arc<[GenreEntry]>,
}

/// Cached detail data for one genre.
struct DetailCache {
    revision: u64,
    name: Name,
    tracks: Arc<[usize]>,
    albums: Vec<usize>,
}

/// The Genres directory (`Route::Genres`) and Genre detail (`Route::Genre`).
pub struct GenresView {
    store: Entity<Store>,
    router: Entity<Router>,
    sort: GenreSort,
    descending: bool,
    grid_scroll: UniformListScrollHandle,
    albums_scroll: ScrollHandle,
    table: TrackTable,
    tab: GenreTab,
    last_genre: Option<Name>,
    directory: Option<DirectoryCache>,
    detail: Option<DetailCache>,
}

impl std::fmt::Debug for GenresView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenresView").finish_non_exhaustive()
    }
}

impl GenresView {
    /// Creates the genres view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            sort: GenreSort::Name,
            descending: false,
            grid_scroll: UniformListScrollHandle::new(),
            albums_scroll: ScrollHandle::new(),
            table: TrackTable::new(cx),
            tab: GenreTab::Songs,
            last_genre: None,
            directory: None,
            detail: None,
        }
    }

    fn ensure_directory(&mut self, store: &Store) -> Arc<[GenreEntry]> {
        let fresh = self.directory.as_ref().is_some_and(|cache| {
            cache.revision == store.revision
                && cache.sort == self.sort
                && cache.descending == self.descending
        });
        if !fresh {
            let mut entries = build_genre_entries(&store.library);
            entries.sort_by(|left, right| {
                let name = left.name.to_lowercase().cmp(&right.name.to_lowercase());
                let primary = match self.sort {
                    GenreSort::Name => name,
                    GenreSort::Songs => left.track_count.cmp(&right.track_count),
                    GenreSort::Albums => left.album_count.cmp(&right.album_count),
                };
                let directed = if self.descending {
                    primary.reverse()
                } else {
                    primary
                };
                directed.then(name)
            });
            self.directory = Some(DirectoryCache {
                revision: store.revision,
                sort: self.sort,
                descending: self.descending,
                entries: entries.into(),
            });
        }
        Arc::clone(
            &self
                .directory
                .as_ref()
                .expect("genre directory just populated")
                .entries,
        )
    }

    fn ensure_detail(
        &mut self,
        store: &Store,
        id: Name,
        label: &str,
    ) -> (Arc<[usize]>, Vec<usize>) {
        let fresh = self
            .detail
            .as_ref()
            .is_some_and(|cache| cache.revision == store.revision && cache.name == id);
        if !fresh {
            let tracks: Arc<[usize]> = browse::tracks_in_genre(&store.library, label).into();
            let albums = albums_of_tracks(&store.library, &tracks);
            self.detail = Some(DetailCache {
                revision: store.revision,
                name: id,
                tracks,
                albums,
            });
        }
        let cache = self.detail.as_ref().expect("genre detail just populated");
        (Arc::clone(&cache.tracks), cache.albums.clone())
    }

    fn render_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let loading = state.loading_library || state.scan.is_some();
        let entries = self.ensure_directory(state);
        let palette = palette(cx);
        let grid = Grid::albums(
            content_width(window, self.router.read(cx)),
            0,
            crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config),
        );

        if entries.is_empty() {
            if loading {
                return page_frame(window)
                    .overflow_hidden()
                    .child(header("Genres", None, div(), &palette))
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
            return page_frame(window)
                .child(header("Genres", Some("0 genres".into()), div(), &palette))
                .child(empty_state(
                    Icon::Genre,
                    "No genres yet",
                    "Genres appear once your music files include genre tags.",
                    &palette,
                ))
                .into_any_element();
        }

        let sort_entity = cx.entity();
        let controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(sort_dropdown(
                "genres-sort",
                self.sort,
                &SORT_OPTIONS,
                move |sort, cx| {
                    sort_entity.update(cx, |view, cx| {
                        view.sort = sort;
                        view.descending = !matches!(sort, GenreSort::Name);
                        cx.notify();
                    });
                },
                &palette,
                cx,
            ))
            .child(
                direction_button("genres-sort-dir", self.descending, &palette).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.descending = !this.descending;
                        cx.notify();
                    }),
                ),
            );

        let store = self.store.clone();
        let router = self.router.clone();
        let count = entries.len();
        page_frame(window)
            .child(header(
                "Genres",
                Some(count_label(count, "genre", "genres").into()),
                controls,
                &palette,
            ))
            .child(list_scroll_area_bleed(
                CARD_BLEED,
                uniform_list("genres-grid", grid.rows(count), move |range, window, cx| {
                    let palette = crate::theme::palette(cx);
                    range
                        .map(|row| {
                            let from = row * grid.columns;
                            let to = (from + grid.columns).min(entries.len());
                            let cards = (from..to)
                                .map(|index| {
                                    genre_card(
                                        &library,
                                        index,
                                        &entries[index],
                                        grid.card,
                                        &store,
                                        &router,
                                        &palette,
                                        window,
                                        cx,
                                    )
                                })
                                .collect();
                            grid_row(cards, grid).into_any_element()
                        })
                        .collect()
                })
                .track_scroll(self.router.read(cx).scroll.bind(&self.grid_scroll))
                .size_full()
                .px(px(CARD_BLEED))
                .pb(px(PAGE_BOTTOM)),
            ))
            .into_any_element()
    }

    fn render_detail(
        &mut self,
        id: Name,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.last_genre != Some(id) {
            self.last_genre = Some(id);
            self.tab = GenreTab::Songs;
            self.albums_scroll = ScrollHandle::new();
            self.table.reset(cx);
        }

        let palette = palette(cx);
        let genre_name = self.router.read(cx).name(id);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let (tracks, genre_albums) = self.ensure_detail(state, id, &genre_name);

        if tracks.is_empty() {
            return page_frame(window)
                .child(back_link(
                    "genre-missing-back",
                    "Genres",
                    Route::Genres,
                    &self.router,
                    &palette,
                ))
                .child(empty_state(
                    Icon::Genre,
                    "No songs in this genre",
                    "Songs tagged with this genre will appear here.",
                    &palette,
                ))
                .into_any_element();
        }

        let art = hero_mosaic(
            &library,
            tracks.iter().copied(),
            Icon::Genre,
            &palette,
            window,
            cx,
        );
        let duration = total_duration(&library, &tracks);
        let summary = format!(
            "{} · {} · {}",
            albums(genre_albums.len()),
            songs(tracks.len()),
            long_duration(duration)
        );
        let mix_store = self.store.clone();
        let mix_name = Arc::clone(&genre_name);
        let actions = action_bar()
            .child(play_actions("genre", &tracks, &self.store, &palette))
            .child(
                icon_pill("genre-mix", Icon::Mix, "Genre mix", false, &palette).on_click(
                    move |_, _, cx| {
                        mix_store.update(cx, |store, cx| store.play_genre_mix(&mix_name, cx));
                    },
                ),
            );

        let tab_entity = cx.entity();
        let tab_items: [(SharedString, GenreTab); 2] = [
            (format!("Songs ({})", tracks.len()).into(), GenreTab::Songs),
            (
                format!("Albums ({})", genre_albums.len()).into(),
                GenreTab::Albums,
            ),
        ];
        let tabs = tab_bar(
            "genre-tab",
            &tab_items,
            self.tab,
            move |tab, cx| {
                tab_entity.update(cx, |view, cx| {
                    view.tab = tab;
                    cx.notify();
                });
            },
            &palette,
        );

        let body = match self.tab {
            GenreTab::Songs => {
                let source = TrackSource::tracks(Arc::clone(&tracks));
                self.table.render(
                    "genre-tracks",
                    window,
                    &source,
                    &self.store,
                    &self.router,
                    cx,
                )
            }
            GenreTab::Albums => {
                let config = &self.store.read(cx).config;
                let grid = Grid::albums(
                    content_width(window, self.router.read(cx)),
                    config.album_columns,
                    crate::layout::LayoutMetrics::current(window, config),
                );
                let cards = album_grid_cards(
                    "genre-album",
                    &library,
                    &genre_albums,
                    grid.card,
                    |entry| SharedString::from(Arc::clone(&entry.artist)),
                    &self.store,
                    &self.router,
                    window,
                    cx,
                );
                scroll_area(
                    "genre-albums-scroll",
                    self.router.read(cx).scroll.bind(&self.albums_scroll),
                    grid_all(cards),
                )
                .into_any_element()
            }
        };

        page_frame(window)
            .child(back_link(
                "genre-back",
                "Genres",
                Route::Genres,
                &self.router,
                &palette,
            ))
            .child(compact_hero(
                art,
                Hero {
                    kicker: "Genre",
                    title: SharedString::from(genre_name),
                },
                vec![div().child(summary).into_any_element()],
                actions,
                &palette,
            ))
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

impl Render for GenresView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.router.read(cx).route {
            Route::Genre(name) => self.render_detail(name, window, cx),
            _ => self.render_directory(window, cx),
        }
    }
}

/// Builds every genre from [`browse::genres`] with up to 4 distinct-album preview tracks.
fn build_genre_entries(library: &Library) -> Vec<GenreEntry> {
    let mut previews: HashMap<String, (Vec<usize>, HashSet<usize>)> = HashMap::new();
    for (index, track) in library.tracks.iter().enumerate() {
        let album = library.album_of.get(index).map(|album| album.0);
        let names: Vec<&Arc<str>> = if track.genres.is_empty() {
            if track.genre.trim().is_empty() {
                Vec::new()
            } else {
                vec![&track.genre]
            }
        } else {
            track.genres.iter().collect()
        };
        for name in names {
            let key = name.trim().to_lowercase();
            let (tracks, seen_albums) = previews.entry(key).or_default();
            if tracks.len() >= 4 {
                continue;
            }
            if let Some(album) = album {
                if seen_albums.insert(album) {
                    tracks.push(index);
                }
            } else if tracks.is_empty() {
                tracks.push(index);
            }
        }
    }
    browse::genres(library)
        .into_iter()
        .map(|genre| {
            let key = genre.name.trim().to_lowercase();
            let preview_tracks: Arc<[usize]> = previews
                .remove(&key)
                .map(|(tracks, _)| tracks)
                .unwrap_or_default()
                .into();
            GenreEntry {
                name: genre.name,
                track_count: genre.track_count,
                album_count: genre.album_count,
                preview_tracks,
            }
        })
        .collect()
}

/// One genre card in the Genres grid.
#[expect(
    clippy::too_many_arguments,
    reason = "a genre card needs its library, entry, handlers and frame"
)]
fn genre_card(
    library: &Arc<Library>,
    index: usize,
    entry: &GenreEntry,
    width: f32,
    store: &Entity<Store>,
    router: &Entity<Router>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let art = mosaic(
        library,
        entry.preview_tracks.iter().copied(),
        Icon::Genre,
        collection_art_edge(width),
        RADIUS_COVER,
        palette,
        window,
        cx,
    );
    let open = router.clone();
    let open_name = Arc::clone(&entry.name);
    let play = store.clone();
    let play_name = Arc::clone(&entry.name);
    let menu_store = store.clone();
    let menu_router = router.clone();
    let menu_name = Arc::clone(&entry.name);
    let subtitle = format!(
        "{} · {}",
        albums(entry.album_count),
        songs(entry.track_count)
    );

    let on_play: Option<Box<CardHandler>> = if entry.track_count == 0 {
        None
    } else {
        Some(Box::new(move |_, _, cx| {
            play.update(cx, |store, cx| {
                let tracks = browse::tracks_in_genre(&store.library, &play_name);
                store.play(&tracks, 0, cx);
            });
        }))
    };

    collection_card(
        CollectionCard {
            id: ("genre-card", index).into(),
            art,
            badge: None,
            title: SharedString::from(Arc::clone(&entry.name)),
            subtitle: subtitle.into(),
            width,
            on_open: Box::new(move |_, _, cx| {
                open.update(cx, |router, cx| {
                    router.go_named(Route::Genre, &open_name, cx);
                });
            }),
            on_play,
        },
        palette,
    )
    .context_menu(move |popup, _, _| genre_menu(popup, &menu_store, &menu_router, &menu_name))
    .into_any_element()
}

/// Right-click menu for a genre card.
fn genre_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    name: &Arc<str>,
) -> PopupMenu {
    let play = store.clone();
    let shuffle = store.clone();
    let mix = store.clone();
    let next = store.clone();
    let queue = store.clone();
    let open = router.clone();
    let play_name = Arc::clone(name);
    let shuffle_name = Arc::clone(name);
    let mix_name = Arc::clone(name);
    let next_name = Arc::clone(name);
    let queue_name = Arc::clone(name);
    let open_name = Arc::clone(name);
    popup
        .min_w(px(200.0))
        .item(
            PopupMenuItem::new("Play")
                .icon(Icon::Play.menu_icon())
                .on_click(move |_, _, cx| {
                    play.update(cx, |store, cx| {
                        let tracks = browse::tracks_in_genre(&store.library, &play_name);
                        store.play(&tracks, 0, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new("Shuffle")
                .icon(Icon::Shuffle.menu_icon())
                .on_click(move |_, _, cx| {
                    shuffle.update(cx, |store, cx| {
                        let tracks = browse::tracks_in_genre(&store.library, &shuffle_name);
                        store.shuffle_play(&tracks, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new("Genre mix")
                .icon(Icon::Mix.menu_icon())
                .on_click(move |_, _, cx| {
                    mix.update(cx, |store, cx| store.play_genre_mix(&mix_name, cx));
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Play next")
                .icon(Icon::Next.menu_icon())
                .on_click(move |_, _, cx| {
                    next.update(cx, |store, cx| {
                        let ids: Vec<TrackId> = browse::tracks_in_genre(&store.library, &next_name)
                            .into_iter()
                            .filter_map(|index| store.library.tracks.get(index))
                            .map(|track| track.id)
                            .collect();
                        store.play_next(&ids, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new("Add to queue")
                .icon(Icon::Queue.menu_icon())
                .on_click(move |_, _, cx| {
                    queue.update(cx, |store, cx| {
                        let ids: Vec<TrackId> =
                            browse::tracks_in_genre(&store.library, &queue_name)
                                .into_iter()
                                .filter_map(|index| store.library.tracks.get(index))
                                .map(|track| track.id)
                                .collect();
                        store.enqueue(&ids, cx);
                    });
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Open genre")
                .icon(Icon::Genre.menu_icon())
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| {
                        router.go_named(Route::Genre, &open_name, cx);
                    });
                }),
        )
}

#[cfg(test)]
mod tests {
    use overture_library::Track;

    use super::*;

    #[test]
    fn build_genre_entries_merges_case_and_keeps_distinct_album_previews() {
        let mut first = Track {
            id: TrackId(1),
            artist: "Artist".into(),
            album_artist: "Artist".into(),
            album: "Album 1".into(),
            genre: "Electronic".into(),
            ..Track::default()
        };
        first.genres = vec!["Electronic".into(), "Ambient".into()].into();
        let second = Track {
            id: TrackId(2),
            artist: "Artist".into(),
            album_artist: "Artist".into(),
            album: "Album 2".into(),
            genre: "electronic".into(),
            ..Track::default()
        };
        let library = Library::new(vec![first, second]);
        let entries = build_genre_entries(&library);
        let electronic = entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case("electronic"))
            .expect("electronic genre exists");
        assert_eq!(electronic.track_count, 2);
        assert_eq!(electronic.album_count, 2);
        assert_eq!(electronic.preview_tracks.len(), 2);
    }
}
