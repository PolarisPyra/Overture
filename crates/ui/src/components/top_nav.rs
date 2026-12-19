//! The destinations in the window's top navigation row.

// Rust guideline compliant 2026-10-09

use crate::nav::Route;

/// Top navigation links, in the order they show.
pub(crate) const LINKS: [(&str, Route); 7] = [
    ("Home", Route::Home),
    ("Albums", Route::Albums),
    ("Songs", Route::Songs),
    ("Playlists", Route::Playlists),
    ("Artists", Route::Artists),
    ("Genres", Route::Genres),
    ("Stats", Route::Stats),
];

/// Whether nav link `target` should appear active for `route`.
pub(crate) fn is_link_active(route: Route, target: Route) -> bool {
    route == target
        || matches!(
            (route, target),
            (Route::Album(_), Route::Albums)
                | (Route::Artist(_), Route::Artists)
                | (
                    Route::Playlist(_) | Route::SmartPlaylist(_),
                    Route::Playlists
                )
                | (Route::Genre(_), Route::Genres)
        )
}

#[cfg(test)]
mod tests {
    use overture_library::AlbumId;

    use super::*;
    use crate::nav::Router;

    #[test]
    fn detail_routes_highlight_only_their_parent_link() {
        let mut router = Router::default();
        let genre = router.intern("Jazz");
        let cases = [
            (Route::Album(AlbumId(0)), Some(Route::Albums)),
            (Route::Artist(0), Some(Route::Artists)),
            (Route::Playlist(1), Some(Route::Playlists)),
            (Route::SmartPlaylist(2), Some(Route::Playlists)),
            (Route::Genre(genre), Some(Route::Genres)),
            (Route::Stats, Some(Route::Stats)),
            (Route::Settings, None),
        ];
        for (route, expected) in cases {
            let active: Vec<Route> = LINKS
                .iter()
                .map(|&(_, target)| target)
                .filter(|&target| is_link_active(route, target))
                .collect();
            assert_eq!(
                active,
                expected.into_iter().collect::<Vec<_>>(),
                "route {route:?}"
            );
        }
    }
}
