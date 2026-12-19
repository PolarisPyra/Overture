//! Jellyfin round trips against a local mock server.

// Rust guideline compliant 2026-10-09

mod common;

use common::{MockServer, Recorded, Reply, fixture};
use overture_providers::jellyfin::Jellyfin;
use overture_providers::{
    CancelToken, Credentials, Provider, ProviderConfig, StreamOptions, SyncMode, collect_catalog,
};
use serde_json::json;

fn page(items: &[serde_json::Value], total: usize) -> Reply {
    Reply::json(&json!({"Items": items, "TotalRecordCount": total}).to_string())
}

fn track(id: &str, name: &str) -> serde_json::Value {
    json!({"Id": id, "Name": name, "Type": "Audio", "Album": "Album", "AlbumId": "al-1", "AlbumArtist": "Band",
           "Artists": ["Band"], "RunTimeTicks": 1_800_000_000_u64, "IndexNumber": 1, "Container": "flac",
           "UserData": {"IsFavorite": true, "PlayCount": 3}})
}

fn route(request: &Recorded) -> Reply {
    let authorized =
        request.headers.get("x-emby-token").map(String::as_str) == Some("jf-token-123");
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/Users/AuthenticateByName") => Reply::json(&fixture("jellyfin_auth.json")),
        ("GET", "/System/Info/Public") => Reply::json(&fixture("jellyfin_public.json")),
        _ if !authorized => Reply::status(401),
        ("GET", "/Users/user-1") => Reply::json(r#"{"Id":"user-1","Name":"alice"}"#),
        ("GET", "/Artists") => page(
            &[json!({"Id": "ar-1", "Name": "Band", "Type": "MusicArtist"})],
            1,
        ),
        ("GET", "/MusicGenres") => page(&[json!({"Id": "g-1", "Name": "Rock"})], 1),
        ("GET", "/Users/user-1/Items") => {
            match request.query.get("IncludeItemTypes").map(String::as_str) {
                Some("MusicAlbum") => page(
                    &[
                        json!({"Id": "al-1", "Name": "Album", "Type": "MusicAlbum", "AlbumArtist": "Band", "ProductionYear": 2001}),
                    ],
                    1,
                ),
                // Three tracks served two per page to exercise StartIndex paging.
                Some("Audio") => match request.query.get("StartIndex").map(String::as_str) {
                    Some("0") => page(&[track("t-1", "One"), track("t-2", "Two")], 3),
                    Some("2") => page(&[track("t-3", "Three")], 3),
                    _ => page(&[], 3),
                },
                Some("Playlist") => page(
                    &[
                        json!({"Id": "pl-1", "Name": "Mix", "Type": "Playlist", "MediaType": "Audio", "ChildCount": 1}),
                    ],
                    1,
                ),
                _ => page(&[], 0),
            }
        }
        ("GET", "/Playlists/pl-1/Items") => {
            page(&[json!({"Id": "t-2", "PlaylistItemId": "e-1"})], 1)
        }
        _ => Reply::status(404),
    }
}

fn provider(url: &str) -> Jellyfin {
    Jellyfin::new(ProviderConfig::new(
        "jf",
        "Jellyfin",
        Credentials::new(url, "alice", "sesame"),
    ))
}

#[test]
fn login_and_test_connection() {
    let server = MockServer::start(route);
    let jellyfin = provider(&server.url);
    let info = jellyfin.test_connection().unwrap();
    assert_eq!(info.name, "Home");
    assert_eq!(info.version.as_deref(), Some("10.10.3"));
    assert_eq!(info.user_id.as_deref(), Some("user-1"));
    let session = jellyfin.session().unwrap();
    assert_eq!(session.access_token.expose(), "jf-token-123");
    assert!(!format!("{session:?}").contains("jf-token-123"));

    let requests = server.requests();
    let login = requests
        .iter()
        .find(|r| r.path == "/Users/AuthenticateByName")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&login.body).unwrap();
    assert_eq!(body["Username"], "alice");
    assert_eq!(body["Pw"], "sesame");
    let authorization = &login.headers["x-emby-authorization"];
    assert!(authorization.starts_with("MediaBrowser "));
    assert!(authorization.contains("Client=\"Overture\""));
}

#[test]
fn full_sync_pages_through_items() {
    let server = MockServer::start(route);
    let jellyfin = provider(&server.url);
    let catalog =
        collect_catalog(&jellyfin, SyncMode::Full, &mut |_| {}, &CancelToken::new()).unwrap();
    assert!(catalog.summary.complete);
    assert_eq!(catalog.artists.len(), 1);
    assert_eq!(catalog.albums.len(), 1);
    assert_eq!(catalog.genres.len(), 1);
    let ids: Vec<&str> = catalog.tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["t-1", "t-2", "t-3"]);
    assert_eq!(catalog.tracks[0].duration_ms, Some(180_000));
    assert!(catalog.tracks[0].favorite);
    assert_eq!(catalog.playlists.len(), 1);
    assert_eq!(catalog.playlists[0].entries[0].entry_id, "e-1");
    assert_eq!(catalog.playlists[0].entries[0].track_id, "t-2");

    let audio_pages: Vec<String> = server
        .requests()
        .iter()
        .filter(|r| r.query.get("IncludeItemTypes").map(String::as_str) == Some("Audio"))
        .map(|r| r.query["StartIndex"].clone())
        .collect();
    assert_eq!(audio_pages, ["0", "2"]);
}

#[test]
fn incremental_sync_sends_min_date() {
    let server = MockServer::start(route);
    let jellyfin = provider(&server.url);
    let catalog = collect_catalog(
        &jellyfin,
        SyncMode::Since(1_700_000_000),
        &mut |_| {},
        &CancelToken::new(),
    )
    .unwrap();
    assert!(!catalog.summary.complete);
    let requests = server.requests();
    let audio = requests
        .iter()
        .find(|r| r.query.get("IncludeItemTypes").map(String::as_str) == Some("Audio"))
        .unwrap();
    assert_eq!(audio.query["MinDateLastSaved"], "2023-11-14T22:13:20Z");
    assert!(!requests.iter().any(|r| r.path == "/MusicGenres"));
}

#[test]
fn stream_sources_carry_token_header() {
    let server = MockServer::start(route);
    let jellyfin = provider(&server.url);
    let original = jellyfin.stream("t-1", &StreamOptions::original()).unwrap();
    assert!(original.url.contains("/Audio/t-1/stream"));
    assert!(
        original
            .headers
            .iter()
            .any(|(name, value)| name == "X-Emby-Token" && value == "jf-token-123")
    );
    assert!(!format!("{original:?}").contains("jf-token-123"));

    let options = StreamOptions {
        max_bitrate_kbps: Some(128),
        format: Some("mp3".into()),
        start_offset_ms: Some(1500),
    };
    let transcoded = jellyfin.stream("t-1", &options).unwrap();
    let url = url::Url::parse(&transcoded.url).unwrap();
    let query: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(url.path(), "/Audio/t-1/universal");
    assert_eq!(query["MaxStreamingBitrate"], "128000");
    assert_eq!(query["StartTimeTicks"], "15000000");
    assert!(transcoded.transcoded);
}
