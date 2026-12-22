//! Composers directory and composer detail pages.

// Rust guideline compliant 2026-10-09

use std::{collections::HashMap, sync::Arc, time::Duration};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, UniformListScrollHandle, Window,
    component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    div, px, uniform_list,
};
use overture_library::{
    Library, TrackId,
    browse::{self, Role},
};

use crate::{
    assets::{Icon, icon},
    components::{
        artwork::cover_with,
        controls::WEIGHT_HEADING,
        tracklist::{TABULAR_NUMBERS, long_duration, songs},
    },
    covers::{Quality, track_cover},
    layout::content_width,
    nav::{Name, Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{ICON_SMALL, PAGE_BOTTOM, RADIUS_ROW, RADIUS_THUMB, TEXT, TEXT_SMALL},
    views::{
        page::{
            Grid, Hero, ROW_BLEED, album_grid_cards, albums, albums_of_tracks, back_link,
            compact_hero, count_label, direction_button, empty_state, grid_all, header,
            hero_mosaic, list_scroll_area_bleed, page_frame, play_actions, scroll_area,
            sort_dropdown, tab_bar, total_duration,
        },
        track_table::{TrackSource, TrackTable},
    },
};

/// Height of one composer row in the directory list.
const COMPOSER_ROW_HEIGHT: f32 = 64.0;
/// Size of the cover thumbnail on each composer row.
const COMPOSER_THUMB: f32 = 44.0;

/// How the composers list can be ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerSort {
    Name,
    Songs,
    Albums,
    Duration,
}

const SORT_OPTIONS: [(&str, ComposerSort); 4] = [
    ("Name", ComposerSort::Name),
    ("Songs", ComposerSort::Songs),
    ("Albums", ComposerSort::Albums),
    ("Duration", ComposerSort::Duration),
];

/// Active tab on a composer detail page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposerTab {
    Songs,
    Albums,
}

/// Precomputed summary of one composer.
#[derive(Debug, Clone)]
struct ComposerEntry {
    name: Arc<str>,
    track_count: usize,
    album_count: usize,
    duration: Duration,
    sample_track: Option<usize>,
}

/// Cached sorted composer list.
struct DirectoryCache {
    revision: u64,
    sort: ComposerSort,
    descending: bool,
    entries: Arc<[ComposerEntry]>,
}

/// Cached detail data for one composer.
struct DetailCache {
    revision: u64,
    name: Name,
    tracks: Arc<[usize]>,
    albums: Vec<usize>,
}

/// The Composers directory (`Route::Composers`) and Composer detail (`Route::Composer`).
pub struct ComposersView {
    store: Entity<Store>,
    router: Entity<Router>,
    sort: ComposerSort,
    descending: bool,
    list_scroll: UniformListScrollHandle,
    albums_scroll: ScrollHandle,
    table: TrackTable,
    tab: ComposerTab,
    last_composer: Option<Name>,
    directory: Option<DirectoryCache>,
    detail: Option<DetailCache>,
}

impl std::fmt::Debug for ComposersView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComposersView").finish_non_exhaustive()
    }
}

impl ComposersView {
    /// Creates the composers view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            sort: ComposerSort::Name,
            descending: false,
            list_scroll: UniformListScrollHandle::new(),
            albums_scroll: ScrollHandle::new(),
            table: TrackTable::new(cx),
            tab: ComposerTab::Songs,
            last_composer: None,
            directory: None,
            detail: None,
        }
    }

    fn ensure_directory(&mut self, store: &Store) -> Arc<[ComposerEntry]> {
        let fresh = self.directory.as_ref().is_some_and(|cache| {
            cache.revision == store.revision
                && cache.sort == self.sort
                && cache.descending == self.descending
        });
        if !fresh {
            let mut entries = build_composer_entries(&store.library);
            entries.sort_by(|left, right| {
                let name = left.name.to_lowercase().cmp(&right.name.to_lowercase());
                let primary = match self.sort {
                    ComposerSort::Name => name,
                    ComposerSort::Songs => left.track_count.cmp(&right.track_count),
                    ComposerSort::Albums => left.album_count.cmp(&right.album_count),
                    ComposerSort::Duration => left.duration.cmp(&right.duration),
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
                .expect("composer directory just populated")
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
            let tracks: Arc<[usize]> =
                browse::tracks_by(&store.library, Role::Composer, label).into();
            let albums = albums_of_tracks(&store.library, &tracks);
            self.detail = Some(DetailCache {
                revision: store.revision,
                name: id,
                tracks,
                albums,
            });
        }
        let cache = self
            .detail
            .as_ref()
            .expect("composer detail just populated");
        (Arc::clone(&cache.tracks), cache.albums.clone())
    }

    fn render_directory(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let entries = self.ensure_directory(state);
        let palette = palette(cx);

        if entries.is_empty() {
            return page_frame(window)
                .child(header(
                    "Composers",
                    Some("0 composers".into()),
                    div(),
                    &palette,
                ))
                .child(empty_state(
                    Icon::Composer,
                    "No composers yet",
                    "Composers appear once your music files include composer tags.",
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
                "composers-sort",
                self.sort,
                &SORT_OPTIONS,
                move |sort, cx| {
                    sort_entity.update(cx, |view, cx| {
                        view.sort = sort;
                        view.descending = !matches!(sort, ComposerSort::Name);
                        cx.notify();
                    });
                },
                &palette,
                cx,
            ))
            .child(
                direction_button("composers-sort-dir", self.descending, &palette).on_click(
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
                "Composers",
                Some(count_label(count, "composer", "composers").into()),
                controls,
                &palette,
            ))
            .child(list_scroll_area_bleed(
                ROW_BLEED,
                uniform_list("composers-list", count, move |range, window, cx| {
                    let palette = crate::theme::palette(cx);
                    range
                        .map(|index| {
                            composer_row(
                                &library,
                                index,
                                &entries[index],
                                &store,
                                &router,
                                &palette,
                                window,
                                cx,
                            )
                        })
                        .collect()
                })
                .track_scroll(self.router.read(cx).scroll.bind(&self.list_scroll))
                .size_full()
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
        if self.last_composer != Some(id) {
            self.last_composer = Some(id);
            self.tab = ComposerTab::Songs;
            self.albums_scroll = ScrollHandle::new();
            self.table.reset(cx);
        }

        let palette = palette(cx);
        let composer_name = self.router.read(cx).name(id);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let (tracks, composer_albums) = self.ensure_detail(state, id, &composer_name);

        if tracks.is_empty() {
            return page_frame(window)
                .child(back_link(
                    "composer-missing-back",
                    "Composers",
                    Route::Composers,
                    &self.router,
                    &palette,
                ))
                .child(empty_state(
                    Icon::Composer,
                    "No songs by this composer",
                    "Songs crediting this composer will appear here.",
                    &palette,
                ))
                .into_any_element();
        }

        let art = hero_mosaic(
            &library,
            tracks.iter().copied(),
            Icon::Composer,
            &palette,
            window,
            cx,
        );
        let duration = total_duration(&library, &tracks);
        let summary = format!(
            "{} · {} · {}",
            albums(composer_albums.len()),
            songs(tracks.len()),
            long_duration(duration),
        );

        let tab_entity = cx.entity();
        let tab_items: [(SharedString, ComposerTab); 2] = [
            (
                format!("Songs ({})", tracks.len()).into(),
                ComposerTab::Songs,
            ),
            (
                format!("Albums ({})", composer_albums.len()).into(),
                ComposerTab::Albums,
            ),
        ];
        let tabs = tab_bar(
            "composer-tab",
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
            ComposerTab::Songs => {
                let source = TrackSource::tracks(Arc::clone(&tracks));
                self.table.render(
                    "composer-tracks",
                    window,
                    &source,
                    &self.store,
                    &self.router,
                    cx,
                )
            }
            ComposerTab::Albums => {
                let config = &self.store.read(cx).config;
                let grid = Grid::albums(
                    content_width(window, self.router.read(cx)),
                    config.album_columns,
                    crate::layout::LayoutMetrics::current(window, config),
                );
                let cards = album_grid_cards(
                    "composer-album",
                    &library,
                    &composer_albums,
                    grid.card,
                    |entry| SharedString::from(Arc::clone(&entry.artist)),
                    &self.store,
                    &self.router,
                    window,
                    cx,
                );
                scroll_area(
                    "composer-albums-scroll",
                    self.router.read(cx).scroll.bind(&self.albums_scroll),
                    grid_all(cards),
                )
                .into_any_element()
            }
        };

        page_frame(window)
            .child(back_link(
                "composer-back",
                "Composers",
                Route::Composers,
                &self.router,
                &palette,
            ))
            .child(compact_hero(
                art,
                Hero {
                    kicker: "Composer",
                    title: SharedString::from(composer_name),
                },
                vec![div().child(summary).into_any_element()],
                play_actions("composer", &tracks, &self.store, &palette),
                &palette,
            ))
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

impl Render for ComposersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.router.read(cx).route {
            Route::Composer(name) => self.render_detail(name, window, cx),
            _ => self.render_directory(window, cx),
        }
    }
}

/// Builds every composer with track count, album count, total duration and a sample track.
fn build_composer_entries(library: &Library) -> Vec<ComposerEntry> {
    let mut extras: HashMap<String, (Duration, Option<usize>)> = HashMap::new();
    for (index, track) in library.tracks.iter().enumerate() {
        let names: Vec<&Arc<str>> = if track.composers.is_empty() {
            if track.composer.trim().is_empty() {
                Vec::new()
            } else {
                vec![&track.composer]
            }
        } else {
            track.composers.iter().collect()
        };
        for name in names {
            let key = name.trim().to_lowercase();
            let entry = extras.entry(key).or_insert((Duration::ZERO, None));
            entry.0 += track.duration;
            if entry.1.is_none() {
                entry.1 = Some(index);
            }
        }
    }
    browse::composers(library)
        .into_iter()
        .map(|composer| {
            let key = composer.name.trim().to_lowercase();
            let (duration, sample_track) = extras.remove(&key).unwrap_or((Duration::ZERO, None));
            ComposerEntry {
                name: composer.name,
                track_count: composer.track_count,
                album_count: composer.album_count,
                duration,
                sample_track,
            }
        })
        .collect()
}

/// One scannable row in the Composers list.
#[expect(
    clippy::too_many_arguments,
    reason = "a composer row needs its library, entry, handlers and frame"
)]
fn composer_row(
    library: &Arc<Library>,
    index: usize,
    entry: &ComposerEntry,
    store: &Entity<Store>,
    router: &Entity<Router>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let thumb = cover_with(
        entry.sample_track.and_then(|track| {
            track_cover(
                library,
                track,
                Quality::fit(COMPOSER_THUMB, window),
                window,
                cx,
            )
        }),
        Icon::Composer,
        COMPOSER_THUMB,
        RADIUS_THUMB,
        palette,
    );
    let hover = palette.bg3;
    let accent_hover = palette.accent.alpha(0.85);
    let group: SharedString = format!("composer-row-{index}").into();
    let open = router.clone();
    let open_name = Arc::clone(&entry.name);
    let play = store.clone();
    let play_name = Arc::clone(&entry.name);
    let menu_store = store.clone();
    let menu_router = router.clone();
    let menu_name = Arc::clone(&entry.name);

    div()
        .w_full()
        .h(px(COMPOSER_ROW_HEIGHT))
        .flex()
        .items_center()
        .child(
            div()
                .id(("composer-row", index))
                .group(group.clone())
                .w_full()
                .h(px(COMPOSER_ROW_HEIGHT - 4.0))
                .px(px(ROW_BLEED))
                .rounded(px(RADIUS_ROW))
                .flex()
                .items_center()
                .gap(px(14.0))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| {
                        router.go_named(Route::Composer, &open_name, cx);
                    });
                })
                .context_menu(move |popup, _, _| {
                    composer_menu(popup, &menu_store, &menu_router, &menu_name)
                })
                .child(thumb)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(crate::layout::font(TEXT))
                                .font_weight(WEIGHT_HEADING)
                                .text_color(palette.fg)
                                .truncate()
                                .child(SharedString::from(Arc::clone(&entry.name))),
                        )
                        .child(
                            div()
                                .text_size(crate::layout::font(TEXT_SMALL))
                                .text_color(palette.fg2)
                                .truncate()
                                .child(format!(
                                    "{} · {}",
                                    albums(entry.album_count),
                                    songs(entry.track_count)
                                )),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .font_features(TABULAR_NUMBERS.clone())
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.fg2)
                        .child(long_duration(entry.duration)),
                )
                .child(
                    div()
                        .id(("composer-play", index))
                        .size(px(32.0))
                        .flex_none()
                        .rounded_full()
                        .bg(crate::theme::play_fill(cx))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.0)
                        .group_hover(group, |style| style.opacity(1.0))
                        .hover(move |style| style.bg(accent_hover))
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            play.update(cx, |store, cx| {
                                let tracks =
                                    browse::tracks_by(&store.library, Role::Composer, &play_name);
                                store.play(&tracks, 0, cx);
                            });
                        })
                        .child(icon(Icon::Play, ICON_SMALL, crate::theme::color(0xffffff))),
                )
                .child(icon(Icon::CaretRight, 14.0, palette.fg3)),
        )
        .into_any_element()
}

/// Right-click menu for a composer row.
fn composer_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    name: &Arc<str>,
) -> PopupMenu {
    let play = store.clone();
    let shuffle = store.clone();
    let next = store.clone();
    let queue = store.clone();
    let open = router.clone();
    let play_name = Arc::clone(name);
    let shuffle_name = Arc::clone(name);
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
                        let tracks = browse::tracks_by(&store.library, Role::Composer, &play_name);
                        store.play(&tracks, 0, cx);
                    });
                }),
        )
        .item(
            PopupMenuItem::new("Shuffle")
                .icon(Icon::Shuffle.menu_icon())
                .on_click(move |_, _, cx| {
                    shuffle.update(cx, |store, cx| {
                        let tracks =
                            browse::tracks_by(&store.library, Role::Composer, &shuffle_name);
                        store.shuffle_play(&tracks, cx);
                    });
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Play next")
                .icon(Icon::Next.menu_icon())
                .on_click(move |_, _, cx| {
                    next.update(cx, |store, cx| {
                        let ids: Vec<TrackId> =
                            browse::tracks_by(&store.library, Role::Composer, &next_name)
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
                            browse::tracks_by(&store.library, Role::Composer, &queue_name)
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
            PopupMenuItem::new("Open composer")
                .icon(Icon::Composer.menu_icon())
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| {
                        router.go_named(Route::Composer, &open_name, cx);
                    });
                }),
        )
}

#[cfg(test)]
mod tests {
    use overture_library::Track;

    use super::*;

    #[test]
    fn build_composer_entries_accumulates_duration_and_counts() {
        let first = Track {
            id: TrackId(1),
            artist: "Artist".into(),
            album_artist: "Artist".into(),
            album: "Album 1".into(),
            composer: "Joe Hisaishi".into(),
            duration: Duration::from_secs(200),
            ..Track::default()
        };
        let second = Track {
            id: TrackId(2),
            artist: "Artist".into(),
            album_artist: "Artist".into(),
            album: "Album 2".into(),
            composer: "joe hisaishi".into(),
            duration: Duration::from_secs(100),
            ..Track::default()
        };
        let library = Library::new(vec![first, second]);
        let entries = build_composer_entries(&library);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].track_count, 2);
        assert_eq!(entries[0].album_count, 2);
        assert_eq!(entries[0].duration, Duration::from_secs(300));
        assert!(entries[0].sample_track.is_some());
    }
}
