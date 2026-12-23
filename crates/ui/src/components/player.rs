//! The player bar along the bottom: now playing, transport, seek bar and toggles.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use overture_playback::Repeat;

use crate::{
    assets::Icon,
    components::{
        artwork::cover, controls::inset_key, disc::Disc, glass, scrubber::Scrubber, volume::Volume,
    },
    covers::{Quality, player_cover, track_cover},
    nav::{Panel, Route, Router},
    store::Store,
    theme::palette,
    tokens::{BAR_ART, PLAY_BUTTON, TRANSPORT_BUTTON},
};

/// Largest jacket beside the title, in pixels.
const ART: f32 = 84.0;
/// Space between the jacket and the title.
const ART_GAP: f32 = 14.0;
/// Space between the title and the artist line.
const LINE_GAP: f32 = 2.0;
/// Narrowest window that shows every control in the bar.
const FULL_MIN_WIDTH: f32 = 960.0;
/// Narrowest window that shows the now-playing title beside the jacket.
const COMPACT_MIN_WIDTH: f32 = 660.0;

/// Narrowest the seek bar shrinks.
const SCRUBBER_MIN: f32 = 140.0;
/// Narrowest the seek bar shrinks in a [`Fit::Narrow`] bar.
const SCRUBBER_MIN_NARROW: f32 = 100.0;
/// Space between the bar's blocks.
const GAP: f32 = 16.0;
/// Padding above the bar's content.
const PAD_TOP: f32 = 8.0;
/// Padding beside the bar's content.
const PAD_X: f32 = 18.0;
/// Padding left of the jacket.
const PAD_LEFT: f32 = 12.0;
/// Padding below the bar's content.
const PAD_BOTTOM: f32 = 7.0;
/// Size of the now-playing title.
const TITLE_TEXT: f32 = 14.5;
/// Size of the now-playing artist line.
const ARTIST_TEXT: f32 = 12.5;
/// Weight of the now-playing title.
const TITLE_WEIGHT: FontWeight = FontWeight::SEMIBOLD;
/// Glyph size on the bar's engraved keys, as a share of a key's diameter.
const KEY_GLYPH: f32 = 0.54;
/// Size of the three transport keys relative to the base button.
const SKIP_SCALE: f32 = 1.15;
/// Size of the secondary engraved keys relative to the base button.
const KEY_SCALE: f32 = 0.78;
/// Glyph size on the transport keys, as a share of a key's diameter.
const SKIP_GLYPH: f32 = 0.56;
/// Width of the sunken rim around the jacket.
const ART_RIM: f32 = 3.0;
/// Corner radius of the rim around a square jacket.
const ART_CORNER: f32 = 9.0;
/// Height of the seek bar's row under the controls.
const SCRUB_ROW: f32 = crate::components::scrubber::SCRUBBER_HEIGHT;
/// Space between the controls row and the seek bar.
const ROW_GAP: f32 = 10.0;
/// Height of the divider between playback and panel toggles.
const DIVIDER: f32 = 20.0;

/// How much of the bar fits in the window's width.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Fit {
    /// Everything, with the full now-playing block.
    Full,
    /// No cast or mini-player buttons, and a narrower now-playing block.
    Compact,
    /// Also no lyrics button, and only the jacket for now playing.
    Narrow,
}

impl Fit {
    /// The fit for a window `width` pixels wide.
    fn for_width(width: f32) -> Self {
        if width >= FULL_MIN_WIDTH {
            Self::Full
        } else if width >= COMPACT_MIN_WIDTH {
            Self::Compact
        } else {
            Self::Narrow
        }
    }

    /// Whether the title and artist show beside the jacket.
    fn shows_title(self) -> bool {
        self != Self::Narrow
    }

    /// Narrowest the seek bar shrinks.
    fn scrubber_min(self) -> f32 {
        match self {
            Self::Full | Self::Compact => SCRUBBER_MIN,
            Self::Narrow => SCRUBBER_MIN_NARROW,
        }
    }
}

/// The bar along the bottom of the window.
pub struct Player {
    store: Entity<Store>,
    router: Entity<Router>,
    scrubber: Entity<Scrubber>,
    volume: Entity<Volume>,
    disc: Entity<Disc>,
}

impl std::fmt::Debug for Player {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Player").finish_non_exhaustive()
    }
}

impl Player {
    /// A player bar for `store` that opens pages through `router`.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        let scrubber = cx.new(|cx| Scrubber::new(store.clone(), cx));
        let volume = cx.new(|cx| Volume::new(store.clone(), cx));
        let disc = cx.new(|_| Disc::default());
        Self {
            store,
            router,
            scrubber,
            volume,
            disc,
        }
    }
}

impl Render for Player {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let store = self.store.read(cx);
        let library = Arc::clone(&store.library);
        let player = store.player;
        let as_disc = store.config.bar_art == 0;
        let current = store.current_index();
        let source = current
            .and_then(|_| store.playing_cover_source())
            .map(std::path::Path::to_path_buf);
        let panel = self.router.read(cx).panel;
        // On playlists the directory column takes the bar's left edge.
        let side_width = if matches!(
            self.router.read(cx).route,
            Route::Playlists | Route::Playlist(_) | Route::SmartPlaylist(_)
        ) {
            crate::layout::playlist_sidebar_width(window)
        } else {
            0.0
        };
        let metrics = crate::layout::LayoutMetrics::current(window, &store.config);
        let available = f32::from(crate::layout::viewport(window).width) - side_width;
        let fit = Fit::for_width(available);
        let small = available < 720.;
        let tight = metrics.player <= 102.0;
        let pad_top = if tight {
            6.0
        } else if metrics.player >= 134.0 {
            10.0
        } else {
            PAD_TOP
        };
        let pad_bottom = if tight {
            5.0
        } else if metrics.player <= 112.0 {
            6.0
        } else {
            PAD_BOTTOM
        };
        let row_gap = if tight {
            6.0
        } else if metrics.player <= 112.0 {
            8.0
        } else {
            ROW_GAP
        };
        // Height of the controls row; the seek bar takes the rest of the bar.
        let row = (metrics.player - pad_top - pad_bottom - SCRUB_ROW - row_gap).max(34.0);
        let control = metrics
            .scale
            .min((available / 1000.).clamp(0.78, 1.25))
            .min((metrics.player - 10.) / PLAY_BUTTON);
        let art = row
            .min(if fit == Fit::Narrow { BAR_ART } else { ART })
            .round();
        let art_gap = if fit == Fit::Full { ART_GAP } else { 10.0 };
        let title_text = if tight { 13.5 } else { TITLE_TEXT };
        let artist_text = if tight { 11.5 } else { ARTIST_TEXT };
        let radii = gpui::component::window_corner_radii(window, cx);
        let light = glass::is_light(&palette);
        // The jacket sits in a shallow well, so it shrinks by the well's rim.
        let art_rim = if art < 44.0 { 2.5 } else { ART_RIM };
        let jacket = (art - 2.0 * art_rim).max(24.0);
        let well = |content: gpui::AnyElement| {
            glass::sunk(div(), light)
                .size(px(art))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(if as_disc { art / 2.0 } else { ART_CORNER }))
                .child(content)
        };

        let info = {
            // The queue's first track stands in before anything plays, so the
            // jacket and title are there from the first queue, like the web bar.
            let index = current.or_else(|| {
                self.store
                    .read(cx)
                    .queue()
                    .tracks()
                    .first()
                    .and_then(|id| library.index_of(*id))
            });
            index.map(|index| {
                let track = &library.tracks[index];
                let album = library.album_of.get(index).copied();
                let router = self.router.clone();
                div()
                    .id("now-playing")
                    .flex()
                    .items_center()
                    .gap(px(art_gap))
                    .min_w(px(0.0))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        if let Some(album) = album {
                            router.update(cx, |router, cx| router.go(Route::Album(album), cx));
                        }
                    })
                    .child({
                        let scale = window.scale_factor();
                        let quality = Quality::for_physical_edge(jacket * scale);
                        let image = match source.as_deref() {
                            Some(path) => player_cover(path, quality, window, cx),
                            None => track_cover(&library, index, quality, window, cx),
                        };
                        well(if as_disc {
                            self.disc.update(cx, |disc, cx| {
                                disc.set(image, jacket, player.playing, scale, cx);
                            });
                            self.disc.clone().into_any_element()
                        } else {
                            // Lets go of the disc's rotated copies while it is not shown.
                            self.disc.update(cx, |disc, cx| disc.clear(jacket, cx));
                            cover(image, jacket, ART_CORNER - art_rim, &palette)
                        })
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(if tight { 2.0 } else { LINE_GAP }))
                            .line_height(gpui::relative(1.25))
                            .when(!fit.shows_title(), |text| text.hidden())
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(title_text))
                                    .font_weight(TITLE_WEIGHT)
                                    .child(SharedString::from(Arc::clone(&track.title))),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(crate::layout::font(artist_text))
                                    .text_color(palette.fg2)
                                    .child(SharedString::from(Arc::clone(&track.artist))),
                            ),
                    )
            })
        };
        // The jacket and title stay on screen before anything plays, like the web bar.
        let info = info.unwrap_or_else(|| {
            div()
                .id("now-playing-empty")
                .flex()
                .items_center()
                .gap(px(art_gap))
                .min_w(px(0.0))
                .child({
                    self.disc.update(cx, |disc, cx| disc.clear(jacket, cx));
                    well(if as_disc {
                        self.disc.clone().into_any_element()
                    } else {
                        cover(None, jacket, ART_CORNER - art_rim, &palette)
                    })
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap(px(if tight { 2.0 } else { LINE_GAP }))
                        .line_height(gpui::relative(1.25))
                        .when(!fit.shows_title(), |text| text.hidden())
                        .child(
                            div()
                                .truncate()
                                .text_size(crate::layout::font(title_text))
                                .font_weight(TITLE_WEIGHT)
                                .text_color(palette.fg2)
                                .child("Not playing"),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(crate::layout::font(artist_text))
                                .text_color(palette.fg2)
                                .child("—"),
                        ),
                )
        });

        let store = self.store.clone();
        let skip_edge = (TRANSPORT_BUTTON * SKIP_SCALE * control)
            .clamp(34.0, 54.0)
            .min((row - 6.0).max(28.0))
            .round();
        let key_edge = (TRANSPORT_BUTTON * KEY_SCALE * control)
            .clamp(26.0, 34.0)
            .min((row - 8.0).max(26.0))
            .round();
        self.volume
            .update(cx, |volume, cx| volume.set_edge(key_edge, cx));
        let transport_button =
            |id: &'static str, glyph: Icon, action: fn(&mut Store, &mut Context<Store>)| {
                let store = store.clone();
                let glyph_size = (skip_edge * SKIP_GLYPH).round();
                inset_key(id, glyph, skip_edge, glyph_size, false, &palette)
                    .rounded_full()
                    .bg(palette.bg3)
                    .hover(move |style| style.bg(palette.bg4))
                    .on_click(move |_, _, cx| store.update(cx, action))
            };
        let transport = div()
            .flex()
            .items_center()
            .gap(px(if fit == Fit::Full { 10.0 } else { 6.0 }))
            .flex_none()
            .child(transport_button("previous", Icon::Prev, Store::previous))
            .child(transport_button(
                "play",
                if player.playing {
                    Icon::PauseLine
                } else {
                    Icon::PlayLine
                },
                Store::toggle,
            ))
            .child(transport_button("next", Icon::Next, Store::next));

        let favorite = current.is_some_and(|index| library.tracks[index].favorite);
        let id = current.map(|index| library.tracks[index].id);
        let key = |id: &'static str, glyph: Icon, on: bool| {
            inset_key(
                id,
                glyph,
                key_edge,
                (key_edge * KEY_GLYPH).round(),
                on,
                &palette,
            )
        };
        let panel_button = |id: &'static str, glyph: Icon, which: Panel| {
            let router = self.router.clone();
            key(id, glyph, panel == Some(which)).on_click(move |_, _, cx| {
                router.update(cx, |router, cx| router.toggle_panel(which, cx));
            })
        };
        let favorite = {
            let store = store.clone();
            key(
                "favorite",
                if favorite {
                    Icon::Heart
                } else {
                    Icon::HeartOutline
                },
                favorite,
            )
            .on_click(move |_, _, cx| {
                if let Some(id) = id {
                    store.update(cx, |store, cx| store.toggle_favorite(id, cx));
                }
            })
        };
        // A groove cut into the bar: a dark line with a lit one beside it.
        let divider = glass::groove(light)
            .h(px(DIVIDER.min((key_edge * 0.7).round())))
            .mx(px(if small { 2.0 } else { 4.0 }));
        let toggles = div()
            .flex()
            .items_center()
            .gap(px(if small {
                4.0
            } else if fit == Fit::Compact {
                6.0
            } else {
                8.0
            }))
            .flex_none()
            .child(key("shuffle", Icon::Shuffle, player.shuffle).on_click({
                let store = store.clone();
                move |_, _, cx| store.update(cx, Store::toggle_shuffle)
            }))
            .child(
                key(
                    "repeat",
                    if player.repeat == Repeat::One {
                        Icon::RepeatOne
                    } else {
                        Icon::Repeat
                    },
                    player.repeat != Repeat::Off,
                )
                .on_click({
                    let store = store.clone();
                    move |_, _, cx| store.update(cx, Store::cycle_repeat)
                }),
            )
            .child(favorite)
            .child(self.volume.clone())
            .child(divider)
            .when(fit != Fit::Narrow, |toggles| {
                toggles.child(panel_button("lyrics", Icon::Lyrics, Panel::Lyrics))
            })
            .child(panel_button("queue", Icon::Queue, Panel::Queue))
            .when(fit == Fit::Full, |toggles| {
                toggles.child(key("cast", Icon::Cast, false)).child(key(
                    "mini-player",
                    Icon::Mini,
                    false,
                ))
            });

        let side = |left: bool| {
            // Equal shares on both sides keep the transport centered in the bar.
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .when(!left, |side| side.justify_end())
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(row_gap))
            // The hairline takes one pixel of the top padding, and keeps the bar
            // apart from a dock of the same color above it.
            .pt(px(pad_top - 1.))
            .border_t_1()
            .border_color(palette.line)
            .pl(px(if small { 8. } else { PAD_LEFT }))
            .pr(px(if small { 10. } else { PAD_X }))
            .pb(px(pad_bottom))
            .w_full()
            .h(px(metrics.player))
            .bg(palette.bg2)
            // Follows the window's lower corners; on playlists the directory holds the left one.
            .rounded_bl(if side_width > 0.0 {
                px(0.0)
            } else {
                radii.bottom_left
            })
            .rounded_br(radii.bottom_right)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(row))
                    .gap(px(if small { 8. } else { GAP }))
                    .child(side(true).child(info))
                    .child(transport)
                    .child(side(false).child(toggles)),
            )
            .child(
                div()
                    .w_full()
                    .h(px(SCRUB_ROW))
                    .min_w(px(if small { 64. } else { fit.scrubber_min() }))
                    .child(self.scrubber.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_drops_controls_as_the_window_narrows() {
        assert_eq!(Fit::for_width(1600.0), Fit::Full);
        assert_eq!(Fit::for_width(FULL_MIN_WIDTH), Fit::Full);
        assert_eq!(Fit::for_width(FULL_MIN_WIDTH - 1.0), Fit::Compact);
        assert_eq!(Fit::for_width(COMPACT_MIN_WIDTH), Fit::Compact);
        assert_eq!(Fit::for_width(COMPACT_MIN_WIDTH - 1.0), Fit::Narrow);
        assert!(Fit::Compact.shows_title());
        assert!(!Fit::Narrow.shows_title());
        assert!(Fit::Narrow.scrubber_min() < Fit::Full.scrubber_min());
    }
}
