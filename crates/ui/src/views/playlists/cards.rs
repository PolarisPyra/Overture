//! Playlist cards, quick-create preset pills, context menus, and overflow buttons.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use gpui::{
    App, Entity, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _,
    component::menu::{PopupMenu, PopupMenuItem},
    div, px,
};
use overture_library::{
    Library, PlaylistSummary, StoredSmartPlaylist, TrackId, playlist_io::PlaylistFormat,
};

use crate::{
    assets::{Icon, icon},
    nav::{Route, Router},
    store::Store,
    theme::Palette,
    tokens::TEXT_SMALL,
    views::page::{more_menu_button, playback_menu, queue_menu_items, track_ids},
};

use super::{
    confirm_delete_playlist, confirm_delete_smart, open_edit_playlist_dialog,
    smart_dialog::{SmartPlaylistDialog, SmartPreset, preset_definition},
    trigger_export,
};

/// A menu item exporting playlist `id`, named `name`, as `format`.
fn export_item(
    store: &Entity<Store>,
    id: i64,
    name: &str,
    format: PlaylistFormat,
) -> PopupMenuItem {
    let store = store.clone();
    let name = name.to_owned();
    PopupMenuItem::new(format!("Export as {}…", format.label()))
        .icon(Icon::Export.menu_icon())
        .on_click(move |_, _, cx| {
            trigger_export(store.clone(), id, &name, format, cx);
        })
}

/// Quick-create preset pills for common smart playlists.
pub(super) fn preset_strip(
    store: &Entity<Store>,
    router: &Entity<Router>,
    palette: &Palette,
) -> impl IntoElement {
    let presets = [
        ("Recently added", SmartPreset::RecentlyAdded),
        ("Top rated", SmartPreset::TopRated),
        ("Most played", SmartPreset::MostPlayed),
        ("Unplayed", SmartPreset::Unplayed),
    ];
    let hover = palette.bg4;
    let fg = palette.fg;
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .children(
            presets
                .into_iter()
                .enumerate()
                .map(|(index, (label, preset))| {
                    let store = store.clone();
                    let router = router.clone();
                    div()
                        .id(("smart-preset", index))
                        .h(px(34.0))
                        .px(px(14.0))
                        .rounded_full()
                        .bg(palette.bg3)
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.fg)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover).text_color(fg))
                        .on_click(move |_, _, cx| {
                            let definition = preset_definition(preset);
                            let created = store.update(cx, |store, cx| {
                                store.create_smart_playlist(label, &definition, cx)
                            });
                            if let Some(id) = created {
                                router.update(cx, |router, cx| {
                                    router.go(Route::SmartPlaylist(id), cx);
                                });
                            }
                        })
                        .child(icon(Icon::Plus, 14.0, palette.accent))
                        .child(label)
                }),
        )
}

/// Right-click menu for a playlist card.
pub(super) fn playlist_card_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    library: &Library,
    summary: &PlaylistSummary,
    tracks: &Arc<[usize]>,
) -> PopupMenu {
    let id = summary.id;
    let edit_store = store.clone();
    let dup_store = store.clone();
    let dup_router = router.clone();
    let export_store = store.clone();
    let del_store = store.clone();
    let del_router = router.clone();
    let edit_summary = summary.clone();
    let export_name = summary.name.clone();
    let del_name = summary.name.clone();

    if tracks.is_empty() {
        popup
    } else {
        playback_menu(popup, store, tracks, track_ids(library, tracks)).separator()
    }
    .item(
        PopupMenuItem::new("Edit details…")
            .icon(Icon::Pencil.menu_icon())
            .on_click(move |_, window, cx| {
                open_edit_playlist_dialog(edit_store.clone(), &edit_summary, window, cx);
            }),
    )
    .item(
        PopupMenuItem::new("Duplicate")
            .icon(Icon::Copy.menu_icon())
            .on_click(move |_, _, cx| {
                let copy = dup_store.update(cx, |store, cx| store.duplicate_playlist(id, cx));
                if let Some(copy_id) = copy {
                    dup_router.update(cx, |router, cx| router.go(Route::Playlist(copy_id), cx));
                }
            }),
    )
    .item(export_item(
        &export_store,
        id,
        &export_name,
        PlaylistFormat::M3u,
    ))
    .item(export_item(
        &export_store,
        id,
        &export_name,
        PlaylistFormat::Xspf,
    ))
    .item(export_item(
        &export_store,
        id,
        &export_name,
        PlaylistFormat::Pls,
    ))
    .separator()
    .item(
        PopupMenuItem::new("Delete…")
            .icon(Icon::Trash.menu_icon())
            .on_click(move |_, window, cx| {
                confirm_delete_playlist(
                    del_store.clone(),
                    del_router.clone(),
                    id,
                    &del_name,
                    window,
                    cx,
                );
            }),
    )
}

/// Right-click menu for a smart playlist card.
pub(super) fn smart_card_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    library: &Library,
    smart: &StoredSmartPlaylist,
    tracks: &Arc<[usize]>,
) -> PopupMenu {
    let edit_store = store.clone();
    let edit_router = router.clone();
    let edit_smart = smart.clone();
    let del_store = store.clone();
    let del_router = router.clone();
    let del_id = smart.id;
    let del_name = smart.name.clone();

    if tracks.is_empty() {
        popup
    } else {
        playback_menu(popup, store, tracks, track_ids(library, tracks)).separator()
    }
    .item(
        PopupMenuItem::new("Edit rules…")
            .icon(Icon::Pencil.menu_icon())
            .on_click(move |_, window, cx| {
                SmartPlaylistDialog::open_edit(
                    edit_store.clone(),
                    edit_router.clone(),
                    edit_smart.clone(),
                    window,
                    cx,
                );
            }),
    )
    .item(
        PopupMenuItem::new("Delete…")
            .icon(Icon::Trash.menu_icon())
            .on_click(move |_, window, cx| {
                confirm_delete_smart(
                    del_store.clone(),
                    del_router.clone(),
                    del_id,
                    &del_name,
                    window,
                    cx,
                );
            }),
    )
}

/// Overflow dropdown button on a playlist detail hero.
pub(super) fn playlist_more_button(
    store: Entity<Store>,
    router: Entity<Router>,
    summary: PlaylistSummary,
    ids: Vec<TrackId>,
    palette: &Palette,
    cx: &mut App,
) -> impl IntoElement {
    more_menu_button("playlist-more", palette, cx, move |menu, _, _| {
        let id = summary.id;
        let dup_store = store.clone();
        let dup_router = router.clone();
        let export_store = store.clone();
        let del_store = store.clone();
        let del_router = router.clone();
        let export_name = summary.name.clone();
        let del_name = summary.name.clone();
        let menu = menu.min_w(px(190.0));
        if ids.is_empty() {
            menu
        } else {
            queue_menu_items(menu, &store, ids.clone()).separator()
        }
        .item(
            PopupMenuItem::new("Duplicate")
                .icon(Icon::Copy.menu_icon())
                .on_click(move |_, _, cx| {
                    let copy = dup_store.update(cx, |store, cx| store.duplicate_playlist(id, cx));
                    if let Some(copy_id) = copy {
                        dup_router.update(cx, |router, cx| router.go(Route::Playlist(copy_id), cx));
                    }
                }),
        )
        .item(export_item(
            &export_store,
            id,
            &export_name,
            PlaylistFormat::M3u,
        ))
        .item(export_item(
            &export_store,
            id,
            &export_name,
            PlaylistFormat::Xspf,
        ))
        .item(export_item(
            &export_store,
            id,
            &export_name,
            PlaylistFormat::Pls,
        ))
        .separator()
        .item(
            PopupMenuItem::new("Delete playlist…")
                .icon(Icon::Trash.menu_icon())
                .on_click(move |_, window, cx| {
                    confirm_delete_playlist(
                        del_store.clone(),
                        del_router.clone(),
                        id,
                        &del_name,
                        window,
                        cx,
                    );
                }),
        )
    })
}

/// Overflow dropdown button on a smart playlist detail hero.
pub(super) fn smart_more_button(
    store: Entity<Store>,
    router: Entity<Router>,
    smart: StoredSmartPlaylist,
    ids: Vec<TrackId>,
    palette: &Palette,
    cx: &mut App,
) -> impl IntoElement {
    more_menu_button("smart-more", palette, cx, move |menu, _, _| {
        let del_store = store.clone();
        let del_router = router.clone();
        let del_id = smart.id;
        let del_name = smart.name.clone();
        let menu = menu.min_w(px(190.0));
        if ids.is_empty() {
            menu
        } else {
            queue_menu_items(menu, &store, ids.clone()).separator()
        }
        .item(
            PopupMenuItem::new("Delete smart playlist…")
                .icon(Icon::Trash.menu_icon())
                .on_click(move |_, window, cx| {
                    confirm_delete_smart(
                        del_store.clone(),
                        del_router.clone(),
                        del_id,
                        &del_name,
                        window,
                        cx,
                    );
                }),
        )
    })
}
