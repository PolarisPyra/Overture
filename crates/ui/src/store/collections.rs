//! Playlist editing, smart playlists, ratings, mixes and play history.
//!
//! These extend [`Store`] with the library features beyond playback: each
//! change is written to the database first and then mirrored in memory, so
//! views redraw from the same state the next launch loads.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::Context;
use overture_library::{
    AlbumId, DatabaseError, PlayRecord, PlaylistSummary, StoredSmartPlaylist, TrackId, browse,
    mixes::{self, Mix, MixOptions},
    smart::{self, SmartPlaylist},
};

use super::{Store, now};

/// Seconds in a day.
const DAY: i64 = 86_400;
/// How far back daily mixes look into the play history.
const MIX_HISTORY_DAYS: i64 = 90;
/// Tracks an album mix starts from.
const ALBUM_MIX_SEEDS: usize = 5;

/// Playlist details, smart playlists and ratings the views show.
#[derive(Debug, Default)]
pub struct Collections {
    /// Every playlist with its description, size and length, by name.
    pub summaries: Vec<PlaylistSummary>,
    /// Every smart playlist, by name.
    pub smart: Vec<StoredSmartPlaylist>,
    /// Album ratings, 0 to 10, keyed by album artist and album title.
    pub album_ratings: HashMap<(String, String), u8>,
    /// Artist ratings, 0 to 10, keyed by artist name.
    pub artist_ratings: HashMap<String, u8>,
    /// Tracks downloaded for offline use, cached so smart playlists evaluate off SQLite.
    pub offline_tracks: HashSet<TrackId>,
    /// Bumped on every change here, for views caching what they derive from it.
    pub revision: u64,
}

impl Store {
    /// Reads playlist details, smart playlists and ratings from the database.
    #[allow(dead_code)]
    pub(super) fn load_collections(&mut self) {
        let Some(database) = &self.database else {
            return;
        };
        let loaded = (|| {
            Ok::<_, DatabaseError>((
                database.playlist_summaries()?,
                database.smart_playlists()?,
                database.album_ratings()?,
                database.artist_ratings()?,
                database.offline_tracks()?,
            ))
        })();
        match loaded {
            Ok((summaries, smart, album_ratings, artist_ratings, offline_tracks)) => {
                self.collections.summaries = summaries;
                self.collections.smart = smart;
                self.collections.album_ratings = album_ratings;
                self.collections.artist_ratings = artist_ratings;
                self.collections.offline_tracks = offline_tracks;
                self.collections.revision += 1;
            }
            Err(error) => self.report(&error),
        }
    }

    /// Reloads every playlist after a change and redraws.
    fn refresh_playlists(&mut self, cx: &mut Context<Self>) {
        self.load_playlists();
        if let Some(database) = &self.database {
            match database.playlist_summaries() {
                Ok(summaries) => self.collections.summaries = summaries,
                Err(error) => self.report(&error),
            }
        }
        self.collections.revision += 1;
        cx.notify();
    }

    /// Details of playlist `id`.
    #[must_use]
    pub fn playlist_summary(&self, id: i64) -> Option<&PlaylistSummary> {
        self.collections
            .summaries
            .iter()
            .find(|summary| summary.id == id)
    }

    /// Library indices of the tracks of playlist `id` with their positions in it.
    ///
    /// Entries whose track left the library are skipped, so the positions
    /// may have gaps.
    #[must_use]
    pub fn playlist_entries(&self, id: i64) -> Vec<(usize, usize)> {
        self.playlists
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| {
                playlist
                    .tracks
                    .iter()
                    .enumerate()
                    .filter_map(|(position, track)| {
                        self.library.index_of(*track).map(|index| (index, position))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Creates a playlist with a description and tracks; returns its id.
    pub fn create_playlist_with(
        &mut self,
        name: &str,
        description: &str,
        tracks: &[TrackId],
        cx: &mut Context<Self>,
    ) -> Option<i64> {
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let database = self.database.as_mut()?;
        let stamp = now();
        let created = database.create_playlist(name, stamp).and_then(|id| {
            let description = description.trim();
            if !description.is_empty() {
                database.set_playlist_description(id, description, stamp)?;
            }
            if !tracks.is_empty() {
                database.set_playlist_tracks(id, tracks, stamp)?;
            }
            Ok(id)
        });
        let id = match created {
            Ok(id) => Some(id),
            Err(error) => {
                self.report(&error);
                None
            }
        };
        self.refresh_playlists(cx);
        id
    }

    /// Renames playlist `id`; blank names are ignored.
    pub fn rename_playlist(&mut self, id: i64, name: &str, cx: &mut Context<Self>) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        self.edit_playlists(cx, |database| database.rename_playlist(id, name, now()));
    }

    /// Replaces the description of playlist `id`.
    pub fn set_playlist_description(&mut self, id: i64, description: &str, cx: &mut Context<Self>) {
        let description = description.trim();
        self.edit_playlists(cx, |database| {
            database.set_playlist_description(id, description, now())
        });
    }

    /// Copies playlist `id` as "<name> copy" and returns the copy's id.
    pub fn duplicate_playlist(&mut self, id: i64, cx: &mut Context<Self>) -> Option<i64> {
        let name = format!("{} copy", self.playlist_summary(id)?.name);
        let database = self.database.as_mut()?;
        let copy = match database.duplicate_playlist(id, &name, now()) {
            Ok(copy) => Some(copy),
            Err(error) => {
                self.report(&error);
                None
            }
        };
        self.refresh_playlists(cx);
        copy
    }

    /// Deletes playlist `id`.
    pub fn delete_playlist(&mut self, id: i64, cx: &mut Context<Self>) {
        self.edit_playlists(cx, |database| database.delete_playlist(id));
    }

    /// Removes the entries at `positions` from playlist `id`.
    pub fn remove_from_playlist(&mut self, id: i64, positions: &[usize], cx: &mut Context<Self>) {
        self.edit_playlists(cx, |database| {
            database.remove_from_playlist(id, positions, now())
        });
    }

    /// Every entry of playlist `id`, including tracks no longer in the library.
    #[must_use]
    pub fn playlist_tracks(&self, id: i64) -> Option<Vec<TrackId>> {
        self.playlists
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| playlist.tracks.clone())
    }

    /// Replaces every entry of playlist `id`, as when undoing a removal.
    pub fn restore_playlist(&mut self, id: i64, tracks: &[TrackId], cx: &mut Context<Self>) {
        self.edit_playlists(cx, |database| {
            database.set_playlist_tracks(id, tracks, now())
        });
    }

    /// Moves the entries at `positions` of playlist `id` before entry `to`.
    ///
    /// `to` counts positions before the move; past the end appends.
    pub fn move_in_playlist(
        &mut self,
        id: i64,
        positions: &[usize],
        to: usize,
        cx: &mut Context<Self>,
    ) {
        self.edit_playlists(cx, |database| {
            database.move_in_playlist(id, positions, to, now())
        });
    }

    /// Writes playlist `id` to `path` with absolute paths; returns whether it was written.
    ///
    /// The extension of `path` picks the format: `.xspf`, `.pls`, or M3U.
    pub fn export_playlist(&mut self, id: i64, path: &Path) -> bool {
        let Some(database) = &self.database else {
            return false;
        };
        match database.export_playlist(id, &self.library, path, false) {
            Ok(()) => true,
            Err(error) => {
                self.report(&error);
                false
            }
        }
    }

    /// Imports each M3U, M3U8, PLS or XSPF file in `paths` as a new playlist.
    ///
    /// Returns the id of the last playlist imported. Entries that match no
    /// library track are dropped and counted in [`Store::error`].
    pub fn import_playlists(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) -> Option<i64> {
        let database = self.database.as_mut()?;
        let mut last = None;
        let mut missing = 0;
        let mut failure = None;
        for path in paths {
            match database.import_playlist(path, &self.library, now()) {
                Ok((id, unmatched)) => {
                    last = Some(id);
                    missing += unmatched;
                }
                Err(error) => failure = Some(error),
            }
        }
        if let Some(error) = failure {
            self.report(&error);
        } else if missing > 0 {
            self.error =
                Some(format!("{missing} imported entries match no song in the library.").into());
        }
        self.refresh_playlists(cx);
        last
    }

    /// Runs one playlist change against the database, then reloads.
    fn edit_playlists(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut overture_library::Database) -> Result<(), DatabaseError>,
    ) {
        let Some(database) = self.database.as_mut() else {
            return;
        };
        if let Err(error) = change(database) {
            self.report(&error);
        }
        self.refresh_playlists(cx);
    }

    /// Smart playlist `id`.
    #[must_use]
    pub fn smart_playlist(&self, id: i64) -> Option<&StoredSmartPlaylist> {
        self.collections.smart.iter().find(|smart| smart.id == id)
    }

    /// Stores a new smart playlist and returns its id.
    pub fn create_smart_playlist(
        &mut self,
        name: &str,
        definition: &SmartPlaylist,
        cx: &mut Context<Self>,
    ) -> Option<i64> {
        let created = self
            .database
            .as_ref()?
            .create_smart_playlist(name.trim(), definition, now());
        let id = match created {
            Ok(id) => Some(id),
            Err(error) => {
                self.report(&error);
                None
            }
        };
        self.refresh_smart(cx);
        id
    }

    /// Replaces the name and rules of smart playlist `id`.
    pub fn update_smart_playlist(
        &mut self,
        id: i64,
        name: &str,
        definition: &SmartPlaylist,
        cx: &mut Context<Self>,
    ) {
        if let Some(database) = &self.database
            && let Err(error) = database.update_smart_playlist(id, name.trim(), definition, now())
        {
            self.report(&error);
        }
        self.refresh_smart(cx);
    }

    /// Deletes smart playlist `id`.
    pub fn delete_smart_playlist(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Some(database) = &self.database
            && let Err(error) = database.delete_smart_playlist(id)
        {
            self.report(&error);
        }
        self.refresh_smart(cx);
    }

    fn refresh_smart(&mut self, cx: &mut Context<Self>) {
        if let Some(database) = &self.database {
            match database.smart_playlists() {
                Ok(smart) => self.collections.smart = smart,
                Err(error) => self.report(&error),
            }
        }
        self.collections.revision += 1;
        cx.notify();
    }

    /// Library indices of the tracks `definition` matches now, in playlist order.
    ///
    /// `seed` decides the order of randomly sorted playlists.
    #[must_use]
    pub fn evaluate_smart(&self, definition: &SmartPlaylist, seed: u64) -> Vec<usize> {
        let context = smart::Context {
            now: now(),
            offline: Some(&self.collections.offline_tracks),
            seed,
        };
        definition
            .evaluate(&self.library, &context)
            .into_iter()
            .filter_map(|id| self.library.index_of(id))
            .collect()
    }

    /// Rates track `id` from 0 to 10 (half stars), or clears its rating.
    pub fn set_rating(&mut self, id: TrackId, rating: Option<u8>, cx: &mut Context<Self>) {
        self.set_ratings(&[id], rating, cx);
    }

    /// Gives every track in `ids` the same rating, or clears theirs.
    pub fn set_ratings(&mut self, ids: &[TrackId], rating: Option<u8>, cx: &mut Context<Self>) {
        let rating = rating.map(|rating| rating.min(10));
        let mut failure = None;
        if let Some(database) = &self.database {
            for &id in ids {
                if let Err(error) = database.set_rating(id, rating) {
                    failure = Some(error);
                }
            }
        }
        if let Some(error) = failure {
            self.report(&error);
        }
        let indices: Vec<usize> = ids
            .iter()
            .filter_map(|&id| self.library.index_of(id))
            .collect();
        if indices.is_empty() {
            return;
        }
        let library = Arc::make_mut(&mut self.library);
        for index in indices {
            library.tracks[index].rating = rating;
        }
        self.revision += 1;
        cx.notify();
    }

    /// The rating of album `album`, 0 to 10.
    #[must_use]
    pub fn album_rating(&self, album: AlbumId) -> Option<u8> {
        let album = self.library.albums.get(album.0)?;
        self.collections
            .album_ratings
            .get(&(album.artist.to_string(), album.title.to_string()))
            .copied()
    }

    /// Rates album `album` from 0 to 10, or clears its rating.
    pub fn set_album_rating(&mut self, album: AlbumId, rating: Option<u8>, cx: &mut Context<Self>) {
        let Some(album) = self.library.albums.get(album.0) else {
            return;
        };
        let key = (album.artist.to_string(), album.title.to_string());
        let rating = rating.map(|rating| rating.min(10));
        if let Some(database) = &self.database
            && let Err(error) = database.set_album_rating(&key.0, &key.1, rating)
        {
            self.report(&error);
            return;
        }
        match rating {
            Some(rating) => self.collections.album_ratings.insert(key, rating),
            None => self.collections.album_ratings.remove(&key),
        };
        self.collections.revision += 1;
        cx.notify();
    }

    /// The rating of artist `name`, 0 to 10.
    #[must_use]
    pub fn artist_rating(&self, name: &str) -> Option<u8> {
        self.collections.artist_ratings.get(name).copied()
    }

    /// Rates artist `name` from 0 to 10, or clears the rating.
    pub fn set_artist_rating(&mut self, name: &str, rating: Option<u8>, cx: &mut Context<Self>) {
        let rating = rating.map(|rating| rating.min(10));
        if let Some(database) = &self.database
            && let Err(error) = database.set_artist_rating(name, rating)
        {
            self.report(&error);
            return;
        }
        match rating {
            Some(rating) => self
                .collections
                .artist_ratings
                .insert(name.to_owned(), rating),
            None => self.collections.artist_ratings.remove(name),
        };
        self.collections.revision += 1;
        cx.notify();
    }

    /// Plays track ids `ids` from the first, skipping any no longer in the library.
    pub fn play_ids(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let indices: Vec<usize> = ids
            .iter()
            .filter_map(|&id| self.library.index_of(id))
            .collect();
        self.play(&indices, 0, cx);
    }

    /// Plays a mix that starts with track `seed` and continues with similar songs.
    pub fn play_song_mix(&mut self, seed: TrackId, cx: &mut Context<Self>) {
        let mix = mixes::song_mix(&self.library, seed, &mix_options());
        self.play_ids(&mix, cx);
    }

    /// Plays a mix of artist `name` and similar music.
    pub fn play_artist_mix(&mut self, name: &str, cx: &mut Context<Self>) {
        let mix = mixes::artist_mix(&self.library, name, &mix_options());
        self.play_ids(&mix, cx);
    }

    /// Plays a mix of genre `name`, varied across artists.
    pub fn play_genre_mix(&mut self, name: &str, cx: &mut Context<Self>) {
        let mix = mixes::genre_mix(&self.library, name, &mix_options());
        self.play_ids(&mix, cx);
    }

    /// Plays a mix built around the songs of album `album`.
    pub fn play_album_mix(&mut self, album: AlbumId, cx: &mut Context<Self>) {
        let mix = self.album_mix(album);
        self.play_ids(&mix, cx);
    }

    /// Songs like those of album `album`: song mixes of its first tracks, interleaved.
    fn album_mix(&self, album: AlbumId) -> Vec<TrackId> {
        let Some(album) = self.library.albums.get(album.0) else {
            return Vec::new();
        };
        let options = mix_options();
        let seeds: Vec<Vec<TrackId>> = album
            .tracks
            .iter()
            .take(ALBUM_MIX_SEEDS)
            .filter_map(|&index| self.library.tracks.get(index))
            .map(|track| {
                let per_seed = MixOptions {
                    length: options.length.div_ceil(ALBUM_MIX_SEEDS),
                    seed: options.seed ^ track.id.0.unsigned_abs(),
                    ..options.clone()
                };
                mixes::song_mix(&self.library, track.id, &per_seed)
            })
            .collect();
        interleave(&seeds, options.length)
    }

    /// Up to `count` mixes for today, from the genres recent listening leans to.
    ///
    /// Without any play history, the library's biggest genres stand in.
    #[must_use]
    pub fn daily_mixes(&self, count: usize) -> Vec<Mix> {
        let stamp = now();
        let options = MixOptions {
            // The same mixes all day, new ones tomorrow.
            seed: u64::try_from(stamp.div_euclid(DAY)).unwrap_or_default(),
            now: stamp,
            ..MixOptions::default()
        };
        let history = self
            .play_history(stamp - MIX_HISTORY_DAYS * DAY, stamp + 1)
            .unwrap_or_default();
        let daily = mixes::daily_mixes(&self.library, &history, count, &options);
        if !daily.is_empty() {
            return daily;
        }
        let mut genres = browse::genres(&self.library);
        genres.sort_by(|left, right| right.track_count.cmp(&left.track_count));
        let mut used = HashSet::new();
        genres
            .into_iter()
            .take(count)
            .filter_map(|genre| {
                let tracks: Vec<TrackId> = mixes::genre_mix(&self.library, &genre.name, &options)
                    .into_iter()
                    .filter(|id| used.insert(*id))
                    .collect();
                (!tracks.is_empty()).then(|| Mix {
                    name: format!("{} Mix", genre.name),
                    genre: Some(Arc::clone(&genre.name)),
                    artists: Vec::new(),
                    tracks,
                })
            })
            .collect()
    }

    /// History entries that started in `from..to` (seconds since the epoch), oldest first.
    ///
    /// # Errors
    ///
    /// Returns the database error when the history cannot be read.
    pub fn play_history(&self, from: i64, to: i64) -> Result<Vec<PlayRecord>, DatabaseError> {
        self.database
            .as_ref()
            .map_or_else(|| Ok(Vec::new()), |database| database.plays(from, to))
    }

    /// When each track was first played, seconds since the epoch.
    ///
    /// # Errors
    ///
    /// Returns the database error when the history cannot be read.
    pub fn first_plays(&self) -> Result<HashMap<TrackId, i64>, DatabaseError> {
        self.database.as_ref().map_or_else(
            || Ok(HashMap::new()),
            overture_library::Database::first_plays,
        )
    }
}

/// Mix settings for a mix made right now, with a fresh seed each time.
fn mix_options() -> MixOptions {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    // Truncation is fine: any 64 bits of the clock make a good seed.
    #[expect(clippy::cast_possible_truncation, reason = "only used as a seed")]
    let seed = nanos as u64;
    MixOptions {
        seed,
        now: now(),
        ..MixOptions::default()
    }
}

/// Takes one track from each list in turn, skipping repeats, up to `length` tracks.
fn interleave(lists: &[Vec<TrackId>], length: usize) -> Vec<TrackId> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
    for round in 0..longest {
        for list in lists {
            if let Some(&id) = list.get(round)
                && seen.insert(id)
            {
                out.push(id);
                if out.len() == length {
                    return out;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interleaving_alternates_and_skips_repeats() {
        let lists = vec![
            vec![TrackId(1), TrackId(2), TrackId(3)],
            vec![TrackId(4), TrackId(1), TrackId(5)],
        ];
        assert_eq!(
            interleave(&lists, 10),
            vec![TrackId(1), TrackId(4), TrackId(2), TrackId(3), TrackId(5)]
        );
    }

    #[test]
    fn interleaving_stops_at_the_length() {
        let lists = vec![vec![TrackId(1), TrackId(2)], vec![TrackId(3)]];
        assert_eq!(interleave(&lists, 2), vec![TrackId(1), TrackId(3)]);
        assert!(interleave(&[], 5).is_empty());
    }
}
