//! Audiobookshelf round trips against a local mock server.

// Rust guideline compliant 2026-10-09

mod common;

use common::{MockServer, Recorded, Reply};
use overture_providers::audiobookshelf::Audiobookshelf;
use overture_providers::{
    CancelToken, Credentials, PlaybackReport, PlaybackState, Provider, ProviderConfig, SyncMode,
    collect_catalog,
};
use serde_json::json;

fn route(request: &Recorded) -> Reply {
    if request.path == "/login" {
        return Reply::json(r#"{"user":{"id":"u1","token":"abs-token"}}"#);
    }
    if request.headers.get("authorization").map(String::as_str) != Some("Bearer abs-token") {
        return Reply::status(401);
    }
    let body = match request.path.as_str() {
        "/api/libraries" => {
            json!({"libraries": [{"id": "lib1", "name": "Books", "mediaType": "book"}]})
        }
        "/api/libraries/lib1/items" => json!({"total": 1, "results": [{
            "id": "li_1", "updatedAt": 1_700_000_500_000_i64,
            "media": {"duration": 20.0, "metadata": {"title": "Dune", "authors": [{"id": "au_1", "name": "Frank Herbert"}]},
                      "audioFiles": [
                          {"index": 1, "ino": "11", "duration": 10.0, "metadata": {"filename": "a.mp3", "ext": ".mp3"}},
                          {"index": 2, "ino": "22", "duration": 10.0, "metadata": {"filename": "b.mp3", "ext": ".mp3"}}
                      ]}
        }]}),
        _ => return Reply::json("OK"),
    };
    Reply::json(&body.to_string())
}

#[test]
fn sync_and_progress_round_trip() {
    let server = MockServer::start(route);
    let config = ProviderConfig::new(
        "abs",
        "Books",
        Credentials::new(&server.url, "alice", "sesame"),
    );
    let abs = Audiobookshelf::new(config);
    let catalog = collect_catalog(&abs, SyncMode::Full, &mut |_| {}, &CancelToken::new()).unwrap();
    assert_eq!(catalog.albums.len(), 1);
    assert_eq!(catalog.artists[0].name, "Frank Herbert");
    let ids: Vec<&str> = catalog.tracks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["li_1:11", "li_1:22"]);

    let report = PlaybackReport {
        track_id: "li_1:22".into(),
        state: PlaybackState::Completed,
        position_ms: 10_000,
        duration_ms: Some(10_000),
        timestamp: 0,
    };
    abs.report_playback(&report).unwrap();
    let requests = server.requests();
    let patch = requests.iter().find(|r| r.method == "PATCH").unwrap();
    assert_eq!(patch.path, "/api/me/progress/li_1");
    let body: serde_json::Value = serde_json::from_str(&patch.body).unwrap();
    // Position within the whole book: the first file (10 s) plus 10 s into the second.
    assert_eq!(body["currentTime"], 20.0);
    assert_eq!(body["isFinished"], true);
    assert_eq!(body["progress"], 1.0);

    let source = abs
        .stream("li_1:11", &overture_providers::StreamOptions::original())
        .unwrap();
    assert!(source.url.ends_with("/api/items/li_1/file/11"));
}
