//! Play history, play counts and resume points.

// Rust guideline compliant 2026-10-09

use std::{collections::HashMap, fmt, time::Duration};

use rusqlite::{OptionalExtension, params};

use super::{Database, DatabaseError, millis, to_millis};
use crate::models::TrackId;

/// Identifies one entry of the play history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlayId(pub i64);

/// How a play ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayEnd {
    /// Played through (or far enough to count, by the caller's rule): counts a play.
    Completed,
    /// Skipped by the user before the end: counts a skip.
    Skipped,
    /// Stopped without counting either way, such as when the app quits.
    Stopped,
}

/// One entry of the play history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayRecord {
    /// History row.
    pub id: PlayId,
    /// The track played.
    pub track: TrackId,
    /// When playback started, seconds since the epoch.
    pub started_at: i64,
    /// How long it was actually listened to.
    pub listened: Duration,
    /// Whether it counted as a full play.
    pub completed: bool,
    /// Whether it was skipped.
    pub skipped: bool,
    /// Where it was played from, such as `album`, `playlist:3` or `mix`.
    pub source: String,
}

/// What a resume point belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ResumeKey {
    /// A single track, such as an audiobook chapter or a long mix.
    Track(TrackId),
    /// An album, by album artist and title.
    Album {
        /// Album artist.
        artist: String,
        /// Album title.
        title: String,
    },
    /// A playlist.
    Playlist(i64),
    /// Anything else, under a caller-chosen key.
    Custom(String),
}

impl fmt::Display for ResumeKey {
    /// The stored key, such as `track:12` or `album:Artist\u{1f}Title`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Track(id) => write!(f, "track:{}", id.0),
            Self::Album { artist, title } => write!(f, "album:{artist}\u{1f}{title}"),
            Self::Playlist(id) => write!(f, "playlist:{id}"),
            Self::Custom(key) => write!(f, "custom:{key}"),
        }
    }
}

/// Where to continue playback of something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumePoint {
    /// The track to continue, when the key covers several.
    pub track: Option<TrackId>,
    /// Position within that track.
    pub position: Duration,
    /// When it was saved, seconds since the epoch.
    pub updated_at: i64,
}

impl Database {
    /// Records that track `track` started playing at `started_at` from `source`.
    ///
    /// Finish it with [`Database::finish_play`] to count the play or skip.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails (for example an unknown track).
    pub fn start_play(
        &self,
        track: TrackId,
        started_at: i64,
        source: &str,
    ) -> Result<PlayId, DatabaseError> {
        self.connection.execute(
            "INSERT INTO play_history (track_id, started_at, source) VALUES (?1, ?2, ?3)",
            params![track.0, started_at, source],
        )?;
        Ok(PlayId(self.connection.last_insert_rowid()))
    }

    /// Ends play `play` after `listened`, updating the track's counters consistently.
    ///
    /// A completed play increments the play count and sets `last_played` to
    /// `now`; a skip increments the skip count. Finishing a play twice has no
    /// further effect.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails; nothing is stored then.
    pub fn finish_play(
        &mut self,
        play: PlayId,
        listened: Duration,
        end: PlayEnd,
        now: i64,
    ) -> Result<(), DatabaseError> {
        let transaction = self.connection.transaction()?;
        let track: Option<i64> = transaction
            .query_row(
                "UPDATE play_history SET listened_ms = ?2, completed = ?3, finished = ?4
                 WHERE id = ?1 AND finished = 0 RETURNING track_id",
                params![
                    play.0,
                    to_millis(listened),
                    end == PlayEnd::Completed,
                    if end == PlayEnd::Skipped { 2 } else { 1 }
                ],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(track) = track {
            match end {
                PlayEnd::Completed => transaction.execute(
                    "UPDATE tracks SET play_count = play_count + 1, last_played = ?2 WHERE id = ?1",
                    params![track, now],
                )?,
                PlayEnd::Skipped => transaction.execute(
                    "UPDATE tracks SET skip_count = skip_count + 1 WHERE id = ?1",
                    [track],
                )?,
                PlayEnd::Stopped => 0,
            };
        }
        transaction.commit()?;
        Ok(())
    }

    /// Counts a complete play of track `id` at `now`, seconds since the epoch.
    ///
    /// Adds a finished history entry as long as the track, so statistics see it.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the update fails.
    pub fn record_play(&self, id: TrackId, now: i64) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO play_history (track_id, started_at, listened_ms, completed, finished)
             SELECT id, ?2 - duration_ms / 1000, duration_ms, 1, 1 FROM tracks WHERE id = ?1",
            params![id.0, now],
        )?;
        self.connection.execute(
            "UPDATE tracks SET play_count = play_count + 1, last_played = ?2 WHERE id = ?1",
            params![id.0, now],
        )?;
        Ok(())
    }

    /// History entries that started in `from..to` (seconds since the epoch), oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn plays(&self, from: i64, to: i64) -> Result<Vec<PlayRecord>, DatabaseError> {
        Ok(self
            .connection
            .prepare(
                "SELECT id, track_id, started_at, listened_ms, completed, finished, source
                 FROM play_history WHERE started_at >= ?1 AND started_at < ?2
                 ORDER BY started_at, id",
            )?
            .query_map(params![from, to], |row| {
                Ok(PlayRecord {
                    id: PlayId(row.get(0)?),
                    track: TrackId(row.get(1)?),
                    started_at: row.get(2)?,
                    listened: millis(row.get(3)?),
                    completed: row.get(4)?,
                    skipped: row.get::<_, i64>(5)? == 2,
                    source: row.get(6)?,
                })
            })?
            .collect::<Result<_, _>>()?)
    }

    /// When each track was first played, seconds since the epoch.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn first_plays(&self) -> Result<HashMap<TrackId, i64>, DatabaseError> {
        Ok(self
            .connection
            .prepare("SELECT track_id, MIN(started_at) FROM play_history GROUP BY track_id")?
            .query_map([], |row| Ok((TrackId(row.get(0)?), row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Deletes history entries that started before `before`; counters are kept.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn prune_history(&self, before: i64) -> Result<usize, DatabaseError> {
        Ok(self
            .connection
            .execute("DELETE FROM play_history WHERE started_at < ?1", [before])?)
    }

    /// Saves where to resume `key`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails.
    pub fn set_resume(
        &self,
        key: &ResumeKey,
        track: Option<TrackId>,
        position: Duration,
        now: i64,
    ) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO resume_points (key, track_id, position_ms, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(key) DO UPDATE SET track_id = excluded.track_id,
                 position_ms = excluded.position_ms, updated_at = excluded.updated_at",
            params![
                key.to_string(),
                track.map(|id| id.0),
                to_millis(position),
                now
            ],
        )?;
        Ok(())
    }

    /// Where to resume `key`, if saved.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn resume(&self, key: &ResumeKey) -> Result<Option<ResumePoint>, DatabaseError> {
        Ok(self
            .connection
            .query_row(
                "SELECT track_id, position_ms, updated_at FROM resume_points WHERE key = ?1",
                [key.to_string()],
                |row| {
                    Ok(ResumePoint {
                        track: row.get::<_, Option<i64>>(0)?.map(TrackId),
                        position: millis(row.get(1)?),
                        updated_at: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// Forgets the resume point of `key`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn clear_resume(&self, key: &ResumeKey) -> Result<(), DatabaseError> {
        self.connection.execute(
            "DELETE FROM resume_points WHERE key = ?1",
            [key.to_string()],
        )?;
        Ok(())
    }
}
