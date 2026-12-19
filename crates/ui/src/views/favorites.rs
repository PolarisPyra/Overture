//! Favorites collection page.

// Rust guideline compliant 2026-10-09

use std::{rc::Rc, sync::Arc};

use gpui::{
    Context, Entity, IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _,
    Window, div,
};
use overture_library::Library;

use crate::{
    assets::Icon,
    components::{
        dialog::{Prompt, PromptDialog},
        tracklist::{long_duration, songs},
    },
    nav::{Route, Router},
    store::Store,
    theme::palette,
    views::{
        page::{
            Hero, action_bar, albums, albums_of_tracks, compact_hero, empty_state, header,
            hero_mosaic, icon_pill, page_frame, play_actions, queue_more_button, total_duration,
            track_ids,
        },
        track_table::{TrackSource, TrackTable},
    },
};

/// The Favorites page (`Route::Favorites`).
pub struct FavoritesView {
    store: Entity<Store>,
    router: Entity<Router>,
    table: TrackTable,
    cached: Option<(u64, Arc<[usize]>)>,
}

impl std::fmt::Debug for FavoritesView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FavoritesView").finish_non_exhaustive()
    }
}

impl FavoritesView {
    /// Creates the Favorites view following the shared store and router.
    pub fn new(store: Entity<Store>, router: Entity<Router>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        cx.observe(&router, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            router,
            table: TrackTable::new(cx),
            cached: None,
        }
    }

    fn favorites(&mut self, store: &Store) -> Arc<[usize]> {
        let fresh = self
            .cached
            .as_ref()
            .is_some_and(|(revision, _)| *revision == store.revision);
        if !fresh {
            let tracks: Arc<[usize]> = collect_favorites(&store.library).into();
            self.cached = Some((store.revision, tracks));
        }
        self.cached
            .as_ref()
            .map_or_else(|| Arc::from([]), |(_, tracks)| Arc::clone(tracks))
    }
}

impl Render for FavoritesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let state = self.store.read(cx);
        let library = Arc::clone(&state.library);
        let tracks = self.favorites(state);

        if tracks.is_empty() {
            return page_frame(window)
                .child(header("Favorites", Some("0 songs".into()), div(), &palette))
                .child(empty_state(
                    Icon::HeartOutline,
                    "No favorites yet",
                    "Click the heart on any song to keep it here.",
                    &palette,
                ));
        }

        let source = TrackSource::tracks(Arc::clone(&tracks));
        let ordered = self.table.ordered(&source, self.store.read(cx));
        let album_count = albums_of_tracks(&library, &ordered).len();
        let duration = total_duration(&library, &ordered);
        let art = hero_mosaic(
            &library,
            ordered.iter().copied(),
            Icon::Heart,
            &palette,
            window,
            cx,
        );

        let ids = track_ids(&library, &ordered);
        let save_store = self.store.clone();
        let save_router = self.router.clone();
        let save_ids = ids.clone();
        let actions = action_bar()
            .child(play_actions("favorites", &ordered, &self.store, &palette))
            .child(
                icon_pill(
                    "favorites-save-playlist",
                    Icon::Playlist,
                    "Save as playlist",
                    false,
                    &palette,
                )
                .on_click(move |_, window, cx| {
                    let store = save_store.clone();
                    let router = save_router.clone();
                    let tracks = save_ids.clone();
                    PromptDialog::open(
                        Prompt {
                            title: "Save favorites as playlist".into(),
                            confirm: "Create".into(),
                            name: "Favorites".to_owned(),
                            description: Some(String::new()),
                            on_submit: Rc::new(move |name, description, _, cx| {
                                let created = store.update(cx, |store, cx| {
                                    store.create_playlist_with(&name, &description, &tracks, cx)
                                });
                                if let Some(id) = created {
                                    router.update(cx, |router, cx| {
                                        router.go(Route::Playlist(id), cx);
                                    });
                                }
                            }),
                        },
                        window,
                        cx,
                    );
                }),
            )
            .child(queue_more_button(
                "favorites-more",
                self.store.clone(),
                ids,
                &palette,
                cx,
            ));

        let summary = format!(
            "{} · {} · {}",
            songs(ordered.len()),
            albums(album_count),
            long_duration(duration),
        );

        page_frame(window)
            .child(compact_hero(
                art,
                Hero {
                    kicker: "Collection",
                    title: "Favorites".into(),
                },
                vec![div().child(summary).into_any_element()],
                actions,
                &palette,
            ))
            .child(self.table.render(
                "favorites-tracks",
                window,
                &source,
                &self.store,
                &self.router,
                cx,
            ))
    }
}

/// Indices of favorited tracks in library order.
fn collect_favorites(library: &Library) -> Vec<usize> {
    library
        .tracks
        .iter()
        .enumerate()
        .filter(|(_, track)| track.favorite)
        .map(|(index, _)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use overture_library::{Track, TrackId};

    use super::*;

    #[test]
    fn collect_favorites_keeps_only_favorited_tracks() {
        let library = Library::new(vec![
            Track {
                id: TrackId(1),
                title: "A".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                album_artist: "Artist".into(),
                track_no: Some(1),
                favorite: false,
                ..Track::default()
            },
            Track {
                id: TrackId(2),
                title: "B".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                album_artist: "Artist".into(),
                track_no: Some(2),
                favorite: true,
                ..Track::default()
            },
            Track {
                id: TrackId(3),
                title: "C".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                album_artist: "Artist".into(),
                track_no: Some(3),
                favorite: true,
                ..Track::default()
            },
        ]);
        let ids: Vec<i64> = collect_favorites(&library)
            .into_iter()
            .map(|index| library.tracks[index].id.0)
            .collect();
        assert_eq!(ids, vec![2, 3]);
        assert!(collect_favorites(&Library::default()).is_empty());
    }
}
