//! Right-click and "more" menus of tracks and albums.

// Rust guideline compliant 2026-10-09

use std::rc::Rc;

use gpui::component::menu::{PopupMenu, PopupMenuItem};
use gpui::{App, Context, Entity, SharedString, Window, px};
use overture_library::{AlbumId, Library, TrackId};

use crate::{
    assets::Icon,
    components::{
        convert_dialog::ConvertDialog,
        dialog::{Prompt, PromptDialog},
        properties::PropertiesDialog,
        rating::{self, MAX},
        tag_editor::TagEditor,
    },
    nav::{Route, Router},
    store::Store,
};

/// Smallest width of a menu.
const MENU_WIDTH: f32 = 200.0;

/// One track and the places it can lead to, for [`track_menu_in`].
#[derive(Debug, Clone, Copy)]
pub struct TrackTarget {
    /// The track.
    pub id: TrackId,
    /// Its album page.
    pub album: Option<Route>,
    /// Its artist page.
    pub artist: Option<Route>,
    /// The playlist showing it and its position there, for "Remove from this playlist".
    pub playlist: Option<(i64, usize)>,
}

/// The actions on one track: queueing, playlists and where it belongs.
#[expect(
    clippy::too_many_arguments,
    reason = "a menu needs every place it can lead to"
)]
pub fn track_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    id: TrackId,
    album: Option<Route>,
    artist: Option<Route>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let target = TrackTarget {
        id,
        album,
        artist,
        playlist: None,
    };
    track_menu_in(popup, store, router, target, window, cx)
}

/// Like [`track_menu`], with "Remove from this playlist" when shown in one.
pub fn track_menu_in(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    target: TrackTarget,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let id = target.id;
    let rating = store
        .read(cx)
        .library
        .track(id)
        .and_then(|track| track.rating);
    let mix = store.clone();
    let mut popup = queue_items(popup.min_w(px(MENU_WIDTH)), store, &[id]);
    popup = playlist_submenu(popup, store, vec![id], window, cx);
    popup = rate_submenu(popup, store, vec![id], rating, window, cx);
    popup = popup.item(
        PopupMenuItem::new("Song mix")
            .icon(Icon::Mix.menu_icon())
            .on_click(move |_, _, cx| mix.update(cx, |store, cx| store.play_song_mix(id, cx))),
    );
    if let Some((playlist, position)) = target.playlist {
        let remove = store.clone();
        popup = popup.item(
            PopupMenuItem::new("Remove from this playlist")
                .icon(Icon::Close.menu_icon())
                .on_click(move |_, _, cx| remove_from_playlist(&remove, playlist, &[position], cx)),
        );
    }
    popup = popup.separator();
    for (label, glyph, route) in [
        ("Go to album", Icon::Album, target.album),
        ("Go to artist", Icon::Artist, target.artist),
    ] {
        if let Some(route) = route {
            let router = router.clone();
            popup =
                popup.item(PopupMenuItem::new(label).icon(glyph.menu_icon()).on_click(
                    move |_, _, cx| router.update(cx, |router, cx| router.go(route, cx)),
                ));
        }
    }
    if let Some(Route::Album(album)) = target.album {
        let mix = store.clone();
        popup = popup.item(
            PopupMenuItem::new("Album mix")
                .icon(Icon::Mix.menu_icon())
                .on_click(move |_, _, cx| {
                    mix.update(cx, |store, cx| store.play_album_mix(album, cx))
                }),
        );
    }
    if let Some(Route::Artist(artist)) = target.artist {
        let mix = store.clone();
        popup = popup.item(
            PopupMenuItem::new("Artist mix")
                .icon(Icon::Mix.menu_icon())
                .on_click(move |_, _, cx| {
                    mix.update(cx, |store, cx| {
                        if let Some(name) = store
                            .library
                            .artists
                            .get(artist)
                            .map(|a| std::sync::Arc::clone(&a.name))
                        {
                            store.play_artist_mix(&name, cx);
                        }
                    });
                }),
        );
    }
    file_items(popup.separator(), store, id, cx)
}

/// "Show in file manager" and "Convert…" for local files, then "Properties…".
fn file_items(mut popup: PopupMenu, store: &Entity<Store>, id: TrackId, cx: &App) -> PopupMenu {
    let path = store
        .read(cx)
        .library
        .track(id)
        .filter(|track| !track.is_remote())
        .map(|track| track.path.clone());
    if let Some(path) = path {
        let convert = store.clone();
        popup = popup
            .item(
                PopupMenuItem::new("Show in file manager")
                    .icon(Icon::FolderOpen.menu_icon())
                    .on_click(move |_, _, cx| cx.reveal_path(&path)),
            )
            .item(
                PopupMenuItem::new("Convert\u{2026}")
                    .icon(Icon::Waveform.menu_icon())
                    .on_click(move |_, window, cx| {
                        ConvertDialog::open(&convert, &[id], window, cx);
                    }),
            );
    }
    if store.read(cx).tags_editable(id) {
        let tags = store.clone();
        popup = popup.item(
            PopupMenuItem::new("Edit tags\u{2026}")
                .icon(Icon::Pencil.menu_icon())
                .on_click(move |_, window, cx| {
                    TagEditor::open(&tags, &[id], window, cx);
                }),
        );
    }
    let store = store.clone();
    popup.item(
        PopupMenuItem::new("Properties…")
            .icon(Icon::Song.menu_icon())
            .on_click(move |_, window, cx| {
                PropertiesDialog::open(&store, id, window, cx);
            }),
    )
}

/// Removes the entries at `positions` of `playlist`, offering Undo.
pub fn remove_from_playlist(
    store: &Entity<Store>,
    playlist: i64,
    positions: &[usize],
    cx: &mut App,
) {
    let before = store.read(cx).playlist_tracks(playlist);
    store.update(cx, |store, cx| {
        store.remove_from_playlist(playlist, positions, cx)
    });
    let Some(before) = before else {
        return;
    };
    let name = store
        .read(cx)
        .playlist_summary(playlist)
        .map(|summary| summary.name.to_string())
        .unwrap_or_default();
    let message = match positions.len() {
        1 => format!("Removed 1 song from \u{201c}{name}\u{201d}"),
        count => format!("Removed {count} songs from \u{201c}{name}\u{201d}"),
    };
    let store = store.clone();
    crate::components::toast::show(
        message,
        Some(Rc::new(move |cx: &mut App| {
            store.update(cx, |store, cx| {
                store.restore_playlist(playlist, &before, cx)
            });
        })),
        cx,
    );
}

/// The target of the track at library index `index`, shown in `playlist` if any.
#[must_use]
pub fn track_target(
    library: &Library,
    index: usize,
    playlist: Option<(i64, usize)>,
) -> TrackTarget {
    let album = library.album_of.get(index).copied();
    let artist = library.album_of(index).and_then(|album| {
        library
            .artists
            .iter()
            .position(|artist| artist.name == album.artist)
    });
    TrackTarget {
        id: library.tracks[index].id,
        album: album.map(Route::Album),
        artist: artist.map(Route::Artist),
        playlist,
    }
}

/// The actions on several selected tracks at once.
///
/// `playlist` names the playlist they are shown in and their positions there.
pub fn tracks_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    tracks: Vec<usize>,
    playlist: Option<(i64, Vec<usize>)>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let ids = store.read(cx).ids(&tracks);
    let play = store.clone();
    let favorite = store.clone();
    let favorite_ids = ids.clone();
    let count = ids.len();
    let mut popup = popup
        .min_w(px(MENU_WIDTH))
        .label(SharedString::from(format!("{count} songs selected")))
        .item(
            PopupMenuItem::new("Play")
                .icon(Icon::Play.menu_icon())
                .on_click(move |_, _, cx| {
                    play.update(cx, |store, cx| store.play(&tracks, 0, cx));
                }),
        );
    popup = queue_items(popup, store, &ids);
    popup = playlist_submenu(popup, store, ids.clone(), window, cx);
    popup = popup.item(
        PopupMenuItem::new("Add to favorites")
            .icon(Icon::HeartOutline.menu_icon())
            .on_click(move |_, _, cx| {
                favorite.update(cx, |store, cx| {
                    for &id in &favorite_ids {
                        let liked = store.library.track(id).is_some_and(|track| track.favorite);
                        if !liked {
                            store.toggle_favorite(id, cx);
                        }
                    }
                });
            }),
    );
    popup = rate_submenu(popup, store, ids.clone(), None, window, cx);
    let (convert, tags, tag_ids) = (store.clone(), store.clone(), ids.clone());
    popup = popup
        .item(
            PopupMenuItem::new("Edit tags\u{2026}")
                .icon(Icon::Pencil.menu_icon())
                .on_click(move |_, window, cx| {
                    TagEditor::open(&tags, &tag_ids, window, cx);
                }),
        )
        .item(
            PopupMenuItem::new("Convert\u{2026}")
                .icon(Icon::Waveform.menu_icon())
                .on_click(move |_, window, cx| {
                    ConvertDialog::open(&convert, &ids, window, cx);
                }),
        );
    if let Some((playlist, positions)) = playlist {
        let remove = store.clone();
        popup = popup.separator().item(
            PopupMenuItem::new("Remove from this playlist")
                .icon(Icon::Close.menu_icon())
                .on_click(move |_, _, cx| {
                    remove_from_playlist(&remove, playlist, &positions, cx);
                }),
        );
    }
    popup
}

/// The actions on one album: play it, queue it, open it or its artist.
pub fn album_menu(
    popup: PopupMenu,
    store: &Entity<Store>,
    router: &Entity<Router>,
    library: &Library,
    album: AlbumId,
) -> PopupMenu {
    let Some(entry) = library.albums.get(album.0) else {
        return popup;
    };
    let tracks = entry.tracks.clone();
    let ids: Vec<TrackId> = tracks
        .iter()
        .map(|&index| library.tracks[index].id)
        .collect();
    let artist = library
        .artists
        .iter()
        .position(|artist| artist.name == entry.artist);
    let (play, next, queue, mix) = (store.clone(), store.clone(), store.clone(), store.clone());
    let queued = ids.clone();
    let converted = ids.clone();
    let tagged = ids.clone();
    let (convert, tags) = (store.clone(), store.clone());
    let (open, open_artist) = (router.clone(), router.clone());
    let mut popup = popup
        .min_w(px(MENU_WIDTH))
        .item(
            PopupMenuItem::new("Play")
                .icon(Icon::Play.menu_icon())
                .on_click(move |_, _, cx| play.update(cx, |store, cx| store.play(&tracks, 0, cx))),
        )
        .item(
            PopupMenuItem::new("Play next")
                .icon(Icon::Next.menu_icon())
                .on_click(move |_, _, cx| next.update(cx, |store, cx| store.play_next(&ids, cx))),
        )
        .item(
            PopupMenuItem::new("Add to queue")
                .icon(Icon::Queue.menu_icon())
                .on_click(move |_, _, cx| queue.update(cx, |store, cx| store.enqueue(&queued, cx))),
        )
        .item(
            PopupMenuItem::new("Album mix")
                .icon(Icon::Mix.menu_icon())
                .on_click(move |_, _, cx| {
                    mix.update(cx, |store, cx| store.play_album_mix(album, cx))
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new("Go to album")
                .icon(Icon::Album.menu_icon())
                .on_click(move |_, _, cx| {
                    open.update(cx, |router, cx| router.go(Route::Album(album), cx))
                }),
        );
    if let Some(artist) = artist {
        popup = popup.item(
            PopupMenuItem::new("Go to artist")
                .icon(Icon::Artist.menu_icon())
                .on_click(move |_, _, cx| {
                    open_artist.update(cx, |router, cx| router.go(Route::Artist(artist), cx))
                }),
        );
    }
    popup
        .separator()
        .item(
            PopupMenuItem::new("Edit tags\u{2026}")
                .icon(Icon::Pencil.menu_icon())
                .on_click(move |_, window, cx| {
                    TagEditor::open(&tags, &tagged, window, cx);
                }),
        )
        .item(
            PopupMenuItem::new("Convert\u{2026}")
                .icon(Icon::Waveform.menu_icon())
                .on_click(move |_, window, cx| {
                    ConvertDialog::open(&convert, &converted, window, cx);
                }),
        )
}

/// "Play next" and "Add to queue" for `ids`.
fn queue_items(popup: PopupMenu, store: &Entity<Store>, ids: &[TrackId]) -> PopupMenu {
    let (next, queue) = (store.clone(), store.clone());
    let (next_ids, queue_ids) = (ids.to_vec(), ids.to_vec());
    popup
        .item(
            PopupMenuItem::new("Play next")
                .icon(Icon::Next.menu_icon())
                .on_click(move |_, _, cx| {
                    next.update(cx, |store, cx| store.play_next(&next_ids, cx));
                }),
        )
        .item(
            PopupMenuItem::new("Add to queue")
                .icon(Icon::Queue.menu_icon())
                .on_click(move |_, _, cx| {
                    queue.update(cx, |store, cx| store.enqueue(&queue_ids, cx));
                }),
        )
}

/// "Add to playlist", listing every playlist after "New playlist…".
fn playlist_submenu(
    popup: PopupMenu,
    store: &Entity<Store>,
    ids: Vec<TrackId>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let playlists = playlist_names(store, cx);
    let store = store.clone();
    popup.submenu_with_icon(
        Some(Icon::Playlist.menu_icon()),
        "Add to playlist",
        window,
        cx,
        move |mut submenu, _, _| {
            let (create, tracks) = (store.clone(), ids.clone());
            submenu = submenu.item(
                PopupMenuItem::new("New playlist…")
                    .icon(Icon::Plus.menu_icon())
                    .on_click(move |_, window, cx| {
                        new_playlist(&create, tracks.clone(), window, cx)
                    }),
            );
            if !playlists.is_empty() {
                submenu = submenu.separator();
            }
            for (playlist, name) in &playlists {
                let (lists, tracks, playlist) = (store.clone(), ids.clone(), *playlist);
                submenu = submenu.item(
                    PopupMenuItem::new(name.clone())
                        .icon(Icon::Playlist.menu_icon())
                        .on_click(move |_, _, cx| {
                            lists.update(cx, |store, cx| {
                                store.add_to_playlist(playlist, &tracks, cx)
                            });
                        }),
                );
            }
            submenu
        },
    )
}

/// "Rate", from five stars down to no rating, with `current` checked.
fn rate_submenu(
    popup: PopupMenu,
    store: &Entity<Store>,
    ids: Vec<TrackId>,
    current: Option<u8>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let store = store.clone();
    popup.submenu_with_icon(
        Some(Icon::StarOutline.menu_icon()),
        "Rate",
        window,
        cx,
        move |mut submenu, _, _| {
            for value in (1..=MAX).rev() {
                let (rate, tracks) = (store.clone(), ids.clone());
                submenu = submenu.item(
                    PopupMenuItem::new(rating::label(value))
                        .checked(current == Some(value))
                        .on_click(move |_, _, cx| {
                            rate.update(cx, |store, cx| {
                                store.set_ratings(&tracks, Some(value), cx)
                            });
                        }),
                );
            }
            let (clear, tracks) = (store.clone(), ids.clone());
            submenu.separator().item(
                PopupMenuItem::new("No rating")
                    .checked(current.is_none() && ids.len() == 1)
                    .on_click(move |_, _, cx| {
                        clear.update(cx, |store, cx| store.set_ratings(&tracks, None, cx));
                    }),
            )
        },
    )
}

/// Asks for a name, then creates a playlist holding `tracks` and opens nothing else.
pub fn new_playlist(
    store: &Entity<Store>,
    tracks: Vec<TrackId>,
    window: &mut Window,
    cx: &mut App,
) {
    let store = store.clone();
    PromptDialog::open(
        Prompt {
            title: "New playlist".into(),
            confirm: "Create".into(),
            name: String::new(),
            description: Some(String::new()),
            on_submit: Rc::new(move |name, description, _, cx| {
                store.update(cx, |store, cx| {
                    store.create_playlist_with(&name, &description, &tracks, cx);
                });
            }),
        },
        window,
        cx,
    );
}

/// Names of the user's playlists, for the "Add to playlist" submenu.
fn playlist_names(store: &Entity<Store>, cx: &App) -> Vec<(i64, SharedString)> {
    store
        .read(cx)
        .playlists
        .iter()
        .map(|playlist| (playlist.id, playlist.name.clone()))
        .collect()
}
