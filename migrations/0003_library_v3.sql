-- Overture library schema, version 3: richer tags, multi-value credits, CUE segments,
-- remote providers, play history, resume points, offline cache, radio, artist info,
-- smart playlists, saved queues and album/artist ratings.
--
-- The tracks table is rebuilt because its UNIQUE(path) constraint cannot hold several
-- CUE segments of one audio file. The migration runner disables foreign keys around
-- this script so dropping the old table does not cascade into playlists.

CREATE TABLE IF NOT EXISTS providers (
    id         INTEGER PRIMARY KEY,
    kind       TEXT    NOT NULL,
    name       TEXT    NOT NULL,
    base_url   TEXT    NOT NULL DEFAULT '',
    user       TEXT    NOT NULL DEFAULT '',
    settings   TEXT    NOT NULL DEFAULT '{}',
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE tracks_v3 (
    id                  INTEGER PRIMARY KEY,
    path                TEXT    NOT NULL,
    cue_no              INTEGER NOT NULL DEFAULT 0,
    start_ms            INTEGER NOT NULL DEFAULT 0,
    end_ms              INTEGER,
    mtime               INTEGER NOT NULL,
    size                INTEGER NOT NULL,
    title               TEXT    NOT NULL,
    artist              TEXT    NOT NULL,
    album               TEXT    NOT NULL,
    album_artist        TEXT    NOT NULL,
    genre               TEXT    NOT NULL,
    year                INTEGER,
    track_no            INTEGER,
    disc_no             INTEGER,
    duration_ms         INTEGER NOT NULL,
    sample_rate         INTEGER,
    bit_depth           INTEGER,
    gain_db             REAL,
    added_at            INTEGER NOT NULL,
    play_count          INTEGER NOT NULL DEFAULT 0,
    last_played         INTEGER,
    favorite            INTEGER NOT NULL DEFAULT 0,
    loudness            REAL,
    peak                REAL,
    composer            TEXT    NOT NULL DEFAULT '',
    comment             TEXT    NOT NULL DEFAULT '',
    disc_subtitle       TEXT    NOT NULL DEFAULT '',
    bpm                 REAL,
    album_gain_db       REAL,
    album_peak          REAL,
    track_peak          REAL,
    rating              INTEGER,
    tag_rating          INTEGER,
    compilation         INTEGER NOT NULL DEFAULT 0,
    has_lyrics          INTEGER NOT NULL DEFAULT 0,
    bitrate             INTEGER,
    channels            INTEGER,
    skip_count          INTEGER NOT NULL DEFAULT 0,
    mb_recording_id     TEXT,
    mb_track_id         TEXT,
    mb_release_id       TEXT,
    mb_release_group_id TEXT,
    mb_artist_id        TEXT,
    mb_album_artist_id  TEXT,
    provider_id         INTEGER REFERENCES providers(id) ON DELETE CASCADE,
    remote_id           TEXT,
    stream_url          TEXT,
    remote_cover_id     TEXT,
    UNIQUE (path, cue_no)
);

INSERT INTO tracks_v3 (id, path, mtime, size, title, artist, album, album_artist, genre, year,
                       track_no, disc_no, duration_ms, sample_rate, bit_depth, gain_db, added_at,
                       play_count, last_played, favorite, loudness, peak)
SELECT id, path, mtime, size, title, artist, album, album_artist, genre, year,
       track_no, disc_no, duration_ms, sample_rate, bit_depth, gain_db, added_at,
       play_count, last_played, favorite, loudness, peak
FROM tracks;

DROP TABLE tracks;
ALTER TABLE tracks_v3 RENAME TO tracks;

-- Every file is read again on the next scan so the new columns and credit tables fill in.
UPDATE tracks SET mtime = -1;

CREATE UNIQUE INDEX tracks_remote ON tracks (provider_id, remote_id) WHERE provider_id IS NOT NULL;

-- Split credits: role 0 artist, 1 album artist, 2 composer, 3 performer.
CREATE TABLE track_artists (
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    role     INTEGER NOT NULL,
    position INTEGER NOT NULL,
    name     TEXT    NOT NULL,
    PRIMARY KEY (track_id, role, position)
);
CREATE INDEX track_artists_name ON track_artists (name COLLATE NOCASE);

CREATE TABLE track_genres (
    track_id INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    name     TEXT    NOT NULL,
    PRIMARY KEY (track_id, position)
);
CREATE INDEX track_genres_name ON track_genres (name COLLATE NOCASE);

CREATE TABLE play_history (
    id          INTEGER PRIMARY KEY,
    track_id    INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    started_at  INTEGER NOT NULL,
    listened_ms INTEGER NOT NULL DEFAULT 0,
    completed   INTEGER NOT NULL DEFAULT 0,
    finished    INTEGER NOT NULL DEFAULT 0,
    source      TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX play_history_started ON play_history (started_at);
CREATE INDEX play_history_track ON play_history (track_id);

CREATE TABLE resume_points (
    key         TEXT    PRIMARY KEY,
    track_id    INTEGER REFERENCES tracks(id) ON DELETE CASCADE,
    position_ms INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE TABLE offline_rules (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL,
    source     TEXT    NOT NULL,
    max_tracks INTEGER,
    quality    TEXT    NOT NULL DEFAULT '',
    enabled    INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE offline_cache (
    track_id    INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
    cached_path TEXT    NOT NULL,
    size        INTEGER NOT NULL DEFAULT 0,
    state       TEXT    NOT NULL,
    quality     TEXT    NOT NULL DEFAULT '',
    cached_at   INTEGER NOT NULL,
    rule_id     INTEGER REFERENCES offline_rules(id) ON DELETE SET NULL
);

CREATE TABLE radio_stations (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL,
    url         TEXT    NOT NULL,
    homepage    TEXT    NOT NULL DEFAULT '',
    favicon     TEXT    NOT NULL DEFAULT '',
    tags        TEXT    NOT NULL DEFAULT '',
    country     TEXT    NOT NULL DEFAULT '',
    external_id TEXT,
    favorite    INTEGER NOT NULL DEFAULT 0,
    created_at  INTEGER NOT NULL DEFAULT 0
);

-- `key` is the folded name (lowercase, no diacritics) so lookups ignore case and accents.
CREATE TABLE artist_info (
    key        TEXT    PRIMARY KEY,
    name       TEXT    NOT NULL,
    mbid       TEXT,
    bio        TEXT    NOT NULL DEFAULT '',
    image_url  TEXT,
    image_path TEXT,
    similar    TEXT    NOT NULL DEFAULT '[]',
    fetched_at INTEGER NOT NULL
);

CREATE TABLE smart_playlists (
    id         INTEGER PRIMARY KEY,
    name       TEXT    NOT NULL,
    rules      TEXT    NOT NULL,
    sort       TEXT    NOT NULL,
    limit_json TEXT    NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

ALTER TABLE playlists ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE playlists ADD COLUMN description TEXT NOT NULL DEFAULT '';
ALTER TABLE playlists ADD COLUMN cover_track INTEGER REFERENCES tracks(id) ON DELETE SET NULL;
ALTER TABLE playlists ADD COLUMN provider_id INTEGER REFERENCES providers(id) ON DELETE CASCADE;
ALTER TABLE playlists ADD COLUMN remote_id TEXT;
UPDATE playlists SET updated_at = created_at;

CREATE TABLE queues (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL UNIQUE,
    position    INTEGER NOT NULL DEFAULT 0,
    position_ms INTEGER NOT NULL DEFAULT 0,
    shuffle     INTEGER NOT NULL DEFAULT 0,
    repeat      TEXT    NOT NULL DEFAULT 'off',
    speed       REAL    NOT NULL DEFAULT 1.0,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);

CREATE TABLE queue_items (
    queue_id          INTEGER NOT NULL REFERENCES queues(id) ON DELETE CASCADE,
    position          INTEGER NOT NULL,
    track_id          INTEGER NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
    original_position INTEGER NOT NULL,
    PRIMARY KEY (queue_id, position)
);

CREATE TABLE album_ratings (
    album_artist TEXT    NOT NULL,
    album        TEXT    NOT NULL,
    rating       INTEGER NOT NULL,
    PRIMARY KEY (album_artist, album)
);

CREATE TABLE artist_ratings (
    name   TEXT    PRIMARY KEY,
    rating INTEGER NOT NULL
);

PRAGMA user_version = 3;
