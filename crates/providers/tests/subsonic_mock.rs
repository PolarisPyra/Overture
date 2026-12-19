//! Subsonic round trips against a local mock server.

// Rust guideline compliant 2026-10-09

mod common;

use common::{MockServer, Recorded, Reply, fixture};
use overture_providers::subsonic::{Subsonic, SubsonicOptions, auth_token};
use overture_providers::{
    Credentials, PlaybackReport, PlaybackState, Provider, ProviderConfig, StreamOptions,
    collect_catalog,
};

fn route(request: &Recorded) -> Reply {
    let name = request
        .path
        .trim_start_matches("/rest/")
        .trim_end_matches(".view");
    let file = match name {
        "ping" => "subsonic_ping.json",
        "getOpenSubsonicExtensions" => "subsonic_extensions.json",
        "getArtists" => "subsonic_artists.json",
        "getAlbumList2" => "subsonic_albums.json",
        "getGenres" => "subsonic_genres.json",
        "search3" => "subsonic_songs.json",
        "getPlaylists" => "subsonic_playlists.json",
        "getPlaylist" => "subsonic_playlist.json",
        _ => return Reply::json(r#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#),
    };
    Reply::json(&fixture(file))
}

fn provider(url: &str) -> Subsonic {
    let config = ProviderConfig::new("nav", "Navidrome", Credentials::new(url, "alice", "sesame"));
    Subsonic::new(config, SubsonicOptions::default())
}

#[test]
fn ping_sends_salted_token() {
    let server = MockServer::start(route);
    let info = provider(&server.url).test_connection().unwrap();
    assert_eq!(info.name, "navidrome");
    assert_eq!(info.version.as_deref(), Some("0.53.3"));
    assert!(info.extensions.contains(&"songLyrics".to_owned()));

    let requests = server.requests();
    let ping = &requests[0];
    assert_eq!(ping.path, "/rest/ping.view");
    assert_eq!(ping.query["u"], "alice");
    assert_eq!(ping.query["f"], "json");
    assert!(
        !ping.query.contains_key("p"),
        "the password must not be sent in token mode"
    );
    let salt = &ping.query["s"];
    assert!(salt.len() >= 6);
    assert_eq!(ping.query["t"], auth_token("sesame", salt));
}

#[test]
fn falls_back_to_legacy_auth_on_error_41() {
    let server = MockServer::start(|request| {
        if request.query.contains_key("t") {
            return Reply::json(
                r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":41,"message":"Token authentication not supported"}}}"#,
            );
        }
        route(request)
    });
    provider(&server.url).test_connection().unwrap();
    let requests = server.requests();
    assert!(requests[0].query.contains_key("t"));
    assert_eq!(requests[1].query["p"], "enc:736573616d65");
}

#[test]
fn rejected_credentials_are_auth_errors() {
    let server = MockServer::start(|_| {
        Reply::json(
            r#"{"subsonic-response":{"status":"failed","version":"1.16.1","error":{"code":40,"message":"Wrong username or password"}}}"#,
        )
    });
    assert!(
        provider(&server.url)
            .test_connection()
            .unwrap_err()
            .is_auth()
    );
}

#[test]
fn full_sync_collects_catalog() {
    let server = MockServer::start(route);
    let subsonic = provider(&server.url);
    let catalog = collect_catalog(
        &subsonic,
        overture_providers::SyncMode::Full,
        &mut |_| {},
        &overture_providers::CancelToken::new(),
    )
    .unwrap();
    assert!(catalog.summary.complete);
    assert_eq!(catalog.artists.len(), 2);
    assert!(catalog.artists[0].favorite);
    assert_eq!(catalog.albums.len(), 2);
    assert_eq!(catalog.albums[0].year, Some(1977));
    assert_eq!(catalog.genres.len(), 1);
    assert_eq!(catalog.tracks.len(), 3);
    let dogs = catalog.tracks.iter().find(|t| t.id == "so-1").unwrap();
    assert_eq!(dogs.rating, Some(4));
    assert_eq!(dogs.duration_ms, Some(1_023_000));
    assert_eq!(catalog.playlists.len(), 1);
    let entries: Vec<&str> = catalog.playlists[0]
        .entries
        .iter()
        .map(|e| e.track_id.as_str())
        .collect();
    assert_eq!(entries, ["so-3", "so-1"]);

    let requests = server.requests();
    let albums = requests
        .iter()
        .find(|r| r.path.ends_with("getAlbumList2.view"))
        .unwrap();
    assert_eq!(albums.query["type"], "alphabeticalByName");
    assert_eq!(albums.query["offset"], "0");
    let songs = requests
        .iter()
        .find(|r| r.path.ends_with("search3.view"))
        .unwrap();
    assert_eq!(songs.query["songOffset"], "0");
    assert_eq!(songs.query["query"], "");
}

#[test]
fn stream_url_and_scrobble() {
    let server = MockServer::start(route);
    let subsonic = provider(&server.url);
    let options = StreamOptions {
        max_bitrate_kbps: Some(192),
        format: Some("opus".into()),
        start_offset_ms: Some(30_000),
    };
    let source = subsonic.stream("so-1", &options).unwrap();
    let url = url::Url::parse(&source.url).unwrap();
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(url.path(), "/rest/stream.view");
    assert_eq!(query["id"], "so-1");
    assert_eq!(query["maxBitRate"], "192");
    assert_eq!(query["format"], "opus");
    assert_eq!(query["timeOffset"], "30");
    assert!(source.transcoded);

    let report = PlaybackReport {
        track_id: "so-1".into(),
        state: PlaybackState::Completed,
        position_ms: 1_000_000,
        duration_ms: Some(1_023_000),
        timestamp: 1_700_000_000,
    };
    subsonic.report_playback(&report).unwrap();
    let requests = server.requests();
    let scrobble = requests
        .iter()
        .find(|r| r.path.ends_with("scrobble.view"))
        .unwrap();
    assert_eq!(scrobble.query["submission"], "true");
    assert_eq!(scrobble.query["id"], "so-1");
}
