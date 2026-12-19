//! Smaller stores: smart playlists, offline cache, radio stations, artist info and saved queues.

// Rust guideline compliant 2026-10-09

use std::{collections::HashSet, path::PathBuf, time::Duration};

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Database, DatabaseError, millis, to_millis};
use crate::{models::TrackId, smart::SmartPlaylist, text::fold};

/// A smart playlist as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredSmartPlaylist {
    /// Database row.
    pub id: i64,
    /// Name shown to the user.
    pub name: String,
    /// Rules, sort and limit.
    pub definition: SmartPlaylist,
    /// When it was created, seconds since the epoch.
    pub created_at: i64,
    /// When it last changed, seconds since the epoch.
    pub updated_at: i64,
}

/// Progress of one track's offline copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheState {
    /// Waiting to be downloaded.
    Queued,
    /// Being downloaded.
    Downloading,
    /// Complete and playable offline.
    Cached,
    /// The last download attempt failed.
    Failed,
}

impl CacheState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Cached => "cached",
            Self::Failed => "failed",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "queued" => Self::Queued,
            "downloading" => Self::Downloading,
            "cached" => Self::Cached,
            _ => Self::Failed,
        }
    }
}

/// One track's offline copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineEntry {
    /// The remote track.
    pub track: TrackId,
    /// Where the copy lives (or will live).
    pub cached_path: PathBuf,
    /// Size of the copy in bytes.
    pub size: u64,
    /// Download progress.
    pub state: CacheState,
    /// Transcoding quality requested, for example `original` or `opus-128`.
    pub quality: String,
    /// When the state last changed, seconds since the epoch.
    pub cached_at: i64,
    /// The auto-offline rule that requested it; `None` when pinned by hand.
    pub rule: Option<i64>,
}

/// What an auto-offline rule keeps available offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum OfflineSource {
    /// A playlist's tracks.
    Playlist {
        /// Playlist row.
        id: i64,
    },
    /// A smart playlist's tracks.
    SmartPlaylist {
        /// Smart playlist row.
        id: i64,
    },
    /// One album.
    Album {
        /// Album artist.
        artist: String,
        /// Album title.
        title: String,
    },
    /// Every track by an artist.
    Artist {
        /// Artist name.
        name: String,
    },
    /// Favorite tracks.
    Favorites,
    /// Tracks played in the last `days` days.
    RecentlyPlayed {
        /// Window length.
        days: u32,
    },
    /// The most played tracks.
    MostPlayed,
    /// Tracks added in the last `days` days.
    RecentlyAdded {
        /// Window length.
        days: u32,
    },
}

/// A rule that keeps a set of tracks downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfflineRule {
    /// Database row (ignored when adding).
    pub id: i64,
    /// Name shown to the user.
    pub name: String,
    /// Which tracks it covers.
    pub source: OfflineSource,
    /// At most this many tracks; `None` for no limit.
    pub max_tracks: Option<u32>,
    /// Transcoding quality to request.
    pub quality: String,
    /// Whether the rule is active.
    pub enabled: bool,
    /// When it was created, seconds since the epoch.
    pub created_at: i64,
}

/// An internet radio station.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RadioStation {
    /// Database row (ignored when adding).
    pub id: i64,
    /// Station name.
    pub name: String,
    /// Stream URL.
    pub url: String,
    /// Station web site.
    pub homepage: String,
    /// Icon URL.
    pub favicon: String,
    /// Descriptive tags.
    pub tags: Vec<String>,
    /// Country name or code.
    pub country: String,
    /// Identifier in a station directory (for example Radio Browser).
    pub external_id: Option<String>,
    /// Marked as favorite.
    pub favorite: bool,
    /// When it was added, seconds since the epoch.
    pub created_at: i64,
}

/// Cached information about an artist from an online source.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtistInfo {
    /// Artist name, matched ignoring case and diacritics.
    pub name: String,
    /// MusicBrainz artist id.
    pub mbid: Option<String>,
    /// Biography text.
    pub bio: String,
    /// Image URL.
    pub image_url: Option<String>,
    /// Downloaded image.
    pub image_path: Option<PathBuf>,
    /// Similar artists' names, most similar first.
    pub similar: Vec<String>,
    /// When it was fetched, seconds since the epoch.
    pub fetched_at: i64,
}

/// Queue repeat mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeat {
    /// Stop at the end.
    #[default]
    Off,
    /// Start over at the end.
    All,
    /// Repeat the current track.
    One,
}

impl Repeat {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::All => "all",
            Self::One => "one",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "all" => Self::All,
            "one" => Self::One,
            _ => Self::Off,
        }
    }
}

/// A play queue saved under a name, restorable with its playback state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SavedQueue {
    /// Unique name (for example `current`).
    pub name: String,
    /// The tracks in play order.
    pub tracks: Vec<TrackId>,
    /// For each entry of `tracks`, its position before shuffling.
    pub original_positions: Vec<usize>,
    /// Index of the current entry.
    pub position: usize,
    /// Playback position within the current entry.
    pub position_in_track: Duration,
    /// Whether shuffle is on.
    pub shuffle: bool,
    /// Repeat mode.
    pub repeat: Repeat,
    /// Playback speed, 1.0 for normal.
    pub speed: f32,
    /// When it was first saved, seconds since the epoch.
    pub created_at: i64,
    /// When it was last saved, seconds since the epoch.
    pub updated_at: i64,
}

fn offline_entry(row: &Row<'_>) -> rusqlite::Result<OfflineEntry> {
    Ok(OfflineEntry {
        track: TrackId(row.get(0)?),
        cached_path: PathBuf::from(row.get::<_, String>(1)?),
        size: row.get::<_, i64>(2)?.unsigned_abs(),
        state: CacheState::parse(&row.get::<_, String>(3)?),
        quality: row.get(4)?,
        cached_at: row.get(5)?,
        rule: row.get(6)?,
    })
}

fn radio_station(row: &Row<'_>) -> rusqlite::Result<RadioStation> {
    let tags: String = row.get(5)?;
    Ok(RadioStation {
        id: row.get(0)?,
        name: row.get(1)?,
        url: row.get(2)?,
        homepage: row.get(3)?,
        favicon: row.get(4)?,
        tags: tags
            .split(',')
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .collect(),
        country: row.get(6)?,
        external_id: row.get(7)?,
        favorite: row.get(8)?,
        created_at: row.get(9)?,
    })
}

const RADIO_COLUMNS: &str =
    "id, name, url, homepage, favicon, tags, country, external_id, favorite, created_at";

impl Database {
    /// Stores a new smart playlist and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails.
    pub fn create_smart_playlist(
        &self,
        name: &str,
        definition: &SmartPlaylist,
        now: i64,
    ) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO smart_playlists (name, rules, sort, limit_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![
                name,
                serde_json::to_string(&definition.rules)?,
                serde_json::to_string(&definition.sort)?,
                serde_json::to_string(&definition.limit)?,
                now
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Replaces the name and definition of smart playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when it does not exist.
    pub fn update_smart_playlist(
        &self,
        id: i64,
        name: &str,
        definition: &SmartPlaylist,
        now: i64,
    ) -> Result<(), DatabaseError> {
        let changed = self.connection.execute(
            "UPDATE smart_playlists SET name = ?2, rules = ?3, sort = ?4, limit_json = ?5,
             updated_at = ?6 WHERE id = ?1",
            params![
                id,
                name,
                serde_json::to_string(&definition.rules)?,
                serde_json::to_string(&definition.sort)?,
                serde_json::to_string(&definition.limit)?,
                now
            ],
        )?;
        if changed == 0 {
            return Err(DatabaseError::Missing("smart playlist", id));
        }
        Ok(())
    }

    /// Deletes smart playlist `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn delete_smart_playlist(&self, id: i64) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM smart_playlists WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Every smart playlist, by name.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Json`] when a stored definition is corrupt.
    pub fn smart_playlists(&self) -> Result<Vec<StoredSmartPlaylist>, DatabaseError> {
        let rows = self
            .connection
            .prepare(
                "SELECT id, name, rules, sort, limit_json, created_at, updated_at
                 FROM smart_playlists ORDER BY name COLLATE NOCASE",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|(id, name, rules, sort, limit, created_at, updated_at)| {
                Ok(StoredSmartPlaylist {
                    id,
                    name,
                    definition: SmartPlaylist {
                        rules: serde_json::from_str(&rules)?,
                        sort: serde_json::from_str(&sort)?,
                        limit: serde_json::from_str(&limit)?,
                    },
                    created_at,
                    updated_at,
                })
            })
            .collect()
    }

    /// Records or replaces the offline copy of `entry.track`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the write fails (for example an unknown track).
    pub fn set_offline(&self, entry: &OfflineEntry) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO offline_cache (track_id, cached_path, size, state, quality, cached_at, rule_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(track_id) DO UPDATE SET cached_path = excluded.cached_path,
                size = excluded.size, state = excluded.state, quality = excluded.quality,
                cached_at = excluded.cached_at, rule_id = excluded.rule_id",
            params![
                entry.track.0,
                entry.cached_path.to_string_lossy(),
                i64::try_from(entry.size).unwrap_or(i64::MAX),
                entry.state.as_str(),
                entry.quality,
                entry.cached_at,
                entry.rule
            ],
        )?;
        Ok(())
    }

    /// The offline copy of `track`, if any.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn offline_entry(&self, track: TrackId) -> Result<Option<OfflineEntry>, DatabaseError> {
        Ok(self
            .connection
            .query_row(
                "SELECT track_id, cached_path, size, state, quality, cached_at, rule_id
                 FROM offline_cache WHERE track_id = ?1",
                [track.0],
                offline_entry,
            )
            .optional()?)
    }

    /// Every offline entry.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn offline_entries(&self) -> Result<Vec<OfflineEntry>, DatabaseError> {
        Ok(self
            .connection
            .prepare(
                "SELECT track_id, cached_path, size, state, quality, cached_at, rule_id
                 FROM offline_cache ORDER BY cached_at",
            )?
            .query_map([], offline_entry)?
            .collect::<Result<_, _>>()?)
    }

    /// The tracks whose offline copy is complete.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn offline_tracks(&self) -> Result<HashSet<TrackId>, DatabaseError> {
        Ok(self
            .connection
            .prepare("SELECT track_id FROM offline_cache WHERE state = 'cached'")?
            .query_map([], |row| Ok(TrackId(row.get(0)?)))?
            .collect::<Result<_, _>>()?)
    }

    /// Forgets the offline copy of `track` and returns it, so the caller can delete the file.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn remove_offline(&self, track: TrackId) -> Result<Option<OfflineEntry>, DatabaseError> {
        let entry = self.offline_entry(track)?;
        self.connection
            .execute("DELETE FROM offline_cache WHERE track_id = ?1", [track.0])?;
        Ok(entry)
    }

    /// Total bytes of complete offline copies.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn offline_size(&self) -> Result<u64, DatabaseError> {
        let total: i64 = self.connection.query_row(
            "SELECT COALESCE(SUM(size), 0) FROM offline_cache WHERE state = 'cached'",
            [],
            |row| row.get(0),
        )?;
        Ok(total.unsigned_abs())
    }

    /// Stores a new auto-offline rule and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails.
    pub fn add_offline_rule(&self, rule: &OfflineRule) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO offline_rules (name, source, max_tracks, quality, enabled, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                rule.name,
                serde_json::to_string(&rule.source)?,
                rule.max_tracks,
                rule.quality,
                rule.enabled,
                rule.created_at
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Replaces auto-offline rule `rule.id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when it does not exist.
    pub fn update_offline_rule(&self, rule: &OfflineRule) -> Result<(), DatabaseError> {
        let changed = self.connection.execute(
            "UPDATE offline_rules SET name = ?2, source = ?3, max_tracks = ?4, quality = ?5,
             enabled = ?6 WHERE id = ?1",
            params![
                rule.id,
                rule.name,
                serde_json::to_string(&rule.source)?,
                rule.max_tracks,
                rule.quality,
                rule.enabled
            ],
        )?;
        if changed == 0 {
            return Err(DatabaseError::Missing("offline rule", rule.id));
        }
        Ok(())
    }

    /// Deletes auto-offline rule `id`; its downloads stay but become pinned by hand.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn remove_offline_rule(&self, id: i64) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM offline_rules WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Every auto-offline rule, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Json`] when a stored source is corrupt.
    pub fn offline_rules(&self) -> Result<Vec<OfflineRule>, DatabaseError> {
        let rows = self
            .connection
            .prepare(
                "SELECT id, name, source, max_tracks, quality, enabled, created_at
                 FROM offline_rules ORDER BY id",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<u32>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, bool>(5)?,
                    row.get::<_, i64>(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(
                |(id, name, source, max_tracks, quality, enabled, created_at)| {
                    Ok(OfflineRule {
                        id,
                        name,
                        source: serde_json::from_str(&source)?,
                        max_tracks,
                        quality,
                        enabled,
                        created_at,
                    })
                },
            )
            .collect()
    }

    /// Stores a new radio station and returns its id.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the insert fails.
    pub fn add_radio_station(&self, station: &RadioStation) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO radio_stations
                (name, url, homepage, favicon, tags, country, external_id, favorite, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                station.name,
                station.url,
                station.homepage,
                station.favicon,
                station.tags.join(","),
                station.country,
                station.external_id,
                station.favorite,
                station.created_at
            ],
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Replaces radio station `station.id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Missing`] when it does not exist.
    pub fn update_radio_station(&self, station: &RadioStation) -> Result<(), DatabaseError> {
        let changed = self.connection.execute(
            "UPDATE radio_stations SET name = ?2, url = ?3, homepage = ?4, favicon = ?5,
             tags = ?6, country = ?7, external_id = ?8, favorite = ?9 WHERE id = ?1",
            params![
                station.id,
                station.name,
                station.url,
                station.homepage,
                station.favicon,
                station.tags.join(","),
                station.country,
                station.external_id,
                station.favorite
            ],
        )?;
        if changed == 0 {
            return Err(DatabaseError::Missing("radio station", station.id));
        }
        Ok(())
    }

    /// Deletes radio station `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn remove_radio_station(&self, id: i64) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM radio_stations WHERE id = ?1", [id])?;
        Ok(())
    }

    /// Every radio station, favorites first, then by name.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn radio_stations(&self) -> Result<Vec<RadioStation>, DatabaseError> {
        Ok(self
            .connection
            .prepare(&format!(
                "SELECT {RADIO_COLUMNS} FROM radio_stations
                 ORDER BY favorite DESC, name COLLATE NOCASE"
            ))?
            .query_map([], radio_station)?
            .collect::<Result<_, _>>()?)
    }

    /// Radio station `id`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn radio_station(&self, id: i64) -> Result<Option<RadioStation>, DatabaseError> {
        Ok(self
            .connection
            .query_row(
                &format!("SELECT {RADIO_COLUMNS} FROM radio_stations WHERE id = ?1"),
                [id],
                radio_station,
            )
            .optional()?)
    }

    /// Cached information about artist `name`, ignoring case and diacritics.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Json`] when the stored similar-artist list is corrupt.
    pub fn artist_info(&self, name: &str) -> Result<Option<ArtistInfo>, DatabaseError> {
        let Some((info, similar)) = self
            .connection
            .query_row(
                "SELECT name, mbid, bio, image_url, image_path, similar, fetched_at
                 FROM artist_info WHERE key = ?1",
                [fold(name)],
                |row| {
                    Ok((
                        ArtistInfo {
                            name: row.get(0)?,
                            mbid: row.get(1)?,
                            bio: row.get(2)?,
                            image_url: row.get(3)?,
                            image_path: row.get::<_, Option<String>>(4)?.map(PathBuf::from),
                            similar: Vec::new(),
                            fetched_at: row.get(6)?,
                        },
                        row.get::<_, String>(5)?,
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        Ok(Some(ArtistInfo {
            similar: serde_json::from_str(&similar)?,
            ..info
        }))
    }

    /// Stores or replaces the cached information about `info.name`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the write fails.
    pub fn put_artist_info(&self, info: &ArtistInfo) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT OR REPLACE INTO artist_info
                (key, name, mbid, bio, image_url, image_path, similar, fetched_at)
             VALUES (?8, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                info.name,
                info.mbid,
                info.bio,
                info.image_url,
                info.image_path.as_ref().map(|path| path.to_string_lossy()),
                serde_json::to_string(&info.similar)?,
                info.fetched_at,
                fold(&info.name)
            ],
        )?;
        Ok(())
    }

    /// Drops artist information fetched before `before`; returns how many entries went.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn prune_artist_info(&self, before: i64) -> Result<usize, DatabaseError> {
        Ok(self
            .connection
            .execute("DELETE FROM artist_info WHERE fetched_at < ?1", [before])?)
    }

    /// Saves `queue` under its name, replacing any queue of that name.
    ///
    /// `created_at` of an existing queue is kept; `updated_at` becomes `now`.
    /// Missing original positions default to the play order.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when writing fails (for example an unknown track).
    pub fn save_queue(&mut self, queue: &SavedQueue, now: i64) -> Result<(), DatabaseError> {
        let transaction = self.connection.transaction()?;
        let id: i64 = transaction.query_row(
            "INSERT INTO queues (name, position, position_ms, shuffle, repeat, speed, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(name) DO UPDATE SET position = excluded.position,
                position_ms = excluded.position_ms, shuffle = excluded.shuffle,
                repeat = excluded.repeat, speed = excluded.speed, updated_at = excluded.updated_at
             RETURNING id",
            params![
                queue.name,
                i64::try_from(queue.position).unwrap_or(i64::MAX),
                to_millis(queue.position_in_track),
                queue.shuffle,
                queue.repeat.as_str(),
                f64::from(queue.speed),
                now
            ],
            |row| row.get(0),
        )?;
        transaction.execute("DELETE FROM queue_items WHERE queue_id = ?1", [id])?;
        {
            let mut insert = transaction.prepare(
                "INSERT INTO queue_items (queue_id, position, track_id, original_position)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (position, track) in queue.tracks.iter().enumerate() {
                let original = queue
                    .original_positions
                    .get(position)
                    .copied()
                    .unwrap_or(position);
                insert.execute(params![
                    id,
                    i64::try_from(position).unwrap_or(i64::MAX),
                    track.0,
                    i64::try_from(original).unwrap_or(i64::MAX)
                ])?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// The queue saved as `name`, if any.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn load_queue(&self, name: &str) -> Result<Option<SavedQueue>, DatabaseError> {
        let Some((id, mut queue)) = self
            .connection
            .query_row(
                "SELECT id, name, position, position_ms, shuffle, repeat, speed, created_at,
                        updated_at FROM queues WHERE name = ?1",
                [name],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        SavedQueue {
                            name: row.get(1)?,
                            position: usize::try_from(row.get::<_, i64>(2)?).unwrap_or(0),
                            position_in_track: millis(row.get(3)?),
                            shuffle: row.get(4)?,
                            repeat: Repeat::parse(&row.get::<_, String>(5)?),
                            // Speeds are small values such as 0.5 or 1.25, exact in f32.
                            speed: row.get::<_, f64>(6)? as f32,
                            created_at: row.get(7)?,
                            updated_at: row.get(8)?,
                            ..SavedQueue::default()
                        },
                    ))
                },
            )
            .optional()?
        else {
            return Ok(None);
        };
        let items = self
            .connection
            .prepare(
                "SELECT track_id, original_position FROM queue_items
                 WHERE queue_id = ?1 ORDER BY position",
            )?
            .query_map([id], |row| {
                Ok((
                    TrackId(row.get(0)?),
                    usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        (queue.tracks, queue.original_positions) = items.into_iter().unzip();
        Ok(Some(queue))
    }

    /// Names of every saved queue, most recently saved first.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the query fails.
    pub fn queue_names(&self) -> Result<Vec<String>, DatabaseError> {
        Ok(self
            .connection
            .prepare("SELECT name FROM queues ORDER BY updated_at DESC, name")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?)
    }

    /// Deletes the queue saved as `name`.
    ///
    /// # Errors
    ///
    /// Returns [`DatabaseError::Sqlite`] when the delete fails.
    pub fn delete_queue(&self, name: &str) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM queues WHERE name = ?1", [name])?;
        Ok(())
    }
}
