//! The SQLite store of tracks, ratings, history, playlists and everything else the library keeps.

// Rust guideline compliant 2026-10-09

mod extras;
mod history;
mod playlists;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::models::{AlbumGrouping, Library, MusicBrainz, Provider, Track, TrackId};

pub use extras::{
    ArtistInfo, CacheState, OfflineEntry, OfflineRule, OfflineSource, RadioStation, Repeat,
    SavedQueue, StoredSmartPlaylist,
};
pub use history::{PlayEnd, PlayId, PlayRecord, ResumeKey, ResumePoint};
pub use playlists::{Playlist, PlaylistSummary};

/// The schema, applied when the database is newer than the file.
const MIGRATIONS: &[&str] = &[
    include_str!("../../../../migrations/0001_init.sql"),
    include_str!("../../../../migrations/0002_loudness.sql"),
    include_str!("../../../../migrations/0003_library_v3.sql"),
];

/// Credit role stored in `track_artists.role` for track artists.
const ROLE_ARTIST: i64 = 0;
/// Credit role for album artists.
const ROLE_ALBUM_ARTIST: i64 = 1;
/// Credit role for composers.
const ROLE_COMPOSER: i64 = 2;
/// Credit role for performers.
const ROLE_PERFORMER: i64 = 3;

/// Why the library database failed.
#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    /// SQLite reported an error.
    #[error("library database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A stored JSON document could not be read or written.
    #[error("library database JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Reading or writing a playlist file failed.
    #[error("playlist file: {0}")]
    Io(#[from] std::io::Error),
    /// A referenced row does not exist.
    #[error("library database: no {0} with id {1}")]
    Missing(&'static str, i64),
}

/// An open library database.
#[derive(Debug)]
pub struct Database {
    connection: Connection,
}

/// Columns read for a [`Track`], in the order [`track_from_row`] expects.
const TRACK_COLUMNS: &str = "id, path, mtime, size, title, artist, album, album_artist, genre,
    year, track_no, disc_no, duration_ms, sample_rate, bit_depth, gain_db, added_at, play_count,
    last_played, favorite, loudness, peak, composer, comment, disc_subtitle, bpm, album_gain_db,
    album_peak, track_peak, COALESCE(rating, tag_rating), compilation, has_lyrics, bitrate,
    channels, skip_count, mb_recording_id, mb_track_id, mb_release_id, mb_release_group_id,
    mb_artist_id, mb_album_artist_id, cue_no, start_ms, end_ms, provider_id, remote_id,
    stream_url, remote_cover_id";

/// Milliseconds stored in the database as a duration.
fn millis(value: i64) -> Duration {
    Duration::from_millis(value.unsigned_abs())
}

/// A duration as stored milliseconds.
pub(crate) fn to_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// An optional text column as a shared string.
fn shared(value: Option<String>) -> Option<Arc<str>> {
    value.map(Arc::from)
}

/// One shared allocation per distinct name read while loading tracks.
///
/// Artists, albums, genres and release ids repeat across thousands of tracks,
/// and most comments and subtitles are empty; each distinct text is stored once.
#[derive(Debug, Default)]
struct Names(HashSet<Arc<str>>);

impl Names {
    /// The shared copy of `name`, stored on first sight.
    fn get(&mut self, name: String) -> Arc<str> {
        if let Some(known) = self.0.get(name.as_str()) {
            return Arc::clone(known);
        }
        let name: Arc<str> = Arc::from(name);
        self.0.insert(Arc::clone(&name));
        name
    }

    /// The shared copy of an optional `name`.
    fn get_some(&mut self, name: Option<String>) -> Option<Arc<str>> {
        name.map(|name| self.get(name))
    }
}

/// Reads one track row selected with [`TRACK_COLUMNS`]. Credits are filled in later.
///
/// Repeating text columns are shared through `names`.
fn track_from_row(row: &Row<'_>, names: &mut Names) -> rusqlite::Result<Track> {
    Ok(Track {
        id: TrackId(row.get(0)?),
        path: PathBuf::from(row.get::<_, String>(1)?),
        mtime: row.get(2)?,
        size: row.get(3)?,
        title: Arc::from(row.get::<_, String>(4)?),
        artist: names.get(row.get(5)?),
        album: names.get(row.get(6)?),
        album_artist: names.get(row.get(7)?),
        genre: names.get(row.get(8)?),
        year: row.get(9)?,
        track_no: row.get(10)?,
        disc_no: row.get(11)?,
        duration: millis(row.get(12)?),
        sample_rate: row.get(13)?,
        bit_depth: row.get(14)?,
        gain_db: row.get(15)?,
        added_at: row.get(16)?,
        play_count: row.get(17)?,
        last_played: row.get(18)?,
        favorite: row.get(19)?,
        loudness: row.get(20)?,
        peak: row.get(21)?,
        composer: names.get(row.get(22)?),
        comment: names.get(row.get(23)?),
        disc_subtitle: names.get(row.get(24)?),
        bpm: row.get(25)?,
        album_gain_db: row.get(26)?,
        album_peak: row.get(27)?,
        track_peak: row.get(28)?,
        rating: row.get(29)?,
        compilation: row.get(30)?,
        has_lyrics: row.get(31)?,
        bitrate: row.get(32)?,
        channels: row.get(33)?,
        skip_count: row.get(34)?,
        musicbrainz: MusicBrainz {
            recording: shared(row.get(35)?),
            track: shared(row.get(36)?),
            release: names.get_some(row.get(37)?),
            release_group: names.get_some(row.get(38)?),
            artist: names.get_some(row.get(39)?),
            album_artist: names.get_some(row.get(40)?),
        },
        cue_no: row.get(41)?,
        start: millis(row.get(42)?),
        end: row.get::<_, Option<i64>>(43)?.map(millis),
        provider_id: row.get(44)?,
        remote_id: shared(row.get(45)?),
        stream_url: shared(row.get(46)?),
        remote_cover_id: shared(row.get(47)?),
        ..Track::default()
    })
}

/// The `path` stored for a remote track: `provider://<provider id>/<remote id>`.
#[must_use]
pub fn remote_locator(provider: i64, remote_id: &str) -> PathBuf {
    PathBuf::from(format!("provider://{provider}/{remote_id}"))
}

/// What is known about the audio of a file being stored again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Audio {
    /// The file was rescanned and may hold different audio.
    MaybeChanged,
    /// Only the file's tags were rewritten; its audio is the same.
    Unchanged,
}

/// Inserts or updates `track` by path and CUE number, keeping user data; returns its id.
///
/// Play counts, favorites, user ratings and history survive; measured loudness
/// is kept when `audio` is [`Audio::Unchanged`] or the file's size and
/// modification time did not change.
fn upsert_track(
    transaction: &Transaction<'_>,
    track: &Track,
    audio: Audio,
) -> rusqlite::Result<i64> {
    let id: i64 = transaction
        .prepare_cached(
            "INSERT INTO tracks (path, cue_no, start_ms, end_ms, mtime, size, title, artist, album,
                 album_artist, genre, year, track_no, disc_no, duration_ms, sample_rate, bit_depth,
                 gain_db, added_at, composer, comment, disc_subtitle, bpm, album_gain_db,
                 album_peak, track_peak, tag_rating, compilation, has_lyrics, bitrate, channels,
                 mb_recording_id, mb_track_id, mb_release_id, mb_release_group_id, mb_artist_id,
                 mb_album_artist_id, provider_id, remote_id, stream_url, remote_cover_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33,
                 ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41)
             ON CONFLICT(path, cue_no) DO UPDATE SET
                 loudness = CASE WHEN ?42 OR (mtime = excluded.mtime AND size = excluded.size)
                                 THEN loudness END,
                 peak = CASE WHEN ?42 OR (mtime = excluded.mtime AND size = excluded.size)
                             THEN peak END,
                 start_ms = excluded.start_ms, end_ms = excluded.end_ms,
                 mtime = excluded.mtime, size = excluded.size, title = excluded.title,
                 artist = excluded.artist, album = excluded.album,
                 album_artist = excluded.album_artist, genre = excluded.genre,
                 year = excluded.year, track_no = excluded.track_no,
                 disc_no = excluded.disc_no, duration_ms = excluded.duration_ms,
                 sample_rate = excluded.sample_rate, bit_depth = excluded.bit_depth,
                 gain_db = excluded.gain_db, composer = excluded.composer,
                 comment = excluded.comment, disc_subtitle = excluded.disc_subtitle,
                 bpm = excluded.bpm, album_gain_db = excluded.album_gain_db,
                 album_peak = excluded.album_peak, track_peak = excluded.track_peak,
                 tag_rating = excluded.tag_rating, compilation = excluded.compilation,
                 has_lyrics = excluded.has_lyrics, bitrate = excluded.bitrate,
                 channels = excluded.channels, mb_recording_id = excluded.mb_recording_id,
                 mb_track_id = excluded.mb_track_id, mb_release_id = excluded.mb_release_id,
                 mb_release_group_id = excluded.mb_release_group_id,
                 mb_artist_id = excluded.mb_artist_id,
                 mb_album_artist_id = excluded.mb_album_artist_id,
                 provider_id = excluded.provider_id, remote_id = excluded.remote_id,
                 stream_url = excluded.stream_url, remote_cover_id = excluded.remote_cover_id
             RETURNING id",
        )?
        .query_row(
            params![
                track.path.to_string_lossy(),
                track.cue_no,
                to_millis(track.start),
                track.end.map(to_millis),
                track.mtime,
                track.size,
                &*track.title,
                &*track.artist,
                &*track.album,
                &*track.album_artist,
                &*track.genre,
                track.year,
                track.track_no,
                track.disc_no,
                to_millis(track.duration),
                track.sample_rate,
                track.bit_depth,
                track.gain_db,
                track.added_at,
                &*track.composer,
                &*track.comment,
                &*track.disc_subtitle,
                track.bpm,
                track.album_gain_db,
                track.album_peak,
                track.track_peak,
                track.rating,
                track.compilation,
                track.has_lyrics,
                track.bitrate,
                track.channels,
                track.musicbrainz.recording.as_deref(),
                track.musicbrainz.track.as_deref(),
                track.musicbrainz.release.as_deref(),
                track.musicbrainz.release_group.as_deref(),
                track.musicbrainz.artist.as_deref(),
                track.musicbrainz.album_artist.as_deref(),
                track.provider_id,
                track.remote_id.as_deref(),
                track.stream_url.as_deref(),
                track.remote_cover_id.as_deref(),
                audio == Audio::Unchanged,
            ],
            |row| row.get(0),
        )?;
    transaction
        .prepare_cached("DELETE FROM track_artists WHERE track_id = ?1")?
        .execute([id])?;
    transaction
        .prepare_cached("DELETE FROM track_genres WHERE track_id = ?1")?
        .execute([id])?;
    let mut credit = transaction.prepare_cached(
        "INSERT OR IGNORE INTO track_artists (track_id, role, position, name)
         VALUES (?1, ?2, ?3, ?4)",
    )?;
    for (role, names) in [
        (ROLE_ARTIST, &track.artists),
        (ROLE_ALBUM_ARTIST, &track.album_artists),
        (ROLE_COMPOSER, &track.composers),
        (ROLE_PERFORMER, &track.performers),
    ] {
        for (position, name) in (0_i64..).zip(names.iter()) {
            credit.execute(params![id, role, position, &**name])?;
        }
    }
    let mut genre = transaction.prepare_cached(
        "INSERT OR IGNORE INTO track_genres (track_id, position, name) VALUES (?1, ?2, ?3)",
    )?;
    for (position, name) in (0_i64..).zip(track.genres.iter()) {
        genre.execute(params![id, position, &**name])?;
    }
    Ok(id)
}

impl Database {
    /// Opens or creates the database at `path` and brings its schema up to date.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the file cannot be opened or migrated;
    /// a failed migration leaves the file at its previous version.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        Self::migrate(Connection::open(path)?)
    }

    /// Opens a fresh database that lives only in memory, for tests and previews.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the schema cannot be created.
    pub fn open_in_memory() -> Result<Self, DatabaseError> {
        Self::migrate(Connection::open_in_memory()?)
    }

    /// Applies pending migrations, each in its own transaction.
    fn migrate(mut connection: Connection) -> Result<Self, DatabaseError> {
        connection.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA temp_store = MEMORY;
             PRAGMA cache_size = -16000;",
        )?;
        // Foreign keys stay off while tables are rebuilt so dropping one does not cascade.
        connection.execute_batch("PRAGMA foreign_keys = OFF;")?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        for migration in MIGRATIONS
            .iter()
            .skip(usize::try_from(version).unwrap_or(0))
        {
            let transaction = connection.transaction()?;
            transaction.execute_batch(migration)?;
            transaction.commit()?;
        }
        connection.execute_batch("PRAGMA foreign_keys = ON;")?;
        Ok(Self { connection })
    }

    /// The schema version of the open database.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the pragma cannot be read.
    pub fn version(&self) -> Result<i64, DatabaseError> {
        Ok(self
            .connection
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// The modification time and size stored for each track's file, by path.
    ///
    /// What a scan compares the disk against. Reads three columns rather than
    /// whole tracks, so a rescan that finds nothing changed never builds a
    /// second copy of the library.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn file_stamps(&self) -> Result<HashMap<PathBuf, (i64, i64)>, DatabaseError> {
        let stamps = self
            .connection
            .prepare("SELECT path, mtime, size FROM tracks")?
            .query_map([], |row| {
                Ok((
                    PathBuf::from(row.get::<_, String>(0)?),
                    (row.get(1)?, row.get(2)?),
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(stamps)
    }

    /// Every stored track, local and remote, with its split credits and genres.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn tracks(&self) -> Result<Vec<Track>, DatabaseError> {
        let mut names = Names::default();
        let mut tracks: Vec<Track> = self
            .connection
            .prepare(&format!("SELECT {TRACK_COLUMNS} FROM tracks"))?
            .query_map([], |row| track_from_row(row, &mut names))?
            .collect::<Result<_, _>>()?;
        let index: HashMap<i64, usize> = tracks
            .iter()
            .enumerate()
            .map(|(position, track)| (track.id.0, position))
            .collect();
        let mut credits: Vec<[Vec<Arc<str>>; 4]> = vec![Default::default(); tracks.len()];
        let mut genres: Vec<Vec<Arc<str>>> = vec![Vec::new(); tracks.len()];
        let mut statement = self.connection.prepare(
            "SELECT track_id, role, name FROM track_artists ORDER BY track_id, role, position",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let (track, role, name): (i64, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if let (Some(&slot), Ok(role)) = (index.get(&track), usize::try_from(role))
                && role < 4
            {
                credits[slot][role].push(names.get(name));
            }
        }
        let mut statement = self
            .connection
            .prepare("SELECT track_id, name FROM track_genres ORDER BY track_id, position")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let (track, name): (i64, String) = (row.get(0)?, row.get(1)?);
            if let Some(&slot) = index.get(&track) {
                genres[slot].push(names.get(name));
            }
        }
        for ((track, [artists, album_artists, composers, performers]), genres) in
            tracks.iter_mut().zip(credits).zip(genres)
        {
            // Rows written before credits were split carry none; the raw tag stands in.
            let or_raw = |list: Vec<Arc<str>>, raw: &Arc<str>| -> Arc<[Arc<str>]> {
                if list.is_empty() && !raw.is_empty() {
                    Arc::from([Arc::clone(raw)])
                } else {
                    list.into()
                }
            };
            track.artists = or_raw(artists, &track.artist);
            track.album_artists = or_raw(album_artists, &track.album_artist);
            track.composers = or_raw(composers, &track.composer);
            track.performers = performers.into();
            track.genres = or_raw(genres, &track.genre);
        }
        Ok(tracks)
    }

    /// One stored track by id, `None` when it does not exist.
    ///
    /// Credits and genres are the raw tag values; use [`Database::tracks`] for split lists.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn track(&self, id: TrackId) -> Result<Option<Track>, DatabaseError> {
        let Some(mut track) = self
            .connection
            .query_row(
                &format!("SELECT {TRACK_COLUMNS} FROM tracks WHERE id = ?1"),
                [id.0],
                |row| track_from_row(row, &mut Names::default()),
            )
            .optional()?
        else {
            return Ok(None);
        };
        let single = |raw: &Arc<str>| -> Arc<[Arc<str>]> {
            if raw.is_empty() {
                Arc::from([])
            } else {
                Arc::from([Arc::clone(raw)])
            }
        };
        track.artists = single(&track.artist);
        track.album_artists = single(&track.album_artist);
        track.composers = single(&track.composer);
        track.genres = single(&track.genre);
        Ok(Some(track))
    }

    /// Loads tracks and providers and indexes them into a [`Library`].
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when a query fails.
    pub fn library(&self, grouping: AlbumGrouping) -> Result<Library, DatabaseError> {
        let mut library = Library::with_grouping(self.tracks()?, grouping);
        library.providers = self.providers()?;
        Ok(library)
    }

    /// Removes indexed tracks beneath `root` without touching their audio files.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when reading or deleting indexed paths fails.
    pub fn remove_under(&mut self, root: &Path) -> Result<(), DatabaseError> {
        let paths: Vec<String> = self
            .connection
            .prepare("SELECT DISTINCT path FROM tracks WHERE provider_id IS NULL")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .filter(|path| Path::new(path).starts_with(root))
            .collect();
        let transaction = self.connection.transaction()?;
        {
            let mut delete = transaction.prepare("DELETE FROM tracks WHERE path = ?1")?;
            for path in paths {
                delete.execute([path])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Stores scanned tracks and removes `gone` paths, in one transaction.
    ///
    /// Tracks keep their id, play count, favorite flag and user rating when their
    /// file is rescanned, and their measured loudness unless the file changed.
    /// When a rescanned file now yields different CUE segments (or none), its
    /// segments that no longer exist are removed.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails; nothing is stored then.
    pub fn apply_scan(&mut self, scanned: &[Track], gone: &[PathBuf]) -> Result<(), DatabaseError> {
        self.store_scan(scanned, gone, Audio::MaybeChanged)
    }

    /// Stores tracks reread after only their tags were rewritten.
    ///
    /// Like [`Database::apply_scan`] with nothing gone, except that measured
    /// loudness is kept even though the files' size and modification time
    /// changed: rewriting tags leaves the audio as it was.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails; nothing is stored then.
    pub fn apply_retag(&mut self, retagged: &[Track]) -> Result<(), DatabaseError> {
        self.store_scan(retagged, &[], Audio::Unchanged)
    }

    /// Stores `scanned` and removes `gone` in one transaction; see [`Database::apply_scan`].
    fn store_scan(
        &mut self,
        scanned: &[Track],
        gone: &[PathBuf],
        audio: Audio,
    ) -> Result<(), DatabaseError> {
        let transaction = self.connection.transaction()?;
        {
            let mut kept: HashMap<String, Vec<u32>> = HashMap::new();
            for track in scanned {
                upsert_track(&transaction, track, audio)?;
                kept.entry(track.path.to_string_lossy().into_owned())
                    .or_default()
                    .push(track.cue_no);
            }
            let mut segments =
                transaction.prepare("SELECT id, cue_no FROM tracks WHERE path = ?1")?;
            let mut delete = transaction.prepare("DELETE FROM tracks WHERE id = ?1")?;
            for (path, cue_numbers) in &kept {
                let stale: Vec<i64> = segments
                    .query_map([path], |row| {
                        Ok((row.get::<_, i64>(0)?, row.get::<_, u32>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?
                    .into_iter()
                    .filter(|(_, cue_no)| !cue_numbers.contains(cue_no))
                    .map(|(id, _)| id)
                    .collect();
                for id in stale {
                    delete.execute([id])?;
                }
            }
            let mut delete_path = transaction.prepare("DELETE FROM tracks WHERE path = ?1")?;
            for path in gone {
                delete_path.execute([path.to_string_lossy()])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Replaces the stored tracks of remote provider `provider` with `tracks`.
    ///
    /// Each track needs a `remote_id`; its `path` is set to [`remote_locator`] and
    /// its `provider_id` to `provider`. Tracks of the provider missing from
    /// `tracks` are removed. User data of tracks that stay is kept.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails; nothing is stored then.
    pub fn apply_provider_tracks(
        &mut self,
        provider: i64,
        tracks: &[Track],
    ) -> Result<Vec<TrackId>, DatabaseError> {
        let transaction = self.connection.transaction()?;
        let mut ids = Vec::with_capacity(tracks.len());
        {
            for track in tracks {
                let Some(remote) = track.remote_id.as_deref() else {
                    continue;
                };
                let stored = Track {
                    path: remote_locator(provider, remote),
                    provider_id: Some(provider),
                    cue_no: 0,
                    ..track.clone()
                };
                ids.push(upsert_track(&transaction, &stored, Audio::MaybeChanged)?);
            }
            let existing: Vec<i64> = transaction
                .prepare("SELECT id FROM tracks WHERE provider_id = ?1")?
                .query_map([provider], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let keep: std::collections::HashSet<i64> = ids.iter().copied().collect();
            let mut delete = transaction.prepare("DELETE FROM tracks WHERE id = ?1")?;
            for id in existing.into_iter().filter(|id| !keep.contains(id)) {
                delete.execute([id])?;
            }
        }
        transaction.commit()?;
        Ok(ids.into_iter().map(TrackId).collect())
    }

    /// Inserts or updates remote tracks of `provider` without removing any others.
    ///
    /// Used by incremental syncs, which only report changed tracks. Like
    /// [`Database::apply_provider_tracks`], each track needs a `remote_id`, user data
    /// of existing tracks is kept and tracks without a `remote_id` are skipped.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails; nothing is stored then.
    pub fn upsert_provider_tracks(
        &mut self,
        provider: i64,
        tracks: &[Track],
    ) -> Result<Vec<TrackId>, DatabaseError> {
        let transaction = self.connection.transaction()?;
        let mut ids = Vec::with_capacity(tracks.len());
        for track in tracks {
            let Some(remote) = track.remote_id.as_deref() else {
                continue;
            };
            let stored = Track {
                path: remote_locator(provider, remote),
                provider_id: Some(provider),
                cue_no: 0,
                ..track.clone()
            };
            ids.push(TrackId(upsert_track(
                &transaction,
                &stored,
                Audio::MaybeChanged,
            )?));
        }
        transaction.commit()?;
        Ok(ids)
    }

    /// Removes the tracks of `provider` whose remote ids are in `remote_ids`; returns how many.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails; nothing is removed then.
    pub fn remove_provider_tracks(
        &mut self,
        provider: i64,
        remote_ids: &[&str],
    ) -> Result<usize, DatabaseError> {
        let transaction = self.connection.transaction()?;
        let mut removed = 0;
        {
            let mut delete = transaction
                .prepare("DELETE FROM tracks WHERE provider_id = ?1 AND remote_id = ?2")?;
            for remote in remote_ids {
                removed += delete.execute(params![provider, remote])?;
            }
        }
        transaction.commit()?;
        Ok(removed)
    }

    /// Writes a consistent, compacted copy of the database to `path` with `VACUUM INTO`.
    ///
    /// Safe while the database is in use; `path` must not exist yet.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when `path` exists, cannot be written, or the copy fails.
    pub fn backup_to(&self, path: &Path) -> Result<(), DatabaseError> {
        let target = path.to_string_lossy();
        self.connection
            .execute("VACUUM INTO ?1", [target.as_ref()])?;
        Ok(())
    }

    /// Stores measured loudness: each entry is a track, its loudness in LUFS and its sample peak.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails; nothing is stored then.
    pub fn set_loudness(&mut self, measured: &[(TrackId, f32, f32)]) -> Result<(), DatabaseError> {
        let transaction = self.connection.transaction()?;
        {
            let mut update =
                transaction.prepare("UPDATE tracks SET loudness = ?2, peak = ?3 WHERE id = ?1")?;
            for &(id, loudness, peak) in measured {
                update.execute(params![id.0, loudness, peak])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Marks or unmarks track `id` as a favorite.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the update fails.
    pub fn set_favorite(&self, id: TrackId, favorite: bool) -> Result<(), DatabaseError> {
        self.connection.execute(
            "UPDATE tracks SET favorite = ?2 WHERE id = ?1",
            params![id.0, favorite],
        )?;
        Ok(())
    }

    /// Sets the user's rating of track `id`, 0–10 (half stars); `None` falls back to the tag.
    ///
    /// Values above 10 are stored as 10.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the update fails.
    pub fn set_rating(&self, id: TrackId, rating: Option<u8>) -> Result<(), DatabaseError> {
        self.connection.execute(
            "UPDATE tracks SET rating = ?2 WHERE id = ?1",
            params![id.0, rating.map(|rating| rating.min(10))],
        )?;
        Ok(())
    }

    /// Sets or clears the rating, 0–10, of the album `album` by `album_artist`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails.
    pub fn set_album_rating(
        &self,
        album_artist: &str,
        album: &str,
        rating: Option<u8>,
    ) -> Result<(), DatabaseError> {
        match rating {
            Some(rating) => self.connection.execute(
                "INSERT INTO album_ratings (album_artist, album, rating) VALUES (?1, ?2, ?3)
                 ON CONFLICT(album_artist, album) DO UPDATE SET rating = excluded.rating",
                params![album_artist, album, rating.min(10)],
            )?,
            None => self.connection.execute(
                "DELETE FROM album_ratings WHERE album_artist = ?1 AND album = ?2",
                params![album_artist, album],
            )?,
        };
        Ok(())
    }

    /// Every album rating, keyed by album artist and album title.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn album_ratings(&self) -> Result<HashMap<(String, String), u8>, DatabaseError> {
        Ok(self
            .connection
            .prepare("SELECT album_artist, album, rating FROM album_ratings")?
            .query_map([], |row| Ok(((row.get(0)?, row.get(1)?), row.get(2)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Sets or clears the rating, 0–10, of artist `name`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails.
    pub fn set_artist_rating(&self, name: &str, rating: Option<u8>) -> Result<(), DatabaseError> {
        match rating {
            Some(rating) => self.connection.execute(
                "INSERT INTO artist_ratings (name, rating) VALUES (?1, ?2)
                 ON CONFLICT(name) DO UPDATE SET rating = excluded.rating",
                params![name, rating.min(10)],
            )?,
            None => self
                .connection
                .execute("DELETE FROM artist_ratings WHERE name = ?1", [name])?,
        };
        Ok(())
    }

    /// Every artist rating, keyed by artist name.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn artist_ratings(&self) -> Result<HashMap<String, u8>, DatabaseError> {
        Ok(self
            .connection
            .prepare("SELECT name, rating FROM artist_ratings")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Every configured provider.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn providers(&self) -> Result<Vec<Provider>, DatabaseError> {
        Ok(self
            .connection
            .prepare(
                "SELECT id, kind, name, base_url, user, settings, enabled FROM providers ORDER BY id",
            )?
            .query_map([], |row| {
                Ok(Provider {
                    id: row.get(0)?,
                    kind: row.get(1)?,
                    name: row.get(2)?,
                    base_url: row.get(3)?,
                    user: row.get(4)?,
                    settings: row.get(5)?,
                    enabled: row.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// Adds `provider` (its `id` is ignored) and returns the new id.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails.
    pub fn add_provider(&self, provider: &Provider, now: i64) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO providers (kind, name, base_url, user, settings, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                provider.kind,
                provider.name,
                provider.base_url,
                provider.user,
                provider.settings,
                provider.enabled,
                now
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Updates the stored provider with `provider.id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when no such provider exists.
    pub fn update_provider(&self, provider: &Provider) -> Result<(), DatabaseError> {
        let changed = self.connection.execute(
            "UPDATE providers SET kind = ?2, name = ?3, base_url = ?4, user = ?5, settings = ?6,
                 enabled = ?7 WHERE id = ?1",
            params![
                provider.id,
                provider.kind,
                provider.name,
                provider.base_url,
                provider.user,
                provider.settings,
                provider.enabled
            ],
        )?;
        if changed == 0 {
            return Err(DatabaseError::Missing("provider", provider.id));
        }
        Ok(())
    }

    /// Removes provider `id` together with its tracks and playlists.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn remove_provider(&self, id: i64) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM providers WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Whether a row with `id` exists in `table`, which must be a trusted table name.
    fn exists(&self, table: &str, id: i64) -> Result<bool, DatabaseError> {
        Ok(self
            .connection
            .query_row(
                &format!("SELECT 1 FROM {table} WHERE id = ?1"),
                [id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }
}

#[cfg(test)]
mod tests;
