//! ListenBrainz: listen submission, loves and hates, recommendations and similarity data.
//!
//! Submissions need the user's token from <https://listenbrainz.org/settings/>, passed in by
//! the caller. Any server implementing the ListenBrainz API (a self-hosted instance, Maloja,
//! Koito and others) works by pointing [`ListenBrainz::with_endpoints`] at it. Similarity
//! data comes from the ListenBrainz Labs API and needs no token.

// Rust guideline compliant 2026-10-09

use std::fmt;

use serde_json::{Map, Value, json};

use crate::error::Error;
use crate::http::{Http, join};
use crate::json::{float, list, text};
use crate::scrobble::{Scrobble, TrackMeta};

/// The public ListenBrainz API.
pub const API_URL: &str = "https://api.listenbrainz.org";

/// The ListenBrainz Labs API (similar artists and recordings).
pub const LABS_URL: &str = "https://labs.api.listenbrainz.org";

/// The most listens ListenBrainz accepts in one import (`MAX_LISTENS_PER_REQUEST`).
pub const MAX_BATCH: usize = 1000;

/// The Labs algorithm ListenBrainz itself uses for artist similarity on its web pages.
pub const ARTIST_ALGORITHM: &str =
    "session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30";

/// The Labs algorithm ListenBrainz uses for recording similarity (LB Radio).
pub const RECORDING_ALGORITHM: &str =
    "session_based_days_9000_session_300_contribution_5_threshold_15_limit_50_skip_30";

/// How a submission is labeled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ListenType {
    /// One listen that just finished.
    Single,
    /// The track playing right now; not stored as a listen.
    PlayingNow,
    /// A batch of past listens, such as an offline backlog.
    Import,
}

impl ListenType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Single => "single",
            Self::PlayingNow => "playing_now",
            Self::Import => "import",
        }
    }
}

/// A recording feedback score.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Feedback {
    Love,
    Hate,
    /// Removes an earlier love or hate.
    Neutral,
}

impl Feedback {
    fn score(self) -> i8 {
        match self {
            Self::Love => 1,
            Self::Hate => -1,
            Self::Neutral => 0,
        }
    }
}

/// The result of validating a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    pub valid: bool,
    /// The account the token belongs to, when valid.
    pub user_name: Option<String>,
}

/// A MusicBrainz match for an artist and title, from the metadata lookup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordingMatch {
    pub recording_mbid: String,
    pub recording_name: Option<String>,
    pub release_mbid: Option<String>,
    pub release_name: Option<String>,
    pub artist_mbids: Vec<String>,
    pub artist_credit_name: Option<String>,
}

/// A recording recommended to a user by collaborative filtering.
#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    pub recording_mbid: String,
    pub score: f64,
}

/// An artist similar to another one.
#[derive(Clone, Debug, PartialEq)]
pub struct SimilarArtist {
    pub mbid: String,
    pub name: String,
    pub score: f64,
}

/// A recording similar to another one.
#[derive(Clone, Debug, PartialEq)]
pub struct SimilarRecording {
    pub mbid: String,
    pub title: String,
    pub artist: String,
    pub score: f64,
}

/// A ListenBrainz API client.
#[derive(Clone)]
pub struct ListenBrainz {
    http: Http,
    token: String,
    api_url: String,
    labs_url: String,
}

impl fmt::Debug for ListenBrainz {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListenBrainz")
            .field("api_url", &self.api_url)
            .field("labs_url", &self.labs_url)
            .field("token", &"…")
            .finish()
    }
}

/// Builds the JSON body of a `submit-listens` request.
#[must_use]
pub fn listen_payload(kind: ListenType, scrobbles: &[Scrobble]) -> Value {
    let payload: Vec<Value> = scrobbles
        .iter()
        .map(|scrobble| {
            let mut listen = Map::new();
            if kind != ListenType::PlayingNow {
                listen.insert("listened_at".into(), json!(scrobble.timestamp));
            }
            listen.insert("track_metadata".into(), track_metadata(&scrobble.track));
            Value::Object(listen)
        })
        .collect();
    json!({ "listen_type": kind.as_str(), "payload": payload })
}

fn track_metadata(track: &TrackMeta) -> Value {
    let mut info = Map::new();
    info.insert("media_player".into(), json!("Overture"));
    info.insert("submission_client".into(), json!("Overture"));
    info.insert(
        "submission_client_version".into(),
        json!(env!("CARGO_PKG_VERSION")),
    );
    if let Some(duration) = track.duration {
        info.insert(
            "duration_ms".into(),
            json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)),
        );
    }
    if let Some(number) = track.track_number {
        info.insert("tracknumber".into(), json!(number));
    }
    if let Some(mbid) = &track.recording_mbid {
        info.insert("recording_mbid".into(), json!(mbid));
    }
    if let Some(mbid) = &track.release_mbid {
        info.insert("release_mbid".into(), json!(mbid));
    }
    if !track.artist_mbids.is_empty() {
        info.insert("artist_mbids".into(), json!(track.artist_mbids));
    }
    if let Some(album_artist) = &track.album_artist {
        info.insert("release_artist_name".into(), json!(album_artist));
    }
    let mut metadata = Map::new();
    metadata.insert("artist_name".into(), json!(track.artist));
    metadata.insert("track_name".into(), json!(track.title));
    if let Some(album) = &track.album {
        metadata.insert("release_name".into(), json!(album));
    }
    metadata.insert("additional_info".into(), Value::Object(info));
    Value::Object(metadata)
}

impl ListenBrainz {
    /// Creates a client for the public ListenBrainz servers authenticating with `token`.
    #[must_use]
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            http: Http::new(),
            token: token.into(),
            api_url: API_URL.to_owned(),
            labs_url: LABS_URL.to_owned(),
        }
    }

    /// Points the client at another ListenBrainz-compatible server and Labs server.
    #[must_use]
    pub fn with_endpoints(
        mut self,
        api_url: impl Into<String>,
        labs_url: impl Into<String>,
    ) -> Self {
        self.api_url = api_url.into();
        self.labs_url = labs_url.into();
        self
    }

    /// Uses `http` for requests, sharing its connection pool.
    #[must_use]
    pub fn with_http(mut self, http: Http) -> Self {
        self.http = http;
        self
    }

    /// Returns the API server this client talks to.
    #[must_use]
    pub fn api_url(&self) -> &str {
        &self.api_url
    }

    fn auth(&self) -> String {
        format!("Token {}", self.token)
    }

    /// Checks the token and returns the account it belongs to.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached. An invalid token is not an error; it is
    /// reported through [`TokenInfo::valid`].
    pub fn validate_token(&self) -> Result<TokenInfo, Error> {
        let url = join(&self.api_url, "1/validate-token");
        let auth = self.auth();
        let answer = match self.http.get_json(&url, &[], &[("Authorization", &auth)]) {
            Ok(answer) => answer,
            Err(error) if error.is_auth() || error.http_status() == Some(400) => {
                return Ok(TokenInfo {
                    valid: false,
                    user_name: None,
                });
            }
            Err(error) => return Err(error),
        };
        Ok(TokenInfo {
            valid: answer
                .get("valid")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            user_name: text(answer.get("user_name")),
        })
    }

    /// Submits listens of the given type.
    ///
    /// # Errors
    ///
    /// Fails when `scrobbles` is empty, when single and playing-now submissions hold more
    /// than one entry or imports more than [`MAX_BATCH`], or when the server rejects them.
    pub fn submit(&self, kind: ListenType, scrobbles: &[Scrobble]) -> Result<(), Error> {
        let max = if kind == ListenType::Import {
            MAX_BATCH
        } else {
            1
        };
        if scrobbles.is_empty() || scrobbles.len() > max {
            return Err(Error::invalid(format!(
                "a {} submission holds 1 to {max} listens, not {}",
                kind.as_str(),
                scrobbles.len()
            )));
        }
        let url = join(&self.api_url, "1/submit-listens");
        let auth = self.auth();
        self.http.post_json(
            &url,
            &listen_payload(kind, scrobbles),
            &[("Authorization", &auth)],
        )?;
        Ok(())
    }

    /// Announces the track playing right now.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or rejects the token.
    pub fn playing_now(&self, track: &TrackMeta) -> Result<(), Error> {
        let scrobble = Scrobble {
            track: track.clone(),
            timestamp: 0,
        };
        self.submit(ListenType::PlayingNow, &[scrobble])
    }

    /// Looks up the MusicBrainz recording matching an artist and a title.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached; no match is `Ok(None)`.
    pub fn lookup_recording(
        &self,
        artist: &str,
        title: &str,
    ) -> Result<Option<RecordingMatch>, Error> {
        let url = join(&self.api_url, "1/metadata/lookup/");
        let answer = match self.http.get_json(
            &url,
            &[("artist_name", artist), ("recording_name", title)],
            &[],
        ) {
            Ok(answer) => answer,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(recording_mbid) = text(answer.get("recording_mbid")) else {
            return Ok(None);
        };
        Ok(Some(RecordingMatch {
            recording_mbid,
            recording_name: text(answer.get("recording_name")),
            release_mbid: text(answer.get("release_mbid")),
            release_name: text(answer.get("release_name")),
            artist_mbids: list(answer.get("artist_mbids"))
                .into_iter()
                .filter_map(|mbid| text(Some(mbid)))
                .collect(),
            artist_credit_name: text(answer.get("artist_credit_name")),
        }))
    }

    /// Records feedback for a recording.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or rejects the token or the id.
    pub fn feedback(&self, recording_mbid: &str, feedback: Feedback) -> Result<(), Error> {
        let url = join(&self.api_url, "1/feedback/recording-feedback");
        let auth = self.auth();
        let body = json!({ "recording_mbid": recording_mbid, "score": feedback.score() });
        self.http
            .post_json(&url, &body, &[("Authorization", &auth)])?;
        Ok(())
    }

    /// Loves a track, or removes the love, resolving its recording id when the tags lack it.
    ///
    /// Returns false when no MusicBrainz recording matches the track, since ListenBrainz
    /// feedback needs one.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached or rejects the token.
    pub fn love(&self, track: &TrackMeta, loved: bool) -> Result<bool, Error> {
        let mbid = match &track.recording_mbid {
            Some(mbid) => mbid.clone(),
            None => match self.lookup_recording(&track.artist, &track.title)? {
                Some(found) => found.recording_mbid,
                None => return Ok(false),
            },
        };
        let feedback = if loved {
            Feedback::Love
        } else {
            Feedback::Neutral
        };
        self.feedback(&mbid, feedback)?;
        Ok(true)
    }

    /// Fetches up to `count` recordings recommended to `user`.
    ///
    /// # Errors
    ///
    /// Fails when the server cannot be reached; a user without recommendations gets an empty
    /// list.
    pub fn recommendations(&self, user: &str, count: u32) -> Result<Vec<Recommendation>, Error> {
        let url = join(
            &self.api_url,
            &format!(
                "1/cf/recommendation/user/{}/recording",
                crate::http::encode(user)
            ),
        );
        let count = count.to_string();
        let answer = match self.http.get_json(&url, &[("count", &count)], &[]) {
            Ok(answer) => answer,
            Err(error) if error.is_not_found() => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(list(answer.get("payload").and_then(|p| p.get("mbids")))
            .into_iter()
            .filter_map(|item| {
                Some(Recommendation {
                    recording_mbid: text(item.get("recording_mbid"))?,
                    score: float(item.get("score")).unwrap_or(0.0),
                })
            })
            .collect())
    }

    /// Lists artists similar to the artist `artist_mbid`, most similar first.
    ///
    /// `algorithm` defaults to [`ARTIST_ALGORITHM`].
    ///
    /// # Errors
    ///
    /// Fails when the Labs server cannot be reached or rejects the algorithm.
    pub fn similar_artists(
        &self,
        artist_mbid: &str,
        algorithm: Option<&str>,
    ) -> Result<Vec<SimilarArtist>, Error> {
        let url = join(&self.labs_url, "similar-artists/json");
        let algorithm = algorithm.unwrap_or(ARTIST_ALGORITHM);
        let answer = self.http.get_json(
            &url,
            &[("artist_mbids", artist_mbid), ("algorithm", algorithm)],
            &[],
        )?;
        let mut artists: Vec<SimilarArtist> = labs_rows(&answer)
            .into_iter()
            .filter_map(|row| {
                Some(SimilarArtist {
                    mbid: text(row.get("artist_mbid"))?,
                    name: text(row.get("name"))?,
                    score: float(row.get("score")).unwrap_or(0.0),
                })
            })
            .filter(|artist| artist.mbid != artist_mbid)
            .collect();
        artists.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(artists)
    }

    /// Lists recordings similar to the recording `recording_mbid`, most similar first.
    ///
    /// `algorithm` defaults to [`RECORDING_ALGORITHM`].
    ///
    /// # Errors
    ///
    /// Fails when the Labs server cannot be reached or rejects the algorithm.
    pub fn similar_recordings(
        &self,
        recording_mbid: &str,
        algorithm: Option<&str>,
    ) -> Result<Vec<SimilarRecording>, Error> {
        let url = join(&self.labs_url, "similar-recordings/json");
        let algorithm = algorithm.unwrap_or(RECORDING_ALGORITHM);
        let answer = self.http.get_json(
            &url,
            &[
                ("recording_mbids", recording_mbid),
                ("algorithm", algorithm),
            ],
            &[],
        )?;
        let mut recordings: Vec<SimilarRecording> = labs_rows(&answer)
            .into_iter()
            .filter_map(|row| {
                Some(SimilarRecording {
                    mbid: text(row.get("recording_mbid"))?,
                    title: text(row.get("recording_name"))?,
                    artist: text(row.get("artist_credit_name"))?,
                    score: float(row.get("score")).unwrap_or(0.0),
                })
            })
            .filter(|recording| recording.mbid != recording_mbid)
            .collect();
        recordings.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(recordings)
    }
}

/// Flattens a Labs answer: either a plain list of rows, or the older list of sections where
/// the rows sit under a `data` key.
fn labs_rows(answer: &Value) -> Vec<&Value> {
    let mut rows = Vec::new();
    for item in list(Some(answer)) {
        match item.get("data") {
            Some(Value::Array(data)) => rows.extend(data.iter()),
            _ => rows.push(item),
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::test_support::{MockServer, Reply};

    fn scrobble() -> Scrobble {
        Scrobble {
            track: TrackMeta {
                artist: "Portishead".into(),
                title: "Roads".into(),
                album: Some("Dummy".into()),
                duration: Some(Duration::from_millis(305_000)),
                recording_mbid: Some("rec-1".into()),
                ..TrackMeta::default()
            },
            timestamp: 1_700_000_000,
        }
    }

    fn client(server: &MockServer) -> ListenBrainz {
        ListenBrainz::new("tok").with_endpoints(server.base(), server.url("/labs"))
    }

    #[test]
    fn payload_encoding() {
        let single = listen_payload(ListenType::Single, &[scrobble()]);
        assert_eq!(single["listen_type"], "single");
        let listen = &single["payload"][0];
        assert_eq!(listen["listened_at"], 1_700_000_000);
        assert_eq!(listen["track_metadata"]["artist_name"], "Portishead");
        assert_eq!(listen["track_metadata"]["release_name"], "Dummy");
        let info = &listen["track_metadata"]["additional_info"];
        assert_eq!(info["duration_ms"], 305_000);
        assert_eq!(info["recording_mbid"], "rec-1");
        assert_eq!(info["media_player"], "Overture");
        assert!(info.get("tracknumber").is_none());

        let now = listen_payload(ListenType::PlayingNow, &[scrobble()]);
        assert_eq!(now["listen_type"], "playing_now");
        assert!(now["payload"][0].get("listened_at").is_none());
    }

    #[test]
    fn submit_sends_token_and_checks_sizes() {
        let server = MockServer::start(vec![Reply::json(200, r#"{"status":"ok"}"#)]);
        let lb = client(&server);
        lb.submit(ListenType::Import, &[scrobble(), scrobble()])
            .unwrap();
        assert!(
            lb.submit(ListenType::Single, &[scrobble(), scrobble()])
                .is_err()
        );
        assert!(lb.submit(ListenType::Import, &[]).is_err());
        let request = &server.requests()[0];
        assert_eq!(request.url, "/1/submit-listens");
        assert_eq!(
            request.header("authorization").as_deref(),
            Some("Token tok")
        );
        let body: Value = serde_json::from_str(&request.body).unwrap();
        assert_eq!(body["payload"].as_array().unwrap().len(), 2);
        assert!(!format!("{lb:?}").contains("tok\""));
    }

    #[test]
    fn validate_token() {
        let server = MockServer::start(vec![
            Reply::json(
                200,
                r#"{"code":200,"message":"Token valid.","valid":true,"user_name":"bob"}"#,
            ),
            Reply::json(
                401,
                r#"{"code":401,"error":"Invalid authorization token."}"#,
            ),
        ]);
        let lb = client(&server);
        assert_eq!(
            lb.validate_token().unwrap(),
            TokenInfo {
                valid: true,
                user_name: Some("bob".into())
            }
        );
        assert!(!lb.validate_token().unwrap().valid);
    }

    #[test]
    fn love_looks_up_missing_mbid() {
        let server = MockServer::start(vec![
            Reply::json(
                200,
                r#"{"recording_mbid":"rec-9","recording_name":"Roads","artist_mbids":["a1"]}"#,
            ),
            Reply::json(200, r#"{"status":"ok"}"#),
            Reply::json(200, r#"{}"#),
        ]);
        let lb = client(&server);
        let mut track = scrobble().track;
        track.recording_mbid = None;
        assert!(lb.love(&track, true).unwrap());
        let requests = server.requests();
        assert!(requests[0].url.starts_with("/1/metadata/lookup/?"));
        let body: Value = serde_json::from_str(&requests[1].body).unwrap();
        assert_eq!(body, json!({"recording_mbid": "rec-9", "score": 1}));
        // No match: nothing to love.
        assert!(!lb.love(&track, true).unwrap());
    }

    #[test]
    fn recommendations_and_similarity() {
        let server = MockServer::routes(vec![
            (
                "/1/cf/",
                Reply::json(
                    200,
                    r#"{"payload":{"mbids":[{"recording_mbid":"r1","score":0.5}]}}"#,
                ),
            ),
            (
                "/labs/similar-artists",
                Reply::json(
                    200,
                    r#"[{"artist_mbid":"a2","name":"Massive Attack","score":90},{"artist_mbid":"a3","name":"Tricky","score":120}]"#,
                ),
            ),
            (
                "/labs/similar-recordings",
                Reply::json(
                    200,
                    r#"[{"data":[{"recording_mbid":"r2","recording_name":"Teardrop","artist_credit_name":"Massive Attack","score":10}]}]"#,
                ),
            ),
        ]);
        let lb = client(&server);
        let recs = lb.recommendations("bob", 10).unwrap();
        assert_eq!(
            recs,
            vec![Recommendation {
                recording_mbid: "r1".into(),
                score: 0.5
            }]
        );
        let artists = lb.similar_artists("a1", None).unwrap();
        assert_eq!(artists[0].name, "Tricky");
        let recordings = lb.similar_recordings("r1", None).unwrap();
        assert_eq!(recordings[0].title, "Teardrop");
        assert!(server.requests()[1].url.contains("algorithm=session_based"));
    }
}
