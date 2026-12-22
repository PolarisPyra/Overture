//! Listening statistics dashboard (`Route::Stats`).

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use gpui::{
    AnyElement, App, AsyncApp, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div, px, relative,
};
use overture_library::{
    AlbumId, Database, Library, TrackId,
    stats::{self, AlbumKey, DayCount, Period, RankBy, Ranked, Streaks},
};
use overture_system::database_file;

use crate::{
    assets::{Icon, icon},
    components::{
        artwork::cover_with,
        controls::{WEIGHT_HEADING, h2},
        song_table::date,
        tracklist::{TABULAR_NUMBERS, long_duration},
    },
    covers::{Quality, album_cover, track_cover},
    nav::{Route, Router},
    store::{Store, now},
    theme::{Palette, palette},
    tokens::{RADIUS_CARD, RADIUS_ROW, RADIUS_THUMB, TEXT, TEXT_CAPTION, TEXT_H1, TEXT_SMALL},
    views::page::{count_label, empty_state, header, page_frame, scroll_area, segmented_pills},
};

/// Seconds in one day.
const DAY_SECS: i64 = 86_400;
/// Maximum number of recent days displayed in the daily activity bar chart.
const MAX_CHART_DAYS: usize = 30;
/// Maximum height of bars in the daily activity chart.
const CHART_HEIGHT: f32 = 108.0;
/// Thumbnail edge length in ranking cards.
const RANK_THUMB: f32 = 38.0;

/// Selectable period presets for the stats header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatsPeriod {
    Week,
    Month,
    Year,
    All,
}

impl StatsPeriod {
    const fn to_period(self) -> Period {
        match self {
            Self::Week => Period::Week,
            Self::Month => Period::Month,
            Self::Year => Period::Year,
            Self::All => Period::All,
        }
    }

    const fn subtitle(self) -> &'static str {
        match self {
            Self::Week => "Last 7 days",
            Self::Month => "Last 30 days",
            Self::Year => "Last 12 months",
            Self::All => "All time",
        }
    }

    const fn chart_window_days(self) -> Option<usize> {
        match self {
            Self::Week => Some(7),
            Self::Month => Some(MAX_CHART_DAYS),
            Self::Year | Self::All => None,
        }
    }
}

/// Cached statistics snapshot computed off the UI thread from SQLite play history.
struct StatsSnapshot {
    revision: u64,
    period: StatsPeriod,
    rank_by: RankBy,
    has_records: bool,
    total_listened: Duration,
    total_plays: usize,
    unique_tracks: usize,
    active_days: usize,
    streaks: Streaks,
    discovered_tracks: usize,
    discovered_artists: usize,
    daily: Vec<DayCount>,
    top_tracks: Vec<Ranked<TrackId>>,
    top_artists: Vec<Ranked<Arc<str>>>,
    top_albums: Vec<Ranked<AlbumKey>>,
    top_genres: Vec<Ranked<Arc<str>>>,
    most_skipped: Vec<Ranked<TrackId>>,
}

/// The Listening Stats dashboard (`Route::Stats`).
pub struct StatsView {
    store: Entity<Store>,
    router: Entity<Router>,
    period: StatsPeriod,
    rank_by: RankBy,
    scroll: ScrollHandle,
    snapshot: Option<StatsSnapshot>,
    pending_key: Option<(u64, StatsPeriod, RankBy)>,
}

impl std::fmt::Debug for StatsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatsView").finish_non_exhaustive()
    }
}

impl StatsView {
    /// Creates the listening stats view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            period: StatsPeriod::Month,
            rank_by: RankBy::Plays,
            scroll: ScrollHandle::new(),
            snapshot: None,
            pending_key: None,
        }
    }

    fn request_snapshot(&mut self, library: Arc<Library>, revision: u64, cx: &mut Context<Self>) {
        let key = (revision, self.period, self.rank_by);
        let fresh = self
            .snapshot
            .as_ref()
            .is_some_and(|snap| (snap.revision, snap.period, snap.rank_by) == key);
        if fresh || self.pending_key == Some(key) {
            return;
        }
        self.pending_key = Some(key);
        let period = self.period;
        let rank_by = self.rank_by;
        let task = cx
            .background_executor()
            .spawn(async move { compute_snapshot_async(&library, period, rank_by, revision) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let computed = task.await;
            let _ = this.update(cx, |view, cx| {
                if view.pending_key == Some(key) {
                    view.pending_key = None;
                }
                if (view.store.read(cx).revision, view.period, view.rank_by) == key
                    || view.snapshot.is_none()
                {
                    view.snapshot = Some(computed);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for StatsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let revision = state.revision;
        let loading_library = state.loading_library;
        let period = self.period;
        let rank_by = self.rank_by;
        if !loading_library {
            self.request_snapshot(Arc::clone(&library), revision, cx);
        }

        let period_entity = cx.entity();
        let period_items: [(SharedString, StatsPeriod); 4] = [
            ("7 days".into(), StatsPeriod::Week),
            ("30 days".into(), StatsPeriod::Month),
            ("Year".into(), StatsPeriod::Year),
            ("All time".into(), StatsPeriod::All),
        ];
        let rank_entity = cx.entity();
        let rank_items: [(SharedString, RankBy); 2] = [
            ("Plays".into(), RankBy::Plays),
            ("Time".into(), RankBy::ListeningTime),
        ];
        let controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.0))
            .child(segmented_pills(
                "stats-period",
                &period_items,
                period,
                move |picked, cx| {
                    period_entity.update(cx, |view, cx| {
                        view.period = picked;
                        cx.notify();
                    });
                },
                &palette,
            ))
            .child(segmented_pills(
                "stats-rank",
                &rank_items,
                rank_by,
                move |picked, cx| {
                    rank_entity.update(cx, |view, cx| {
                        view.rank_by = picked;
                        cx.notify();
                    });
                },
                &palette,
            ));

        let Some(snap) = self.snapshot.as_ref() else {
            return page_frame(window).child(header(
                "Listening stats",
                Some(period.subtitle().into()),
                controls,
                &palette,
            ));
        };
        if !snap.has_records {
            return page_frame(window)
                .child(header(
                    "Listening stats",
                    Some(period.subtitle().into()),
                    controls,
                    &palette,
                ))
                .child(empty_state(
                    Icon::Stats,
                    "No listening history for this period",
                    "Play a few songs or choose a wider range to see your listening stats.",
                    &palette,
                ));
        }

        let width = crate::layout::content_width(window, self.router.read(cx));
        let kpis = render_kpis(snap, width < 820.0, &palette);
        let chart =
            (!snap.daily.is_empty()).then(|| render_daily_chart(&snap.daily, rank_by, &palette));
        let top_songs_card = render_top_tracks_card(
            &library,
            &snap.top_tracks,
            rank_by,
            &self.store,
            &palette,
            window,
            cx,
        );
        let top_artists_card = render_top_artists_card(
            &library,
            &snap.top_artists,
            rank_by,
            &self.router,
            &palette,
            window,
            cx,
        );
        let top_albums_card = render_top_albums_card(
            &library,
            &snap.top_albums,
            rank_by,
            &self.router,
            &palette,
            window,
            cx,
        );
        let top_genres_card =
            render_top_genres_card(&snap.top_genres, rank_by, &self.router, &palette);
        let skipped_card = (!snap.most_skipped.is_empty()).then(|| {
            render_most_skipped_card(
                &library,
                &snap.most_skipped,
                &self.store,
                &palette,
                window,
                cx,
            )
        });

        let summary_subtitle = format!(
            "{} · {} · {}",
            period.subtitle(),
            count_label(snap.total_plays, "play", "plays"),
            long_duration(snap.total_listened),
        );

        let left_col = div()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(top_songs_card)
            .child(top_genres_card);
        let right_col = div()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(top_artists_card)
            .child(top_albums_card);
        let rankings = if width < 860.0 {
            div()
                .flex()
                .flex_col()
                .gap(px(16.0))
                .child(left_col)
                .child(right_col)
        } else {
            div()
                .flex()
                .gap(px(16.0))
                .child(left_col.flex_1())
                .child(right_col.flex_1())
        };

        page_frame(window)
            .child(header(
                "Listening stats",
                Some(summary_subtitle.into()),
                controls,
                &palette,
            ))
            .child(scroll_area(
                "stats-scroll",
                self.router.read(cx).scroll.bind(&self.scroll),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(18.0))
                    .child(kpis)
                    .children(chart)
                    .child(rankings)
                    .children(skipped_card),
            ))
    }
}

/// Computes a full [`StatsSnapshot`] off the UI thread using its own SQLite connection.
fn compute_snapshot_async(
    library: &Library,
    period: StatsPeriod,
    rank_by: RankBy,
    revision: u64,
) -> StatsSnapshot {
    let timestamp = now();
    let (from, to) = period.to_period().range(timestamp);
    let database = Database::open(&database_file()).ok();
    let records = database
        .as_ref()
        .and_then(|db| db.plays(from, to).ok())
        .unwrap_or_default();
    let all_records = if period == StatsPeriod::All {
        records.clone()
    } else {
        database
            .as_ref()
            .and_then(|db| db.plays(i64::MIN, i64::MAX).ok())
            .unwrap_or_default()
    };
    let first_plays = database
        .as_ref()
        .and_then(|db| db.first_plays().ok())
        .unwrap_or_default();
    build_snapshot(
        library,
        &records,
        &all_records,
        &first_plays,
        period,
        rank_by,
        timestamp,
        revision,
    )
}

/// Pure aggregation behind [`compute_snapshot_async`] for deterministic testing.
#[expect(
    clippy::too_many_arguments,
    reason = "snapshot assembly takes pre-fetched library, history slices and cache keys"
)]
fn build_snapshot(
    library: &Library,
    records: &[overture_library::PlayRecord],
    all_records: &[overture_library::PlayRecord],
    first_plays: &std::collections::HashMap<TrackId, i64>,
    period: StatsPeriod,
    rank_by: RankBy,
    timestamp: i64,
    revision: u64,
) -> StatsSnapshot {
    let (from, to) = period.to_period().range(timestamp);
    let total_listened = stats::total_listening(records);
    let total_plays = records.iter().filter(|record| !record.skipped).count();
    let unique_tracks = records
        .iter()
        .filter(|record| !record.skipped)
        .map(|record| record.track)
        .collect::<HashSet<_>>()
        .len();
    let daily_all = stats::plays_per_day(records, 0);
    let active_days = daily_all
        .iter()
        .filter(|day| day.plays > 0 || !day.listened.is_zero())
        .count();
    let daily = build_daily_series(&daily_all, period, timestamp);
    let streaks = stats::streaks(all_records, timestamp, 0);
    let discovered_tracks = stats::newly_discovered(first_plays, from, to).len();
    let discovered_artists = stats::newly_discovered_artists(first_plays, library, from, to).len();

    StatsSnapshot {
        revision,
        period,
        rank_by,
        has_records: !records.is_empty(),
        total_listened,
        total_plays,
        unique_tracks,
        active_days,
        streaks,
        discovered_tracks,
        discovered_artists,
        daily,
        top_tracks: stats::top_tracks(records, rank_by, 8),
        top_artists: stats::top_artists(records, library, rank_by, 8),
        top_albums: stats::top_albums(records, library, rank_by, 8),
        top_genres: stats::top_genres(records, library, rank_by, 6),
        most_skipped: stats::most_skipped(records, 5),
    }
}

/// Top row of four KPI summary cards (2×2 grid on narrower viewports).
fn render_kpis(snap: &StatsSnapshot, compact: bool, palette: &Palette) -> impl IntoElement {
    let avg_sub = if snap.active_days > 0 {
        format!(
            "Across {}",
            count_label(snap.active_days, "active day", "active days")
        )
    } else {
        "No active days".to_owned()
    };
    let listened = kpi_card(
        Icon::Clock,
        "Time listened",
        long_duration(snap.total_listened),
        avg_sub,
        palette,
    );
    let plays = kpi_card(
        Icon::Play,
        "Total plays",
        snap.total_plays.to_string(),
        format!(
            "{} unique",
            count_label(snap.unique_tracks, "song", "songs")
        ),
        palette,
    );
    let streak = kpi_card(
        Icon::Fire,
        "Current streak",
        count_label(snap.streaks.current as usize, "day", "days"),
        format!(
            "Longest: {}",
            count_label(snap.streaks.longest as usize, "day", "days")
        ),
        palette,
    );
    let discovered = kpi_card(
        Icon::MusicNotes,
        "Discovered",
        count_label(snap.discovered_tracks, "song", "songs"),
        format!(
            "{} new",
            count_label(snap.discovered_artists, "artist", "artists")
        ),
        palette,
    );
    if compact {
        div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(div().flex().gap(px(14.0)).child(listened).child(plays))
            .child(div().flex().gap(px(14.0)).child(streak).child(discovered))
    } else {
        div()
            .flex()
            .gap(px(14.0))
            .child(listened)
            .child(plays)
            .child(streak)
            .child(discovered)
    }
}

/// One metric card in the KPI strip.
fn kpi_card(
    glyph: Icon,
    label: &'static str,
    value: String,
    sub: String,
    palette: &Palette,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w(px(0.0))
        .p(px(18.0))
        .rounded(px(RADIUS_CARD + 2.0))
        .bg(palette.bg2)
        .border_1()
        .border_color(palette.line)
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(7.0))
                .child(icon(glyph, 15.0, palette.accent))
                .child(
                    div()
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.fg2)
                        .truncate()
                        .child(label),
                ),
        )
        .child(
            div()
                .font_features(TABULAR_NUMBERS.clone())
                .text_size(crate::layout::font(TEXT_H1 - 2.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.fg)
                .truncate()
                .child(value),
        )
        .child(
            div()
                .text_size(crate::layout::font(TEXT_CAPTION))
                .text_color(palette.fg2)
                .truncate()
                .child(sub),
        )
}

/// Daily listening activity bar chart card.
fn render_daily_chart(days: &[DayCount], rank_by: RankBy, palette: &Palette) -> impl IntoElement {
    let peak = days
        .iter()
        .map(|day| day_metric(*day, rank_by))
        .max()
        .unwrap_or(1)
        .max(1);
    let peak_label = match rank_by {
        RankBy::Plays => format!("Peak: {}", count_label(peak as usize, "play", "plays")),
        RankBy::ListeningTime => format!("Peak: {}", long_duration(Duration::from_secs(peak))),
    };
    let first_date = days
        .first()
        .map(|day| date(day.day * DAY_SECS))
        .unwrap_or_default();
    let mid_date: SharedString = if days.len() >= 3 {
        days.get(days.len() / 2)
            .map(|day| date(day.day * DAY_SECS))
            .unwrap_or_default()
    } else {
        SharedString::default()
    };
    let last_date = days
        .last()
        .map(|day| date(day.day * DAY_SECS))
        .unwrap_or_default();

    let (bar_gap, bar_radius) = if days.len() <= 14 {
        (10.0, 6.0)
    } else if days.len() <= 40 {
        (4.0, 4.0)
    } else {
        (2.0, 3.0)
    };
    let bars: Vec<AnyElement> = days
        .iter()
        .map(|day| {
            let value = day_metric(*day, rank_by);
            let ratio = bar_ratio(value, peak);
            let height = if value == 0 {
                4.0
            } else {
                (ratio * CHART_HEIGHT).max(8.0)
            };
            let color = if value == 0 {
                palette.bg3
            } else {
                palette.accent
            };
            div()
                .flex_1()
                .h_full()
                .flex()
                .items_end()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(48.0))
                        .h(px(height))
                        .rounded_t(px(bar_radius))
                        .bg(color),
                )
                .into_any_element()
        })
        .collect();

    section_card(
        "Daily activity",
        Some(peak_label.into()),
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .h(px(CHART_HEIGHT))
                    .flex()
                    .items_end()
                    .gap(px(bar_gap))
                    .children(bars),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .font_features(TABULAR_NUMBERS.clone())
                    .text_size(crate::layout::font(TEXT_CAPTION))
                    .text_color(palette.fg3)
                    .child(first_date)
                    .child(mid_date)
                    .child(last_date),
            ),
        palette,
    )
}

/// Builds a ranked section card with proportional progress bars.
fn ranked_card<K>(
    title: &'static str,
    empty_message: &'static str,
    items: &[Ranked<K>],
    rank_by: RankBy,
    palette: &Palette,
    mut build_row: impl FnMut(usize, &Ranked<K>, f32) -> Option<AnyElement>,
) -> gpui::Div {
    let max_value = items
        .first()
        .map_or(1, |entry| ranked_metric(entry, rank_by))
        .max(1);
    let rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .filter_map(|(pos, entry)| {
            let ratio = bar_ratio(ranked_metric(entry, rank_by), max_value);
            build_row(pos, entry, ratio)
        })
        .collect();
    section_card(
        title,
        None,
        rank_list_body(rows, empty_message, palette),
        palette,
    )
}

/// Top songs ranking card.
fn render_top_tracks_card(
    library: &Arc<Library>,
    items: &[Ranked<TrackId>],
    rank_by: RankBy,
    store: &Entity<Store>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    ranked_card(
        "Top songs",
        "No song plays recorded yet.",
        items,
        rank_by,
        palette,
        |pos, entry, ratio| {
            let index = library.index_of(entry.key)?;
            let track = &library.tracks[index];
            let thumb = cover_with(
                track_cover(library, index, Quality::fit(RANK_THUMB, window), window, cx),
                Icon::Song,
                RANK_THUMB,
                RADIUS_THUMB,
                palette,
            );
            let play = store.clone();
            Some(
                rank_row(
                    ("stats-track", pos),
                    pos + 1,
                    Some(thumb),
                    SharedString::from(Arc::clone(&track.title)),
                    Some(SharedString::from(Arc::clone(&track.artist))),
                    format_metric(entry, rank_by),
                    ratio,
                    palette,
                )
                .on_click(move |_, _, cx| {
                    play.update(cx, |store, cx| store.play(&[index], 0, cx));
                })
                .into_any_element(),
            )
        },
    )
}

/// Top artists ranking card.
fn render_top_artists_card(
    library: &Arc<Library>,
    items: &[Ranked<Arc<str>>],
    rank_by: RankBy,
    router: &Entity<Router>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    ranked_card(
        "Top artists",
        "No artist plays recorded yet.",
        items,
        rank_by,
        palette,
        |pos, entry, ratio| {
            let artist_index = library
                .artists
                .iter()
                .position(|artist| artist.name.eq_ignore_ascii_case(&entry.key));
            let image = artist_index
                .and_then(|idx| library.artists[idx].albums.first().copied())
                .and_then(|album| {
                    album_cover(
                        library,
                        album.0,
                        Quality::fit(RANK_THUMB, window),
                        window,
                        cx,
                    )
                });
            let thumb = cover_with(image, Icon::Artist, RANK_THUMB, RANK_THUMB / 2.0, palette);
            let mut row = rank_row(
                ("stats-artist", pos),
                pos + 1,
                Some(thumb),
                SharedString::from(Arc::clone(&entry.key)),
                None,
                format_metric(entry, rank_by),
                ratio,
                palette,
            );
            if let Some(artist_index) = artist_index {
                let open = router.clone();
                row = row.on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| router.go(Route::Artist(artist_index), cx));
                });
            }
            Some(row.into_any_element())
        },
    )
}

/// Top albums ranking card.
fn render_top_albums_card(
    library: &Arc<Library>,
    items: &[Ranked<AlbumKey>],
    rank_by: RankBy,
    router: &Entity<Router>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    ranked_card(
        "Top albums",
        "No album plays recorded yet.",
        items,
        rank_by,
        palette,
        |pos, entry, ratio| {
            let album_index = library.albums.iter().position(|album| {
                album.title == entry.key.title && album.artist == entry.key.artist
            });
            let image = album_index.and_then(|album| {
                album_cover(library, album, Quality::fit(RANK_THUMB, window), window, cx)
            });
            let thumb = cover_with(image, Icon::Album, RANK_THUMB, RADIUS_THUMB, palette);
            let mut row = rank_row(
                ("stats-album", pos),
                pos + 1,
                Some(thumb),
                SharedString::from(Arc::clone(&entry.key.title)),
                Some(SharedString::from(Arc::clone(&entry.key.artist))),
                format_metric(entry, rank_by),
                ratio,
                palette,
            );
            if let Some(album_index) = album_index {
                let open = router.clone();
                row = row.on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| {
                        router.go(Route::Album(AlbumId(album_index)), cx);
                    });
                });
            }
            Some(row.into_any_element())
        },
    )
}

/// Top genres ranking card.
fn render_top_genres_card(
    items: &[Ranked<Arc<str>>],
    rank_by: RankBy,
    router: &Entity<Router>,
    palette: &Palette,
) -> gpui::Div {
    ranked_card(
        "Top genres",
        "No genre plays recorded yet.",
        items,
        rank_by,
        palette,
        |pos, entry, ratio| {
            let open = router.clone();
            let name = Arc::clone(&entry.key);
            Some(
                rank_row(
                    ("stats-genre", pos),
                    pos + 1,
                    None,
                    SharedString::from(Arc::clone(&entry.key)),
                    None,
                    format_metric(entry, rank_by),
                    ratio,
                    palette,
                )
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| router.go_named(Route::Genre, &name, cx));
                })
                .into_any_element(),
            )
        },
    )
}

/// Most skipped tracks card.
fn render_most_skipped_card(
    library: &Arc<Library>,
    items: &[Ranked<TrackId>],
    store: &Entity<Store>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Div {
    let max_skips = items
        .first()
        .map_or(1, |entry| u64::from(entry.plays))
        .max(1);
    let rows: Vec<AnyElement> = items
        .iter()
        .enumerate()
        .filter_map(|(pos, entry)| {
            let index = library.index_of(entry.key)?;
            let track = &library.tracks[index];
            let thumb = cover_with(
                track_cover(library, index, Quality::fit(RANK_THUMB, window), window, cx),
                Icon::Song,
                RANK_THUMB,
                RADIUS_THUMB,
                palette,
            );
            let play = store.clone();
            let ratio = bar_ratio(u64::from(entry.plays), max_skips);
            Some(
                rank_row(
                    ("stats-skipped", pos),
                    pos + 1,
                    Some(thumb),
                    SharedString::from(Arc::clone(&track.title)),
                    Some(SharedString::from(Arc::clone(&track.artist))),
                    count_label(entry.plays as usize, "skip", "skips"),
                    ratio,
                    palette,
                )
                .on_click(move |_, _, cx| {
                    play.update(cx, |store, cx| store.play(&[index], 0, cx));
                })
                .into_any_element(),
            )
        })
        .collect();
    section_card(
        "Most skipped",
        None,
        rank_list_body(rows, "No skipped songs.", palette),
        palette,
    )
}

/// A rounded container card for a dashboard section.
fn section_card(
    title: &'static str,
    trailing: Option<SharedString>,
    body: impl IntoElement,
    palette: &Palette,
) -> gpui::Div {
    div()
        .p(px(20.0))
        .rounded(px(RADIUS_CARD + 2.0))
        .bg(palette.bg2)
        .border_1()
        .border_color(palette.line)
        .flex()
        .flex_col()
        .gap(px(14.0))
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(12.0))
                .child(h2(title))
                .children(trailing.map(|text| {
                    div()
                        .font_features(TABULAR_NUMBERS.clone())
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .text_color(palette.fg2)
                        .child(text)
                })),
        )
        .child(body)
}

/// Rows inside a ranking card, or a muted note when empty.
fn rank_list_body(rows: Vec<AnyElement>, empty_text: &'static str, palette: &Palette) -> gpui::Div {
    if rows.is_empty() {
        return div()
            .py(px(12.0))
            .text_size(crate::layout::font(TEXT_SMALL))
            .text_color(palette.fg3)
            .child(empty_text);
    }
    div().flex().flex_col().gap(px(4.0)).children(rows)
}

/// One ranked item row with rank number, optional thumbnail, proportional bar, and tabular metric.
#[expect(
    clippy::too_many_arguments,
    reason = "a ranked row needs its id, position, optional art, labels, metric and bar ratio"
)]
fn rank_row(
    id: impl Into<gpui::ElementId>,
    rank: usize,
    thumb: Option<AnyElement>,
    title: SharedString,
    subtitle: Option<SharedString>,
    metric: String,
    ratio: f32,
    palette: &Palette,
) -> gpui::Stateful<gpui::Div> {
    let hover = palette.bg3;
    div()
        .id(id)
        .px(px(8.0))
        .py(px(7.0))
        .mx(px(-8.0))
        .rounded(px(RADIUS_ROW))
        .flex()
        .items_center()
        .gap(px(12.0))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(
            div()
                .w(px(20.0))
                .flex_none()
                .text_right()
                .font_features(TABULAR_NUMBERS.clone())
                .text_size(crate::layout::font(TEXT_SMALL))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.fg3)
                .child(rank.to_string()),
        )
        .children(thumb)
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_size(crate::layout::font(TEXT))
                                        .font_weight(WEIGHT_HEADING)
                                        .text_color(palette.fg)
                                        .truncate()
                                        .child(title),
                                )
                                .children(subtitle.map(|sub| {
                                    div()
                                        .text_size(crate::layout::font(TEXT_CAPTION))
                                        .text_color(palette.fg2)
                                        .truncate()
                                        .child(sub)
                                })),
                        )
                        .child(
                            div()
                                .flex_none()
                                .font_features(TABULAR_NUMBERS.clone())
                                .text_size(crate::layout::font(TEXT_SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.fg2)
                                .child(metric),
                        ),
                )
                .child(
                    div()
                        .h(px(4.0))
                        .w_full()
                        .rounded_full()
                        .bg(palette.bg3)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(relative(ratio.clamp(0.04, 1.0)))
                                .rounded_full()
                                .bg(palette.accent),
                        ),
                ),
        )
}

/// Numeric value used to compare daily bars under `rank_by`.
fn day_metric(day: DayCount, rank_by: RankBy) -> u64 {
    match rank_by {
        RankBy::Plays => u64::from(day.plays),
        RankBy::ListeningTime => day.listened.as_secs(),
    }
}

/// Numeric value used to scale proportional ranking bars under `rank_by`.
fn ranked_metric<K>(entry: &Ranked<K>, rank_by: RankBy) -> u64 {
    match rank_by {
        RankBy::Plays => u64::from(entry.plays),
        RankBy::ListeningTime => entry.listened.as_secs(),
    }
}

/// Formats a ranked entry's primary metric cleanly.
fn format_metric<K>(entry: &Ranked<K>, rank_by: RankBy) -> String {
    match rank_by {
        RankBy::Plays => count_label(entry.plays as usize, "play", "plays"),
        RankBy::ListeningTime => long_duration(entry.listened),
    }
}

/// Scales `value / peak` safely into `0.0..=1.0`.
#[expect(
    clippy::cast_precision_loss,
    reason = "visual bar ratio only needs approximate floating precision"
)]
fn bar_ratio(value: u64, peak: u64) -> f32 {
    if peak == 0 {
        0.0
    } else {
        (value as f32 / peak as f32).clamp(0.0, 1.0)
    }
}

/// Builds the chart's daily series, padding fixed calendar windows (`Week`/`Month`)
/// with zero-play slots so sparse listening spans the full period instead of stretching.
fn build_daily_series(days: &[DayCount], period: StatsPeriod, timestamp: i64) -> Vec<DayCount> {
    let Some(window) = period.chart_window_days() else {
        return slice_recent_days(days, MAX_CHART_DAYS);
    };
    let end_day = timestamp.div_euclid(DAY_SECS);
    let span = i64::try_from(window.saturating_sub(1)).unwrap_or(0);
    let start_day = end_day - span;
    let by_day: HashMap<i64, DayCount> = days.iter().map(|entry| (entry.day, *entry)).collect();
    (start_day..=end_day)
        .map(|day| {
            by_day.get(&day).copied().unwrap_or(DayCount {
                day,
                plays: 0,
                listened: Duration::ZERO,
            })
        })
        .collect()
}

/// Keeps at most the trailing `max_days` entries of `days`.
fn slice_recent_days(days: &[DayCount], max_days: usize) -> Vec<DayCount> {
    if days.len() <= max_days {
        days.to_vec()
    } else {
        days[days.len() - max_days..].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_ratio_clamps_and_handles_zero() {
        assert_eq!(bar_ratio(0, 0), 0.0);
        assert_eq!(bar_ratio(5, 10), 0.5);
        assert_eq!(bar_ratio(15, 10), 1.0);
    }

    #[test]
    fn format_metric_switches_between_plays_and_time() {
        let entry = Ranked {
            key: "Rock",
            plays: 1,
            listened: Duration::from_secs(3_720),
        };
        assert_eq!(format_metric(&entry, RankBy::Plays), "1 play");
        assert_eq!(format_metric(&entry, RankBy::ListeningTime), "1 hr 2 min");
    }

    #[test]
    fn slice_recent_days_keeps_trailing_window() {
        let days: Vec<DayCount> = (0..40)
            .map(|day| DayCount {
                day,
                plays: 1,
                listened: Duration::from_secs(60),
            })
            .collect();
        let sliced = slice_recent_days(&days, 30);
        assert_eq!(sliced.len(), 30);
        assert_eq!(sliced[0].day, 10);
        assert_eq!(sliced[29].day, 39);
    }

    #[test]
    fn build_daily_series_pads_month_and_week_windows() {
        let now = 1_750_000_000_i64;
        let today = now.div_euclid(DAY_SECS);
        let sparse = vec![
            DayCount {
                day: today - 2,
                plays: 3,
                listened: Duration::from_secs(600),
            },
            DayCount {
                day: today,
                plays: 5,
                listened: Duration::from_secs(900),
            },
        ];

        let month = build_daily_series(&sparse, StatsPeriod::Month, now);
        assert_eq!(month.len(), 30);
        assert_eq!(month.first().map(|day| day.day), Some(today - 29));
        assert_eq!(month.last().map(|day| day.day), Some(today));
        assert_eq!(month[27].plays, 3);
        assert_eq!(month[28].plays, 0);
        assert_eq!(month[29].plays, 5);

        let week = build_daily_series(&sparse, StatsPeriod::Week, now);
        assert_eq!(week.len(), 7);
        assert_eq!(week[4].plays, 3);
        assert_eq!(week[5].plays, 0);
        assert_eq!(week[6].plays, 5);

        let all = build_daily_series(&sparse, StatsPeriod::All, now);
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn build_snapshot_aggregates_kpis_rankings_and_skips() {
        use std::collections::HashMap;

        use overture_library::{PlayId, PlayRecord, Track};

        let now = 1_750_000_000_i64;
        let library = Library::new(vec![
            Track {
                id: TrackId(1),
                title: "Dawn".into(),
                artist: "Artist A".into(),
                album: "Album A".into(),
                album_artist: "Artist A".into(),
                genre: "Ambient".into(),
                track_no: Some(1),
                ..Track::default()
            },
            Track {
                id: TrackId(2),
                title: "Skip Me".into(),
                artist: "Artist B".into(),
                album: "Album B".into(),
                album_artist: "Artist B".into(),
                genre: "Rock".into(),
                track_no: Some(1),
                ..Track::default()
            },
        ]);
        let records = vec![
            PlayRecord {
                id: PlayId(1),
                track: TrackId(1),
                started_at: now - 3600,
                listened: Duration::from_secs(240),
                completed: true,
                skipped: false,
                source: String::new(),
            },
            PlayRecord {
                id: PlayId(2),
                track: TrackId(1),
                started_at: now - 1800,
                listened: Duration::from_secs(180),
                completed: true,
                skipped: false,
                source: String::new(),
            },
            PlayRecord {
                id: PlayId(3),
                track: TrackId(2),
                started_at: now - 900,
                listened: Duration::from_secs(12),
                completed: false,
                skipped: true,
                source: String::new(),
            },
        ];
        let mut first_plays = HashMap::new();
        first_plays.insert(TrackId(1), now - 3600);

        let snap = build_snapshot(
            &library,
            &records,
            &records,
            &first_plays,
            StatsPeriod::Week,
            RankBy::Plays,
            now,
            1,
        );
        assert!(snap.has_records);
        assert_eq!(snap.total_plays, 2);
        assert_eq!(snap.unique_tracks, 1);
        assert_eq!(snap.active_days, 1);
        assert_eq!(snap.discovered_tracks, 1);
        assert_eq!(snap.discovered_artists, 1);
        assert_eq!(snap.top_tracks[0].key, TrackId(1));
        assert_eq!(snap.top_artists[0].key.as_ref(), "Artist A");
        assert_eq!(snap.top_genres[0].key.as_ref(), "Ambient");
        assert_eq!(snap.most_skipped[0].key, TrackId(2));
    }
}
