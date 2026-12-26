//! Track rows: number, cover, title, album, favorite, length and a menu.
//!
//! Views build a [`Rows`] once per frame and hand it to a `uniform_list`,
//! which asks it only for the rows on screen.

// Rust guideline compliant 2026-10-09

use std::{
    ops::Range,
    sync::{Arc, LazyLock},
    time::Duration,
};

use crate::kit::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui::{
    AnyElement, App, ElementId, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use overture_library::{Library, TrackId};

use crate::{
    assets::{Icon, icon},
    components::{artwork::cover, controls::WEIGHT_TITLE, menus::track_menu},
    covers::{Quality, track_cover},
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{
        COL_DURATION, COL_NUMBER, ICON_SMALL, RADIUS_ROW, RADIUS_THUMB, ROW_HEADER, TEXT_CAPTION,
        TEXT_SMALL, THUMB,
    },
};

/// Keeps duration digits the same width, so adjacent times share a clean edge.
pub(crate) static TABULAR_NUMBERS: LazyLock<gpui::FontFeatures> =
    LazyLock::new(|| gpui::FontFeatures::new([(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)]));

/// Which columns a row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// Number, cover, title and artist, album, favorite, length.
    Full,
    /// Track number, title, favorite, length: the rows of an album page.
    Album,
}

/// What a list of rows draws from, captured once per frame.
#[derive(Clone)]
pub struct Rows {
    /// Library indices of the rows, in order.
    pub tracks: Arc<[usize]>,
    /// The track in the transport.
    pub current: Option<TrackId>,
    /// Columns shown.
    pub style: Style,
    /// Where playback goes.
    pub store: Entity<Store>,
    /// Where "Go to album" goes.
    pub router: Entity<Router>,
    /// Prefix that keeps element ids unique between lists.
    pub id: &'static str,
}

impl std::fmt::Debug for Rows {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows")
            .field("id", &self.id)
            .field("len", &self.tracks.len())
            .field("style", &self.style)
            .finish_non_exhaustive()
    }
}

impl Rows {
    /// Rows of `tracks` from the store's current library.
    pub fn new(
        id: &'static str,
        tracks: Arc<[usize]>,
        style: Style,
        store: &Entity<Store>,
        router: &Entity<Router>,
        cx: &App,
    ) -> Self {
        let state = store.read(cx);
        Self {
            tracks,
            current: state.player.track,
            style,
            store: store.clone(),
            router: router.clone(),
            id,
        }
    }

    /// How many rows there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether there are no rows.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// The rows in `range`, for `uniform_list`.
    pub fn render(
        &self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        range
            .map(|position| self.row(position, window, cx))
            .collect()
    }

    /// Row `position` of the list.
    pub fn row(&self, position: usize, window: &mut Window, cx: &mut App) -> AnyElement {
        let palette = palette(cx);
        let library = Arc::clone(&self.store.read(cx).library);
        let index = self.tracks[position];
        let track = &library.tracks[index];
        let id = track.id;
        let playing = self.current == Some(id);
        let group: SharedString = format!("{}-{position}", self.id).into();
        let title_color = if playing { palette.accent } else { palette.fg };
        let number: SharedString = match self.style {
            Style::Full => (position + 1).to_string().into(),
            Style::Album => track
                .track_no
                .map_or_else(|| (position + 1).to_string(), |number| number.to_string())
                .into(),
        };
        let height = crate::layout::LayoutMetrics::current(window, &self.store.read(cx).config).row;
        let play_tracks = Arc::clone(&self.tracks);
        let store = self.store.clone();
        let hover = palette.bg3;
        let mut row = div()
            .id(ElementId::NamedInteger(self.id.into(), position as u64))
            .group(group.clone())
            .h(px(height))
            .w_full()
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .rounded(px(RADIUS_ROW))
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .on_click(move |_, _, cx| {
                store.update(cx, |store, cx| store.play(&play_tracks, position, cx));
            })
            .child(
                div()
                    .w(px(COL_NUMBER))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .relative()
                    .child(
                        div()
                            .text_color(if playing { palette.accent } else { palette.fg3 })
                            .group_hover(group.clone(), |style| style.opacity(0.0))
                            .child(number),
                    )
                    .child(
                        div()
                            .absolute()
                            .right_0()
                            .top(px(1.0))
                            .opacity(0.0)
                            .group_hover(group.clone(), |style| style.opacity(1.0))
                            .child(icon(Icon::Play, 16.0, palette.fg)),
                    ),
            );
        if self.style == Style::Full {
            let edge = THUMB.min(height - 6.);
            row = row.child(cover(
                track_cover(
                    &library,
                    index,
                    Quality::for_physical_edge(edge * window.scale_factor()),
                    window,
                    cx,
                ),
                edge,
                RADIUS_THUMB,
                &palette,
            ));
        }
        let album_artist = library
            .album_of(index)
            .map(|album| Arc::clone(&album.artist));
        let show_artist =
            self.style == Style::Full || album_artist.as_deref() != Some(&*track.artist);
        row = row.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .truncate()
                        .font_weight(WEIGHT_TITLE)
                        .text_color(title_color)
                        .child(SharedString::from(Arc::clone(&track.title))),
                )
                .when(show_artist, |column| {
                    column.child(
                        div()
                            .truncate()
                            .text_size(crate::layout::font(TEXT_SMALL))
                            .text_color(palette.fg2)
                            .child(SharedString::from(Arc::clone(&track.artist))),
                    )
                }),
        );
        if self.style == Style::Full {
            row = row.child(
                div()
                    .flex_basis(relative(0.3))
                    .min_w_0()
                    .truncate()
                    .text_color(palette.fg2)
                    .child(SharedString::from(Arc::clone(&track.album))),
            );
        }
        let favorite = track.favorite;
        let store = self.store.clone();
        row = row
            .child(
                div()
                    .id("favorite")
                    .size(px(32.0))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .when(!favorite, |heart| {
                        heart
                            .opacity(0.0)
                            .group_hover(group.clone(), |style| style.opacity(1.0))
                    })
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        store.update(cx, |store, cx| store.toggle_favorite(id, cx));
                    })
                    .child(if favorite {
                        icon(Icon::Heart, ICON_SMALL, palette.accent)
                    } else {
                        icon(Icon::HeartOutline, ICON_SMALL, palette.fg2)
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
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
                                let menu = self.menu(&library, index);
                                move |popup, window, cx| menu(popup, window, cx)
                            }),
                    ),
            );
        row = row.child(
            div()
                .w(px(COL_DURATION))
                .flex_none()
                .flex()
                .justify_end()
                .font_features(TABULAR_NUMBERS.clone())
                .text_color(palette.fg2)
                .child(duration(track.duration)),
        );
        let menu = self.menu(&library, index);
        row.context_menu(move |popup, window, cx| menu(popup, window, cx))
            .into_any_element()
    }

    /// Builds the menu of the track at library index `index`.
    fn menu(
        &self,
        library: &Library,
        index: usize,
    ) -> impl Fn(PopupMenu, &mut Window, &mut gpui::Context<PopupMenu>) -> PopupMenu + 'static {
        menu_for(library, index, &self.store, &self.router)
    }
}

/// Builds the menu of the track at library index `index`.
pub(crate) fn menu_for(
    library: &Library,
    index: usize,
    store: &Entity<Store>,
    router: &Entity<Router>,
) -> impl Fn(PopupMenu, &mut Window, &mut gpui::Context<PopupMenu>) -> PopupMenu + 'static {
    let store = store.clone();
    let router = router.clone();
    let id = library.tracks[index].id;
    let album = library.album_of.get(index).copied();
    let artist = library.album_of(index).and_then(|album| {
        library
            .artists
            .iter()
            .position(|artist| artist.name == album.artist)
    });
    move |popup, window, cx| {
        track_menu(
            popup,
            &store,
            &router,
            id,
            album.map(Route::Album),
            artist.map(Route::Artist),
            window,
            cx,
        )
    }
}

/// The column header above album tracks.
pub fn header(palette: &Palette) -> impl IntoElement {
    div()
        .h(px(ROW_HEADER))
        .px(px(12.0))
        .mb(px(6.0))
        .flex()
        .items_center()
        .gap(px(12.0))
        .border_b_1()
        .border_color(palette.line)
        .text_size(crate::layout::font(TEXT_CAPTION))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(palette.fg3)
        .child(div().w(px(COL_NUMBER)).flex().justify_end().child("#"))
        .child(div().flex_1().child("Title"))
        .child(div().w(px(32.0)))
        .child(div().w(px(COL_DURATION)).flex().justify_end().child("Time"))
        .child(div().w(px(32.0)))
}

/// `m:ss`, or `h:mm:ss` from an hour up.
#[must_use]
pub fn duration(length: Duration) -> SharedString {
    let seconds = length.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}").into()
    } else {
        format!("{minutes}:{seconds:02}").into()
    }
}

/// A length in words, such as "1 hr 12 min".
#[must_use]
pub fn long_duration(length: Duration) -> String {
    let minutes = length.as_secs().div_ceil(60);
    if minutes >= 60 {
        format!("{} hr {} min", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} min")
    }
}

/// "1 song" or "12 songs".
#[must_use]
pub fn songs(count: usize) -> String {
    if count == 1 {
        "1 song".to_owned()
    } else {
        format!("{count} songs")
    }
}
