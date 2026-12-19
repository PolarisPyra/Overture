//! Library health (`Route::Health`): missing files, duplicate songs, albums without art and incomplete tags.

// Rust guideline compliant 2026-10-09

use std::{rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};
use overture_library::{
    AlbumId, Library, TrackId,
    health::{Gaps, HealthReport, check},
};

use crate::{
    assets::{Icon, icon},
    components::{
        controls::pill,
        dialog::{ConfirmDialog, Tone},
        tag_editor::TagEditor,
        tracklist::{TABULAR_NUMBERS, duration},
    },
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{PAGE_BOTTOM, RADIUS_ROW, TEXT_CAPTION},
    views::page::{
        ROW_BLEED, count_label, empty_state, header, list_scroll_area_bleed, page_frame,
        segmented_pills,
    },
};

/// Height of every row, group headings included, so the list can be virtualized.
const ROW: f32 = 58.0;
/// Edge of the icon at the start of a row.
const ROW_ICON: f32 = 18.0;

/// Which problems the page lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Missing,
    Duplicates,
    NoCover,
    Incomplete,
}

impl Tab {
    const ALL: [Self; 4] = [
        Self::Missing,
        Self::Duplicates,
        Self::NoCover,
        Self::Incomplete,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::Missing => "Missing files",
            Self::Duplicates => "Duplicates",
            Self::NoCover => "No cover",
            Self::Incomplete => "Incomplete tags",
        }
    }

    /// How many problems of this kind `report` holds.
    fn count(self, report: &HealthReport) -> usize {
        match self {
            Self::Missing => report.missing.len(),
            Self::Duplicates => report.duplicates.len(),
            Self::NoCover => report.no_cover.len(),
            Self::Incomplete => report.incomplete.len(),
        }
    }

    /// Icon, title and detail shown when this tab has nothing to list.
    const fn clean(self) -> (Icon, &'static str, &'static str) {
        match self {
            Self::Missing => (
                Icon::Check,
                "No missing files",
                "Every song in the library has its file.",
            ),
            Self::Duplicates => (
                Icon::Check,
                "No duplicates",
                "No song is in the library more than once.",
            ),
            Self::NoCover => (
                Icon::Check,
                "Every album has a cover",
                "Each album has art beside its files or in its tags.",
            ),
            Self::Incomplete => (
                Icon::Check,
                "Tags are complete",
                "Every song has an artist, album, track number, year and genre.",
            ),
        }
    }
}

/// One line of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Row {
    /// A song whose file is gone.
    Missing(TrackId),
    /// The heading of a group of copies, by index in the report's duplicates.
    Group(usize),
    /// One copy in a group.
    Copy(TrackId),
    /// An album without art.
    NoCover(AlbumId),
    /// A song missing tags.
    Incomplete(TrackId, Gaps),
}

/// The rows of `tab`, leaving out songs and albums no longer in `library`.
fn rows(report: &HealthReport, tab: Tab, library: &Library) -> Vec<Row> {
    let present = |id: TrackId| library.index_of(id).is_some();
    match tab {
        Tab::Missing => report
            .missing
            .iter()
            .copied()
            .filter(|&id| present(id))
            .map(Row::Missing)
            .collect(),
        Tab::Duplicates => report
            .duplicates
            .iter()
            .enumerate()
            .filter(|(_, group)| group.iter().filter(|&&id| present(id)).count() > 1)
            .flat_map(|(index, group)| {
                std::iter::once(Row::Group(index)).chain(
                    group
                        .iter()
                        .copied()
                        .filter(|&id| present(id))
                        .map(Row::Copy),
                )
            })
            .collect(),
        Tab::NoCover => report
            .no_cover
            .iter()
            .copied()
            .filter(|album| album.0 < library.albums.len())
            .map(Row::NoCover)
            .collect(),
        Tab::Incomplete => report
            .incomplete
            .iter()
            .copied()
            .filter(|&(id, _)| present(id))
            .map(|(id, gaps)| Row::Incomplete(id, gaps))
            .collect(),
    }
}

/// A finished check and the library it looked at.
#[derive(Debug)]
struct Checked {
    /// The store revision checked.
    revision: u64,
    /// The library checked, so album ids keep meaning what they meant.
    library: Arc<Library>,
    report: Arc<HealthReport>,
}

/// The library health page.
pub struct HealthView {
    store: Entity<Store>,
    router: Entity<Router>,
    tab: Tab,
    checked: Option<Checked>,
    /// The store revision being checked now, if any.
    checking: Option<u64>,
    list: UniformListScrollHandle,
    _check: Option<Task<()>>,
}

impl std::fmt::Debug for HealthView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HealthView")
            .field("tab", &self.tab)
            .field("checking", &self.checking)
            .finish_non_exhaustive()
    }
}

impl HealthView {
    /// Creates the page following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |view, _, cx| {
            view.release_if_hidden(cx);
            cx.notify();
        })
        .detach();
        cx.observe(&router, |view, _, cx| {
            view.release_if_hidden(cx);
            cx.notify();
        })
        .detach();
        Self {
            store,
            router,
            tab: Tab::Missing,
            checked: None,
            checking: None,
            list: UniformListScrollHandle::new(),
            _check: None,
        }
    }

    /// Checks the library in the background, replacing any check under way.
    fn start_check(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let revision = store.revision;
        let library = Arc::clone(&store.library);
        self.checking = Some(revision);
        let checking = cx.background_executor().spawn({
            let library = Arc::clone(&library);
            async move { check(&library) }
        });
        self._check = Some(cx.spawn(async move |this, cx| {
            let report = checking.await;
            let _ = this.update(cx, |view, cx| {
                if view.checking == Some(revision) {
                    view.checking = None;
                    view.checked = Some(Checked {
                        revision,
                        library,
                        report: Arc::new(report),
                    });
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// Lets go of an out-of-date check while the page is hidden.
    ///
    /// A check keeps the library it looked at. Once the store changes, that
    /// is a second whole library in memory, and it would stay until the page
    /// is next opened, which checks again anyway.
    fn release_if_hidden(&mut self, cx: &mut Context<Self>) {
        if self.router.read(cx).route == Route::Health {
            return;
        }
        let revision = self.store.read(cx).revision;
        if self
            .checked
            .as_ref()
            .is_some_and(|checked| checked.revision != revision)
        {
            self.checked = None;
        }
    }

    /// Starts a check when the page is showing and the library changed since the last one.
    fn check_if_stale(&mut self, cx: &mut Context<Self>) {
        if self.router.read(cx).route != Route::Health {
            return;
        }
        let revision = self.store.read(cx).revision;
        let fresh = self
            .checked
            .as_ref()
            .is_some_and(|checked| checked.revision == revision);
        if !fresh && self.checking != Some(revision) {
            self.start_check(cx);
        }
    }

    /// Buttons acting on every problem of the current tab.
    fn tab_actions(&self, rows: &[Row], palette: &Palette) -> Option<AnyElement> {
        let store = self.store.clone();
        match self.tab {
            Tab::Missing if !rows.is_empty() => {
                let ids: Vec<TrackId> = rows
                    .iter()
                    .filter_map(|row| match row {
                        Row::Missing(id) => Some(*id),
                        _ => None,
                    })
                    .collect();
                Some(
                    pill(
                        "health-forget-all",
                        "Remove all from library",
                        false,
                        palette,
                    )
                    .on_click(move |_, window, cx| {
                        let store = store.clone();
                        let ids = ids.clone();
                        ConfirmDialog::open(
                            "Remove missing songs?",
                            format!(
                                "{} will be removed from the library. Playlists lose them too.",
                                count_label(ids.len(), "song", "songs")
                            ),
                            "Remove",
                            Tone::Danger,
                            Rc::new(move |_, cx| {
                                store.update(cx, |store, cx| store.forget_tracks(&ids, cx));
                            }),
                            window,
                            cx,
                        );
                    })
                    .into_any_element(),
                )
            }
            Tab::Incomplete if rows.len() > 1 => {
                let ids: Vec<TrackId> = rows
                    .iter()
                    .filter_map(|row| match row {
                        Row::Incomplete(id, _) => Some(*id),
                        _ => None,
                    })
                    .collect();
                Some(
                    pill("health-edit-all", "Edit all\u{2026}", false, palette)
                        .on_click(move |_, window, cx| TagEditor::open(&store, &ids, window, cx))
                        .into_any_element(),
                )
            }
            _ => None,
        }
    }
}

impl Render for HealthView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.check_if_stale(cx);
        let palette = palette(cx);
        let tab = self.tab;
        let entity = cx.entity();
        let check_again = pill(
            "health-check",
            if self.checking.is_some() {
                "Checking\u{2026}"
            } else {
                "Check again"
            },
            false,
            &palette,
        )
        .when(self.checking.is_none(), |button| {
            button.on_click(move |_, _, cx| entity.update(cx, |view, cx| view.start_check(cx)))
        });

        let Some(checked) = self.checked.as_ref() else {
            return page_frame(window)
                .child(header("Library health", Some("Checking your library\u{2026}".into()), check_again, &palette))
                .child(empty_state(
                    Icon::Waveform,
                    "Checking your library",
                    "Looking for missing files, duplicates, albums without art and incomplete tags.",
                    &palette,
                ))
                .into_any_element();
        };
        let library = Arc::clone(&self.store.read(cx).library);
        let report = Arc::clone(&checked.report);
        // Album ids index the library the check saw; once it changes a new check is under way.
        let albums_library = Arc::clone(&checked.library);
        let rows: Rc<[Row]> = rows(
            &report,
            tab,
            if tab == Tab::NoCover {
                &albums_library
            } else {
                &library
            },
        )
        .into();

        let total: usize = Tab::ALL.iter().map(|tab| tab.count(&report)).sum();
        let subtitle = if total == 0 {
            "No problems found".to_owned()
        } else {
            count_label(total, "problem", "problems")
        };
        let tab_entity = cx.entity();
        let tab_items: Vec<(SharedString, Tab)> = Tab::ALL
            .iter()
            .map(|&tab| {
                (
                    format!("{} \u{b7} {}", tab.label(), tab.count(&report)).into(),
                    tab,
                )
            })
            .collect();
        let controls = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .mb(px(12.0))
            .child(segmented_pills(
                "health-tab",
                &tab_items,
                tab,
                move |picked, cx| {
                    tab_entity.update(cx, |view, cx| {
                        view.tab = picked;
                        cx.notify();
                    });
                },
                &palette,
            ))
            .children(self.tab_actions(&rows, &palette));

        let page = page_frame(window)
            .child(header(
                "Library health",
                Some(subtitle.into()),
                check_again,
                &palette,
            ))
            .child(controls);
        if rows.is_empty() {
            let (glyph, title, detail) = tab.clean();
            return page
                .child(empty_state(glyph, title, detail, &palette))
                .into_any_element();
        }
        let store = self.store.clone();
        let router = self.router.clone();
        let count = rows.len();
        page.child(list_scroll_area_bleed(
            ROW_BLEED,
            uniform_list("health-list", count, move |range, window, cx| {
                let palette = crate::theme::palette(cx);
                let context = RowContext {
                    library: &library,
                    albums_library: &albums_library,
                    report: &report,
                    store: &store,
                    router: &router,
                    palette: &palette,
                };
                range
                    .map(|index| context.row(index, rows[index], window, cx))
                    .collect()
            })
            .track_scroll(self.router.read(cx).scroll.bind(&self.list))
            .size_full()
            .pb(px(PAGE_BOTTOM)),
        ))
        .into_any_element()
    }
}

/// What every row needs.
struct RowContext<'a> {
    library: &'a Library,
    albums_library: &'a Library,
    report: &'a HealthReport,
    store: &'a Entity<Store>,
    router: &'a Entity<Router>,
    palette: &'a Palette,
}

impl RowContext<'_> {
    fn row(&self, index: usize, row: Row, _: &mut Window, _: &mut App) -> AnyElement {
        let palette = self.palette;
        let base = div()
            .id(("health-row", index))
            .h(px(ROW))
            .px(px(ROW_BLEED))
            .flex()
            .items_center()
            .gap(px(12.0))
            .rounded(px(RADIUS_ROW));
        match row {
            Row::Missing(id) => {
                let Some(track) = self.library.track(id) else {
                    return div().into_any_element();
                };
                let store = self.store.clone();
                base.hover(|style| style.bg(palette.bg2))
                    .child(icon(Icon::Close, ROW_ICON, palette.fg3))
                    .child(lines(
                        track.title.to_string(),
                        format!("{} \u{b7} {}", track.artist, track.path.display()),
                        palette,
                    ))
                    .child(
                        pill(
                            ("health-forget", index),
                            "Remove from library",
                            false,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            store.update(cx, |store, cx| store.forget_tracks(&[id], cx))
                        }),
                    )
                    .into_any_element()
            }
            Row::Group(group) => {
                let ids = &self.report.duplicates[group];
                let first = ids.iter().find_map(|&id| self.library.track(id));
                let (title, artist) = first.map_or_else(Default::default, |track| {
                    (track.title.to_string(), track.artist.to_string())
                });
                let copies = ids
                    .iter()
                    .filter(|&&id| self.library.index_of(id).is_some())
                    .count();
                base.pt(px(10.0))
                    .child(icon(Icon::Copy, ROW_ICON, palette.accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{title} \u{2014} {artist}")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(crate::layout::font(TEXT_CAPTION))
                            .text_color(palette.fg2)
                            .child(count_label(copies, "copy", "copies")),
                    )
                    .into_any_element()
            }
            Row::Copy(id) => {
                let Some(track) = self.library.track(id) else {
                    return div().into_any_element();
                };
                let (play, reveal, trash) =
                    (self.store.clone(), track.path.clone(), self.store.clone());
                let name = track.path.file_name().map_or_else(
                    || track.path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                base.pl(px(ROW_BLEED + ROW_ICON + 12.0))
                    .hover(|style| style.bg(palette.bg2))
                    .child(lines(
                        format!("{} \u{b7} {}", track.format_label(), duration(track.duration)),
                        format!("{} \u{b7} {}", track.album, track.path.display()),
                        palette,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(6.0))
                            .child(pill(("health-play", index), "Play", false, palette).on_click(
                                move |_, _, cx| play.update(cx, |store, cx| store.play_ids(&[id], cx)),
                            ))
                            .child(pill(("health-show", index), "Show", false, palette).on_click(
                                move |_, _, cx| cx.reveal_path(&reveal),
                            ))
                            .child(pill(("health-trash", index), "Move to trash", false, palette).on_click(
                                move |_, window, cx| {
                                    let store = trash.clone();
                                    ConfirmDialog::open(
                                        "Move to trash?",
                                        format!("\u{201c}{name}\u{201d} will be moved to the trash and removed from the library."),
                                        "Move to trash",
                                        Tone::Danger,
                                        Rc::new(move |_, cx| {
                                            store.update(cx, |store, cx| store.trash_tracks(&[id], cx));
                                        }),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                    )
                    .into_any_element()
            }
            Row::NoCover(album) => {
                let library = self.albums_library;
                let Some(entry) = library.albums.get(album.0) else {
                    return div().into_any_element();
                };
                let ids: Vec<TrackId> = entry
                    .tracks
                    .iter()
                    .map(|&index| library.tracks[index].id)
                    .collect();
                let folder = entry.folder.clone().or_else(|| {
                    entry
                        .tracks
                        .first()
                        .map(|&index| library.tracks[index].path.clone())
                });
                let (edit, router) = (self.store.clone(), self.router.clone());
                base.hover(|style| style.bg(palette.bg2))
                    .child(icon(Icon::Album, ROW_ICON, palette.fg3))
                    .child(lines(
                        entry.title.to_string(),
                        format!(
                            "{} \u{b7} {}{}",
                            entry.artist,
                            count_label(entry.tracks.len(), "song", "songs"),
                            folder.as_ref().map_or_else(String::new, |folder| format!(
                                " \u{b7} {}",
                                folder.display()
                            )),
                        ),
                        palette,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(6.0))
                            .child(
                                pill(("health-open-album", index), "Open", false, palette)
                                    .on_click(move |_, _, cx| {
                                        router.update(cx, |router, cx| {
                                            router.go(Route::Album(album), cx)
                                        });
                                    }),
                            )
                            .when_some(folder, |buttons, folder| {
                                buttons.child(
                                    pill(("health-folder", index), "Show", false, palette)
                                        .on_click(move |_, _, cx| cx.reveal_path(&folder)),
                                )
                            })
                            .child(
                                pill(("health-cover", index), "Add cover\u{2026}", false, palette)
                                    .on_click(move |_, window, cx| {
                                        TagEditor::open(&edit, &ids, window, cx)
                                    }),
                            ),
                    )
                    .into_any_element()
            }
            Row::Incomplete(id, gaps) => {
                let Some(track) = self.library.track(id) else {
                    return div().into_any_element();
                };
                let store = self.store.clone();
                base.hover(|style| style.bg(palette.bg2))
                    .child(icon(Icon::Pencil, ROW_ICON, palette.fg3))
                    .child(lines(
                        track.title.to_string(),
                        format!(
                            "{} \u{b7} Missing: {}",
                            track.path.display(),
                            gaps.labels().join(", ")
                        ),
                        palette,
                    ))
                    .child(
                        pill(("health-edit", index), "Edit tags\u{2026}", false, palette).on_click(
                            move |_, window, cx| TagEditor::open(&store, &[id], window, cx),
                        ),
                    )
                    .into_any_element()
            }
        }
    }
}

/// A title over a dimmer detail line, both cut to fit.
fn lines(title: String, detail: String, palette: &Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(div().truncate().child(title))
        .child(
            div()
                .truncate()
                .text_size(crate::layout::font(TEXT_CAPTION))
                .text_color(palette.fg3)
                .font_features(TABULAR_NUMBERS.clone())
                .child(detail),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use overture_library::Track;

    use super::*;

    fn track(id: i64) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(format!("/music/{id}.flac")),
            ..Track::default()
        }
    }

    #[test]
    fn rows_skip_songs_no_longer_in_the_library() {
        let library = Library::new(vec![track(1), track(2), track(3)]);
        let report = HealthReport {
            missing: vec![TrackId(1), TrackId(9)],
            duplicates: vec![vec![TrackId(2), TrackId(3)], vec![TrackId(1), TrackId(8)]],
            no_cover: Vec::new(),
            incomplete: vec![(TrackId(9), Gaps::default())],
        };
        assert_eq!(
            rows(&report, Tab::Missing, &library),
            vec![Row::Missing(TrackId(1))]
        );
        assert_eq!(
            rows(&report, Tab::Duplicates, &library),
            vec![Row::Group(0), Row::Copy(TrackId(2)), Row::Copy(TrackId(3))],
            "a group with one song left is no longer a duplicate"
        );
        assert!(rows(&report, Tab::Incomplete, &library).is_empty());
    }
}
