//! Years overview (`Route::Years`) and decade/year detail (`Route::Decade`).

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};
use overture_library::{
    Library,
    browse::{self, Decade},
};

use crate::{
    assets::{Icon, icon},
    components::{
        controls::{WEIGHT_HEADING, action},
        tracklist::{TABULAR_NUMBERS, long_duration, songs},
    },
    layout::content_width,
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{ICON_SMALL, RADIUS_CARD, RADIUS_COVER, TEXT, TEXT_CAPTION, TEXT_H2, TEXT_SMALL},
    views::{
        mixes::mosaic,
        page::{
            Grid, Hero, album_grid_cards, albums, albums_of_tracks, back_link, compact_hero,
            count_label, empty_state, grid_all, header, hero_mosaic, page_frame, play_actions,
            scroll_area, segmented_pills, tab_bar, total_duration,
        },
        track_table::{TrackSource, TrackTable},
    },
};

/// Size of the mosaic cover inside each decade card.
const DECADE_CARD_ART: f32 = 88.0;

/// Active tab on a decade detail page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecadeTab {
    Albums,
    Songs,
}

/// Precomputed summary of one decade for the Years overview.
#[derive(Debug, Clone)]
struct DecadeEntry {
    decade: Decade,
    years: Vec<(u16, usize)>,
    preview_tracks: Arc<[usize]>,
}

/// Cached decade summaries per library revision.
struct OverviewCache {
    revision: u64,
    decades: Vec<DecadeEntry>,
    min_year: Option<u16>,
    max_year: Option<u16>,
    year_count: usize,
}

/// Cached tracks and albums for one decade or single year.
struct DetailCache {
    revision: u64,
    decade: u16,
    year: Option<u16>,
    tracks: Arc<[usize]>,
    albums: Vec<usize>,
    available_years: Vec<(u16, usize)>,
}

/// The Years overview (`Route::Years`) and Decade detail (`Route::Decade`).
pub struct YearsView {
    store: Entity<Store>,
    router: Entity<Router>,
    newest_first: bool,
    overview_scroll: ScrollHandle,
    albums_scroll: ScrollHandle,
    table: TrackTable,
    tab: DecadeTab,
    last_decade: Option<u16>,
    selected_year: Option<u16>,
    overview: Option<OverviewCache>,
    detail: Option<DetailCache>,
}

impl std::fmt::Debug for YearsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YearsView").finish_non_exhaustive()
    }
}

impl YearsView {
    /// Creates the years view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            newest_first: true,
            overview_scroll: ScrollHandle::new(),
            albums_scroll: ScrollHandle::new(),
            table: TrackTable::new(cx),
            tab: DecadeTab::Albums,
            last_decade: None,
            selected_year: None,
            overview: None,
            detail: None,
        }
    }

    fn ensure_overview(&mut self, store: &Store) -> &OverviewCache {
        let fresh = self
            .overview
            .as_ref()
            .is_some_and(|cache| cache.revision == store.revision);
        if !fresh {
            let years = browse::years(&store.library);
            let min_year = years.first().map(|&(year, _)| year);
            let max_year = years.last().map(|&(year, _)| year);
            let year_count = years.len();
            let decades = build_decade_entries(&store.library, &years);
            self.overview = Some(OverviewCache {
                revision: store.revision,
                decades,
                min_year,
                max_year,
                year_count,
            });
        }
        self.overview.as_ref().expect("overview just populated")
    }

    fn ensure_detail(&mut self, store: &Store, decade: u16, year: Option<u16>) -> &DetailCache {
        let fresh = self.detail.as_ref().is_some_and(|cache| {
            cache.revision == store.revision && cache.decade == decade && cache.year == year
        });
        if !fresh {
            let (from, to) = match year {
                Some(year) => (year, year),
                None => (decade, decade.saturating_add(9)),
            };
            let tracks: Arc<[usize]> = browse::tracks_in_years(&store.library, from, to).into();
            let albums = albums_of_tracks(&store.library, &tracks);
            let available_years: Vec<(u16, usize)> = browse::years(&store.library)
                .into_iter()
                .filter(|&(y, _)| y >= decade && y <= decade.saturating_add(9))
                .collect();
            self.detail = Some(DetailCache {
                revision: store.revision,
                decade,
                year,
                tracks,
                albums,
                available_years,
            });
        }
        self.detail.as_ref().expect("decade detail just populated")
    }

    fn render_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let cache = self.ensure_overview(state);
        let min_year = cache.min_year;
        let max_year = cache.max_year;
        let year_count = cache.year_count;
        let mut entries = cache.decades.clone();
        if self.newest_first {
            entries.reverse();
        }

        if entries.is_empty() {
            return page_frame(window)
                .child(header("Years", Some("0 years".into()), div(), &palette))
                .child(empty_state(
                    Icon::Calendar,
                    "No release years yet",
                    "Years appear once your music files include release year tags.",
                    &palette,
                ))
                .into_any_element();
        }

        let span = match (min_year, max_year) {
            (Some(min), Some(max)) if min == max => format!("{min}"),
            (Some(min), Some(max)) => format!("{min}–{max}"),
            _ => String::new(),
        };
        let subtitle = if span.is_empty() {
            format!(
                "{} · {}",
                count_label(entries.len(), "decade", "decades"),
                count_label(year_count, "year", "years"),
            )
        } else {
            format!(
                "{} · {} · {span}",
                count_label(entries.len(), "decade", "decades"),
                count_label(year_count, "year", "years"),
            )
        };

        let order_entity = cx.entity();
        let order_items: [(SharedString, bool); 2] =
            [("Newest".into(), true), ("Oldest".into(), false)];
        let order_toggle = segmented_pills(
            "years-order",
            &order_items,
            self.newest_first,
            move |newest_first, cx| {
                order_entity.update(cx, |view, cx| {
                    view.newest_first = newest_first;
                    cx.notify();
                });
            },
            &palette,
        );

        let this = cx.entity();
        let cards: Vec<AnyElement> = entries
            .iter()
            .map(|entry| {
                decade_card(
                    &library,
                    entry,
                    self.newest_first,
                    &self.store,
                    &self.router,
                    &this,
                    &palette,
                    window,
                    cx,
                )
            })
            .collect();

        page_frame(window)
            .child(header(
                "Years",
                Some(subtitle.into()),
                order_toggle,
                &palette,
            ))
            .child(scroll_area(
                "years-scroll",
                self.router.read(cx).scroll.bind(&self.overview_scroll),
                div().flex().flex_col().gap(px(14.0)).children(cards),
            ))
            .into_any_element()
    }

    fn render_detail(
        &mut self,
        decade: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.last_decade != Some(decade) {
            self.last_decade = Some(decade);
            if self
                .selected_year
                .is_some_and(|year| year < decade || year > decade.saturating_add(9))
            {
                self.selected_year = None;
            }
            self.tab = DecadeTab::Albums;
            self.albums_scroll = ScrollHandle::new();
            self.table.reset(cx);
        }

        let palette = palette(cx);
        let selected_year = self.selected_year;
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let detail = self.ensure_detail(state, decade, selected_year);
        let tracks = Arc::clone(&detail.tracks);
        let decade_albums = detail.albums.clone();
        let mut available_years = detail.available_years.clone();
        if self.newest_first {
            available_years.reverse();
        }

        let art = hero_mosaic(
            &library,
            tracks.iter().copied(),
            Icon::Calendar,
            &palette,
            window,
            cx,
        );
        let duration = total_duration(&library, &tracks);
        let summary = format!(
            "{} · {} · {}",
            albums(decade_albums.len()),
            songs(tracks.len()),
            long_duration(duration),
        );
        let (kicker, title) = match selected_year {
            Some(year) => ("Year", year.to_string()),
            None => ("Decade", decade_label(decade)),
        };

        let year_pills = render_year_filter_bar(
            decade,
            selected_year,
            &available_years,
            &cx.entity(),
            &palette,
        );

        let tab_entity = cx.entity();
        let tab_items: [(SharedString, DecadeTab); 2] = [
            (
                format!("Albums ({})", decade_albums.len()).into(),
                DecadeTab::Albums,
            ),
            (format!("Songs ({})", tracks.len()).into(), DecadeTab::Songs),
        ];
        let tabs = tab_bar(
            "decade-tab",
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

        let body = if tracks.is_empty() {
            empty_state(
                Icon::Calendar,
                "No songs for this period",
                "Try another year or return to Years.",
                &palette,
            )
        } else {
            match self.tab {
                DecadeTab::Songs => {
                    let source = TrackSource::tracks(Arc::clone(&tracks));
                    self.table.render(
                        "decade-tracks",
                        window,
                        &source,
                        &self.store,
                        &self.router,
                        cx,
                    )
                }
                DecadeTab::Albums => {
                    let config = &self.store.read(cx).config;
                    let grid = Grid::albums(
                        content_width(window, self.router.read(cx)),
                        config.album_columns,
                        crate::layout::LayoutMetrics::current(window, config),
                    );
                    let cards = album_grid_cards(
                        "decade-album",
                        &library,
                        &decade_albums,
                        grid.card,
                        |entry| match entry.year {
                            Some(year) => format!("{} · {year}", entry.artist).into(),
                            None => entry.artist.to_string().into(),
                        },
                        &self.store,
                        &self.router,
                        window,
                        cx,
                    );
                    scroll_area(
                        "decade-albums-scroll",
                        self.router.read(cx).scroll.bind(&self.albums_scroll),
                        grid_all(cards),
                    )
                    .into_any_element()
                }
            }
        };

        page_frame(window)
            .child(back_link(
                "decade-back",
                "Years",
                Route::Years,
                &self.router,
                &palette,
            ))
            .child(compact_hero(
                art,
                Hero {
                    kicker,
                    title: title.into(),
                },
                vec![div().child(summary).into_any_element()],
                play_actions("decade", &tracks, &self.store, &palette),
                &palette,
            ))
            .child(year_pills)
            .child(tabs)
            .child(body)
            .into_any_element()
    }
}

impl Render for YearsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.router.read(cx).route {
            Route::Decade(start) => self.render_detail(start, window, cx),
            _ => self.render_overview(window, cx),
        }
    }
}

/// Formats a decade start year as `"1990s"`.
#[must_use]
fn decade_label(start: u16) -> String {
    format!("{start}s")
}

/// Groups library years into decades with 4-album preview tracks for mosaics.
fn build_decade_entries(library: &Library, years: &[(u16, usize)]) -> Vec<DecadeEntry> {
    let mut previews: HashMap<u16, (Vec<usize>, HashSet<usize>)> = HashMap::new();
    for (index, track) in library.tracks.iter().enumerate() {
        let Some(year) = track.year else {
            continue;
        };
        let decade = year - year % 10;
        let album = library.album_of.get(index).map(|album| album.0);
        let (tracks, seen_albums) = previews.entry(decade).or_default();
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
    let grouped = group_years_by_decade(years);
    browse::decades(library)
        .into_iter()
        .map(|decade| {
            let preview_tracks: Arc<[usize]> = previews
                .remove(&decade.start)
                .map(|(tracks, _)| tracks)
                .unwrap_or_default()
                .into();
            let decade_years = grouped.get(&decade.start).cloned().unwrap_or_default();
            DecadeEntry {
                decade,
                years: decade_years,
                preview_tracks,
            }
        })
        .collect()
}

/// Groups `(year, track_count)` pairs by their decade start year.
fn group_years_by_decade(years: &[(u16, usize)]) -> HashMap<u16, Vec<(u16, usize)>> {
    let mut grouped: HashMap<u16, Vec<(u16, usize)>> = HashMap::new();
    for &(year, count) in years {
        grouped
            .entry(year - year % 10)
            .or_default()
            .push((year, count));
    }
    grouped
}

/// One decade card on the Years overview page.
#[expect(
    clippy::too_many_arguments,
    reason = "a decade card needs its library, entry, handlers and frame"
)]
fn decade_card(
    library: &Arc<Library>,
    entry: &DecadeEntry,
    newest_first: bool,
    store: &Entity<Store>,
    router: &Entity<Router>,
    view: &Entity<YearsView>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut gpui::App,
) -> AnyElement {
    let start = entry.decade.start;
    let end = start.saturating_add(9);
    let art = mosaic(
        library,
        entry.preview_tracks.iter().copied(),
        Icon::Calendar,
        DECADE_CARD_ART,
        RADIUS_COVER,
        palette,
        window,
        cx,
    );
    let open_router = router.clone();
    let open_view = view.clone();
    let play_store = store.clone();
    let shuffle_store = store.clone();
    let hover = palette.bg3;
    let accent_hover = palette.accent.alpha(0.85);
    let pill_hover = palette.bg4;

    let mut years = entry.years.clone();
    if newest_first {
        years.reverse();
    }

    let year_pills: Vec<AnyElement> = years
        .into_iter()
        .map(|(year, count)| {
            let pill_router = router.clone();
            let pill_view = view.clone();
            div()
                .id(("year-pill", usize::from(year)))
                .h(px(30.0))
                .px(px(12.0))
                .rounded_full()
                .bg(palette.bg3)
                .border_1()
                .border_color(palette.line)
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .hover(move |style| style.bg(pill_hover))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    pill_view.update(cx, |view, cx| {
                        view.selected_year = Some(year);
                        cx.notify();
                    });
                    pill_router.update(cx, |router, cx| router.go(Route::Decade(start), cx));
                })
                .child(
                    div()
                        .font_features(TABULAR_NUMBERS.clone())
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.fg)
                        .child(year.to_string()),
                )
                .child(
                    div()
                        .font_features(TABULAR_NUMBERS.clone())
                        .text_size(crate::layout::font(TEXT_CAPTION))
                        .text_color(palette.fg2)
                        .child(count.to_string()),
                )
                .into_any_element()
        })
        .collect();

    div()
        .id(("decade-card", usize::from(start)))
        .p(px(18.0))
        .rounded(px(RADIUS_CARD + 4.0))
        .bg(palette.bg2)
        .border_1()
        .border_color(palette.line)
        .flex()
        .flex_col()
        .gap(px(14.0))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .on_click(move |_, _, cx| {
            open_view.update(cx, |view, cx| {
                view.selected_year = None;
                cx.notify();
            });
            open_router.update(cx, |router, cx| router.go(Route::Decade(start), cx));
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(18.0))
                .child(art)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(
                            div()
                                .text_size(crate::layout::font(TEXT_H2))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.fg)
                                .child(decade_label(start)),
                        )
                        .child(
                            div()
                                .text_size(crate::layout::font(TEXT_SMALL))
                                .text_color(palette.fg2)
                                .child(format!(
                                    "{} · {}",
                                    albums(entry.decade.album_count),
                                    songs(entry.decade.track_count),
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(("decade-play", usize::from(start)))
                                .h(px(36.0))
                                .px(px(16.0))
                                .rounded_full()
                                .bg(crate::theme::play_fill(cx))
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .cursor_pointer()
                                .hover(move |style| style.bg(accent_hover))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    play_store.update(cx, |store, cx| {
                                        let tracks =
                                            browse::tracks_in_years(&store.library, start, end);
                                        store.play(&tracks, 0, cx);
                                    });
                                })
                                .child(icon(Icon::Play, ICON_SMALL, crate::theme::color(0xffffff)))
                                .child(
                                    div()
                                        .text_size(crate::layout::font(TEXT))
                                        .font_weight(WEIGHT_HEADING)
                                        .text_color(crate::theme::color(0xffffff))
                                        .child("Play"),
                                ),
                        )
                        .child(
                            action(
                                ("decade-shuffle", usize::from(start)),
                                Icon::Shuffle,
                                false,
                                palette,
                            )
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                shuffle_store.update(cx, |store, cx| {
                                    let tracks =
                                        browse::tracks_in_years(&store.library, start, end);
                                    store.shuffle_play(&tracks, cx);
                                });
                            }),
                        ),
                ),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .children(year_pills),
        )
        .into_any_element()
}

/// Interactive year filter strip on a decade detail page.
fn render_year_filter_bar(
    decade: u16,
    selected: Option<u16>,
    years: &[(u16, usize)],
    view: &Entity<YearsView>,
    palette: &Palette,
) -> gpui::Div {
    let hover = palette.bg3;
    let fg = palette.fg;
    let all_view = view.clone();
    let all_selected = selected.is_none();

    let mut all_pill = div()
        .id("decade-filter-all")
        .h(px(30.0))
        .px(px(12.0))
        .rounded_full()
        .flex()
        .items_center()
        .text_size(crate::layout::font(TEXT_SMALL))
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .on_click(move |_, _, cx| {
            all_view.update(cx, |view, cx| {
                view.selected_year = None;
                view.table.reset(cx);
                cx.notify();
            });
        })
        .child(format!("All {}", decade_label(decade)));
    if all_selected {
        all_pill = all_pill
            .bg(palette.accent.alpha(0.16))
            .border_1()
            .border_color(palette.accent.alpha(0.45))
            .text_color(palette.accent);
    } else {
        all_pill = all_pill
            .bg(palette.bg2)
            .border_1()
            .border_color(palette.line)
            .text_color(palette.fg2)
            .hover(move |style| style.bg(hover).text_color(fg));
    }

    let mut bar = div()
        .mb(px(14.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(all_pill);

    for &(year, count) in years {
        let is_selected = selected == Some(year);
        let pick_view = view.clone();
        let mut pill = div()
            .id(("decade-filter-year", usize::from(year)))
            .h(px(30.0))
            .px(px(11.0))
            .rounded_full()
            .flex()
            .items_center()
            .gap(px(5.0))
            .font_features(TABULAR_NUMBERS.clone())
            .text_size(crate::layout::font(TEXT_SMALL))
            .font_weight(if is_selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                pick_view.update(cx, |view, cx| {
                    view.selected_year = Some(year);
                    view.table.reset(cx);
                    cx.notify();
                });
            })
            .child(year.to_string())
            .child(
                div()
                    .text_size(crate::layout::font(TEXT_CAPTION))
                    .text_color(if is_selected {
                        palette.accent.alpha(0.8)
                    } else {
                        palette.fg3
                    })
                    .child(count.to_string()),
            );
        if is_selected {
            pill = pill
                .bg(palette.accent.alpha(0.16))
                .border_1()
                .border_color(palette.accent.alpha(0.45))
                .text_color(palette.accent);
        } else {
            pill = pill
                .bg(palette.bg2)
                .border_1()
                .border_color(palette.line)
                .text_color(palette.fg2)
                .hover(move |style| style.bg(hover).text_color(fg));
        }
        bar = bar.child(pill);
    }
    bar
}

#[cfg(test)]
mod tests {
    use overture_library::{Track, TrackId};

    use super::*;

    fn track_in_year(id: i64, album: &str, year: Option<u16>) -> Track {
        Track {
            id: TrackId(id),
            title: format!("Track {id}").into(),
            artist: "Artist".into(),
            album: album.into(),
            album_artist: "Artist".into(),
            year,
            ..Track::default()
        }
    }

    #[test]
    fn group_years_buckets_into_decades() {
        let grouped = group_years_by_decade(&[(1989, 4), (1990, 12), (1994, 8), (2001, 3)]);
        assert_eq!(grouped[&1980], vec![(1989, 4)]);
        assert_eq!(grouped[&1990], vec![(1990, 12), (1994, 8)]);
        assert_eq!(grouped[&2000], vec![(2001, 3)]);
        assert_eq!(decade_label(1990), "1990s");
    }

    #[test]
    fn build_decade_entries_deduplicates_album_previews_and_skips_untagged() {
        let library = Library::new(vec![
            track_in_year(1, "A1", Some(1991)),
            track_in_year(2, "A1", Some(1991)),
            track_in_year(3, "A2", Some(1994)),
            track_in_year(4, "A3", Some(2002)),
            track_in_year(5, "NoYear", None),
        ]);
        let years = browse::years(&library);
        let entries = build_decade_entries(&library, &years);
        assert_eq!(entries.len(), 2);

        let nineties = entries
            .iter()
            .find(|entry| entry.decade.start == 1990)
            .expect("1990s decade exists");
        assert_eq!(nineties.decade.track_count, 3);
        assert_eq!(nineties.years, vec![(1991, 2), (1994, 1)]);
        // Two tracks share A1, so only two distinct album covers are kept for the mosaic.
        assert_eq!(nineties.preview_tracks.len(), 2);

        let aughts = entries
            .iter()
            .find(|entry| entry.decade.start == 2000)
            .expect("2000s decade exists");
        assert_eq!(aughts.decade.track_count, 1);
        assert_eq!(aughts.years, vec![(2002, 1)]);
        assert_eq!(aughts.preview_tracks.len(), 1);
    }
}
