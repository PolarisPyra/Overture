//! Folder browser page (`Route::Folders` and `Route::Folder`).

// Rust guideline compliant 2026-10-09

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled as _, UniformListScrollHandle, Window,
    component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    div, px, uniform_list,
};
use overture_library::{
    Library,
    browse::{self, FolderNode},
};

use crate::{
    assets::{Icon, icon},
    components::{
        artwork::cover_with,
        controls::{WEIGHT_HEADING, h2},
        tracklist::{Rows, Style, TABULAR_NUMBERS, long_duration, songs},
    },
    covers::{Quality, track_cover},
    nav::{Route, Router},
    store::Store,
    theme::{Palette, palette},
    tokens::{ICON_SMALL, PAGE_BOTTOM, RADIUS_ROW, RADIUS_THUMB, TEXT, TEXT_SMALL},
    views::{
        page::{
            ROW_BLEED, count_label, empty_state, header, icon_pill, list_scroll_area_bleed,
            page_frame, play_actions, playback_menu, scroll_area, tab_bar, track_ids,
        },
        track_table::{TrackSource, TrackTable},
    },
};

/// Height of one subfolder row.
const FOLDER_ROW_HEIGHT: f32 = 62.0;
/// Edge size of a subfolder's thumbnail.
const FOLDER_THUMB: f32 = 42.0;

/// View mode when a folder contains subfolders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderTab {
    Browse,
    AllSongs,
}

/// Cached folder tree for the current library revision.
struct TreeCache {
    revision: u64,
    root: Option<Arc<FolderNode>>,
}

/// The Folders browser (`Route::Folders` and `Route::Folder`).
pub struct FoldersView {
    store: Entity<Store>,
    router: Entity<Router>,
    browse_scroll: ScrollHandle,
    folders_list: UniformListScrollHandle,
    table: TrackTable,
    tab: FolderTab,
    last_path: Option<PathBuf>,
    tree: Option<TreeCache>,
}

impl std::fmt::Debug for FoldersView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FoldersView").finish_non_exhaustive()
    }
}

impl FoldersView {
    /// Creates the folder browser following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            browse_scroll: ScrollHandle::new(),
            folders_list: UniformListScrollHandle::new(),
            table: TrackTable::new(cx),
            tab: FolderTab::Browse,
            last_path: None,
            tree: None,
        }
    }

    fn ensure_tree(&mut self, store: &Store) -> Option<Arc<FolderNode>> {
        let fresh = self
            .tree
            .as_ref()
            .is_some_and(|cache| cache.revision == store.revision);
        if !fresh {
            self.tree = Some(TreeCache {
                revision: store.revision,
                root: browse::folder_tree(&store.library).map(Arc::new),
            });
        }
        self.tree.as_ref().and_then(|cache| cache.root.clone())
    }
}

impl Render for FoldersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let route = self.router.read(cx).route;
        let requested_path = match route {
            Route::Folder(name) => Some(PathBuf::from(self.router.read(cx).name(name).as_ref())),
            _ => None,
        };
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let root_opt = self.ensure_tree(state);

        let Some(root) = root_opt else {
            return page_frame(window)
                .child(header("Folders", Some("0 folders".into()), div(), &palette))
                .child(empty_state(
                    Icon::Folder,
                    "No local folders yet",
                    "Choose a music folder in Settings to browse your library by folder.",
                    &palette,
                ));
        };

        let current = requested_path
            .as_deref()
            .and_then(|path| root.find(path))
            .unwrap_or(&root);
        let current_path = current.path.clone();
        if self.last_path.as_ref() != Some(&current_path) {
            self.last_path = Some(current_path.clone());
            self.tab = FolderTab::Browse;
            self.browse_scroll = ScrollHandle::new();
            self.folders_list = UniformListScrollHandle::new();
            self.table.reset(cx);
        }

        let trail = breadcrumbs(&root, &current_path);
        let is_root = current.path == root.path;
        let parent_path = if trail.len() >= 2 {
            Some(trail[trail.len() - 2].1.clone())
        } else {
            None
        };
        let all_tracks: Arc<[usize]> = collect_folder_tracks(current).into();

        let mut subtitle_parts = Vec::new();
        if !current.children.is_empty() {
            subtitle_parts.push(count_label(current.children.len(), "folder", "folders"));
        }
        subtitle_parts.push(songs(current.total_tracks));
        subtitle_parts.push(long_duration(current.total_duration));
        let subtitle: SharedString = subtitle_parts.join(" · ").into();

        let title: SharedString = if is_root {
            "Folders".into()
        } else {
            current.name.clone().into()
        };

        let mut actions = div().flex().items_center().gap(px(8.0));
        if let Some(parent) = parent_path {
            let up_router = self.router.clone();
            let root_path = root.path.clone();
            actions = actions.child(
                icon_pill("folder-up", Icon::Back, "Up", false, &palette).on_click(
                    move |_, _, cx| {
                        up_router.update(cx, |router, cx| {
                            if parent == root_path {
                                router.go(Route::Folders, cx);
                            } else {
                                router.go_named(Route::Folder, &parent.to_string_lossy(), cx);
                            }
                        });
                    },
                ),
            );
        }
        actions = actions.child(play_actions("folder", &all_tracks, &self.store, &palette));

        let crumb_bar =
            (!is_root).then(|| render_breadcrumbs(&trail, &root.path, &self.router, &palette));

        let body: AnyElement = if current.children.is_empty() {
            let source = TrackSource::tracks(Arc::clone(&all_tracks));
            self.table.render(
                "folder-tracks",
                window,
                &source,
                &self.store,
                &self.router,
                cx,
            )
        } else {
            let tab_entity = cx.entity();
            let tab_items: [(SharedString, FolderTab); 2] = [
                ("Browse".into(), FolderTab::Browse),
                (
                    format!("All songs ({})", current.total_tracks).into(),
                    FolderTab::AllSongs,
                ),
            ];
            let tabs = tab_bar(
                "folder-tab",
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

            let content = match self.tab {
                FolderTab::AllSongs => {
                    let source = TrackSource::tracks(Arc::clone(&all_tracks));
                    self.table.render(
                        "folder-all-tracks",
                        window,
                        &source,
                        &self.store,
                        &self.router,
                        cx,
                    )
                }
                FolderTab::Browse => {
                    if current.tracks.is_empty() {
                        let children: Arc<[FolderNode]> = current.children.clone().into();
                        let count = children.len();
                        let store = self.store.clone();
                        let router = self.router.clone();
                        list_scroll_area_bleed(
                            ROW_BLEED,
                            uniform_list("folder-browse-list", count, move |range, window, cx| {
                                let library = Arc::clone(&store.read(cx).library);
                                let palette = crate::theme::palette(cx);
                                range
                                    .map(|index| {
                                        folder_row(
                                            &library,
                                            index,
                                            &children[index],
                                            false,
                                            &store,
                                            &router,
                                            &palette,
                                            window,
                                            cx,
                                        )
                                    })
                                    .collect()
                            })
                            .track_scroll(self.router.read(cx).scroll.bind(&self.folders_list))
                            .size_full()
                            .pb(px(PAGE_BOTTOM)),
                        )
                        .into_any_element()
                    } else {
                        let folder_rows: Vec<AnyElement> = current
                            .children
                            .iter()
                            .enumerate()
                            .map(|(index, child)| {
                                folder_row(
                                    &library,
                                    index,
                                    child,
                                    true,
                                    &self.store,
                                    &self.router,
                                    &palette,
                                    window,
                                    cx,
                                )
                            })
                            .collect();

                        let direct_tracks: Arc<[usize]> = current.tracks.clone().into();
                        let rows = Rows::new(
                            "folder-direct",
                            Arc::clone(&direct_tracks),
                            Style::Full,
                            &self.store,
                            &self.router,
                            cx,
                        );
                        let elements = rows.render(0..rows.len(), window, cx);

                        scroll_area(
                            "folder-browse-scroll",
                            self.router.read(cx).scroll.bind(&self.browse_scroll),
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(22.0))
                                .child(div().flex().flex_col().children(folder_rows))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.0))
                                        .child(h2("Songs in this folder"))
                                        .child(div().flex().flex_col().children(elements)),
                                ),
                        )
                        .into_any_element()
                    }
                }
            };

            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(tabs)
                .child(content)
                .into_any_element()
        };

        page_frame(window)
            .children(crumb_bar)
            .child(header(title, Some(subtitle), actions, &palette))
            .child(body)
    }
}

/// Clickable path breadcrumbs from the library root to the current folder.
fn render_breadcrumbs(
    trail: &[(String, PathBuf)],
    root_path: &Path,
    router: &Entity<Router>,
    palette: &Palette,
) -> impl IntoElement {
    let hover_bg = palette.bg3;
    let hover_fg = palette.fg;
    let mut row = div()
        .mb(px(10.0))
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0));

    for (index, (label, path)) in trail.iter().enumerate() {
        if index > 0 {
            row = row.child(icon(Icon::CaretRight, 12.0, palette.fg3));
        }
        let is_last = index + 1 == trail.len();
        let display = if index == 0 {
            "Library".to_owned()
        } else {
            label.clone()
        };
        if is_last {
            row = row.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded_full()
                    .bg(palette.bg2)
                    .text_size(crate::layout::font(TEXT_SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.fg)
                    .child(display),
            );
        } else {
            let nav_router = router.clone();
            let target_path = path.clone();
            let is_root_crumb = path == root_path;
            row = row.child(
                div()
                    .id(("folder-crumb", index))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded_full()
                    .text_size(crate::layout::font(TEXT_SMALL))
                    .text_color(palette.fg2)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                    .on_click(move |_, _, cx| {
                        nav_router.update(cx, |router, cx| {
                            if is_root_crumb {
                                router.go(Route::Folders, cx);
                            } else {
                                router.go_named(Route::Folder, &target_path.to_string_lossy(), cx);
                            }
                        });
                    })
                    .child(display),
            );
        }
    }
    row
}

/// One subfolder row in the Browse list.
#[expect(
    clippy::too_many_arguments,
    reason = "a folder row needs its library, node, handlers and frame"
)]
fn folder_row(
    library: &Library,
    index: usize,
    node: &FolderNode,
    bleed_margin: bool,
    store: &Entity<Store>,
    router: &Entity<Router>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let first_track = first_track_in_folder(node);
    let thumb = cover_with(
        first_track.and_then(|track| {
            track_cover(
                library,
                track,
                Quality::fit(FOLDER_THUMB, window),
                window,
                cx,
            )
        }),
        Icon::Folder,
        FOLDER_THUMB,
        RADIUS_THUMB,
        palette,
    );
    let hover = palette.bg3;
    let accent_hover = palette.accent.alpha(0.85);
    let group: SharedString = format!("folder-row-{index}").into();
    let tracks: Arc<[usize]> = collect_folder_tracks(node).into();
    let open = router.clone();
    let open_path = node.path.to_string_lossy().into_owned();
    let play = store.clone();
    let play_tracks = Arc::clone(&tracks);
    let menu_store = store.clone();
    let menu_router = router.clone();
    let menu_tracks = Arc::clone(&tracks);
    let menu_path = open_path.clone();

    let mut meta_parts = Vec::new();
    if !node.children.is_empty() {
        meta_parts.push(count_label(node.children.len(), "folder", "folders"));
    }
    meta_parts.push(songs(node.total_tracks));

    let mut outer = div().h(px(FOLDER_ROW_HEIGHT)).flex().items_center();
    if bleed_margin {
        outer = outer.mx(px(-ROW_BLEED));
    }
    outer
        .child(
            div()
                .id(("folder-row", index))
                .group(group.clone())
                .w_full()
                .h(px(FOLDER_ROW_HEIGHT - 4.0))
                .px(px(ROW_BLEED))
                .rounded(px(RADIUS_ROW))
                .flex()
                .items_center()
                .gap(px(14.0))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| {
                        router.go_named(Route::Folder, &open_path, cx);
                    });
                })
                .context_menu(move |popup, _, cx| {
                    let library = Arc::clone(&menu_store.read(cx).library);
                    folder_menu(
                        popup,
                        &menu_store,
                        &menu_router,
                        &library,
                        &menu_path,
                        &menu_tracks,
                    )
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
                                .child(node.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(crate::layout::font(TEXT_SMALL))
                                .text_color(palette.fg2)
                                .truncate()
                                .child(meta_parts.join(" · ")),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .font_features(TABULAR_NUMBERS.clone())
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.fg2)
                        .child(long_duration(node.total_duration)),
                )
                .children((!tracks.is_empty()).then(|| {
                    div()
                        .id(("folder-play", index))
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
                            play.update(cx, |store, cx| store.play(&play_tracks, 0, cx));
                        })
                        .child(icon(Icon::Play, ICON_SMALL, crate::theme::color(0xffffff)))
                }))
                .child(icon(Icon::CaretRight, 14.0, palette.fg3)),
        )
        .into_any_element()
}

/// Right-click menu for a subfolder row.
fn folder_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    library: &Library,
    path: &str,
    tracks: &Arc<[usize]>,
) -> PopupMenu {
    let open = router.clone();
    let open_path = path.to_owned();
    playback_menu(popup, store, tracks, track_ids(library, tracks))
        .separator()
        .item(
            PopupMenuItem::new("Open folder")
                .icon(Icon::FolderOpen.menu_icon())
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| {
                        router.go_named(Route::Folder, &open_path, cx);
                    });
                }),
        )
}

/// First track anywhere inside `node`, for cover thumbnails.
fn first_track_in_folder(node: &FolderNode) -> Option<usize> {
    node.tracks
        .first()
        .copied()
        .or_else(|| node.children.iter().find_map(first_track_in_folder))
}

/// Every track in `node` and its subfolders, in tree order.
fn collect_folder_tracks(node: &FolderNode) -> Vec<usize> {
    let mut out = Vec::with_capacity(node.total_tracks);
    collect_folder_tracks_into(node, &mut out);
    out
}

fn collect_folder_tracks_into(node: &FolderNode, out: &mut Vec<usize>) {
    out.extend_from_slice(&node.tracks);
    for child in &node.children {
        collect_folder_tracks_into(child, out);
    }
}

/// Breadcrumb segments `(display_name, full_path)` from `root` down to `target`.
fn breadcrumbs(root: &FolderNode, target: &Path) -> Vec<(String, PathBuf)> {
    let mut trail = Vec::new();
    let mut cursor = root;
    trail.push((cursor.name.clone(), cursor.path.clone()));
    while cursor.path != target {
        let Some(next) = cursor
            .children
            .iter()
            .find(|child| target.starts_with(&child.path))
        else {
            break;
        };
        trail.push((next.name.clone(), next.path.clone()));
        cursor = next;
    }
    trail
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn sample_tree() -> FolderNode {
        FolderNode {
            path: PathBuf::from("/music"),
            name: "/music".to_owned(),
            tracks: vec![0],
            total_tracks: 3,
            total_duration: Duration::from_secs(300),
            children: vec![FolderNode {
                path: PathBuf::from("/music/Jazz"),
                name: "Jazz".to_owned(),
                tracks: vec![],
                total_tracks: 2,
                total_duration: Duration::from_secs(200),
                children: vec![FolderNode {
                    path: PathBuf::from("/music/Jazz/Miles"),
                    name: "Miles".to_owned(),
                    tracks: vec![1, 2],
                    total_tracks: 2,
                    total_duration: Duration::from_secs(200),
                    children: vec![],
                }],
            }],
        }
    }

    #[test]
    fn breadcrumbs_trace_from_root_to_target() {
        let tree = sample_tree();
        let root_trail = breadcrumbs(&tree, Path::new("/music"));
        assert_eq!(root_trail.len(), 1);
        assert_eq!(root_trail[0].0, "/music");

        let trail = breadcrumbs(&tree, Path::new("/music/Jazz/Miles"));
        let names: Vec<&str> = trail.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, vec!["/music", "Jazz", "Miles"]);

        let missing = breadcrumbs(&tree, Path::new("/elsewhere/unknown"));
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0, "/music");
    }

    #[test]
    fn collect_folder_tracks_walks_subfolders_in_order() {
        let tree = sample_tree();
        assert_eq!(collect_folder_tracks(&tree), vec![0, 1, 2]);
        assert_eq!(first_track_in_folder(&tree), Some(0));
        assert_eq!(first_track_in_folder(&tree.children[0]), Some(1));

        let empty_node = FolderNode {
            path: PathBuf::from("/music/Empty"),
            name: "Empty".to_owned(),
            tracks: vec![],
            total_tracks: 0,
            total_duration: Duration::ZERO,
            children: vec![],
        };
        assert_eq!(collect_folder_tracks(&empty_node), Vec::<usize>::new());
        assert_eq!(first_track_in_folder(&empty_node), None);
    }
}
