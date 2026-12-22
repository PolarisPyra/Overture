//! Artists directory and artist detail pages.

// Rust guideline compliant 2026-10-09

use std::{cmp::Reverse, collections::HashSet, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, UniformListScrollHandle, Window,
    component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    div, px, uniform_list,
};
use overture_library::Library;

use crate::{
    assets::Icon,
    components::{
        artwork::{Card, CardHandler, card, card_skeleton, cover_with},
        controls::h2,
        rating,
        tracklist::{Rows, Style, long_duration, songs},
    },
    covers::{Artwork, Quality, album_artwork, album_cover, preload},
    layout::content_width,
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{PAGE_BOTTOM, TEXT_SMALL},
    views::{
        page::{
            CARD_BLEED, Grid, Hero, action_bar, album_grid_cards, albums, back_link, compact_hero,
            count_label, direction_button, empty_state, grid_all, grid_row, header, icon_pill,
            list_scroll_area_bleed, page_frame, play_actions, queue_menu_items, queue_more_button,
            scroll_area, sort_dropdown, tab_bar, total_duration, track_ids,
        },
        track_table::{TrackSource, TrackTable},
    },
};

/// Diameter of the circular hero portrait on an artist page.
const HERO_ART: f32 = 164.0;
/// Maximum popular tracks shown on the Overview tab before "See all".
const POPULAR_LIMIT: usize = 8;

/// How the artists directory can be ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtistSort {
    Name,
    Albums,
    Songs,
    Rating,
}

const SORT_OPTIONS: [(&str, ArtistSort); 4] = [
    ("Name", ArtistSort::Name),
    ("Albums", ArtistSort::Albums),
    ("Songs", ArtistSort::Songs),
    ("Rating", ArtistSort::Rating),
];

/// Active tab on an artist detail page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtistTab {
    Overview,
    Songs,
}

/// Cached directory ordering and per-artist track counts.
struct DirectoryCache {
    revision: u64,
    collections_revision: u64,
    sort: ArtistSort,
    descending: bool,
    order: Arc<[usize]>,
    track_counts: Arc<[usize]>,
}

/// Cached track list and album list for the currently viewed artist.
struct ArtistDetailCache {
    revision: u64,
    artist: usize,
    all_tracks: Arc<[usize]>,
    popular_tracks: Arc<[usize]>,
    albums_by_year: Vec<usize>,
}

/// The Artists directory (`Route::Artists`) and Artist detail (`Route::Artist`).
pub struct ArtistsView {
    store: Entity<Store>,
    router: Entity<Router>,
    sort: ArtistSort,
    descending: bool,
    grid_scroll: UniformListScrollHandle,
    overview_scroll: ScrollHandle,
    table: TrackTable,
    tab: ArtistTab,
    last_artist: Option<usize>,
    directory: Option<DirectoryCache>,
    detail: Option<ArtistDetailCache>,
}

impl std::fmt::Debug for ArtistsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ArtistsView").finish_non_exhaustive()
    }
}

impl ArtistsView {
    /// Creates the artists view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            sort: ArtistSort::Name,
            descending: false,
            grid_scroll: UniformListScrollHandle::new(),
            overview_scroll: ScrollHandle::new(),
            table: TrackTable::new(cx),
            tab: ArtistTab::Overview,
            last_artist: None,
            directory: None,
            detail: None,
        }
    }

    fn ensure_directory(&mut self, store: &Store) -> (Arc<[usize]>, Arc<[usize]>) {
        let fresh = self.directory.as_ref().is_some_and(|cache| {
            cache.revision == store.revision
                && cache.collections_revision == store.collections.revision
                && cache.sort == self.sort
                && cache.descending == self.descending
        });
        if !fresh {
            let library = &store.library;
            let track_counts: Vec<usize> = library
                .artists
                .iter()
                .map(|artist| {
                    artist
                        .albums
                        .iter()
                        .filter_map(|album| library.albums.get(album.0))
                        .map(|album| album.tracks.len())
                        .sum()
                })
                .collect();
            let mut order: Vec<usize> = (0..library.artists.len()).collect();
            order.sort_by(|&left, &right| {
                let a = &library.artists[left];
                let b = &library.artists[right];
                let name = a.name.to_lowercase().cmp(&b.name.to_lowercase());
                let primary = match self.sort {
                    ArtistSort::Name => name,
                    ArtistSort::Albums => a.albums.len().cmp(&b.albums.len()),
                    ArtistSort::Songs => track_counts[left].cmp(&track_counts[right]),
                    ArtistSort::Rating => store
                        .artist_rating(&a.name)
                        .unwrap_or(0)
                        .cmp(&store.artist_rating(&b.name).unwrap_or(0)),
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
                collections_revision: store.collections.revision,
                sort: self.sort,
                descending: self.descending,
                order: order.into(),
                track_counts: track_counts.into(),
            });
        }
        let cache = self.directory.as_ref().expect("directory just populated");
        (Arc::clone(&cache.order), Arc::clone(&cache.track_counts))
    }

    fn ensure_detail(&mut self, store: &Store, artist: usize) -> &ArtistDetailCache {
        let fresh = self
            .detail
            .as_ref()
            .is_some_and(|cache| cache.revision == store.revision && cache.artist == artist);
        if !fresh {
            let library = &store.library;
            let all_tracks = collect_artist_tracks(library, artist);
            let popular_tracks = rank_popular_tracks(library, &all_tracks, POPULAR_LIMIT);
            let mut albums_by_year: Vec<usize> = library
                .artists
                .get(artist)
                .map(|entry| entry.albums.iter().map(|album| album.0).collect())
                .unwrap_or_default();
            albums_by_year.sort_by(|&left, &right| {
                let a = &library.albums[left];
                let b = &library.albums[right];
                b.year
                    .cmp(&a.year)
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            });
            self.detail = Some(ArtistDetailCache {
                revision: store.revision,
                artist,
                all_tracks: all_tracks.into(),
                popular_tracks: popular_tracks.into(),
                albums_by_year,
            });
        }
        self.detail.as_ref().expect("detail just populated")
    }

    fn render_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.store.read(cx);
        let loading = state.loading_library || state.scan.is_some();
        let (order, track_counts) = self.ensure_directory(state);
        let palette = palette(cx);
        let grid = Grid::albums(
            content_width(window, self.router.read(cx)),
            0,
            crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config),
        );

        if order.is_empty() {
            if loading {
                return page_frame(window)
                    .overflow_hidden()
                    .child(header("Artists", None, div(), &palette))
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
                .child(header("Artists", Some("0 artists".into()), div(), &palette))
                .child(empty_state(
                    Icon::Artist,
                    "No artists yet",
                    "Artists appear here once your music folder has been scanned.",
                    &palette,
                ))
                .into_any_element();
        }

        let this = cx.entity();
        let sort_entity = this.clone();
        let controls = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(sort_dropdown(
                "artists-sort",
                self.sort,
                &SORT_OPTIONS,
                move |sort, cx| {
                    sort_entity.update(cx, |view, cx| {
                        view.sort = sort;
                        view.descending = matches!(
                            sort,
                            ArtistSort::Albums | ArtistSort::Songs | ArtistSort::Rating
                        );
                        cx.notify();
                    });
                },
                &palette,
                cx,
            ))
            .child(
                direction_button("artists-sort-dir", self.descending, &palette).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.descending = !this.descending;
                        cx.notify();
                    }),
                ),
            );

        let store = self.store.clone();
        let router = self.router.clone();
        let count = order.len();
        page_frame(window)
            .child(header(
                "Artists",
                Some(count_label(count, "artist", "artists").into()),
                controls,
                &palette,
            ))
            .child(list_scroll_area_bleed(
                CARD_BLEED,
                uniform_list(
                    "artists-grid",
                    grid.rows(count),
                    move |range, window, cx| {
                        let library = Arc::clone(&store.read(cx).library);
                        let palette = crate::theme::palette(cx);
                        let art_edge = (grid.card - 2.0 * CARD_BLEED).max(40.0);
                        let quality = Quality::for_physical_edge(art_edge * window.scale_factor());
                        let ahead_from = (range.end * grid.columns).min(order.len());
                        let ahead_to = ((range.end + 2) * grid.columns).min(order.len());
                        for &index in &order[ahead_from..ahead_to] {
                            if let Some(album) =
                                library.artists.get(index).and_then(|a| a.albums.first())
                            {
                                preload(&library, album.0, quality, cx);
                            }
                        }
                        range
                            .map(|row| {
                                let from = row * grid.columns;
                                let to = (from + grid.columns).min(order.len());
                                let cards = (from..to)
                                    .map(|slot| {
                                        let index = order[slot];
                                        artist_card(
                                            &library,
                                            index,
                                            track_counts[index],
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
                    },
                )
                .track_scroll(self.router.read(cx).scroll.bind(&self.grid_scroll))
                .size_full()
                .px(px(CARD_BLEED))
                .pb(px(PAGE_BOTTOM)),
            ))
            .into_any_element()
    }

    fn render_detail(
        &mut self,
        artist_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.last_artist != Some(artist_index) {
            self.last_artist = Some(artist_index);
            self.tab = ArtistTab::Overview;
            self.overview_scroll = ScrollHandle::new();
            self.table.reset(cx);
        }

        let palette = palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let Some(artist) = library.artists.get(artist_index) else {
            return page_frame(window)
                .child(back_link(
                    "artist-missing-back",
                    "Artists",
                    Route::Artists,
                    &self.router,
                    &palette,
                ))
                .child(empty_state(
                    Icon::Artist,
                    "Artist not found",
                    "This artist is no longer in your library.",
                    &palette,
                ))
                .into_any_element();
        };
        let artist_name = Arc::clone(&artist.name);
        let first_album = artist.albums.first().map(|album| album.0);
        let artist_rating = state.artist_rating(&artist_name);
        let detail = self.ensure_detail(state, artist_index);
        let all_tracks = Arc::clone(&detail.all_tracks);
        let popular_tracks = Arc::clone(&detail.popular_tracks);
        let albums_by_year = detail.albums_by_year.clone();

        let hero_art = (crate::layout::window_height(window) * 0.17)
            .clamp(92.0, HERO_ART)
            .round();
        let portrait = cover_with(
            first_album.and_then(|album| {
                album_cover(
                    &library,
                    album,
                    Quality::for_physical_edge(hero_art * window.scale_factor()),
                    window,
                    cx,
                )
            }),
            Icon::Artist,
            hero_art,
            hero_art / 2.0,
            &palette,
        );

        let duration = total_duration(&library, &all_tracks);
        let summary_text = format!(
            "{} · {} · {}",
            albums(albums_by_year.len()),
            songs(all_tracks.len()),
            long_duration(duration)
        );
        let rate_store = self.store.clone();
        let rate_name = Arc::clone(&artist_name);
        let rating_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(12.0))
            .gap_y(px(4.0))
            .child(summary_text)
            .child(rating::stars(
                ("artist-rating", artist_index),
                artist_rating,
                16.0,
                Some(Rc::new(move |value, _, cx| {
                    rate_store.update(cx, |store, cx| {
                        store.set_artist_rating(&rate_name, value, cx);
                    });
                })),
                &palette,
                window,
                cx,
            ))
            .into_any_element();

        let mix_store = self.store.clone();
        let mix_name = Arc::clone(&artist_name);
        let more_store = self.store.clone();
        let ids = track_ids(&library, &all_tracks);
        let actions = action_bar()
            .child(play_actions("artist", &all_tracks, &self.store, &palette))
            .child(
                icon_pill("artist-mix", Icon::Mix, "Artist mix", false, &palette).on_click(
                    move |_, _, cx| {
                        mix_store.update(cx, |store, cx| store.play_artist_mix(&mix_name, cx));
                    },
                ),
            )
            .child(queue_more_button(
                "artist-more",
                more_store,
                ids,
                &palette,
                cx,
            ));

        let tab_entity = cx.entity();
        let tab_items: [(SharedString, ArtistTab); 2] = [
            ("Overview".into(), ArtistTab::Overview),
            (
                format!("Songs ({})", all_tracks.len()).into(),
                ArtistTab::Songs,
            ),
        ];
        let tabs = tab_bar(
            "artist-tab",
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
            ArtistTab::Songs => {
                let source = TrackSource::tracks(Arc::clone(&all_tracks));
                self.table.render(
                    "artist-tracks",
                    window,
                    &source,
                    &self.store,
                    &self.router,
                    cx,
                )
            }
            ArtistTab::Overview => {
                let config = &self.store.read(cx).config;
                let grid = Grid::albums(
                    content_width(window, self.router.read(cx)),
                    config.album_columns,
                    crate::layout::LayoutMetrics::current(window, config),
                );
                let album_cards = album_grid_cards(
                    "artist-album",
                    &library,
                    &albums_by_year,
                    grid.card,
                    |entry| match entry.year {
                        Some(year) => format!("{year} · {}", songs(entry.tracks.len())).into(),
                        None => songs(entry.tracks.len()).into(),
                    },
                    &self.store,
                    &self.router,
                    window,
                    cx,
                );

                let popular_rows = Rows::new(
                    "artist-popular",
                    Arc::clone(&popular_tracks),
                    Style::Full,
                    &self.store,
                    &self.router,
                    cx,
                );
                let popular_elements = popular_rows.render(0..popular_rows.len(), window, cx);
                let has_more_songs = all_tracks.len() > popular_tracks.len();
                let see_all_entity = cx.entity();
                let accent = palette.accent;

                scroll_area(
                    "artist-overview-scroll",
                    self.router.read(cx).scroll.bind(&self.overview_scroll),
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(28.0))
                        .children((!album_cards.is_empty()).then(|| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(14.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap(px(10.0))
                                        .child(h2("Albums"))
                                        .child(
                                            div()
                                                .text_size(crate::layout::font(TEXT_SMALL))
                                                .text_color(palette.fg2)
                                                .child(albums_by_year.len().to_string()),
                                        ),
                                )
                                .child(grid_all(album_cards))
                        }))
                        .children((!popular_elements.is_empty()).then(|| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(10.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(h2("Popular songs"))
                                        .children(has_more_songs.then(|| {
                                            div()
                                                .id("artist-see-all-songs")
                                                .text_size(crate::layout::font(TEXT_SMALL))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(accent)
                                                .cursor_pointer()
                                                .hover(|style| style.underline())
                                                .on_click(move |_, _, cx| {
                                                    see_all_entity.update(cx, |view, cx| {
                                                        view.tab = ArtistTab::Songs;
                                                        cx.notify();
                                                    });
                                                })
                                                .child(format!(
                                                    "See all {} songs",
                                                    all_tracks.len()
                                                ))
                                        })),
                                )
                                .child(div().flex().flex_col().children(popular_elements))
                        })),
                )
                .into_any_element()
            }
        };

        page_frame(window)
            .child(back_link(
                "artist-back",
                "Artists",
                Route::Artists,
                &self.router,
                &palette,
            ))
            .child(compact_hero(
                portrait,
                Hero {
                    kicker: "Artist",
                    title: SharedString::from(artist_name),
                },
                vec![rating_row],
                actions,
                &palette,
            ))
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

impl Render for ArtistsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.router.read(cx).route {
            Route::Artist(index) => self.render_detail(index, window, cx),
            _ => self.render_directory(window, cx),
        }
    }
}

/// Circular card for one artist in the directory grid.
#[expect(
    clippy::too_many_arguments,
    reason = "an artist card needs its library data, handlers and frame"
)]
fn artist_card(
    library: &Library,
    index: usize,
    track_count: usize,
    width: f32,
    store: &Entity<Store>,
    router: &Entity<Router>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let artist = &library.artists[index];
    let art_edge = (width - 2.0 * CARD_BLEED).max(40.0);
    let artwork = artist.albums.first().map_or(Artwork::Missing, |album| {
        album_artwork(
            library,
            album.0,
            Quality::for_physical_edge(art_edge * window.scale_factor()),
            window,
            cx,
        )
    });
    let tracks: Arc<[usize]> = artist
        .albums
        .iter()
        .filter_map(|album| library.albums.get(album.0))
        .flat_map(|album| album.tracks.iter().copied())
        .collect();
    let play_tracks = Arc::clone(&tracks);
    let menu_tracks = Arc::clone(&tracks);
    let open = router.clone();
    let play = store.clone();
    let menu_store = store.clone();
    let menu_router = router.clone();
    let name = Arc::clone(&artist.name);
    let subtitle = format!("{} · {}", albums(artist.albums.len()), songs(track_count));

    let on_play: Option<Box<CardHandler>> = if play_tracks.is_empty() {
        None
    } else {
        Some(Box::new(move |_, _, cx| {
            play.update(cx, |store, cx| store.play(&play_tracks, 0, cx));
        }))
    };

    card(
        Card {
            id: ("artist-card", index).into(),
            artwork,
            placeholder: Icon::Artist,
            title: SharedString::from(Arc::clone(&artist.name)),
            subtitle: subtitle.into(),
            width,
            round: true,
            selected: false,
            on_open: Box::new(move |_, _, cx| {
                open.update(cx, |router, cx| router.go(Route::Artist(index), cx));
            }),
            on_play,
        },
        palette,
    )
    .context_menu(move |popup, _, cx| {
        let library = Arc::clone(&menu_store.read(cx).library);
        artist_menu(
            popup,
            &menu_store,
            &menu_router,
            &library,
            index,
            &name,
            &menu_tracks,
        )
    })
    .into_any_element()
}

/// Right-click menu for an artist card.
fn artist_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    library: &Library,
    index: usize,
    name: &Arc<str>,
    tracks: &Arc<[usize]>,
) -> PopupMenu {
    let play = store.clone();
    let shuffle = store.clone();
    let mix = store.clone();
    let open = router.clone();
    let play_tracks = Arc::clone(tracks);
    let shuffle_tracks = Arc::clone(tracks);
    let mix_name = Arc::clone(name);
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
            .item(
                PopupMenuItem::new("Artist mix")
                    .icon(Icon::Mix.menu_icon())
                    .on_click(move |_, _, cx| {
                        mix.update(cx, |store, cx| store.play_artist_mix(&mix_name, cx));
                    }),
            )
            .separator(),
        store,
        track_ids(library, tracks),
    )
    .separator()
    .item(
        PopupMenuItem::new("Go to artist")
            .icon(Icon::Artist.menu_icon())
            .on_click(move |_, _, cx| {
                open.update(cx, |router, cx| router.go(Route::Artist(index), cx));
            }),
    )
}

/// Every track belonging to `artist`: album tracks first, then featured appearances.
fn collect_artist_tracks(library: &Library, artist: usize) -> Vec<usize> {
    let Some(entry) = library.artists.get(artist) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for album in &entry.albums {
        if let Some(album) = library.albums.get(album.0) {
            for &track in &album.tracks {
                if seen.insert(track) {
                    out.push(track);
                }
            }
        }
    }
    let name_lower = entry.name.to_lowercase();
    for (index, track) in library.tracks.iter().enumerate() {
        let matches = track.artist.to_lowercase() == name_lower
            || track
                .artists
                .iter()
                .any(|credited| credited.to_lowercase() == name_lower);
        if matches && seen.insert(index) {
            out.push(index);
        }
    }
    out
}

/// Ranks `tracks` by play count, favorite flag, and rating, returning up to `limit` tracks.
fn rank_popular_tracks(library: &Library, tracks: &[usize], limit: usize) -> Vec<usize> {
    let mut ranked: Vec<(usize, usize)> = tracks.iter().copied().enumerate().collect();
    ranked.sort_by_key(|&(order, index)| {
        let track = &library.tracks[index];
        (
            Reverse(track.play_count),
            Reverse(track.favorite),
            Reverse(track.rating.unwrap_or(0)),
            order,
        )
    });
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, index)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use overture_library::{Track, TrackId};

    use super::*;

    fn sample_track(
        id: i64,
        artist: &str,
        plays: u32,
        favorite: bool,
        rating: Option<u8>,
    ) -> Track {
        Track {
            id: TrackId(id),
            title: format!("Track {id}").into(),
            artist: artist.into(),
            album: "Album".into(),
            album_artist: artist.into(),
            track_no: Some(id as u32),
            duration: Duration::from_secs(180),
            play_count: plays,
            favorite,
            rating,
            ..Track::default()
        }
    }

    #[test]
    fn popular_tracks_rank_by_plays_favorite_and_rating() {
        let library = Library::new(vec![
            sample_track(1, "A", 1, false, Some(6)),
            sample_track(2, "A", 10, false, None),
            sample_track(3, "A", 10, true, None),
            sample_track(4, "A", 1, false, Some(10)),
        ]);
        let all: Vec<usize> = (0..library.tracks.len()).collect();
        let ranked_ids: Vec<i64> = rank_popular_tracks(&library, &all, 3)
            .into_iter()
            .map(|index| library.tracks[index].id.0)
            .collect();
        assert_eq!(ranked_ids, vec![3, 2, 4]);
    }

    #[test]
    fn collect_artist_tracks_includes_featured_tracks_without_duplicates() {
        let mut feat = sample_track(2, "Other", 0, false, None);
        feat.artists = vec!["Other".into(), "A".into()].into();
        let library = Library::new(vec![sample_track(1, "A", 0, false, None), feat]);
        let artist_index = library
            .artists
            .iter()
            .position(|artist| artist.name.as_ref() == "A")
            .expect("artist A exists");
        let ids: Vec<i64> = collect_artist_tracks(&library, artist_index)
            .into_iter()
            .map(|index| library.tracks[index].id.0)
            .collect();
        assert_eq!(ids, vec![1, 2]);
    }
}
