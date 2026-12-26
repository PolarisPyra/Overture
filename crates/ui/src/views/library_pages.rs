//! Songs list, search results, and settings pages.

// Rust guideline compliant 2026-10-09

use std::{cell::Cell, rc::Rc, sync::Arc};

use gpui::{
    Context, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Render, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use overture_system::Theme;

use crate::{
    assets::{Icon, icon},
    components::{
        controls::{empty, switch},
        song_table::{self, SongRows},
        ticks::tick_slider,
    },
    kit::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    nav::{Route, Router},
    store::Store,
    theme::palette,
    tokens::PAGE_BOTTOM,
    views::{
        page::{header, list_scroll_area, page_frame, play_actions},
        settings,
    },
};

/// Height of the spectrum under the now-playing cover.
const SPECTRUM_HEIGHT: f32 = 64.0;
/// Space between the track's text and the spectrum.
const SPECTRUM_GAP: f32 = 16.0;

/// Lyric text sizes offered in settings, in points.
const LYRIC_SIZES: [(&str, f32); 4] = [
    ("Small", 16.0),
    ("Medium", 20.0),
    ("Large", 24.0),
    ("Extra large", 30.0),
];

/// The Lyrics section of the settings page.
fn lyrics_settings(
    store: &Entity<Store>,
    lyrics: overture_system::settings::LyricsSettings,
    compact: bool,
    palette: &crate::theme::Palette,
    cx: &mut gpui::App,
) -> gpui::AnyElement {
    use overture_system::settings::LyricsAlignment;

    let row =
        |label: &'static str, note: Option<&'static str>, control: gpui::AnyElement| {
            div()
                .flex()
                .when(compact, |r| r.flex_col())
                .when(!compact, |r| r.items_center().justify_between())
                .gap(px(if compact { 8.0 } else { 20.0 }))
                .py(px(12.0))
                .border_t_1()
                .border_color(palette.line)
                .child(
                    div()
                        .when(!compact, |d| d.flex_1())
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(label)
                        .when_some(note, |d, note| {
                            d.child(
                                div()
                                    .text_size(crate::layout::font(13.0))
                                    .text_color(palette.fg2)
                                    .child(note),
                            )
                        }),
                )
                .child(control)
        };
    let toggle =
        |id: &'static str, on: bool, change: fn(&mut overture_system::settings::LyricsSettings)| {
            let store = store.clone();
            switch(id, on, palette, move |cx| {
                store.update(cx, |store, cx| store.set_lyrics_settings(change, cx));
            })
        };

    let synced = toggle("lyrics-synced-toggle", lyrics.show_synced, |l| {
        l.show_synced = !l.show_synced;
    });
    let follow = toggle("lyrics-follow-toggle", lyrics.auto_scroll, |l| {
        l.auto_scroll = !l.auto_scroll;
    });
    let online = toggle("lyrics-online-toggle", lyrics.fetch_online, |l| {
        l.fetch_online = !l.fetch_online;
    });
    let prefer_synced = toggle("lyrics-prefer-synced-toggle", lyrics.prefer_synced, |l| {
        l.prefer_synced = !l.prefer_synced;
    });

    let alignment_name = |alignment| match alignment {
        LyricsAlignment::Left => "Left",
        LyricsAlignment::Center => "Center",
        LyricsAlignment::Right => "Right",
    };
    let align_store = store.clone();
    let current_alignment = lyrics.alignment;
    let alignment = select(
        "lyrics-alignment",
        alignment_name(current_alignment),
        136.0,
        palette,
        cx,
        move |mut menu, _, _| {
            for choice in [
                LyricsAlignment::Left,
                LyricsAlignment::Center,
                LyricsAlignment::Right,
            ] {
                let store = align_store.clone();
                menu = menu.item(
                    PopupMenuItem::new(alignment_name(choice))
                        .checked(choice == current_alignment)
                        .on_click(move |_, _, cx| {
                            store.update(cx, |store, cx| {
                                store.set_lyrics_settings(|l| l.alignment = choice, cx);
                            });
                        }),
                );
            }
            menu
        },
    );

    let current_size = lyrics.font_size();
    let size_name = LYRIC_SIZES
        .iter()
        .min_by(|a, b| {
            (a.1 - current_size)
                .abs()
                .total_cmp(&(b.1 - current_size).abs())
        })
        .map_or("Medium", |size| size.0);
    let size_store = store.clone();
    let size = select(
        "lyrics-size",
        size_name,
        136.0,
        palette,
        cx,
        move |mut menu, _, _| {
            for (name, points) in LYRIC_SIZES {
                let store = size_store.clone();
                menu = menu.item(
                    PopupMenuItem::new(name)
                        .checked(name == size_name)
                        .on_click(move |_, _, cx| {
                            store.update(cx, |store, cx| {
                                store.set_lyrics_settings(|l| l.font_size = points, cx);
                            });
                        }),
                );
            }
            menu
        },
    );

    div()
        .w_full()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .max_w(px(820.0))
        .gap(px(4.0))
        .child(
            div()
                .mb(px(4.0))
                .text_size(crate::layout::font(18.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child("Lyrics"),
        )
        .child(row(
            "Highlight words as they are sung",
            Some("Turn off to show synced lyrics as plain text."),
            synced,
        ))
        .child(row(
            "Follow the current line",
            Some("Scrolls the lyrics along with the song."),
            follow,
        ))
        .child(row("Alignment", None, alignment))
        .child(row("Text size", None, size))
        .child(row(
            "Look for lyrics online",
            Some("Searches for songs that have no lyrics in their tags or next to the file."),
            online,
        ))
        .child(row(
            "Prefer synced lyrics",
            Some("Looks online for timed lyrics even when a song has plain ones."),
            prefer_synced,
        ))
        .into_any_element()
}

/// Names of [`crate::theme::ACCENTS`], in the same order.
const ACCENT_NAMES: [&str; 8] = [
    "Blue", "Violet", "Pink", "Red", "Orange", "Yellow", "Green", "Cyan",
];

/// A settings select: shows the current choice and opens a menu of choices below it.
/// Height of a button or dropdown in settings.
pub(crate) const CONTROL_HEIGHT: f32 = 46.0;
/// Width a settings dropdown gains over the width its caller asks for.
const SELECT_GROWTH: f32 = 28.0;
/// Padding beside the label of a settings button.
pub(crate) const BUTTON_PAD_X: f32 = 20.0;
/// Padding above and below the label of a settings button.
const BUTTON_PAD_Y: f32 = 13.0;

pub(crate) fn select(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    width: f32,
    palette: &crate::theme::Palette,
    _cx: &mut gpui::App,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> gpui::AnyElement {
    let hover_bg = palette.bg4;
    div()
        .id(id)
        .role(Role::Button)
        .cursor_pointer()
        .flex()
        .items_center()
        .bg(palette.bg3)
        .text_color(palette.fg)
        .hover(move |style| style.bg(hover_bg))
        .active(move |style| style.bg(hover_bg))
        .h(px(CONTROL_HEIGHT))
        .w(px(width + SELECT_GROWTH))
        .px(px(16.0))
        .rounded(px(8.0))
        .child(
            div()
                .text_size(crate::layout::font(crate::tokens::TEXT))
                .flex_1()
                .flex()
                .items_center()
                .justify_between()
                .child(label.into())
                .child(icon(Icon::CaretDown, 14.0, palette.fg2)),
        )
        .dropdown_menu(move |menu, window, cx| {
            build(menu.min_w(px(width + SELECT_GROWTH)), window, cx)
        })
        .into_any_element()
}

/// Library pages that show tracks, search results, or preferences.
pub struct LibraryPage {
    store: Entity<Store>,
    router: Entity<Router>,
    settings_scroll: gpui::ScrollHandle,
    songs_list: UniformListScrollHandle,
    search_list: UniformListScrollHandle,
    settings_section: usize,
    /// Whether the albums-per-row slider is being dragged.
    columns_drag: Rc<Cell<bool>>,
    /// Cached `(0..tracks.len())` slice, keyed by library revision.
    all_tracks: Option<(u64, Arc<[usize]>)>,
    /// Cached search result track indices, keyed by `(revision, query)`.
    search_cache: Option<(u64, String, Arc<[usize]>)>,
    /// The last tracks sorted for the songs table: input, sort, revision, output.
    sorted: Option<SortedTracks>,
    /// Serial of the last [`crate::nav::Reveal`] the songs table scrolled to.
    revealed: u64,
    /// Spectrum under the now-playing cover.
    visualizer: Entity<crate::components::visualizer::Visualizer>,
    /// Sliders of the Equalizer settings.
    eq_editor: Entity<settings::EqEditor>,
}

/// Tracks in table order, kept until their input or sort changes.
struct SortedTracks {
    input: Arc<[usize]>,
    sort: Option<overture_system::SongSort>,
    revision: u64,
    output: Arc<[usize]>,
}

impl std::fmt::Debug for LibraryPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LibraryPage").finish_non_exhaustive()
    }
}

impl LibraryPage {
    /// Creates a page that follows the shared route and library.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        let visualizer = gpui::AppContext::new(cx, |cx| {
            crate::components::visualizer::Visualizer::new(store.clone(), cx)
        });
        let eq_editor =
            gpui::AppContext::new(cx, |cx| settings::EqEditor::new(store.clone(), cx));
        Self {
            store,
            router,
            visualizer,
            eq_editor,
            settings_scroll: gpui::ScrollHandle::new(),
            songs_list: UniformListScrollHandle::new(),
            search_list: UniformListScrollHandle::new(),
            settings_section: 0,
            columns_drag: Rc::default(),
            all_tracks: None,
            search_cache: None,
            sorted: None,
            revealed: 0,
        }
    }

    fn all_track_indices(&mut self, revision: u64, count: usize) -> Arc<[usize]> {
        if let Some((cached_rev, ref cached)) = self.all_tracks
            && cached_rev == revision
            && cached.len() == count
        {
            return Arc::clone(cached);
        }
        let indices: Arc<[usize]> = (0..count).collect::<Vec<_>>().into();
        self.all_tracks = Some((revision, Arc::clone(&indices)));
        indices
    }

    fn tracks(
        &mut self,
        indices: Arc<[usize]>,
        title: &str,
        is_search: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let state = self.store.read(cx);
        let sort = state.config.songs_table.sort;
        let revision = state.revision;
        let fresh = self.sorted.as_ref().is_some_and(|sorted| {
            sorted.sort == sort
                && sorted.revision == revision
                && Arc::ptr_eq(&sorted.input, &indices)
        });
        if !fresh {
            self.sorted = Some(SortedTracks {
                output: song_table::sorted(&state.library, &indices, sort),
                input: Arc::clone(&indices),
                sort,
                revision,
            });
        }
        let ordered = self
            .sorted
            .as_ref()
            .map_or_else(|| Arc::clone(&indices), |sorted| Arc::clone(&sorted.output));
        let list_handle = if is_search {
            &self.search_list
        } else {
            &self.songs_list
        };
        // A song picked from the search field scrolls into the middle of the list.
        if let Some(reveal) = self
            .router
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
                list_handle.scroll_to_item(position, ScrollStrategy::Center);
            }
        }
        let table = state.config.songs_table.clone();
        let rows = SongRows::new(Arc::clone(&ordered), window, &self.store, &self.router, cx);
        let palette = palette(cx);
        if indices.is_empty() {
            return page_frame(window)
                .child(header(title, Some("0 songs".into()), div(), &palette))
                .child(
                    empty(
                        Icon::Song,
                        "No songs yet",
                        "Choose a music folder in Settings to scan your library.",
                        &palette,
                    )
                    .flex_1(),
                )
                .into_any_element();
        }
        let list_id = if is_search {
            "library-search-tracks"
        } else {
            "library-tracks"
        };
        page_frame(window)
            .child(header(
                title,
                Some(format!("{} songs", indices.len()).into()),
                play_actions("songs", &ordered, &self.store, &palette),
                &palette,
            ))
            .child(song_table::header(&rows, &table, &palette, &self.store))
            .child(list_scroll_area(
                uniform_list(list_id, indices.len(), move |range, window, cx| {
                    rows.render(range, window, cx)
                })
                .track_scroll(self.router.read(cx).scroll.bind(list_handle))
                .size_full()
                .pb(px(PAGE_BOTTOM)),
            ))
            .into_any_element()
    }

    fn settings(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let palette = palette(cx);
        let config = self.store.read(cx).config.clone();
        const SECTIONS: [&str; 13] = [
            "Appearance",
            "Styles",
            "Playback",
            "Equalizer",
            "Output",
            "Library",
            "Lyrics",
            "Offline & cache",
            "Play on",
            "Window",
            "Device sync",
            "Shortcuts",
            "Updates",
        ];
        let active = self.settings_section.min(SECTIONS.len() - 1);
        let width = crate::layout::content_width(window, self.router.read(cx));
        let compact = width < 850. || (config.text_scale > 110 && width < 1050.);
        let stacked_nav = width < 590.;
        let store = self.store.clone();
        let section_page = cx.entity();
        let section_links = SECTIONS.iter().enumerate().map(|(index, title)| {
            let page = section_page.clone();
            let link_store = self.store.clone();
            div()
                .id(gpui::ElementId::NamedInteger(
                    "settings-section".into(),
                    index as u64,
                ))
                .when(!stacked_nav, |d| d.w_full())
                .px(px(if stacked_nav { 12.0 } else { 16.0 }))
                .py(px(if stacked_nav { 8.0 } else { 12.0 }))
                .rounded(px(8.0))
                .text_color(if index == active {
                    palette.fg
                } else {
                    palette.fg2
                })
                .bg(if index == active {
                    palette.accent.alpha(0.14)
                } else {
                    gpui::Hsla::transparent_black()
                })
                .cursor_pointer()
                .hover(|style| style.bg(palette.bg3))
                .child(*title)
                .on_click(move |_, _, cx| {
                    page.update(cx, |page, cx| {
                        page.settings_section = index;
                        cx.notify();
                    });
                    // These panes show what is on the machine right now.
                    link_store.update(cx, |store, cx| match *title {
                        "Output" => store.refresh_output_devices(cx),
                        "Offline & cache" => store.refresh_cache_usage(cx),
                        _ => {}
                    });
                })
        });
        let section_title = SECTIONS[active];
        let kit = settings::Kit {
            store: &self.store,
            palette: &palette,
            compact,
        };
        let settings_pane = if section_title == "Appearance" {
            let theme_name = match config.theme {
                Theme::Dark => "Dark",
                Theme::Black => "Black",
                Theme::Light => "Light",
            };
            let theme_store = store.clone();
            let current_theme = config.theme;
            let theme_control = select(
                "appearance-theme",
                theme_name,
                136.0,
                &palette,
                cx,
                move |mut menu, _, _| {
                    for (label, theme) in [
                        ("Dark", Theme::Dark),
                        ("Black", Theme::Black),
                        ("Light", Theme::Light),
                    ] {
                        let store = theme_store.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(theme == current_theme)
                                .on_click(move |_, _, cx| {
                                    store.update(cx, |store, cx| store.set_surfaces(theme, cx))
                                }),
                        );
                    }
                    menu
                },
            );
            let accent_store = store.clone();
            let accent_control = div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child({
                    let accent = config.accent;
                    let label = crate::theme::ACCENTS
                        .iter()
                        .position(|color| *color == accent)
                        .map_or("Custom", |i| ACCENT_NAMES[i]);
                    select(
                        "accent-mode",
                        label,
                        146.0,
                        &palette,
                        cx,
                        move |mut menu, _, _| {
                            for (&hex, &name) in
                                crate::theme::ACCENTS.iter().zip(ACCENT_NAMES.iter())
                            {
                                let store = accent_store.clone();
                                menu = menu.item(
                                    PopupMenuItem::element(move |_, _| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(10.0))
                                            .child(
                                                div()
                                                    .size(px(12.0))
                                                    .rounded(px(3.0))
                                                    .bg(crate::theme::color(hex)),
                                            )
                                            .child(name)
                                    })
                                    .checked(hex == accent)
                                    .on_click(
                                        move |_, _, cx| {
                                            store.update(cx, |store, cx| store.set_accent(hex, cx))
                                        },
                                    ),
                                );
                            }
                            menu
                        },
                    )
                })
                .child(
                    div()
                        .size(px(CONTROL_HEIGHT))
                        .p(px(6.0))
                        .rounded(px(8.0))
                        .bg(palette.bg3)
                        .child(
                            div()
                                .size_full()
                                .rounded(px(3.0))
                                .bg(crate::theme::color(config.accent)),
                        ),
                );
            let choice = |id: &'static str,
                          options: &'static [(u8, &'static str)],
                          current: u8,
                          apply: fn(&mut overture_system::Config, u8),
                          cx: &mut gpui::App| {
                let target = store.clone();
                let label = options
                    .iter()
                    .find(|o| o.0 == current)
                    .unwrap_or(&options[0])
                    .1;
                select(id, label, 180., &palette, cx, move |mut menu, _, _| {
                    for &(value, name) in options {
                        let target = target.clone();
                        menu =
                            menu.item(PopupMenuItem::new(name).checked(value == current).on_click(
                                move |_, _, cx| {
                                    target.update(cx, |s, cx| {
                                        s.change_sizing(|c| apply(c, value), cx)
                                    })
                                },
                            ));
                    }
                    menu
                })
            };
            let scale = choice(
                "interface-scale",
                &[
                    (0, "Auto"),
                    (80, "80%"),
                    (90, "90%"),
                    (100, "100%"),
                    (110, "110%"),
                    (125, "125%"),
                    (150, "150%"),
                ],
                config.ui_scale,
                |c, v| c.ui_scale = v,
                cx,
            );
            let density = choice(
                "interface-density",
                &[(0, "Compact"), (1, "Comfortable"), (2, "Spacious")],
                config.density,
                |c, v| c.density = v,
                cx,
            );
            let text = choice(
                "text-scale",
                &[(90, "90%"), (100, "100%"), (110, "110%"), (125, "125%")],
                config.text_scale,
                |c, v| c.text_scale = v,
                cx,
            );
            let bar_art = choice(
                "bar-art",
                &[(0, "Spinning CD"), (1, "Album cover")],
                config.bar_art,
                |c, v| c.bar_art = v,
                cx,
            );
            let reset_store = store.clone();
            let reset = div()
                .id("reset-sizing")
                .role(Role::Button)
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .h(px(CONTROL_HEIGHT))
                .px(px(BUTTON_PAD_X))
                .rounded(px(8.0))
                .bg(palette.bg3)
                .text_color(palette.fg)
                .border_1()
                .border_color(palette.line)
                .hover(move |style| style.bg(palette.bg4))
                .active(move |style| style.bg(palette.bg4))
                .text_size(crate::layout::font(crate::tokens::TEXT))
                .child("Reset to defaults")
                .on_click(move |_, _, cx| {
                    reset_store.update(cx, |s, cx| {
                        s.change_sizing(
                            |c| {
                                let defaults = overture_system::Config::default();
                                c.ui_scale = defaults.ui_scale;
                                c.text_scale = defaults.text_scale;
                                c.density = defaults.density;
                                c.album_columns = defaults.album_columns;
                            },
                            cx,
                        )
                    });
                });
            const FEWEST_COLUMNS: u8 = 4;
            const MOST_COLUMNS: u8 = 24;
            let metrics = crate::layout::LayoutMetrics::current(window, &config);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "album grid columns always fit in a u8"
            )]
            let auto_columns = (super::page::Grid::albums(width, 0, metrics).columns as u8)
                .clamp(FEWEST_COLUMNS, MOST_COLUMNS);
            let chosen_columns = if config.album_columns == 0 {
                0
            } else {
                config.album_columns.clamp(FEWEST_COLUMNS, MOST_COLUMNS)
            };
            let effective_columns = if chosen_columns == 0 {
                auto_columns
            } else {
                chosen_columns
            };
            let column_labels: Vec<SharedString> = std::iter::once(SharedString::from("Auto"))
                .chain((FEWEST_COLUMNS..=MOST_COLUMNS).map(|columns| {
                    if columns % 4 == 0 && columns >= 8 {
                        columns.to_string().into()
                    } else {
                        SharedString::from("")
                    }
                }))
                .collect();
            let chosen_stop = if chosen_columns == 0 {
                0
            } else {
                usize::from(chosen_columns - FEWEST_COLUMNS) + 1
            };
            let columns_store = store.clone();
            let slider = tick_slider(
                "album-columns",
                &column_labels,
                chosen_stop,
                &self.columns_drag,
                &palette,
                move |stop, _, cx| {
                    columns_store.update(cx, |store, cx| {
                        // The stop index is at most 21, so it fits in a u8.
                        #[expect(clippy::cast_possible_truncation, reason = "stop <= 21")]
                        let columns = if stop == 0 {
                            0
                        } else {
                            FEWEST_COLUMNS + (stop - 1) as u8
                        };
                        store.set_album_columns(columns, cx);
                    });
                },
            );
            let auto_store = store.clone();
            let dec_store = store.clone();
            let inc_store = store.clone();
            let is_auto = chosen_columns == 0;
            let can_dec = is_auto || chosen_columns > FEWEST_COLUMNS;
            let can_inc = is_auto || chosen_columns < MOST_COLUMNS;
            let readout = if is_auto {
                format!("Auto ({auto_columns})")
            } else {
                format!("{chosen_columns} per row")
            };
            let step_button = |id: &'static str, label: &'static str, enabled: bool| {
                div()
                    .id(id)
                    .size(px(26.0))
                    .rounded(px(6.0))
                    .bg(palette.bg3)
                    .border_1()
                    .border_color(palette.line)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(crate::layout::font(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.fg)
                    .when(enabled, |btn| {
                        btn.cursor_pointer().hover(|style| style.bg(palette.bg4))
                    })
                    .when(!enabled, |btn| btn.opacity(0.4))
                    .child(label)
            };
            let columns_control = div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .px(px(18.0))
                        .child(
                            div()
                                .id("album-columns-auto")
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded(px(6.0))
                                .flex()
                                .items_center()
                                .text_size(crate::layout::font(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .bg(if is_auto { palette.accent } else { palette.bg3 })
                                .text_color(if is_auto {
                                    palette.on_accent
                                } else {
                                    palette.fg2
                                })
                                .cursor_pointer()
                                .when(!is_auto, |btn| btn.hover(|style| style.bg(palette.bg4)))
                                .on_click(move |_, _, cx| {
                                    auto_store.update(cx, |store, cx| {
                                        store.set_album_columns(0, cx)
                                    });
                                })
                                .child("Auto"),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    step_button("album-columns-dec", "-", can_dec).when(
                                        can_dec,
                                        |btn| {
                                            btn.on_click(move |_, _, cx| {
                                                let next = effective_columns
                                                    .saturating_sub(1)
                                                    .max(FEWEST_COLUMNS);
                                                dec_store.update(cx, |store, cx| {
                                                    store.set_album_columns(next, cx)
                                                });
                                            })
                                        },
                                    ),
                                )
                                .child(
                                    div()
                                        .min_w(px(74.0))
                                        .text_center()
                                        .text_size(crate::layout::font(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(palette.fg)
                                        .child(readout),
                                )
                                .child(
                                    step_button("album-columns-inc", "+", can_inc).when(
                                        can_inc,
                                        |btn| {
                                            btn.on_click(move |_, _, cx| {
                                                let next = effective_columns
                                                    .saturating_add(1)
                                                    .min(MOST_COLUMNS);
                                                inc_store.update(cx, |store, cx| {
                                                    store.set_album_columns(next, cx)
                                                });
                                            })
                                        },
                                    ),
                                ),
                        ),
                )
                .child(slider);
            let setting_row =
                |label: &'static str, hint: Option<SharedString>, control: gpui::AnyElement| {
                    div()
                        .flex()
                        .when(compact, |row| row.flex_col())
                        .when(!compact, |row| row.items_center())
                        .gap(px(if compact { 8. } else { 20. }))
                        .py(px(12.0))
                        .border_b_1()
                        .border_color(palette.line)
                        .child(
                            div()
                                .when(!compact, |d| d.flex_1())
                                .min_w(px(0.0))
                                .child(label)
                                .children(hint.map(|hint| {
                                    div()
                                        .mt(px(4.0))
                                        .text_size(crate::layout::font(12.0))
                                        .text_color(palette.fg2)
                                        .child(hint)
                                })),
                        )
                        .child(div().w(px(340.0)).max_w_full().flex_none().child(control))
                };
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .max_w(px(820.0))
                .child(
                    div()
                        .mb(px(10.0))
                        .text_size(crate::layout::font(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Appearance"),
                )
                .child(setting_row("Theme", None, theme_control.into_any_element()))
                .child(setting_row(
                    "Accent color",
                    Some("The desktop accent follows your selected Overture color.".into()),
                    accent_control.into_any_element(),
                ))
                .child(setting_row(
                    "Interface scale",
                    Some("Auto follows the window size.".into()),
                    scale,
                ))
                .child(setting_row("Interface density", None, density))
                .child(setting_row("Text size", None, text))
                .child(setting_row(
                    "Albums per row",
                    Some("Auto fits your window, or pick an exact count for album grids.".into()),
                    columns_control.into_any_element(),
                ))
                .child(setting_row(
                    "Player bar artwork",
                    Some("How the playing album is drawn in the bar at the bottom.".into()),
                    bar_art,
                ))
                .children(
                    settings::appearance_rows(&kit, &config).into_iter().map(
                        |(label, hint, control)| setting_row(label, Some(hint.into()), control),
                    ),
                )
                .child(setting_row(
                    "Display settings",
                    None,
                    reset.into_any_element(),
                ))
                .into_any_element()
        } else if section_title == "Playback" {
            settings::playback(&kit, &config, cx)
        } else if section_title == "Library" {
            let store = self.store.clone();
            let roots = config.music_folders();
            let folder_rows = roots.iter().enumerate().map(|(index, folder)| {
                let folder_path = folder.clone();
                let remove_store = self.store.clone();
                div()
                    .id(gpui::ElementId::NamedInteger(
                        "music-folder".into(),
                        index as u64,
                    ))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(palette.line)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_color(palette.fg2)
                            .child(folder.display().to_string()),
                    )
                    .child(
                        div()
                            .id(gpui::ElementId::NamedInteger(
                                "remove-music-folder".into(),
                                index as u64,
                            ))
                            .size(px(40.0))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.bg3))
                            .child(icon(Icon::Close, 16.0, palette.fg2))
                            .on_click(move |_, _, cx| {
                                remove_store.update(cx, |store, cx| {
                                    store.remove_music_folder(&folder_path, cx);
                                })
                            }),
                    )
            });
            let scan_active = self.store.read(cx).scan.is_some();
            let add_folder = div()
                .id("add-music-folder")
                .mt(px(12.0))
                .px(px(BUTTON_PAD_X))
                .py(px(BUTTON_PAD_Y))
                .flex()
                .items_center()
                .gap(px(8.0))
                .rounded(px(8.0))
                .bg(palette.bg3)
                .cursor_pointer()
                .child(icon(Icon::Plus, 16.0, palette.fg))
                .child("Add music folder")
                .on_click(cx.listener(|this, _, _, cx| {
                    let selection = cx.prompt_for_paths(PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: true,
                        prompt: Some("Add music folders".into()),
                    });
                    let store = this.store.clone();
                    cx.spawn(async move |_, cx| {
                        if let Ok(Ok(Some(paths))) = selection.await {
                            store.update(cx, |store, cx| {
                                store.add_music_folders(paths, cx);
                            });
                        }
                    })
                    .detach();
                }));
            let watch_enabled = config.watch_folders;
            let watch_store = self.store.clone();
            let watch_control = div()
                .id("watch-folders-toggle")
                .w(px(40.0))
                .h(px(22.0))
                .p(px(3.0))
                .flex()
                .items_center()
                .rounded_full()
                .bg(if watch_enabled {
                    palette.accent
                } else {
                    palette.bg4
                })
                .child(div().size(px(16.0)).rounded_full().bg(if watch_enabled {
                    palette.on_accent
                } else {
                    palette.fg2
                }));
            let watch_control = if watch_enabled {
                watch_control.justify_end()
            } else {
                watch_control.justify_start()
            }
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                watch_store.update(cx, |store, cx| {
                    store.set_watch_folders(!watch_enabled, cx);
                })
            });
            let scan_on_start = config.scan_folders_on_start;
            let startup_store = self.store.clone();
            let startup_control = div()
                .id("scan-on-start-toggle")
                .w(px(40.0))
                .h(px(22.0))
                .p(px(3.0))
                .flex()
                .items_center()
                .rounded_full()
                .bg(if scan_on_start {
                    palette.accent
                } else {
                    palette.bg4
                })
                .child(div().size(px(16.0)).rounded_full().bg(if scan_on_start {
                    palette.on_accent
                } else {
                    palette.fg2
                }));
            let startup_control = if scan_on_start {
                startup_control.justify_end()
            } else {
                startup_control.justify_start()
            }
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                startup_store.update(cx, |store, cx| {
                    store.set_scan_folders_on_start(!scan_on_start, cx);
                })
            });
            let rescan_minutes = config.auto_rescan_minutes;
            let interval_store = self.store.clone();
            let health_router = self.router.clone();
            let interval_label = if rescan_minutes == 0 {
                "Off".to_owned()
            } else {
                format!("{rescan_minutes} min")
            };
            let interval_control = select(
                "auto-rescan-interval",
                interval_label,
                112.0,
                &palette,
                cx,
                move |mut menu, _, _| {
                    for minutes in [0, 15, 30, 60, 120] {
                        let store = interval_store.clone();
                        let label = if minutes == 0 {
                            "Off".to_owned()
                        } else {
                            format!("{minutes} min")
                        };
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(minutes == rescan_minutes)
                                .on_click(move |_, _, cx| {
                                    store.update(cx, |store, cx| {
                                        store.set_auto_rescan_minutes(minutes, cx)
                                    })
                                }),
                        );
                    }
                    menu
                },
            );
            let config_row = |label: &'static str, control: gpui::AnyElement| {
                div()
                    .flex()
                    .when(compact, |r| r.flex_col())
                    .when(!compact, |r| r.items_center().justify_between())
                    .gap(px(if compact { 8.0 } else { 20.0 }))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(palette.line)
                    .child(label)
                    .child(control)
            };
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .max_w(px(820.0))
                .gap(px(4.0))
                .child(
                    div()
                        .mb(px(4.0))
                        .text_size(crate::layout::font(18.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Music library"),
                )
                .children(folder_rows)
                .when(roots.is_empty(), |pane| {
                    pane.child(
                        div()
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(palette.line)
                            .text_color(palette.fg2)
                            .child("No music folders selected."),
                    )
                })
                .child(add_folder)
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(8.0))
                        .my(px(8.0))
                        .child(
                            div()
                                .id("rescan")
                                .w(px(176.0))
                                .px(px(BUTTON_PAD_X))
                                .py(px(BUTTON_PAD_Y))
                                .rounded(px(8.0))
                                .bg(palette.bg3)
                                .when(!roots.is_empty() && !scan_active, |button| {
                                    button.cursor_pointer()
                                })
                                .text_color(if roots.is_empty() || scan_active {
                                    palette.fg3
                                } else {
                                    palette.fg
                                })
                                .child(if scan_active {
                                    "Scanning library..."
                                } else {
                                    "Rescan library"
                                })
                                .on_click(move |_, _, cx| {
                                    store.update(cx, |store, cx| store.rescan(cx))
                                }),
                        )
                        .child(
                            div()
                                .id("library-health")
                                .px(px(BUTTON_PAD_X))
                                .py(px(BUTTON_PAD_Y))
                                .rounded(px(8.0))
                                .bg(palette.bg3)
                                .cursor_pointer()
                                .text_color(palette.fg)
                                .child("Check library health")
                                .on_click(move |_, _, cx| {
                                    health_router
                                        .update(cx, |router, cx| router.go(Route::Health, cx));
                                }),
                        ),
                )
                .child(config_row(
                    "Scan folders at launch",
                    startup_control.into_any_element(),
                ))
                .child(config_row(
                    "Rescan local folders every",
                    interval_control.into_any_element(),
                ))
                .child(config_row(
                    "Watch local folders for changes",
                    watch_control.into_any_element(),
                ))
                .children(settings::library_rows(&kit, &config, cx))
                .into_any_element()
        } else if section_title == "Lyrics" {
            lyrics_settings(&self.store, config.lyrics, compact, &palette, cx)
        } else {
            match section_title {
                "Styles" => settings::styles(&kit, &config),
                "Equalizer" => settings::equalizer(&kit, &config, &self.eq_editor, cx),
                "Output" => settings::output(&kit, &config, cx),
                "Offline & cache" => settings::offline(&kit, cx),
                "Play on" => settings::play_on(&kit, &config, cx),
                "Window" => settings::window(&kit, &config),
                "Device sync" => settings::device_sync(&kit, &config, cx),
                "Updates" => settings::updates(&kit, cx),
                _ => settings::shortcuts(&kit, cx),
            }
        };
        page_frame(window)
            .id("settings-page")
            .track_scroll(self.router.read(cx).scroll.bind(&self.settings_scroll))
            .overflow_y_scroll()
            .pb(px(PAGE_BOTTOM))
            .child(header("Settings", None, div(), &palette))
            .child(
                div()
                    .flex()
                    .items_start()
                    .when(stacked_nav, |d| d.flex_col())
                    .gap(px(if stacked_nav { 18.0 } else { 28.0 }))
                    .child(if stacked_nav {
                        div()
                            .w_full()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.0))
                            .children(section_links)
                    } else {
                        div()
                            .w(px(if compact { 150. } else { 200. }))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .children(section_links)
                    })
                    .child(settings_pane),
            )
            .into_any_element()
    }
}

impl Render for LibraryPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let route = self.router.read(cx).route;
        match route {
            Route::Songs => {
                let (revision, count) = {
                    let state = self.store.read(cx);
                    (state.revision, state.library.tracks.len())
                };
                let indices = self.all_track_indices(revision, count);
                self.tracks(indices, "Songs", false, window, cx)
            }
            Route::Search => {
                let (revision, count, query) = {
                    let state = self.store.read(cx);
                    (
                        state.revision,
                        state.library.tracks.len(),
                        state.search_query.trim().to_owned(),
                    )
                };
                // An empty query lists every song; otherwise the search syntax applies.
                let indices: Arc<[usize]> = if query.is_empty() {
                    self.all_track_indices(revision, count)
                } else if let Some((cached_rev, ref cached_q, ref cached)) = self.search_cache
                    && cached_rev == revision
                    && *cached_q == query
                {
                    Arc::clone(cached)
                } else {
                    let computed: Arc<[usize]> = {
                        let state = self.store.read(cx);
                        overture_library::search_tracks(&state.library, &query).into()
                    };
                    self.search_cache = Some((revision, query, Arc::clone(&computed)));
                    computed
                };
                self.tracks(indices, "Search", true, window, cx)
            }
            Route::Settings => self.settings(window, cx),
            Route::NowPlaying => {
                let state = self.store.read(cx);
                let colors = palette(cx);
                let Some(index) = state.current_index() else {
                    return empty(
                        Icon::Song,
                        "Nothing playing",
                        "Play a song to see it here.",
                        &colors,
                    )
                    .size_full()
                    .into_any_element();
                };
                let library = Arc::clone(&state.library);
                let track = &library.tracks[index];
                let metrics = crate::layout::LayoutMetrics::current(window, &state.config);
                let width = crate::layout::content_width(window, self.router.read(cx));
                let show_spectrum = state.config.interface.visualizer;
                // The spectrum and its gap come out of the height the cover may take.
                let spectrum_room = if show_spectrum {
                    SPECTRUM_HEIGHT + SPECTRUM_GAP
                } else {
                    0.0
                };
                let edge = metrics
                    .now_playing_edge(width, crate::layout::window_height(window) - spectrum_room);
                let toggle_store = self.store.clone();
                let spectrum_toggle = crate::components::controls::icon_button(
                    "spectrum-toggle",
                    Icon::Waveform,
                    if show_spectrum {
                        colors.accent
                    } else {
                        colors.fg3
                    },
                    &colors,
                )
                .on_click(move |_, _, cx| {
                    toggle_store.update(cx, |store, cx| store.set_visualizer(!show_spectrum, cx));
                });
                let quality =
                    crate::covers::Quality::for_physical_edge(edge * window.scale_factor());
                let image = crate::covers::track_cover(&library, index, quality, window, cx);
                page_frame(window)
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .pb(px(16.))
                    .child(crate::components::artwork::cover(
                        image,
                        edge,
                        crate::tokens::RADIUS_COVER,
                        &colors,
                    ))
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_size(crate::layout::font(24.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(Arc::clone(&track.title))),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .child(SharedString::from(Arc::clone(&track.artist))),
                    )
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .text_color(colors.fg2)
                            .child(SharedString::from(Arc::clone(&track.album))),
                    )
                    .when(show_spectrum, |page| {
                        page.child(
                            div()
                                .mt(px(SPECTRUM_GAP - 8.0))
                                .w(px(edge))
                                .h(px(SPECTRUM_HEIGHT))
                                .child(self.visualizer.clone()),
                        )
                    })
                    .child(spectrum_toggle)
                    .into_any_element()
            }
            _ => empty(
                Icon::Song,
                "Nothing here",
                "Select a page from the navigation bar.",
                &palette(cx),
            )
            .size_full()
            .into_any_element(),
        }
    }
}
