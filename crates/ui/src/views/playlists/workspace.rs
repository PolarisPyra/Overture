//! Playlist browser, selected playlist and artist rail.
use super::*;
use crate::{
    assets::icon,
    components::artwork::{cover_with, tile},
    covers::{Quality, album_cover, track_cover},
    theme::color,
    tokens::{
        ICON_SMALL, PAGE_X, RADIUS_CARD, RADIUS_ROW, RADIUS_THUMB, TEXT, TEXT_CAPTION, TEXT_SMALL,
    },
};
use gpui::StyledImage as _;
use gpui::{
    Div, FontWeight, InteractiveElement as _, ObjectFit, SharedString,
    component::menu::ContextMenuExt as _, img, prelude::FluentBuilder as _,
};

pub(super) fn center(banner: Div, body: AnyElement, _p: Palette) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .child(banner)
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .pr(px(crate::tokens::PAGE_X))
                .child(body),
        )
        .into_any_element()
}

fn label(p: Palette, title: SharedString, sub: String) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .truncate()
                .text_size(crate::layout::font(12.))
                .text_color(p.fg2)
                .child(sub),
        )
}

use crate::views::page::rail;

/// A small muted heading over a group of rows, as in the app sidebar.
fn section(p: Palette, text: &'static str) -> Div {
    div()
        .px(px(10.))
        .py(px(6.))
        .text_size(crate::layout::font(TEXT_CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.fg3)
        .child(text)
}

/// A quiet icon-and-label action at the foot of the directory.
fn tool_row(p: Palette, id: &'static str, glyph: Icon, text: &'static str) -> gpui::Stateful<Div> {
    let hover = p.bg3;
    let fg = p.fg;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .py(px(7.))
        .rounded(px(RADIUS_ROW))
        .text_size(crate::layout::font(TEXT_SMALL))
        .text_color(p.fg2)
        .cursor_pointer()
        .hover(move |d| d.bg(hover).text_color(fg))
        .child(icon(glyph, ICON_SMALL, p.fg2))
        .child(text)
}

pub(super) struct Banner {
    pub kind: &'static str,
    pub title: String,
    pub description: String,
    pub duration: std::time::Duration,
    pub tracks: Arc<[usize]>,
    pub actions: Div,
    pub cover: Option<usize>,
}

pub(super) struct Rankings {
    revision: u64,
    artists: Vec<(usize, u64)>,
}

impl PlaylistsView {
    pub(super) fn workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = crate::theme::palette(cx);
        let router = self.router.read(cx);
        let width = f32::from(crate::layout::viewport(window).width)
            - crate::layout::side_panel_width(window, router);
        let route = self.shown_route(cx);
        if self.last_route != Some(route) {
            let next_scroll = self
                .route_scrolls
                .remove(&route)
                .unwrap_or_else(UniformListScrollHandle::new);
            let prev_scroll = self.table.swap_scroll(next_scroll, cx);
            if let Some(prev) = self.last_route {
                if self.route_scrolls.len() >= 32 {
                    self.route_scrolls.clear();
                }
                self.route_scrolls.insert(prev, prev_scroll);
            }
            self.last_route = Some(route);
        }
        // The app draws the directory column to the left, outside this view.
        let left = crate::layout::playlist_sidebar_width(window);
        let right = (width * 0.23).clamp(232., 340.);
        let wide = width >= 980.;
        self.table.playlist_layout = Some((p, width - left - 8. - if wide { right } else { 0. }));
        let center = match route {
            Route::Playlist(id) => self.render_playlist_detail(id, window, cx),
            Route::SmartPlaylist(id) => self.render_smart_detail(id, window, cx),
            _ => self.welcome(p),
        };
        // The playlist and the artist rail share one raised surface beside the directory.
        div()
            .size_full()
            .flex()
            .pt(px(crate::tokens::PANEL_INSET))
            .text_size(crate::layout::font(14.))
            .text_color(p.fg)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .rounded_tl(px(RADIUS_CARD))
                    .bg(p.bg2)
                    .child(center)
                    .children(wide.then(|| self.artists(right, window, cx))),
            )
            .into_any_element()
    }

    /// The route this view shows; the bare playlists route opens the first list.
    fn shown_route(&self, cx: &App) -> Route {
        let router = self.router.read(cx);
        let collections = &self.store.read(cx).collections;
        match router.route {
            Route::Playlists => collections
                .summaries
                .first()
                .map(|p| Route::Playlist(p.id))
                .or_else(|| {
                    collections
                        .smart
                        .first()
                        .map(|p| Route::SmartPlaylist(p.id))
                })
                .unwrap_or(Route::Playlists),
            r => r,
        }
    }

    /// The playlist directory, drawn by the app as a full-height column.
    ///
    /// It sits beside the player bar rather than above it, so it reaches the
    /// window bottom.
    pub(crate) fn directory_column(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let route = self.shown_route(cx);
        self.directory(route, window, cx)
            .w(px(crate::layout::playlist_sidebar_width(window)))
            .pt(px(crate::tokens::PANEL_INSET))
            .into_any_element()
    }

    fn directory(&self, active: Route, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let summaries = state.collections.summaries.clone();
        let smart = state.collections.smart.clone();
        let summaries_empty = summaries.is_empty();
        let mut rows = div().flex().flex_col().gap(px(2.));
        for summary in summaries {
            let id = summary.id;
            let track = summary
                .cover_track
                .and_then(|t| library.index_of(t))
                .or_else(|| {
                    self.store
                        .read(cx)
                        .playlists
                        .iter()
                        .find(|l| l.id == id)?
                        .tracks
                        .first()
                        .and_then(|t| library.index_of(*t))
                });
            let art =
                track.and_then(|i| track_cover(&library, i, Quality::fit(40., window), window, cx));
            let store = self.store.clone();
            let router = self.router.clone();
            rows = rows.child(
                self.entry(
                    p,
                    Route::Playlist(id),
                    active,
                    summary.name.clone(),
                    songs(summary.track_count),
                    tile(p, art, &summary.name, 40.),
                )
                .context_menu(move |menu, _, cx| {
                    let (lib, tracks) = {
                        let s = store.read(cx);
                        let tracks = s
                            .playlist_entries(id)
                            .into_iter()
                            .map(|(i, _)| i)
                            .collect();
                        (Arc::clone(&s.library), tracks)
                    };
                    cards::playlist_card_menu(menu, &store, &router, &lib, &summary, &tracks)
                }),
            );
        }
        if summaries_empty {
            rows = rows.child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .text_size(crate::layout::font(TEXT_SMALL))
                    .text_color(p.fg3)
                    .child("No playlists yet"),
            );
        }
        if !smart.is_empty() {
            rows = rows.child(section(p, "Smart playlists").mt(px(14.)));
        }
        for item in smart {
            let store = self.store.clone();
            let router = self.router.clone();
            rows = rows.child(
                self.entry(
                    p,
                    Route::SmartPlaylist(item.id),
                    active,
                    item.name.clone(),
                    summarize_smart(&item.definition),
                    cover_with(None, Icon::Smart, 40., RADIUS_THUMB, &p),
                )
                .context_menu(move |menu, _, cx| {
                    let (lib, tracks) = {
                        let s = store.read(cx);
                        let tracks = s
                            .evaluate_smart(&item.definition, item.id.unsigned_abs().wrapping_add(1))
                            .into();
                        (Arc::clone(&s.library), tracks)
                    };
                    cards::smart_card_menu(menu, &store, &router, &lib, &item, &tracks)
                }),
            );
        }
        let (s, r) = (self.store.clone(), self.router.clone());
        let (ss, rr) = (s.clone(), r.clone());
        let (si, ri) = (s.clone(), r.clone());
        div()
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .px(px(10.))
            .pt(px(4.))
            .pb(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(36.))
                    .flex_none()
                    .child(section(p, "Playlists"))
                    .child(
                        div()
                            .id("create-playlist")
                            .cursor_pointer()
                            .rounded(px(RADIUS_ROW))
                            .p(px(6.))
                            .hover(move |d| d.bg(p.bg3))
                            .on_click(move |_, w, cx| {
                                open_create_playlist_dialog(s.clone(), r.clone(), w, cx)
                            })
                            .child(icon(Icon::Plus, ICON_SMALL, p.fg2)),
                    ),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().child(rail(
                "playlist-directory",
                &self.overview_scroll,
                rows,
            )))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(p.line)
                    .child(
                        tool_row(p, "new-smart", Icon::Smart, "New smart playlist").on_click(
                            move |_, w, cx| {
                                SmartPlaylistDialog::open_new(ss.clone(), rr.clone(), w, cx)
                            },
                        ),
                    )
                    .child(
                        tool_row(p, "import", Icon::Import, "Import playlist")
                            .on_click(move |_, _, cx| trigger_import(si.clone(), ri.clone(), cx)),
                    ),
            )
    }

    fn entry(
        &self,
        p: Palette,
        route: Route,
        active: Route,
        name: String,
        sub: String,
        art: AnyElement,
    ) -> gpui::Stateful<Div> {
        let router = self.router.clone();
        div()
            .id(SharedString::from(format!("list-{route:?}")))
            .flex()
            .items_center()
            .gap(px(10.))
            .p(px(6.))
            .rounded(px(RADIUS_ROW))
            .when(route == active, |d| d.bg(p.bg3))
            .hover(move |d| d.bg(p.bg3))
            .cursor_pointer()
            .on_click(move |_, _, cx| router.update(cx, |r, cx| r.go(route, cx)))
            .child(art)
            .child(label(p, name.into(), sub))
    }

    /// The empty state shown before any playlist exists.
    fn welcome(&self, p: Palette) -> AnyElement {
        let (s, r) = (self.store.clone(), self.router.clone());
        let (si, ri) = (s.clone(), r.clone());
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .p(px(PAGE_X))
            .child(
                div()
                    .w(px(560.))
                    .max_w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(10.))
                    .child(icon(Icon::Playlist, 52., p.fg2))
                    .child(
                        div()
                            .mt(px(8.))
                            .text_size(crate::layout::font(24.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("No playlists yet"),
                    )
                    .child(
                        div()
                            .text_center()
                            .text_size(crate::layout::font(15.))
                            .line_height(px(22.))
                            .text_color(p.fg2)
                            .child(
                                "Gather songs into a playlist, or bring one in from another app.",
                            ),
                    )
                    .child(
                        div()
                            .mt(px(14.))
                            .flex()
                            .flex_wrap()
                            .justify_center()
                            .gap(px(10.))
                            .child(
                                icon_pill("start-playlist", Icon::Plus, "New playlist", true, &p)
                                    .on_click(move |_, w, cx| {
                                        open_create_playlist_dialog(s.clone(), r.clone(), w, cx)
                                    }),
                            )
                            .child(
                                icon_pill("start-import", Icon::Import, "Import", false, &p)
                                    .on_click(move |_, _, cx| {
                                        trigger_import(si.clone(), ri.clone(), cx)
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(28.))
                            .pt(px(20.))
                            .w_full()
                            .border_t_1()
                            .border_color(p.line)
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(12.))
                            .child(
                                div()
                                    .text_size(crate::layout::font(TEXT))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.fg2)
                                    .child("Or let a smart playlist fill itself"),
                            )
                            .child(cards::preset_strip(&self.store, &self.router, &p)),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn banner(&self, data: Banner, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let lib = Arc::clone(&self.store.read(cx).library);
        let p = crate::theme::palette(cx);
        let Banner {
            kind,
            title: name,
            description,
            duration,
            tracks,
            mut actions,
            cover,
        } = data;
        let image =
            cover.and_then(|i| track_cover(&lib, i, Quality::for_physical_edge(800.), window, cx));
        let white = color(0xffffff);
        let play = self.store.clone();
        let shuffle = play.clone();
        let queue = Arc::clone(&tracks);
        if !tracks.is_empty() {
            actions = actions.child(
                div()
                    .id("playlist-shuffle")
                    .cursor_pointer()
                    .p(px(9.))
                    .rounded_full()
                    .bg(white.alpha(0.18))
                    .hover(move |d| d.bg(white.alpha(0.35)))
                    .on_click(move |_, _, cx| {
                        shuffle.update(cx, |s, cx| s.shuffle_play(&queue, cx))
                    })
                    .child(icon(Icon::Shuffle, 17., white)),
            );
        }
        let banner_h = (crate::layout::window_height(window) * 0.18)
            .clamp(124., 184.)
            .round();
        let table_w = self.table.playlist_layout.map_or(700., |(_, w)| w);
        let title_size = if table_w > 680. && banner_h >= 160. {
            42.
        } else if table_w > 480. {
            30.
        } else {
            24.
        };
        let play_size = if banner_h >= 156. { 50. } else { 44. };
        let play_icon = if banner_h >= 156. { 22. } else { 19. };
        div()
            .relative()
            .h(px(banner_h))
            .flex_none()
            .rounded_tl(px(RADIUS_CARD))
            .bg(p.bg3)
            .children(image.map(|im| {
                img(im)
                    .absolute()
                    .inset_0()
                    .size_full()
                    .rounded_tl(px(RADIUS_CARD))
                    .object_fit(ObjectFit::Cover)
            }))
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded_tl(px(RADIUS_CARD))
                    .bg(gpui::black().alpha(0.62)),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    .items_center()
                    .p(px(if banner_h >= 156. { 20. } else { 16. }))
                    .gap(px(12.))
                    .text_color(white)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(title_size))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name),
                            )
                            .child(div().truncate().child(format!(
                                "{kind} · {} · {}",
                                songs(tracks.len()),
                                long_duration(duration)
                            )))
                            .when(!description.is_empty(), |d| {
                                d.child(
                                    div()
                                        .truncate()
                                        .text_size(crate::layout::font(13.))
                                        .child(description),
                                )
                            })
                            .child(actions.mt(px(6.))),
                    )
                    .children((!tracks.is_empty()).then(|| {
                        div()
                            .id("playlist-play")
                            .size(px(play_size))
                            .rounded_full()
                            .bg(crate::theme::play_fill(cx))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|d| d.opacity(0.88))
                            .on_click(move |_, _, cx| {
                                play.update(cx, |s, cx| s.play(&tracks, 0, cx))
                            })
                            .child(icon(Icon::Play, play_icon, white))
                    })),
            )
    }
    fn artists(&mut self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let lib = Arc::clone(&self.store.read(cx).library);
        let revision = self.store.read(cx).revision;
        let ranks = self.rankings.get_or_insert_with(|| Rankings {
            revision: revision.wrapping_sub(1),
            artists: Vec::new(),
        });
        if ranks.revision != revision {
            ranks.artists = lib
                .artists
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let plays = a
                        .albums
                        .iter()
                        .flat_map(|id| &lib.albums[id.0].tracks)
                        .map(|&t| u64::from(lib.tracks[t].play_count))
                        .sum();
                    (i, plays)
                })
                .collect();
            ranks
                .artists
                .sort_by_key(|&(i, n)| std::cmp::Reverse((n, lib.artists[i].track_count)));
            ranks.artists.truncate(20);
            ranks.revision = revision;
        }
        let p = crate::theme::palette(cx);
        let rows = ranks.artists.iter().map(|&(i, n)| {
            let a = &lib.artists[i];
            let router = self.router.clone();
            let image = a
                .albums
                .first()
                .and_then(|id| album_cover(&lib, id.0, Quality::fit(40., window), window, cx));
            let sub = if n == 0 {
                songs(a.track_count)
            } else {
                crate::views::page::count_label(n as usize, "play", "plays")
            };
            div()
                .id(("playlist-artist", i))
                .flex()
                .items_center()
                .p(px(6.))
                .gap(px(10.))
                .rounded(px(RADIUS_ROW))
                .cursor_pointer()
                .hover(move |d| d.bg(p.bg3))
                .on_click(move |_, _, cx| router.update(cx, |r, cx| r.go(Route::Artist(i), cx)))
                .child(tile(p, image, &a.name, 40.))
                .child(label(
                    p,
                    Arc::clone(&a.name).into(),
                    format!(
                        "{sub} · {}",
                        crate::views::page::count_label(a.albums.len(), "album", "albums")
                    ),
                ))
        });
        div()
            .flex_none()
            .w(px(width))
            .h_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(p.line)
            .px(px(10.))
            .pt(px(8.))
            .when(!lib.artists.is_empty(), |d| {
                d.child(section(p, "Top artists").mb(px(4.))).child(
                    div().flex_1().min_h_0().flex().flex_col().child(rail(
                        "playlist-artists",
                        &self.artist_scroll,
                        div().children(rows),
                    )),
                )
            })
    }
}
