//! Playlists directory, playlist detail, and smart playlist detail/editor pages.

// Rust guideline compliant 2026-10-09

mod cards;
mod smart_dialog;
mod workspace;

use std::{collections::HashMap, path::PathBuf, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, IntoElement, ParentElement as _, PathPromptOptions, Render,
    ScrollHandle, StatefulInteractiveElement as _, Styled as _, UniformListScrollHandle, Window,
    div, px,
};
use overture_library::{PlaylistSummary, StoredSmartPlaylist, playlist_io::PlaylistFormat};

use crate::{
    assets::Icon,
    components::{
        dialog::{ConfirmDialog, Prompt, PromptDialog, Tone},
        toast,
        tracklist::{long_duration, songs},
    },
    nav::{Route, Router},
    store::Store,
    theme::Palette,
    views::{
        page::{
            action_bar, back_link, empty_state, icon_pill, page_frame, total_duration, track_ids,
        },
        track_table::{TrackSource, TrackTable},
    },
};

use self::{
    cards::{playlist_more_button, smart_more_button},
    smart_dialog::{SmartPlaylistDialog, summarize_smart},
};

/// Cached smart playlist evaluation so frames do not re-scan the library.
struct SmartEvalCache {
    revision: u64,
    collections_revision: u64,
    id: i64,
    tracks: Arc<[usize]>,
}

/// The Playlists overview (`Route::Playlists`), Playlist detail (`Route::Playlist`),
/// and Smart Playlist detail (`Route::SmartPlaylist`).
pub struct PlaylistsView {
    store: Entity<Store>,
    router: Entity<Router>,
    artist_scroll: ScrollHandle,
    rankings: Option<workspace::Rankings>,
    overview_scroll: ScrollHandle,
    table: TrackTable,
    route_scrolls: HashMap<Route, UniformListScrollHandle>,
    last_route: Option<Route>,
    smart_cache: Option<SmartEvalCache>,
}

impl std::fmt::Debug for PlaylistsView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaylistsView").finish_non_exhaustive()
    }
}

impl PlaylistsView {
    /// Creates the playlists view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            artist_scroll: ScrollHandle::new(),
            rankings: None,
            overview_scroll: ScrollHandle::new(),
            table: TrackTable::new(cx),
            route_scrolls: HashMap::new(),
            last_route: None,
            smart_cache: None,
        }
    }

    fn evaluate_smart_cached(
        &mut self,
        store: &Store,
        smart: &StoredSmartPlaylist,
    ) -> Arc<[usize]> {
        let fresh = self.smart_cache.as_ref().is_some_and(|cache| {
            cache.revision == store.revision
                && cache.collections_revision == store.collections.revision
                && cache.id == smart.id
        });
        if !fresh {
            let seed = smart.id.unsigned_abs().wrapping_add(1);
            let tracks: Arc<[usize]> = store.evaluate_smart(&smart.definition, seed).into();
            self.smart_cache = Some(SmartEvalCache {
                revision: store.revision,
                collections_revision: store.collections.revision,
                id: smart.id,
                tracks,
            });
        }
        self.smart_cache
            .as_ref()
            .map_or_else(|| Arc::from([]), |cache| Arc::clone(&cache.tracks))
    }

    fn render_playlist_detail(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = crate::theme::palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let Some(summary) = state.playlist_summary(id).cloned() else {
            return page_frame(window)
                .child(back_link(
                    "playlist-missing-back",
                    "Playlists",
                    Route::Playlists,
                    &self.router,
                    &palette,
                ))
                .child(empty_state(
                    Icon::Playlist,
                    "Playlist not found",
                    "This playlist may have been deleted.",
                    &palette,
                ))
                .into_any_element();
        };
        let entries = state.playlist_entries(id);
        let source = TrackSource::playlist(id, &entries);
        let ordered = self.table.ordered(&source, self.store.read(cx));
        let duration = total_duration(&library, &ordered);
        let edit_store = self.store.clone();
        let edit_summary = summary.clone();
        let ids = track_ids(&library, &ordered);

        let actions = action_bar()
            .child(
                icon_pill("playlist-edit", Icon::Pencil, "Edit", false, &palette).on_click(
                    move |_, window, cx| {
                        open_edit_playlist_dialog(edit_store.clone(), &edit_summary, window, cx);
                    },
                ),
            )
            .child(playlist_more_button(
                self.store.clone(),
                self.router.clone(),
                summary.clone(),
                ids,
                &palette,
                cx,
            ));

        let body: AnyElement = if entries.is_empty() {
            empty_state(
                Icon::Playlist,
                "This playlist is empty",
                "Right-click any song in your library and choose Add to playlist.",
                &palette,
            )
        } else {
            self.table.render(
                "playlist-tracks",
                window,
                &source,
                &self.store,
                &self.router,
                cx,
            )
        };

        let banner = self.banner(
            workspace::Banner {
                kind: "Playlist",
                title: summary.name,
                description: summary.description,
                duration,
                tracks: ordered,
                actions,
                cover: summary
                    .cover_track
                    .and_then(|id| library.index_of(id))
                    .or_else(|| source.tracks.first().copied()),
            },
            window,
            cx,
        );
        workspace::center(banner, body, palette)
    }

    fn render_smart_detail(
        &mut self,
        id: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = crate::theme::palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let Some(smart) = state.smart_playlist(id).cloned() else {
            return page_frame(window)
                .child(back_link(
                    "smart-missing-back",
                    "Playlists",
                    Route::Playlists,
                    &self.router,
                    &palette,
                ))
                .child(empty_state(
                    Icon::Smart,
                    "Smart playlist not found",
                    "This smart playlist may have been deleted.",
                    &palette,
                ))
                .into_any_element();
        };
        let tracks = self.evaluate_smart_cached(state, &smart);
        let source = TrackSource::tracks(Arc::clone(&tracks));
        let ordered = self.table.ordered(&source, self.store.read(cx));
        let duration = total_duration(&library, &ordered);
        let edit_store = self.store.clone();
        let edit_router = self.router.clone();
        let edit_smart = smart.clone();
        let ids = track_ids(&library, &ordered);

        let actions = action_bar()
            .child(
                icon_pill("smart-edit", Icon::Pencil, "Edit rules", false, &palette).on_click(
                    move |_, window, cx| {
                        SmartPlaylistDialog::open_edit(
                            edit_store.clone(),
                            edit_router.clone(),
                            edit_smart.clone(),
                            window,
                            cx,
                        );
                    },
                ),
            )
            .child(smart_more_button(
                self.store.clone(),
                self.router.clone(),
                smart.clone(),
                ids,
                &palette,
                cx,
            ));

        let body: AnyElement = if tracks.is_empty() {
            empty_state(
                Icon::Smart,
                "No matching songs",
                "Edit the rules to match songs from your library.",
                &palette,
            )
        } else {
            self.table.render(
                "smart-playlist-tracks",
                window,
                &source,
                &self.store,
                &self.router,
                cx,
            )
        };

        let banner = self.banner(
            workspace::Banner {
                kind: "Smart playlist",
                title: smart.name,
                description: summarize_smart(&smart.definition),
                duration,
                tracks: ordered,
                actions,
                cover: tracks.first().copied(),
            },
            window,
            cx,
        );
        workspace::center(banner, body, palette)
    }
}

impl Render for PlaylistsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.workspace(window, cx)
    }
}

/// Opens the dialog to create an empty playlist and navigates to it.
fn open_create_playlist_dialog(
    store: Entity<Store>,
    router: Entity<Router>,
    window: &mut Window,
    cx: &mut App,
) {
    PromptDialog::open(
        Prompt {
            title: "New playlist".into(),
            confirm: "Create".into(),
            name: String::new(),
            description: Some(String::new()),
            on_submit: Rc::new(move |name, description, _, cx| {
                let created = store.update(cx, |store, cx| {
                    store.create_playlist_with(&name, &description, &[], cx)
                });
                if let Some(id) = created {
                    router.update(cx, |router, cx| router.go(Route::Playlist(id), cx));
                }
            }),
        },
        window,
        cx,
    );
}

/// Opens the dialog to rename and edit a playlist's description.
pub(super) fn open_edit_playlist_dialog(
    store: Entity<Store>,
    summary: &PlaylistSummary,
    window: &mut Window,
    cx: &mut App,
) {
    let id = summary.id;
    PromptDialog::open(
        Prompt {
            title: "Edit playlist".into(),
            confirm: "Save".into(),
            name: summary.name.clone(),
            description: Some(summary.description.clone()),
            on_submit: Rc::new(move |name, description, _, cx| {
                store.update(cx, |store, cx| {
                    store.rename_playlist(id, &name, cx);
                    store.set_playlist_description(id, &description, cx);
                });
            }),
        },
        window,
        cx,
    );
}

/// Confirms deleting a user playlist.
pub(super) fn confirm_delete_playlist(
    store: Entity<Store>,
    router: Entity<Router>,
    id: i64,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    ConfirmDialog::open(
        "Delete playlist",
        format!("Delete \"{name}\"? Your music files will not be affected."),
        "Delete",
        Tone::Danger,
        Rc::new(move |_, cx| {
            store.update(cx, |store, cx| store.delete_playlist(id, cx));
            router.update(cx, |router, cx| {
                if router.route == Route::Playlist(id) {
                    router.go(Route::Playlists, cx);
                }
            });
        }),
        window,
        cx,
    );
}

/// Confirms deleting a smart playlist.
pub(super) fn confirm_delete_smart(
    store: Entity<Store>,
    router: Entity<Router>,
    id: i64,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    ConfirmDialog::open(
        "Delete smart playlist",
        format!("Delete smart playlist \"{name}\"?"),
        "Delete",
        Tone::Danger,
        Rc::new(move |_, cx| {
            store.update(cx, |store, cx| store.delete_smart_playlist(id, cx));
            router.update(cx, |router, cx| {
                if router.route == Route::SmartPlaylist(id) {
                    router.go(Route::Playlists, cx);
                }
            });
        }),
        window,
        cx,
    );
}

/// Opens the native file picker to import M3U/PLS/XSPF playlists.
fn trigger_import(store: Entity<Store>, router: Entity<Router>, cx: &mut App) {
    let prompt = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Import playlists".into()),
    });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = prompt.await
            && !paths.is_empty()
        {
            cx.update(|cx| {
                let imported = store.update(cx, |store, cx| store.import_playlists(&paths, cx));
                if let Some(id) = imported {
                    router.update(cx, |router, cx| router.go(Route::Playlist(id), cx));
                }
            });
        }
    })
    .detach();
}

/// Opens the native save dialog to export a playlist as `format`.
///
/// The saved file's extension decides the format written, so a name typed
/// with another playlist extension is honored.
pub(super) fn trigger_export(
    store: Entity<Store>,
    id: i64,
    name: &str,
    format: PlaylistFormat,
    cx: &mut App,
) {
    let suggested = format!("{}.{}", safe_filename(name), format.extension());
    let shown = name.to_owned();
    let directory = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let prompt = cx.prompt_for_new_path(&directory, Some(&suggested));
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(path))) = prompt.await {
            cx.update(|cx| {
                if store.update(cx, |store, _| store.export_playlist(id, &path)) {
                    let format = PlaylistFormat::from_path(&path).unwrap_or(PlaylistFormat::M3u);
                    toast::show(
                        format!("Exported “{shown}” as {}", format.label()),
                        None,
                        cx,
                    );
                }
            });
        }
    })
    .detach();
}

/// Replaces path separators so a playlist name makes a safe default export filename.
pub(super) fn safe_filename(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            other => other,
        })
        .collect();
    if cleaned.is_empty() {
        "playlist".to_owned()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_filename_sanitizes_separators_and_blank_names() {
        assert_eq!(
            safe_filename("Jazz / Late Night: Vol*1"),
            "Jazz - Late Night- Vol-1"
        );
        assert_eq!(safe_filename("   "), "playlist");
    }
}
