//! Database tests: migrations, scans, playlists, history, queues and the smaller stores.

// Rust guideline compliant 2026-10-09

use super::*;
use crate::smart::{Field, Group, Operator, Rule, SmartPlaylist, Sort};

fn track(path: &str, title: &str, artists: &[&str]) -> Track {
    Track {
        path: PathBuf::from(path),
        mtime: 1,
        size: 10,
        title: title.into(),
        artist: artists.join("; ").into(),
        artists: artists.iter().map(|&artist| Arc::from(artist)).collect(),
        album: "Album".into(),
        album_artist: artists[0].into(),
        album_artists: vec![Arc::from(artists[0])].into(),
        genre: "Rock; Pop".into(),
        genres: vec![Arc::from("Rock"), Arc::from("Pop")].into(),
        composer: "Writer".into(),
        composers: vec![Arc::from("Writer")].into(),
        duration: Duration::from_secs(100),
        added_at: 5,
        bpm: Some(120.0),
        comment: "note".into(),
        ..Track::default()
    }
}

fn scanned(database: &mut Database, tracks: &[Track]) -> Vec<Track> {
    database.apply_scan(tracks, &[]).unwrap();
    let mut stored = database.tracks().unwrap();
    stored.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.cue_no.cmp(&right.cue_no))
    });
    stored
}

#[test]
fn fresh_database_is_current() {
    let database = Database::open_in_memory().unwrap();
    assert_eq!(
        database.version().unwrap(),
        i64::try_from(MIGRATIONS.len()).unwrap()
    );
    assert!(database.tracks().unwrap().is_empty());
}

#[test]
fn migrates_a_version_2_database() {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(MIGRATIONS[0]).unwrap();
    connection.execute_batch(MIGRATIONS[1]).unwrap();
    connection
        .execute_batch(
            "INSERT INTO tracks (id, path, mtime, size, title, artist, album, album_artist, genre,
                 duration_ms, added_at, play_count, favorite, loudness)
             VALUES (7, '/m/a.flac', 3, 4, 'Song', 'A; B', 'Al', 'A', 'Rock', 90000, 1, 4, 1, -9.5);
             INSERT INTO playlists (id, name, created_at) VALUES (1, 'Mine', 42);
             INSERT INTO playlist_tracks (playlist_id, position, track_id) VALUES (1, 0, 7);",
        )
        .unwrap();
    let mut database = Database::migrate(connection).unwrap();
    assert_eq!(database.version().unwrap(), 3);
    let tracks = database.tracks().unwrap();
    assert_eq!(tracks.len(), 1);
    let old = &tracks[0];
    assert_eq!(old.id, TrackId(7));
    assert_eq!(old.play_count, 4);
    assert!(old.favorite);
    assert_eq!(old.loudness, Some(-9.5));
    assert_eq!(old.mtime, -1, "migration forces a rescan");
    assert_eq!(
        &*old.artists[0], "A; B",
        "raw tags stand in until the rescan"
    );
    let playlist = database.playlist(1).unwrap().unwrap();
    assert_eq!(playlist.tracks, [TrackId(7)]);
    assert_eq!(playlist.updated_at, 42);

    // The rescan keeps the id, counters and playlist entry.
    let stored = scanned(&mut database, &[track("/m/a.flac", "Song", &["A", "B"])]);
    assert_eq!(stored[0].id, TrackId(7));
    assert_eq!(stored[0].play_count, 4);
    assert_eq!(stored[0].artists.len(), 2);
}

#[test]
fn scan_round_trips_new_fields_and_credits() {
    let mut database = Database::open_in_memory().unwrap();
    let mut song = track("/m/a.flac", "Song", &["A", "B"]);
    song.performers = vec![Arc::from("Drummer")].into();
    song.musicbrainz.recording = Some("mbid".into());
    song.album_gain_db = Some(-6.5);
    song.rating = Some(8);
    song.has_lyrics = true;
    let stored = scanned(&mut database, &[song]);
    let stored = &stored[0];
    assert_eq!(
        stored.artists.iter().map(|a| &**a).collect::<Vec<_>>(),
        ["A", "B"]
    );
    assert_eq!(stored.genres.len(), 2);
    assert_eq!(&*stored.composers[0], "Writer");
    assert_eq!(&*stored.performers[0], "Drummer");
    assert_eq!(stored.musicbrainz.recording.as_deref(), Some("mbid"));
    assert_eq!(stored.album_gain_db, Some(-6.5));
    assert_eq!(
        stored.rating,
        Some(8),
        "tag rating shows until the user rates"
    );
    assert!(stored.has_lyrics);
    assert_eq!(stored.bpm, Some(120.0));

    database.set_rating(stored.id, Some(3)).unwrap();
    database.set_favorite(stored.id, true).unwrap();
    let again = database.tracks().unwrap();
    assert_eq!(again[0].rating, Some(3));
    assert!(again[0].favorite);
    database.set_rating(stored.id, None).unwrap();
    assert_eq!(database.tracks().unwrap()[0].rating, Some(8));
}

#[test]
fn cue_segments_replace_and_disappear() {
    let mut database = Database::open_in_memory().unwrap();
    let segment = |number: u32| Track {
        cue_no: number,
        start: Duration::from_secs(u64::from(number) * 60),
        end: Some(Duration::from_secs(u64::from(number) * 60 + 60)),
        ..track("/m/whole.flac", &format!("Part {number}"), &["A"])
    };
    let stored = scanned(&mut database, &[segment(1), segment(2), segment(3)]);
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[1].start, Duration::from_secs(120));
    assert_eq!(stored[1].end, Some(Duration::from_secs(180)));
    // The sheet lost a track: the stale segment goes.
    let stored = scanned(&mut database, &[segment(1), segment(2)]);
    assert_eq!(stored.len(), 2);
    database
        .apply_scan(&[], &[PathBuf::from("/m/whole.flac")])
        .unwrap();
    assert!(database.tracks().unwrap().is_empty());
}

#[test]
fn loudness_is_stored() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(&mut database, &[track("/m/a.flac", "Song", &["A"])]);
    database
        .set_loudness(&[(stored[0].id, -11.0, 0.9)])
        .unwrap();
    let tracks = database.tracks().unwrap();
    assert_eq!(tracks[0].loudness, Some(-11.0));
    assert_eq!(tracks[0].peak, Some(0.9));
}

#[test]
fn retagging_keeps_loudness_but_rescanning_a_changed_file_drops_it() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(&mut database, &[track("/m/a.flac", "Song", &["A"])]);
    database
        .set_loudness(&[(stored[0].id, -11.0, 0.9)])
        .unwrap();
    // Writing tags changes the file's size and time but not its audio.
    let mut retagged = track("/m/a.flac", "Renamed", &["A"]);
    retagged.mtime = stored[0].mtime + 1;
    retagged.size = stored[0].size + 1;
    database.apply_retag(&[retagged.clone()]).unwrap();
    let tracks = database.tracks().unwrap();
    assert_eq!(&*tracks[0].title, "Renamed");
    assert_eq!(tracks[0].id, stored[0].id);
    assert_eq!(tracks[0].loudness, Some(-11.0));
    assert_eq!(tracks[0].peak, Some(0.9));
    // A rescan that finds the file changed again measures it anew.
    retagged.mtime += 1;
    database.apply_scan(&[retagged], &[]).unwrap();
    let tracks = database.tracks().unwrap();
    assert_eq!(tracks[0].loudness, None);
    assert_eq!(tracks[0].peak, None);
}

#[test]
fn removing_a_root_keeps_other_folders() {
    let mut database = Database::open_in_memory().unwrap();
    scanned(
        &mut database,
        &[
            track("/a/1.flac", "One", &["A"]),
            track("/b/2.flac", "Two", &["B"]),
        ],
    );
    database.remove_under(Path::new("/a")).unwrap();
    let left = database.tracks().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].path, PathBuf::from("/b/2.flac"));
}

#[test]
fn playlist_operations() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(
        &mut database,
        &[
            track("/m/1.flac", "One", &["A"]),
            track("/m/2.flac", "Two", &["A"]),
            track("/m/3.flac", "Three", &["A"]),
        ],
    );
    let ids: Vec<TrackId> = stored.iter().map(|track| track.id).collect();
    let list = database.create_playlist("Mix", 10).unwrap();
    database.add_to_playlist(list, &ids).unwrap();
    database.move_in_playlist(list, &[0], 3, 11).unwrap();
    assert_eq!(
        database.playlist(list).unwrap().unwrap().tracks,
        [ids[1], ids[2], ids[0]]
    );
    database
        .insert_into_playlist(list, 1, &[ids[0]], 12)
        .unwrap();
    database.remove_from_playlist(list, &[0], 13).unwrap();
    let playlist = database.playlist(list).unwrap().unwrap();
    assert_eq!(playlist.tracks, [ids[0], ids[2], ids[0]]);
    assert_eq!(playlist.updated_at, 13);

    database.rename_playlist(list, "Renamed", 14).unwrap();
    database
        .set_playlist_description(list, "words", 15)
        .unwrap();
    database.set_playlist_cover(list, Some(ids[2]), 16).unwrap();
    let copy = database.duplicate_playlist(list, "Copy", 17).unwrap();
    let copied = database.playlist(copy).unwrap().unwrap();
    assert_eq!(copied.tracks, playlist.tracks);
    assert_eq!(copied.description, "words");
    assert_eq!(copied.cover_track, Some(ids[2]));

    let summaries = database.playlist_summaries().unwrap();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[1].name, "Renamed");
    assert_eq!(summaries[1].track_count, 3);
    assert_eq!(summaries[1].duration, Duration::from_secs(300));

    database.clear_playlist(list, 18).unwrap();
    assert!(database.playlist(list).unwrap().unwrap().tracks.is_empty());
    database.delete_playlist(list).unwrap();
    assert!(database.playlist(list).unwrap().is_none());
    assert!(matches!(
        database.rename_playlist(list, "x", 0),
        Err(DatabaseError::Missing("playlist", _))
    ));
    let legacy = database.playlists().unwrap();
    assert_eq!(legacy.len(), 1);
    assert_eq!(legacy[0].1, "Copy");
}

#[test]
fn playlist_import_and_export() {
    let mut database = Database::open_in_memory().unwrap();
    let directory = std::env::temp_dir().join(format!("overture-pl-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let first = directory.join("1.flac");
    let second = directory.join("2.flac");
    scanned(
        &mut database,
        &[
            track(first.to_str().unwrap(), "One", &["A"]),
            track(second.to_str().unwrap(), "Two", &["A"]),
        ],
    );
    let library = database.library(AlbumGrouping::default()).unwrap();
    let source = directory.join("road trip.m3u8");
    std::fs::write(&source, "#EXTM3U\n2.flac\nmissing.flac\n1.flac\n").unwrap();
    let (id, missing) = database.import_playlist(&source, &library, 3).unwrap();
    assert_eq!(missing, 1);
    let playlist = database.playlist(id).unwrap().unwrap();
    assert_eq!(playlist.name, "road trip");
    let paths: Vec<PathBuf> = playlist
        .tracks
        .iter()
        .map(|&track| library.track(track).unwrap().path.clone())
        .collect();
    assert_eq!(paths, [second.clone(), first.clone()]);

    let exported = directory.join("out.m3u");
    database
        .export_playlist(id, &library, &exported, true)
        .unwrap();
    let text = std::fs::read_to_string(&exported).unwrap();
    assert!(
        text.contains("\n2.flac") && text.contains("\n1.flac"),
        "{text}"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn history_keeps_counters_consistent() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(&mut database, &[track("/m/1.flac", "One", &["A"])]);
    let id = stored[0].id;
    let play = database.start_play(id, 100, "album").unwrap();
    database
        .finish_play(play, Duration::from_secs(90), PlayEnd::Completed, 190)
        .unwrap();
    database
        .finish_play(play, Duration::from_secs(90), PlayEnd::Completed, 200)
        .unwrap();
    let skip = database.start_play(id, 300, "queue").unwrap();
    database
        .finish_play(skip, Duration::from_secs(5), PlayEnd::Skipped, 305)
        .unwrap();
    database.record_play(id, 1000).unwrap();

    let track = &database.tracks().unwrap()[0];
    assert_eq!(track.play_count, 2, "finishing twice counts once");
    assert_eq!(track.skip_count, 1);
    assert_eq!(track.last_played, Some(1000));

    let plays = database.plays(0, 2000).unwrap();
    assert_eq!(plays.len(), 3);
    assert_eq!(plays[0].source, "album");
    assert!(plays[0].completed && !plays[0].skipped);
    assert!(plays[1].skipped);
    assert_eq!(plays[2].listened, Duration::from_secs(100));
    assert_eq!(database.first_plays().unwrap()[&id], 100);
    let top = crate::stats::top_tracks(&plays, crate::stats::RankBy::Plays, 5);
    assert_eq!(top[0].plays, 2);
    assert_eq!(database.prune_history(250).unwrap(), 1);
    assert_eq!(database.plays(0, 2000).unwrap().len(), 2);
}

#[test]
fn resume_points() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(&mut database, &[track("/m/book.m4b", "Book", &["A"])]);
    let key = ResumeKey::Album {
        artist: "A".into(),
        title: "Album".into(),
    };
    assert!(database.resume(&key).unwrap().is_none());
    database
        .set_resume(&key, Some(stored[0].id), Duration::from_millis(61_500), 7)
        .unwrap();
    database
        .set_resume(&key, Some(stored[0].id), Duration::from_millis(62_000), 8)
        .unwrap();
    let point = database.resume(&key).unwrap().unwrap();
    assert_eq!(point.position, Duration::from_millis(62_000));
    assert_eq!(point.updated_at, 8);
    database.clear_resume(&key).unwrap();
    assert!(database.resume(&key).unwrap().is_none());
}

#[test]
fn queues_round_trip() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(
        &mut database,
        &[
            track("/m/1.flac", "One", &["A"]),
            track("/m/2.flac", "Two", &["A"]),
        ],
    );
    let queue = SavedQueue {
        name: "current".into(),
        tracks: vec![stored[1].id, stored[0].id],
        original_positions: vec![1, 0],
        position: 1,
        position_in_track: Duration::from_millis(1234),
        shuffle: true,
        repeat: Repeat::All,
        speed: 1.25,
        ..SavedQueue::default()
    };
    database.save_queue(&queue, 50).unwrap();
    database.save_queue(&queue, 60).unwrap();
    let loaded = database.load_queue("current").unwrap().unwrap();
    assert_eq!(loaded.tracks, queue.tracks);
    assert_eq!(loaded.original_positions, [1, 0]);
    assert_eq!(loaded.repeat, Repeat::All);
    assert_eq!(loaded.speed, 1.25);
    assert_eq!((loaded.created_at, loaded.updated_at), (50, 60));
    assert_eq!(database.queue_names().unwrap(), ["current"]);
    database.delete_queue("current").unwrap();
    assert!(database.load_queue("current").unwrap().is_none());
}

#[test]
fn smart_playlists_offline_radio_and_artist_info() {
    let mut database = Database::open_in_memory().unwrap();
    let stored = scanned(&mut database, &[track("/m/1.flac", "One", &["A"])]);
    let definition = SmartPlaylist {
        rules: Group::all(vec![
            Rule::new(Field::Title, Operator::Contains("on".into())).into(),
        ]),
        sort: Some(Sort::Ascending(Field::Title)),
        limit: None,
    };
    let smart = database
        .create_smart_playlist("Ones", &definition, 1)
        .unwrap();
    let all = database.smart_playlists().unwrap();
    assert_eq!(all[0].definition, definition);
    database
        .update_smart_playlist(smart, "Renamed", &SmartPlaylist::default(), 2)
        .unwrap();
    assert_eq!(database.smart_playlists().unwrap()[0].name, "Renamed");
    database.delete_smart_playlist(smart).unwrap();
    assert!(database.smart_playlists().unwrap().is_empty());

    let rule = OfflineRule {
        id: 0,
        name: "Favorites".into(),
        source: OfflineSource::Favorites,
        max_tracks: Some(100),
        quality: "original".into(),
        enabled: true,
        created_at: 1,
    };
    let rule_id = database.add_offline_rule(&rule).unwrap();
    assert_eq!(
        database.offline_rules().unwrap()[0].source,
        OfflineSource::Favorites
    );
    let entry = OfflineEntry {
        track: stored[0].id,
        cached_path: PathBuf::from("/cache/1.flac"),
        size: 1000,
        state: CacheState::Cached,
        quality: "original".into(),
        cached_at: 3,
        rule: Some(rule_id),
    };
    database.set_offline(&entry).unwrap();
    assert!(database.offline_tracks().unwrap().contains(&stored[0].id));
    assert_eq!(database.offline_size().unwrap(), 1000);
    database.remove_offline_rule(rule_id).unwrap();
    assert_eq!(
        database.offline_entry(stored[0].id).unwrap().unwrap().rule,
        None
    );
    assert_eq!(
        database.remove_offline(stored[0].id).unwrap(),
        Some(OfflineEntry {
            rule: None,
            ..entry
        })
    );
    assert!(database.offline_entries().unwrap().is_empty());

    let station = RadioStation {
        name: "Jazz FM".into(),
        url: "http://example.invalid/stream".into(),
        tags: vec!["jazz".into(), "smooth".into()],
        ..RadioStation::default()
    };
    let station_id = database.add_radio_station(&station).unwrap();
    let mut loaded = database.radio_station(station_id).unwrap().unwrap();
    assert_eq!(loaded.tags, ["jazz", "smooth"]);
    loaded.favorite = true;
    database.update_radio_station(&loaded).unwrap();
    assert!(database.radio_stations().unwrap()[0].favorite);
    database.remove_radio_station(station_id).unwrap();
    assert!(database.radio_stations().unwrap().is_empty());

    let info = ArtistInfo {
        name: "Björk".into(),
        bio: "Icelandic".into(),
        similar: vec!["Sigur Rós".into()],
        fetched_at: 10,
        ..ArtistInfo::default()
    };
    database.put_artist_info(&info).unwrap();
    assert_eq!(database.artist_info("BJÖRK").unwrap(), Some(info.clone()));
    assert_eq!(database.prune_artist_info(11).unwrap(), 1);
    assert!(database.artist_info("Björk").unwrap().is_none());
}

#[test]
fn ratings_and_providers() {
    let mut database = Database::open_in_memory().unwrap();
    database.set_album_rating("A", "Album", Some(9)).unwrap();
    database.set_artist_rating("A", Some(12)).unwrap();
    assert_eq!(
        database.album_ratings().unwrap()[&("A".to_owned(), "Album".to_owned())],
        9
    );
    assert_eq!(database.artist_ratings().unwrap()["A"], 10, "clamped to 10");
    database.set_album_rating("A", "Album", None).unwrap();
    assert!(database.album_ratings().unwrap().is_empty());

    let provider = Provider {
        id: 0,
        kind: "subsonic".into(),
        name: "Home".into(),
        base_url: "https://music.example.invalid".into(),
        user: "me".into(),
        settings: "{}".into(),
        enabled: true,
    };
    let provider_id = database.add_provider(&provider, 1).unwrap();
    let remote = Track {
        remote_id: Some("r1".into()),
        ..track("ignored", "Remote", &["R"])
    };
    let ids = database
        .apply_provider_tracks(provider_id, std::slice::from_ref(&remote))
        .unwrap();
    let again = database
        .apply_provider_tracks(provider_id, &[remote])
        .unwrap();
    assert_eq!(ids, again, "remote ids are stable");
    let library = database.library(AlbumGrouping::default()).unwrap();
    let stored = library.track(ids[0]).unwrap();
    assert!(stored.is_remote());
    assert_eq!(stored.path, remote_locator(provider_id, "r1"));
    assert_eq!(library.provider_of(stored).unwrap().name, "Home");
    database.remove_provider(provider_id).unwrap();
    assert!(
        database.tracks().unwrap().is_empty(),
        "provider tracks go with it"
    );
}

#[test]
fn incremental_provider_changes_and_backup() {
    let mut database = Database::open_in_memory().unwrap();
    let provider = Provider {
        id: 0,
        kind: "subsonic".into(),
        name: "Home".into(),
        base_url: "https://music.example.invalid".into(),
        user: "me".into(),
        settings: "{}".into(),
        enabled: true,
    };
    let provider_id = database.add_provider(&provider, 1).unwrap();
    let first = Track {
        remote_id: Some("r1".into()),
        ..track("ignored", "One", &["R"])
    };
    let second = Track {
        remote_id: Some("r2".into()),
        ..track("ignored", "Two", &["R"])
    };
    let ids = database
        .apply_provider_tracks(provider_id, &[first.clone(), second])
        .unwrap();
    database.set_favorite(ids[1], true).unwrap();
    let renamed = Track {
        title: "Uno".into(),
        ..first
    };
    let upserted = database
        .upsert_provider_tracks(provider_id, &[renamed])
        .unwrap();
    assert_eq!(upserted, vec![ids[0]], "same row for the same remote id");
    let tracks = database.tracks().unwrap();
    assert_eq!(tracks.len(), 2, "upserting removes nothing");
    assert!(tracks.iter().any(|t| &*t.title == "Uno"));
    assert!(tracks.iter().any(|t| t.id == ids[1] && t.favorite));

    let dir = std::env::temp_dir().join(format!("overture-backup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let copy = dir.join("copy.sqlite");
    drop(std::fs::remove_file(&copy));
    database.backup_to(&copy).unwrap();
    assert!(
        database.backup_to(&copy).is_err(),
        "an existing file is kept"
    );
    assert_eq!(Database::open(&copy).unwrap().tracks().unwrap().len(), 2);

    assert_eq!(
        database
            .remove_provider_tracks(provider_id, &["r2", "missing"])
            .unwrap(),
        1
    );
    let left = database.tracks().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].remote_id.as_deref(), Some("r1"));
    let single = database.track(ids[0]).unwrap().unwrap();
    assert_eq!(&*single.title, "Uno");
    assert_eq!(single.provider_id, Some(provider_id));
    assert!(
        database.track(ids[1]).unwrap().is_none(),
        "removed rows are gone"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
