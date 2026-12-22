//! Playlists: creating, editing, reordering, importing and exporting.

// Rust guideline compliant 2026-10-09

use std::{collections::HashSet, fs, path::Path, time::Duration};

use rusqlite::{OptionalExtension, params};

use super::{Database, DatabaseError, millis};
use crate::{
    models::{Library, TrackId},
    playlist_io::{self, PlaylistFormat},
};

/// A playlist with its tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    /// Database row.
    pub id: i64,
    /// Name shown to the user.
    pub name: String,
    /// Free-form description.
    pub description: String,
    /// When it was created, seconds since the epoch.
    pub created_at: i64,
    /// When it last changed, seconds since the epoch.
    pub updated_at: i64,
    /// Track whose cover represents the playlist.
    pub cover_track: Option<TrackId>,
    /// Remote provider the playlist is synced with.
    pub provider_id: Option<i64>,
    /// Identifier of the playlist at its provider.
    pub remote_id: Option<String>,
    /// Tracks in order.
    pub tracks: Vec<TrackId>,
}

/// A playlist's details without its tracks, for lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistSummary {
    /// Database row.
    pub id: i64,
    /// Name shown to the user.
    pub name: String,
    /// Free-form description.
    pub description: String,
    /// How many entries it has.
    pub track_count: usize,
    /// Total length of its entries.
    pub duration: Duration,
    /// When it was created, seconds since the epoch.
    pub created_at: i64,
    /// When it last changed, seconds since the epoch.
    pub updated_at: i64,
    /// Track whose cover represents the playlist.
    pub cover_track: Option<TrackId>,
    /// Remote provider the playlist is synced with.
    pub provider_id: Option<i64>,
}

/// Inserts `tracks` into `list` before position `at` (clamped to the end).
pub(crate) fn insert_at(list: &mut Vec<TrackId>, at: usize, tracks: &[TrackId]) {
    let at = at.min(list.len());
    list.splice(at..at, tracks.iter().copied());
}

/// Removes the entries at `positions` (out-of-range positions are ignored).
pub(crate) fn remove_positions(list: &mut Vec<TrackId>, positions: &[usize]) {
    let drop: HashSet<usize> = positions.iter().copied().collect();
    let mut index = 0;
    list.retain(|_| {
        let keep = !drop.contains(&index);
        index += 1;
        keep
    });
}

/// Moves the entries at `positions` so they start at `to`, keeping their relative order.
///
/// `to` is a position in the list as it was before the move; entries moved
/// down land after the entry that was at `to - 1`.
pub(crate) fn move_positions(list: &mut Vec<TrackId>, positions: &[usize], to: usize) {
    let mut moving: Vec<usize> = positions
        .iter()
        .copied()
        .filter(|&position| position < list.len())
        .collect();
    moving.sort_unstable();
    moving.dedup();
    let before = moving.iter().filter(|&&position| position < to).count();
    let picked: Vec<TrackId> = moving.iter().map(|&position| list[position]).collect();
    remove_positions(list, &moving);
    let at = to.saturating_sub(before).min(list.len());
    insert_at(list, at, &picked);
}

impl Database {
    /// Every playlist as its id, name and track ids, in order.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn playlists(&self) -> Result<Vec<(i64, String, Vec<TrackId>)>, DatabaseError> {
        let mut statement = self.connection.prepare(
            "SELECT p.id, p.name, e.track_id
             FROM playlists p
             LEFT JOIN playlist_tracks e ON e.playlist_id = p.id
             ORDER BY p.name COLLATE NOCASE, p.id, e.position",
        )?;
        let mut rows = statement.query([])?;
        let mut lists: Vec<(i64, String, Vec<TrackId>)> = Vec::new();
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            let track: Option<i64> = row.get(2)?;
            if lists.last().is_none_or(|(last_id, _, _)| *last_id != id) {
                let name: String = row.get(1)?;
                lists.push((id, name, Vec::new()));
            }
            if let (Some(track_id), Some((_, _, tracks))) = (track, lists.last_mut()) {
                tracks.push(TrackId(track_id));
            }
        }
        Ok(lists)
    }

    /// Every playlist with its entry count and total length, by name.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn playlist_summaries(&self) -> Result<Vec<PlaylistSummary>, DatabaseError> {
        Ok(self
            .connection
            .prepare(
                "SELECT p.id, p.name, p.description, COUNT(e.track_id),
                        COALESCE(SUM(t.duration_ms), 0), p.created_at, p.updated_at,
                        p.cover_track, p.provider_id
                 FROM playlists p
                 LEFT JOIN playlist_tracks e ON e.playlist_id = p.id
                 LEFT JOIN tracks t ON t.id = e.track_id
                 GROUP BY p.id ORDER BY p.name COLLATE NOCASE",
            )?
            .query_map([], |row| {
                Ok(PlaylistSummary {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    description: row.get(2)?,
                    track_count: usize::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                    duration: millis(row.get(4)?),
                    created_at: row.get(5)?,
                    updated_at: row.get(6)?,
                    cover_track: row.get::<_, Option<i64>>(7)?.map(TrackId),
                    provider_id: row.get(8)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// The track ids of playlist `id`, in order.
    fn playlist_tracks(&self, id: i64) -> Result<Vec<TrackId>, DatabaseError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT track_id FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position",
            )?
            .query_map([id], |row| Ok(TrackId(row.get(0)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Playlist `id` with its tracks.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn playlist(&self, id: i64) -> Result<Option<Playlist>, DatabaseError> {
        let Some(mut playlist) = self
            .connection
            .query_row(
                "SELECT id, name, description, created_at, updated_at, cover_track, provider_id,
                        remote_id FROM playlists WHERE id = ?1",
                [id],
                |row| {
                    Ok(Playlist {
                        id: row.get(0)?,
                        name: row.get(1)?,
                        description: row.get(2)?,
                        created_at: row.get(3)?,
                        updated_at: row.get(4)?,
                        cover_track: row.get::<_, Option<i64>>(5)?.map(TrackId),
                        provider_id: row.get(6)?,
                        remote_id: row.get(7)?,
                        tracks: Vec::new(),
                    })
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        playlist.tracks = self.playlist_tracks(id)?;
        Ok(Some(playlist))
    }

    /// Creates a playlist named `name` and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails.
    pub fn create_playlist(&self, name: &str, now: i64) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO playlists (name, created_at, updated_at) VALUES (?1, ?2, ?2)",
            params![name, now],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Links playlist `id` to a remote provider's playlist, or unlinks it with `None`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn set_playlist_remote(
        &self,
        id: i64,
        remote: Option<(i64, &str)>,
    ) -> Result<(), DatabaseError> {
        self.update_playlist(
            id,
            "provider_id = ?2, remote_id = ?3",
            params![
                id,
                remote.map(|(provider, _)| provider),
                remote.map(|(_, remote)| remote)
            ],
        )
    }

    /// Runs `UPDATE playlists SET {set} WHERE id = ?1`, failing when nothing matched.
    fn update_playlist(
        &self,
        id: i64,
        set: &str,
        values: &[&dyn rusqlite::ToSql],
    ) -> Result<(), DatabaseError> {
        let changed = self
            .connection
            .execute(&format!("UPDATE playlists SET {set} WHERE id = ?1"), values)?;
        if changed == 0 {
            return Err(DatabaseError::Missing("playlist", id));
        }
        Ok(())
    }

    /// Renames playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn rename_playlist(&self, id: i64, name: &str, now: i64) -> Result<(), DatabaseError> {
        self.update_playlist(id, "name = ?2, updated_at = ?3", params![id, name, now])
    }

    /// Sets the description of playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn set_playlist_description(
        &self,
        id: i64,
        description: &str,
        now: i64,
    ) -> Result<(), DatabaseError> {
        self.update_playlist(
            id,
            "description = ?2, updated_at = ?3",
            params![id, description, now],
        )
    }

    /// Sets (or clears) the track whose cover represents playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn set_playlist_cover(
        &self,
        id: i64,
        track: Option<TrackId>,
        now: i64,
    ) -> Result<(), DatabaseError> {
        self.update_playlist(
            id,
            "cover_track = ?2, updated_at = ?3",
            params![id, track.map(|track| track.0), now],
        )
    }

    /// Deletes playlist `id` and its entries.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn delete_playlist(&self, id: i64) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM playlists WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Copies playlist `id` (description, cover and tracks) under `name`; returns the copy's id.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn duplicate_playlist(
        &mut self,
        id: i64,
        name: &str,
        now: i64,
    ) -> Result<i64, DatabaseError> {
        let source = self
            .playlist(id)?
            .ok_or(DatabaseError::Missing("playlist", id))?;
        let copy = self.create_playlist(name, now)?;
        self.connection.execute(
            "UPDATE playlists SET description = ?2, cover_track = ?3 WHERE id = ?1",
            params![
                copy,
                source.description,
                source.cover_track.map(|track| track.0)
            ],
        )?;
        self.write_playlist(copy, &source.tracks, now)?;
        Ok(copy)
    }

    /// Replaces the entries of playlist `id` with `tracks`, in one transaction.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist, or
    /// [`DatabaseError::Sqlite`] when writing fails (for example an unknown track id).
    pub fn set_playlist_tracks(
        &mut self,
        id: i64,
        tracks: &[TrackId],
        now: i64,
    ) -> Result<(), DatabaseError> {
        if !self.exists("playlists", id)? {
            return Err(DatabaseError::Missing("playlist", id));
        }
        self.write_playlist(id, tracks, now)
    }

    /// Rewrites every entry of playlist `id` and bumps its `updated_at`.
    fn write_playlist(
        &mut self,
        id: i64,
        tracks: &[TrackId],
        now: i64,
    ) -> Result<(), DatabaseError> {
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [id])?;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO playlist_tracks (playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
            )?;
            for (position, track) in (0_i64..).zip(tracks) {
                insert.execute(params![id, position, track.0])?;
            }
        }
        transaction.execute(
            "UPDATE playlists SET updated_at = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Loads, edits and rewrites the entries of playlist `id`.
    fn edit_playlist(
        &mut self,
        id: i64,
        now: i64,
        change: impl FnOnce(&mut Vec<TrackId>),
    ) -> Result<(), DatabaseError> {
        if !self.exists("playlists", id)? {
            return Err(DatabaseError::Missing("playlist", id));
        }
        let mut tracks = self.playlist_tracks(id)?;
        change(&mut tracks);
        self.write_playlist(id, &tracks, now)
    }

    /// Appends `tracks` to playlist `playlist`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails.
    pub fn add_to_playlist(
        &mut self,
        playlist: i64,
        tracks: &[TrackId],
    ) -> Result<(), DatabaseError> {
        let transaction = self.connection.transaction()?;
        let end: i64 = transaction
            .query_row(
                "SELECT MAX(position) + 1 FROM playlist_tracks WHERE playlist_id = ?1",
                [playlist],
                |row| row.get(0),
            )
            .optional()?
            .flatten()
            .unwrap_or(0);
        {
            let mut insert = transaction.prepare(
                "INSERT INTO playlist_tracks (playlist_id, position, track_id) VALUES (?1, ?2, ?3)",
            )?;
            for (offset, track) in (0_i64..).zip(tracks) {
                insert.execute(params![playlist, end + offset, track.0])?;
            }
        }
        transaction.execute(
            "UPDATE playlists SET updated_at = MAX(updated_at, unixepoch()) WHERE id = ?1",
            [playlist],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Inserts `tracks` into playlist `id` before position `at` (past the end appends).
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn insert_into_playlist(
        &mut self,
        id: i64,
        at: usize,
        tracks: &[TrackId],
        now: i64,
    ) -> Result<(), DatabaseError> {
        self.edit_playlist(id, now, |list| insert_at(list, at, tracks))
    }

    /// Removes the entries at `positions` from playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn remove_from_playlist(
        &mut self,
        id: i64,
        positions: &[usize],
        now: i64,
    ) -> Result<(), DatabaseError> {
        self.edit_playlist(id, now, |list| remove_positions(list, positions))
    }

    /// Moves the entries at `positions` of playlist `id` to position `to`, keeping their order.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn move_in_playlist(
        &mut self,
        id: i64,
        positions: &[usize],
        to: usize,
        now: i64,
    ) -> Result<(), DatabaseError> {
        self.edit_playlist(id, now, |list| move_positions(list, positions, to))
    }

    /// Removes every entry of playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist.
    pub fn clear_playlist(&mut self, id: i64, now: i64) -> Result<(), DatabaseError> {
        self.edit_playlist(id, now, Vec::clear)
    }

    /// Imports the M3U, M3U8, PLS or XSPF file at `path` as a new playlist.
    ///
    /// The playlist takes the file's name; entries are matched to `library`
    /// tracks (see [`playlist_io::match_entries`]). Returns the new playlist id
    /// and how many entries matched no track.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Io`] when the file cannot be read or has an
    /// unknown extension, and [`DatabaseError::Sqlite`] when storing fails.
    pub fn import_playlist(
        &mut self,
        path: &Path,
        library: &Library,
        now: i64,
    ) -> Result<(i64, usize), DatabaseError> {
        let format = PlaylistFormat::from_path(path).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not an M3U, PLS or XSPF playlist",
            )
        })?;
        let text = crate::cue::decode(&fs::read(path)?);
        let entries = playlist_io::parse(format, &text);
        let base = path.parent().unwrap_or_else(|| Path::new("/"));
        let (tracks, missing) = playlist_io::match_entries(library, &entries, base);
        let name = path.file_stem().map_or_else(
            || "Imported".to_owned(),
            |stem| stem.to_string_lossy().into_owned(),
        );
        let id = self.create_playlist(&name, now)?;
        self.write_playlist(id, &tracks, now)?;
        Ok((id, missing))
    }

    /// Writes playlist `id` to `path`, with relative paths when `relative`.
    ///
    /// The format follows the extension of `path` (`.xspf`, `.pls`), and is
    /// extended M3U otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when the playlist does not exist and
    /// [`DatabaseError::Io`] when the file cannot be written.
    pub fn export_playlist(
        &self,
        id: i64,
        library: &Library,
        path: &Path,
        relative: bool,
    ) -> Result<(), DatabaseError> {
        let playlist = self
            .playlist(id)?
            .ok_or(DatabaseError::Missing("playlist", id))?;
        let format = PlaylistFormat::from_path(path).unwrap_or(PlaylistFormat::M3u);
        fs::write(
            path,
            playlist_io::export(
                format,
                library,
                &playlist.tracks,
                path,
                &playlist.name,
                relative,
            ),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(values: &[i64]) -> Vec<TrackId> {
        values.iter().copied().map(TrackId).collect()
    }

    #[test]
    fn moving_down_and_up_keeps_order() {
        let mut list = ids(&[0, 1, 2, 3, 4, 5]);
        move_positions(&mut list, &[1, 2], 5);
        assert_eq!(list, ids(&[0, 3, 4, 1, 2, 5]));
        let mut list = ids(&[0, 1, 2, 3, 4, 5]);
        move_positions(&mut list, &[4, 1], 0);
        assert_eq!(list, ids(&[1, 4, 0, 2, 3, 5]));
        let mut list = ids(&[0, 1, 2]);
        move_positions(&mut list, &[0], 3);
        assert_eq!(list, ids(&[1, 2, 0]));
        move_positions(&mut list, &[9], 0);
        assert_eq!(list, ids(&[1, 2, 0]));
    }

    #[test]
    fn insert_and_remove() {
        let mut list = ids(&[1, 2, 3]);
        insert_at(&mut list, 1, &ids(&[9, 8]));
        assert_eq!(list, ids(&[1, 9, 8, 2, 3]));
        insert_at(&mut list, 99, &ids(&[7]));
        assert_eq!(list, ids(&[1, 9, 8, 2, 3, 7]));
        remove_positions(&mut list, &[0, 2, 42]);
        assert_eq!(list, ids(&[9, 2, 3, 7]));
    }
}
