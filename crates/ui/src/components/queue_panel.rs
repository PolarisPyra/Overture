//! The queue side panel: what plays now, what plays next and what played.
//!
//! Upcoming entries can be dragged into a new order, removed (with Undo),
//! played at once or moved to the top; the panel can also clear what is
//! left and save the whole queue as a playlist.

// Rust guideline compliant 2026-10-09

use std::{rc::Rc, sync::Arc};

use gpui::component::{
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    scroll::{Scrollbar, ScrollbarMode},
};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use overture_library::{Library, TrackId};

use crate::{
    assets::{Icon, icon},
    components::{
        artwork::cover,
        dialog::{Prompt, PromptDialog},
        menus::{TrackTarget, track_menu_in, track_target},
        toast,
        tracklist::{TABULAR_NUMBERS, duration, long_duration},
    },
    covers::{Quality, track_cover},
    nav::Router,
    store::Store,
    theme::{Palette, palette},
    tokens::{RADIUS_ROW, TEXT_CAPTION, TEXT_SMALL},
};

/// Height of every row, headers included, so the list can be virtualized.
const ROW: f32 = 54.0;
/// Edge of a row's cover thumbnail.
const THUMB: f32 = 38.0;
/// Corner radius of a thumbnail.
const THUMB_RADIUS: f32 = 6.0;
/// Edge of a row's remove button.
const REMOVE: f32 = 26.0;

/// One line of the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    /// A section title.
    Header(Section),
    /// The queue entry at this position.
    Entry(usize, Section),
    /// Explains an empty section.
    Empty(Section),
}

/// The three parts of the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Now,
    Next,
    Played,
}

/// An upcoming entry being dragged to a new place.
#[derive(Debug, Clone, Copy)]
struct EntryDrag {
    from: usize,
}

/// What follows the pointer while dragging an entry.
struct EntryGhost {
    label: SharedString,
    fill: Hsla,
    text: Hsla,
}

impl Render for EntryGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(32.0))
            .max_w(px(280.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .rounded(px(8.0))
            .bg(self.fill)
            .shadow_lg()
            .text_size(crate::layout::font(TEXT_CAPTION))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.text)
            .child(div().truncate().child(self.label.clone()))
    }
}

/// The queue panel.
pub struct QueuePanel {
    store: Entity<Store>,
    router: Entity<Router>,
    list: UniformListScrollHandle,
    /// Whether the entries before the current one are listed.
    show_played: bool,
    /// The current position last scrolled to, so a new track brings itself into view.
    followed: Option<usize>,
}

impl std::fmt::Debug for QueuePanel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueuePanel")
            .field("show_played", &self.show_played)
            .finish_non_exhaustive()
    }
}

impl QueuePanel {
    /// A queue panel for the store's queue.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            list: UniformListScrollHandle::new(),
            show_played: false,
            followed: None,
        }
    }

    /// The panel's lines for a queue of `len` entries playing `current`.
    fn items(len: usize, current: usize, show_played: bool) -> Vec<Item> {
        let mut items = Vec::new();
        if len == 0 {
            items.push(Item::Empty(Section::Now));
            return items;
        }
        items.push(Item::Header(Section::Now));
        items.push(Item::Entry(current, Section::Now));
        items.push(Item::Header(Section::Next));
        if current + 1 < len {
            items.extend((current + 1..len).map(|position| Item::Entry(position, Section::Next)));
        } else {
            items.push(Item::Empty(Section::Next));
        }
        if current > 0 {
            items.push(Item::Header(Section::Played));
            if show_played {
                // The most recent first, as a history reads.
                items.extend(
                    (0..current)
                        .rev()
                        .map(|position| Item::Entry(position, Section::Played)),
                );
            }
        }
        items
    }
}

/// Removes queue entries and offers to put them back.
fn remove_with_undo(store: &Entity<Store>, indices: &[usize], cx: &mut App) {
    let removed = store.update(cx, |store, cx| store.remove_many_from_queue(indices, cx));
    offer_undo(store, removed, cx);
}

/// Shows what left the queue, with Undo restoring it.
fn offer_undo(store: &Entity<Store>, removed: Vec<(usize, TrackId)>, cx: &mut App) {
    let message = match removed.as_slice() {
        [] => return,
        [(_, id)] => {
            let library = &store.read(cx).library;
            let title = library
                .track(*id)
                .map_or_else(|| "song".into(), |track| track.title.to_string());
            format!("Removed \u{201c}{title}\u{201d} from the queue")
        }
        many => format!("Removed {} songs from the queue", many.len()),
    };
    let store = store.clone();
    toast::show(
        message,
        Some(Rc::new(move |cx: &mut App| {
            store.update(cx, |store, cx| store.restore_to_queue(&removed, cx));
        })),
        cx,
    );
}

/// Where dropping entry `from` on the "Up next" title puts it: right after `current`.
fn top_of_next(from: usize, current: usize) -> usize {
    if from > current { current + 1 } else { current }
}

impl Render for QueuePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let store = self.store.read(cx);
        let queue = store.queue();
        let len = queue.len();
        let current = queue.position();
        let upcoming = len.saturating_sub(current + 1);
        let remaining = store.queue_remaining();
        let items: Arc<[Item]> = Self::items(len, current, self.show_played).into();
        if self.followed != Some(current) {
            self.followed = Some(current);
            if let Some(row) = items
                .iter()
                .position(|item| matches!(item, Item::Header(Section::Now)))
            {
                self.list.scroll_to_item(row, ScrollStrategy::Top);
            }
        }
        let summary: SharedString = if len == 0 {
            "Nothing queued".into()
        } else {
            format!(
                "{upcoming} up next \u{b7} {} left",
                long_duration(remaining)
            )
            .into()
        };
        let save_store = self.store.clone();
        let clear_store = self.store.clone();
        let header = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(crate::layout::font(18.0))
                            .text_color(palette.fg)
                            .child("Queue"),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(crate::layout::font(TEXT_CAPTION))
                            .text_color(palette.fg2)
                            .child(summary),
                    ),
            )
            .child(
                pill("queue-save", "Save", &palette)
                    .when(len > 0, |button| {
                        button.on_click(move |_, window, cx| {
                            save_as_playlist(&save_store, window, cx)
                        })
                    })
                    .when(len == 0, |button| button.opacity(0.5)),
            )
            .child(
                pill("queue-clear", "Clear", &palette)
                    .when(upcoming > 0, |button| {
                        button.on_click(move |_, _, cx| {
                            let removed =
                                clear_store.update(cx, |store, cx| store.clear_upcoming(cx));
                            offer_undo(&clear_store, removed, cx);
                        })
                    })
                    .when(upcoming == 0, |button| button.opacity(0.5)),
            );
        let tracks: Arc<[TrackId]> = queue.tracks().into();
        let (store, router) = (self.store.clone(), self.router.clone());
        let panel = cx.entity();
        let count = items.len();
        let list = uniform_list("queue-list", count, move |range, window, cx| {
            let library = Arc::clone(&store.read(cx).library);
            range
                .map(|row| {
                    let context = RowContext {
                        library: &library,
                        tracks: &tracks,
                        current,
                        store: &store,
                        router: &router,
                        panel: &panel,
                    };
                    context.row(items[row], window, cx)
                })
                .collect()
        })
        .track_scroll(&self.list)
        .size_full();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(div().flex_1().min_w(px(0.0)).h_full().child(list))
                    .child(
                        div()
                            .relative()
                            .w(px(crate::views::page::SCROLLBAR_LANE))
                            .flex_none()
                            .h_full()
                            .child(
                                Scrollbar::vertical(&self.list)
                                    .viewport_from_layout()
                                    .mode(ScrollbarMode::Always),
                            ),
                    ),
            )
    }
}

/// A small rounded text button for the panel's header.
fn pill(id: &'static str, label: &'static str, palette: &Palette) -> gpui::Stateful<gpui::Div> {
    let hover = palette.bg4;
    div()
        .id(id)
        .h(px(30.0))
        .px(px(12.0))
        .flex()
        .items_center()
        .rounded(px(8.0))
        .bg(palette.bg3)
        .text_size(crate::layout::font(TEXT_SMALL))
        .text_color(palette.fg)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label)
}

/// Asks for a name and saves the whole queue as a playlist.
fn save_as_playlist(store: &Entity<Store>, window: &mut Window, cx: &mut App) {
    let store = store.clone();
    PromptDialog::open(
        Prompt {
            title: "Save queue as playlist".into(),
            confirm: "Save".into(),
            name: String::new(),
            description: None,
            on_submit: Rc::new(move |name, _, _, cx| {
                let saved = store.update(cx, |store, cx| store.save_queue_as_playlist(&name, cx));
                if saved.is_some() {
                    toast::show(
                        format!("Saved the queue as \u{201c}{name}\u{201d}"),
                        None,
                        cx,
                    );
                }
            }),
        },
        window,
        cx,
    );
}

/// What each row of one frame needs.
struct RowContext<'a> {
    library: &'a Library,
    tracks: &'a [TrackId],
    current: usize,
    store: &'a Entity<Store>,
    router: &'a Entity<Router>,
    panel: &'a Entity<QueuePanel>,
}

impl RowContext<'_> {
    fn row(&self, item: Item, window: &mut Window, cx: &mut App) -> AnyElement {
        let palette = palette(cx);
        match item {
            Item::Header(section) => self.header(section, &palette, cx),
            Item::Empty(section) => div()
                .h(px(ROW))
                .px(px(10.0))
                .flex()
                .items_center()
                .text_size(crate::layout::font(TEXT_SMALL))
                .text_color(palette.fg2)
                .child(match section {
                    Section::Now => "Play something to fill the queue.",
                    Section::Next | Section::Played => "Nothing else is queued.",
                })
                .into_any_element(),
            Item::Entry(position, section) => self.entry(position, section, &palette, window, cx),
        }
    }

    fn header(&self, section: Section, palette: &Palette, cx: &App) -> AnyElement {
        let label = match section {
            Section::Now => "Now playing",
            Section::Next => "Up next",
            Section::Played => "Played",
        };
        let mut header = div()
            .id(("queue-header", section as usize))
            .h(px(ROW))
            .px(px(10.0))
            .pt(px(14.0))
            .flex()
            .items_center()
            .justify_between()
            .rounded(px(RADIUS_ROW))
            .text_size(crate::layout::font(TEXT_CAPTION))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(palette.fg2)
            .child(label);
        match section {
            Section::Next => {
                let (store, current) = (self.store.clone(), self.current);
                let over = palette.accent.alpha(0.22);
                header = header
                    .drag_over::<EntryDrag>(move |style, _, _, _| style.bg(over))
                    .on_drop(move |drag: &EntryDrag, _, cx| {
                        let to = top_of_next(drag.from, current);
                        store.update(cx, |store, cx| store.move_in_queue(drag.from, to, cx));
                    });
            }
            Section::Played => {
                let shown = self.panel.read(cx).show_played;
                let panel = self.panel.clone();
                header = header.child(
                    div()
                        .id("queue-played-toggle")
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .hover(|style| style.text_color(palette.fg))
                        .on_click(move |_, _, cx| {
                            panel.update(cx, |panel, cx| {
                                panel.show_played = !panel.show_played;
                                cx.notify();
                            });
                        })
                        .child(if shown { "Hide" } else { "Show" }),
                );
            }
            Section::Now => {}
        }
        header.into_any_element()
    }

    fn entry(
        &self,
        position: usize,
        section: Section,
        palette: &Palette,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let Some(index) = self
            .tracks
            .get(position)
            .and_then(|&id| self.library.index_of(id))
        else {
            return div().h(px(ROW)).into_any_element();
        };
        let track = &self.library.tracks[index];
        let playing = section == Section::Now;
        let group: SharedString = format!("queue-row-{position}").into();
        let jump = self.store.clone();
        let mut row = div()
            .id(("queue-entry", position))
            .group(group.clone())
            .h(px(ROW))
            .px(px(8.0))
            .flex()
            .items_center()
            .gap(px(10.0))
            .rounded(px(RADIUS_ROW))
            .when(playing, |row| row.bg(palette.accent.alpha(0.14)))
            .when(!playing, |row| row.hover(|style| style.bg(palette.bg3)))
            .when(section == Section::Played, |row| row.opacity(0.62))
            .cursor_pointer()
            .on_click(move |_, _, cx| {
                if !playing {
                    jump.update(cx, |store, cx| store.jump(position, cx));
                }
            })
            .child(cover(
                track_cover(self.library, index, Quality::fit(THUMB, window), window, cx),
                THUMB,
                THUMB_RADIUS,
                palette,
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .truncate()
                            .text_size(crate::layout::font(TEXT_SMALL))
                            .text_color(if playing { palette.accent } else { palette.fg })
                            .child(SharedString::from(Arc::clone(&track.title))),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(crate::layout::font(TEXT_CAPTION))
                            .text_color(palette.fg2)
                            .child(SharedString::from(Arc::clone(&track.artist))),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .font_features(TABULAR_NUMBERS.clone())
                    .text_size(crate::layout::font(TEXT_CAPTION))
                    .text_color(palette.fg2)
                    .child(duration(track.duration)),
            );
        if !playing {
            let remove = self.store.clone();
            row = row.child(
                div()
                    .id(("queue-remove", position))
                    .size(px(REMOVE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
                    .hover(|style| style.bg(palette.bg4))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        remove_with_undo(&remove, &[position], cx);
                    })
                    .child(icon(Icon::Close, 14.0, palette.fg2)),
            );
        }
        if section == Section::Next {
            row = self.draggable(row, position, &track.title, palette);
        }
        let (store, router, current) = (self.store.clone(), self.router.clone(), self.current);
        let target = track_target(self.library, index, None);
        row.context_menu(move |popup, window, cx| {
            entry_menu(
                popup, &store, &router, target, position, current, window, cx,
            )
        })
        .into_any_element()
    }

    /// Lets upcoming entry `position` be dragged onto another upcoming entry.
    fn draggable(
        &self,
        row: gpui::Stateful<gpui::Div>,
        position: usize,
        title: &str,
        palette: &Palette,
    ) -> gpui::Stateful<gpui::Div> {
        let label = SharedString::from(title.to_owned());
        let (fill, text) = (palette.bg3, palette.fg);
        let over = palette.accent.alpha(0.22);
        let store = self.store.clone();
        row.on_drag(EntryDrag { from: position }, move |_, _, _, cx| {
            cx.new(|_| EntryGhost {
                label: label.clone(),
                fill,
                text,
            })
        })
        .drag_over::<EntryDrag>(move |style, drag, _, _| {
            if drag.from == position {
                style
            } else {
                style.bg(over)
            }
        })
        .on_drop(move |drag: &EntryDrag, _, cx| {
            store.update(cx, |store, cx| store.move_in_queue(drag.from, position, cx));
        })
    }
}

/// The right-click menu of queue entry `position`.
#[expect(
    clippy::too_many_arguments,
    reason = "a menu needs every place it can lead to"
)]
fn entry_menu(
    mut popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    target: TrackTarget,
    position: usize,
    current: usize,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    if position != current {
        let (play, top, remove) = (store.clone(), store.clone(), store.clone());
        popup = popup
            .item(
                PopupMenuItem::new("Play now")
                    .icon(Icon::Play.menu_icon())
                    .on_click(move |_, _, cx| {
                        play.update(cx, |store, cx| store.jump(position, cx));
                    }),
            )
            .item(
                PopupMenuItem::new("Move to top of Up next")
                    .icon(Icon::CaretUp.menu_icon())
                    .on_click(move |_, _, cx| {
                        let to = top_of_next(position, current);
                        top.update(cx, |store, cx| store.move_in_queue(position, to, cx));
                    }),
            )
            .item(
                PopupMenuItem::new("Remove from queue")
                    .icon(Icon::Close.menu_icon())
                    .on_click(move |_, _, cx| {
                        remove_with_undo(&remove, &[position], cx);
                    }),
            )
            .separator();
    }
    track_menu_in(popup, store, router, target, window, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_list_now_next_and_collapsed_history() {
        let items = QueuePanel::items(4, 1, false);
        assert_eq!(
            items,
            vec![
                Item::Header(Section::Now),
                Item::Entry(1, Section::Now),
                Item::Header(Section::Next),
                Item::Entry(2, Section::Next),
                Item::Entry(3, Section::Next),
                Item::Header(Section::Played),
            ]
        );
        let shown = QueuePanel::items(3, 2, true);
        assert_eq!(
            &shown[3..],
            &[
                Item::Empty(Section::Next),
                Item::Header(Section::Played),
                Item::Entry(1, Section::Played),
                Item::Entry(0, Section::Played),
            ]
        );
        assert_eq!(
            QueuePanel::items(0, 0, true),
            vec![Item::Empty(Section::Now)]
        );
    }

    #[test]
    fn dropping_on_up_next_lands_right_after_the_current_track() {
        assert_eq!(top_of_next(5, 2), 3);
        assert_eq!(top_of_next(0, 2), 2);
    }
}
