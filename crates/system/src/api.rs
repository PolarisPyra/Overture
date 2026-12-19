//! A local HTTP control API on `127.0.0.1`, for scripts, launchers and stream decks.
//!
//! [`ApiServer::start`] listens on loopback only. Every request must carry the
//! access token, as `Authorization: Bearer <token>` or `X-Overture-Token:
//! <token>`; [`ensure_token`] creates one in the keyring on first use.
//!
//! | Method | Path | Body | Effect |
//! |---|---|---|---|
//! | GET | `/status` | | [`ApiStatus`] as JSON |
//! | POST | `/play`, `/pause`, `/toggle`, `/next`, `/previous` | | transport |
//! | POST | `/seek` | `{"ms": 61000}` | jump to a position |
//! | POST | `/volume` | `{"volume": 0.5}` | volume from 0 to 1 |
//! | POST | `/shuffle` | `{"enabled": true}` or empty | set or toggle shuffle |
//! | POST | `/repeat` | `{"mode": "off" \| "all" \| "one"}` or empty | set or cycle repeat |
//! | GET | `/queue` | | the queue as JSON |
//! | POST | `/queue` | `{"ids": [1, 2], "next": false}` | add tracks |
//! | POST | `/play-track` | `{"id": 42}` | play a track now |
//! | POST | `/sleep` | `{"minutes": 30}` | sleep timer; 0 cancels |
//! | POST | `/rate` | `{"id": 42, "rating": 8}` | rating from 0 to 10 (half stars) |
//!
//! Commands answer `202 Accepted` once forwarded to the app as an
//! [`ApiCommand`]; the app applies them on its own thread and publishes the
//! result through the shared [`ApiStatus`].

// Rust guideline compliant 2026-10-09

use std::{
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, RwLock},
    thread::JoinHandle,
    time::{Duration, Instant},
};

use overture_playback::Repeat;
use serde::{Deserialize, Serialize};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::{
    secrets::{Secret, SecretError, SecretRef, Secrets},
    settings::ApiSettings,
};

/// Largest request body accepted, 64 KiB; enough for thousands of queued ids.
const MAX_BODY: u64 = 64 * 1024;

/// Highest rating accepted, in half stars.
pub const MAX_RATING: u8 = 10;

/// A request from an API client, forwarded to the app.
#[derive(Debug, Clone, PartialEq)]
pub enum ApiCommand {
    /// Start playing.
    Play,
    /// Pause.
    Pause,
    /// Play or pause.
    Toggle,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
    /// Jump to a position in the current track.
    Seek(Duration),
    /// Set the volume from 0 to 1.
    SetVolume(f32),
    /// Set shuffle, or toggle it with `None`.
    Shuffle(Option<bool>),
    /// Set the repeat mode, or cycle it with `None`.
    Repeat(Option<Repeat>),
    /// Add tracks to the queue, after the current one when `next` is set.
    Enqueue {
        /// Library ids of the tracks, in order.
        ids: Vec<i64>,
        /// Whether to insert after the current track instead of at the end.
        next: bool,
    },
    /// Play a track now.
    PlayTrack(i64),
    /// Start a sleep timer, or cancel it with zero minutes.
    Sleep {
        /// Minutes until playback stops.
        minutes: u32,
    },
    /// Rate a track.
    Rate {
        /// Library id of the track.
        id: i64,
        /// Rating from 0 to [`MAX_RATING`] half stars; 0 clears it.
        rating: u8,
    },
}

/// A track as the API reports it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiTrack {
    /// Library id.
    pub id: i64,
    /// Title.
    pub title: String,
    /// Artist.
    pub artist: String,
    /// Album.
    pub album: String,
    /// Length in milliseconds.
    pub duration_ms: u64,
    /// Rating from 0 to 10 half stars, if rated.
    pub rating: Option<u8>,
}

/// The player state the API reports; the app keeps it current.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiStatus {
    /// Whether audio is playing.
    pub playing: bool,
    /// The current track.
    pub track: Option<ApiTrack>,
    /// Position in the current track, in milliseconds.
    pub position_ms: u64,
    /// Volume from 0 to 1.
    pub volume: f32,
    /// Whether shuffle is on.
    pub shuffle: bool,
    /// Repeat mode: `"off"`, `"all"` or `"one"`.
    #[serde(with = "repeat_name")]
    pub repeat: Repeat,
    /// The queue, in play order.
    pub queue: Vec<ApiTrack>,
    /// Index of the current track in [`ApiStatus::queue`].
    pub queue_index: Option<usize>,
    /// Seconds until the sleep timer stops playback.
    ///
    /// Worked out from [`ApiStatus::sleep_deadline`] by [`ApiStatus::at`].
    pub sleep_remaining_secs: Option<u64>,
    /// When [`ApiStatus::position_ms`] was taken, while audio plays.
    ///
    /// [`ApiStatus::at`] moves the position on by the time since, so the app
    /// need not wake to keep it current.
    #[serde(skip)]
    pub position_taken: Option<Instant>,
    /// When the sleep timer stops playback, while one runs.
    #[serde(skip)]
    pub sleep_deadline: Option<Instant>,
}

impl ApiStatus {
    /// The status as it stands at `now`, with the position and the sleep timer moved on.
    #[must_use]
    pub fn at(&self, now: Instant) -> Self {
        let mut status = self.clone();
        if let Some(taken) = self.position_taken {
            let elapsed = now.saturating_duration_since(taken).as_millis();
            let moved = self
                .position_ms
                .saturating_add(u64::try_from(elapsed).unwrap_or(u64::MAX));
            status.position_ms = match &self.track {
                Some(track) if track.duration_ms > 0 => moved.min(track.duration_ms),
                _ => moved,
            };
        }
        if let Some(deadline) = self.sleep_deadline {
            status.sleep_remaining_secs = Some(deadline.saturating_duration_since(now).as_secs());
        }
        status
    }
}

impl Default for ApiStatus {
    fn default() -> Self {
        Self {
            playing: false,
            track: None,
            position_ms: 0,
            volume: 1.0,
            shuffle: false,
            repeat: Repeat::Off,
            queue: Vec::new(),
            queue_index: None,
            sleep_remaining_secs: None,
            position_taken: None,
            sleep_deadline: None,
        }
    }
}

/// Serializes [`Repeat`] as `"off"`, `"all"` or `"one"`.
mod repeat_name {
    use overture_playback::Repeat;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(super) fn name(repeat: Repeat) -> &'static str {
        match repeat {
            Repeat::Off => "off",
            Repeat::All => "all",
            Repeat::One => "one",
        }
    }

    pub(super) fn parse(name: &str) -> Option<Repeat> {
        match name.to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Repeat::Off),
            "all" | "queue" | "playlist" => Some(Repeat::All),
            "one" | "track" => Some(Repeat::One),
            _ => None,
        }
    }

    pub(super) fn serialize<S: Serializer>(
        repeat: &Repeat,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(name(*repeat))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Repeat, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse(&text).ok_or_else(|| D::Error::custom(format!("unknown repeat mode `{text}`")))
    }
}

/// Returns the API token named by `settings`, creating and storing one if needed.
///
/// # Errors
///
/// Returns an error when the secret store cannot be read or written.
pub fn ensure_token(secrets: &Secrets, settings: &ApiSettings) -> Result<Secret, SecretError> {
    let name = settings
        .token
        .clone()
        .unwrap_or_else(|| SecretRef::new("api/token"));
    if let Some(token) = secrets.get(&name)?
        && !token.expose().is_empty()
    {
        return Ok(token);
    }
    // 32 random bytes as hex: 256 bits, far beyond guessing over loopback.
    let token = crate::random::token(32);
    secrets.set(&name, &token)?;
    Ok(Secret::new(token))
}

/// The running control API; dropping it stops the server.
pub struct ApiServer {
    server: Arc<Server>,
    address: SocketAddr,
    worker: Option<JoinHandle<()>>,
}

/// What the request thread needs.
struct Handler {
    token: Secret,
    status: Arc<RwLock<ApiStatus>>,
    commands: async_channel::Sender<ApiCommand>,
    wake: Box<dyn Fn() + Send>,
}

impl ApiServer {
    /// Starts the API on `127.0.0.1:port`; port 0 picks a free one.
    ///
    /// Commands go to `commands`, after which `wake` is called; status is
    /// read from `status`, which the app keeps current.
    ///
    /// # Errors
    ///
    /// Returns an error when `token` is empty or the port cannot be bound.
    pub fn start(
        port: u16,
        token: Secret,
        status: Arc<RwLock<ApiStatus>>,
        commands: async_channel::Sender<ApiCommand>,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Self> {
        if token.expose().is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the API token is empty",
            ));
        }
        let server = Server::http((Ipv4Addr::LOCALHOST, port)).map_err(io::Error::other)?;
        let address = server
            .server_addr()
            .to_ip()
            .ok_or_else(|| io::Error::other("the API server has no IP address"))?;
        let server = Arc::new(server);
        let handler = Handler {
            token,
            status,
            commands,
            wake: Box::new(wake),
        };
        let worker = std::thread::Builder::new()
            .name("overture-api".into())
            .spawn({
                let server = Arc::clone(&server);
                move || {
                    // `recv` fails once `unblock` is called on drop.
                    while let Ok(request) = server.recv() {
                        handler.handle(request);
                    }
                }
            })?;
        Ok(Self {
            server,
            address,
            worker: Some(worker),
        })
    }

    /// The address the server listens on.
    #[must_use]
    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl std::fmt::Debug for ApiServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiServer")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The result of routing a request.
#[derive(Debug, PartialEq)]
enum Reply {
    Json(u16, String),
    Command(ApiCommand),
    Error(u16, &'static str),
}

#[derive(Deserialize)]
struct SeekBody {
    ms: u64,
}

#[derive(Deserialize)]
struct VolumeBody {
    volume: f32,
}

#[derive(Deserialize)]
struct ShuffleBody {
    enabled: bool,
}

#[derive(Deserialize)]
struct RepeatBody {
    mode: String,
}

#[derive(Deserialize)]
struct QueueBody {
    ids: Vec<i64>,
    #[serde(default)]
    next: bool,
}

#[derive(Deserialize)]
struct TrackBody {
    id: i64,
}

#[derive(Deserialize)]
struct SleepBody {
    minutes: u32,
}

#[derive(Deserialize)]
struct RateBody {
    id: i64,
    rating: u8,
}

#[derive(Serialize)]
struct QueueReply<'a> {
    queue: &'a [ApiTrack],
    queue_index: Option<usize>,
}

impl Handler {
    fn handle(&self, mut request: Request) {
        let reply = if self.authorized(&request) {
            let mut body = Vec::new();
            let read = request
                .as_reader()
                .take(MAX_BODY + 1)
                .read_to_end(&mut body);
            if read.is_err() {
                Reply::Error(400, "unreadable body")
            } else if body.len() as u64 > MAX_BODY {
                Reply::Error(413, "body too large")
            } else {
                let path = request.url().split('?').next().unwrap_or("").to_owned();
                let now = Instant::now();
                let status = self.status.read().map_or_else(
                    |poisoned| poisoned.into_inner().at(now),
                    |status| status.at(now),
                );
                route(request.method(), &path, &body, &status)
            }
        } else {
            Reply::Error(401, "missing or wrong token")
        };
        let (code, text) = match reply {
            Reply::Json(code, text) => (code, text),
            Reply::Error(code, message) => (code, error_json(message)),
            Reply::Command(command) => {
                if self.commands.try_send(command).is_ok() {
                    (self.wake)();
                    (202, r#"{"ok":true}"#.to_owned())
                } else {
                    (503, error_json("Overture is shutting down"))
                }
            }
        };
        let mut response = Response::from_string(text).with_status_code(code);
        if let Ok(header) = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]) {
            response.add_header(header);
        }
        if code == 401
            && let Ok(header) = Header::from_bytes(&b"WWW-Authenticate"[..], &b"Bearer"[..])
        {
            response.add_header(header);
        }
        let _ = request.respond(response);
    }

    fn authorized(&self, request: &Request) -> bool {
        request.headers().iter().any(|header| {
            let value = header.value.as_str().trim();
            let offered = if header.field.equiv("Authorization") {
                value.strip_prefix("Bearer ").map(str::trim)
            } else if header.field.equiv("X-Overture-Token") {
                Some(value)
            } else {
                None
            };
            offered.is_some_and(|offered| {
                crate::random::constant_time_eq(offered.as_bytes(), self.token.expose().as_bytes())
            })
        })
    }
}

fn error_json(message: &str) -> String {
    serde_json::json!({ "error": message }).to_string()
}

/// Parses an optional JSON body: `None` when empty, an error reply when invalid.
fn optional<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<Option<T>, Reply> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(body)
        .map(Some)
        .map_err(|_| Reply::Error(400, "invalid JSON body"))
}

/// Parses a required JSON body.
fn required<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Reply> {
    optional(body)?.ok_or(Reply::Error(400, "a JSON body is required"))
}

/// Answers one authorized request.
fn route(method: &Method, path: &str, body: &[u8], status: &ApiStatus) -> Reply {
    let path = path.trim_end_matches('/');
    let get = *method == Method::Get;
    let post = *method == Method::Post;
    let result = match (path, get, post) {
        ("/status", true, _) => serde_json::to_string(status)
            .map(|json| Reply::Json(200, json))
            .map_err(|_| Reply::Error(500, "status unavailable")),
        ("/queue", true, _) => serde_json::to_string(&QueueReply {
            queue: &status.queue,
            queue_index: status.queue_index,
        })
        .map(|json| Reply::Json(200, json))
        .map_err(|_| Reply::Error(500, "queue unavailable")),
        ("/play", _, true) => Ok(Reply::Command(ApiCommand::Play)),
        ("/pause", _, true) => Ok(Reply::Command(ApiCommand::Pause)),
        ("/toggle", _, true) => Ok(Reply::Command(ApiCommand::Toggle)),
        ("/next", _, true) => Ok(Reply::Command(ApiCommand::Next)),
        ("/previous", _, true) => Ok(Reply::Command(ApiCommand::Previous)),
        ("/seek", _, true) => required::<SeekBody>(body)
            .map(|seek| Reply::Command(ApiCommand::Seek(Duration::from_millis(seek.ms)))),
        ("/volume", _, true) => required::<VolumeBody>(body).and_then(|volume| {
            if volume.volume.is_finite() && (0.0..=1.0).contains(&volume.volume) {
                Ok(Reply::Command(ApiCommand::SetVolume(volume.volume)))
            } else {
                Err(Reply::Error(400, "volume must be between 0 and 1"))
            }
        }),
        ("/shuffle", _, true) => optional::<ShuffleBody>(body)
            .map(|shuffle| Reply::Command(ApiCommand::Shuffle(shuffle.map(|s| s.enabled)))),
        ("/repeat", _, true) => optional::<RepeatBody>(body).and_then(|repeat| match repeat {
            None => Ok(Reply::Command(ApiCommand::Repeat(None))),
            Some(body) => repeat_name::parse(&body.mode)
                .map(|mode| Reply::Command(ApiCommand::Repeat(Some(mode))))
                .ok_or(Reply::Error(400, "mode must be off, all or one")),
        }),
        ("/queue", _, true) => required::<QueueBody>(body).and_then(|queue| {
            if queue.ids.is_empty() {
                Err(Reply::Error(400, "ids must not be empty"))
            } else {
                Ok(Reply::Command(ApiCommand::Enqueue {
                    ids: queue.ids,
                    next: queue.next,
                }))
            }
        }),
        ("/play-track", _, true) => {
            required::<TrackBody>(body).map(|track| Reply::Command(ApiCommand::PlayTrack(track.id)))
        }
        ("/sleep", _, true) => required::<SleepBody>(body).map(|sleep| {
            Reply::Command(ApiCommand::Sleep {
                minutes: sleep.minutes,
            })
        }),
        ("/rate", _, true) => required::<RateBody>(body).and_then(|rate| {
            if rate.rating <= MAX_RATING {
                Ok(Reply::Command(ApiCommand::Rate {
                    id: rate.id,
                    rating: rate.rating,
                }))
            } else {
                Err(Reply::Error(400, "rating must be between 0 and 10"))
            }
        }),
        (
            "/status" | "/queue" | "/play" | "/pause" | "/toggle" | "/next" | "/previous" | "/seek"
            | "/volume" | "/shuffle" | "/repeat" | "/play-track" | "/sleep" | "/rate",
            _,
            _,
        ) => Err(Reply::Error(405, "method not allowed")),
        _ => Err(Reply::Error(404, "no such endpoint")),
    };
    result.unwrap_or_else(|reply| reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "test-token-123";

    struct Fixture {
        server: ApiServer,
        commands: async_channel::Receiver<ApiCommand>,
        status: Arc<RwLock<ApiStatus>>,
        agent: ureq::Agent,
    }

    impl Fixture {
        fn new() -> Self {
            let (sender, commands) = async_channel::unbounded();
            let status = Arc::new(RwLock::new(ApiStatus::default()));
            let server =
                ApiServer::start(0, Secret::new(TOKEN), Arc::clone(&status), sender, || {})
                    .unwrap();
            let agent = ureq::Agent::config_builder()
                .http_status_as_error(false)
                .proxy(None)
                .build()
                .into();
            Self {
                server,
                commands,
                status,
                agent,
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{path}", self.server.address())
        }

        fn post(&self, path: &str, body: &str) -> (u16, String) {
            let mut response = self
                .agent
                .post(&self.url(path))
                .header("Authorization", &format!("Bearer {TOKEN}"))
                .content_type("application/json")
                .send(body)
                .unwrap();
            let code = response.status().as_u16();
            (code, response.body_mut().read_to_string().unwrap())
        }

        fn get(&self, path: &str, token: Option<&str>) -> (u16, String) {
            let mut request = self.agent.get(&self.url(path));
            if let Some(token) = token {
                request = request.header("X-Overture-Token", token);
            }
            let mut response = request.call().unwrap();
            let code = response.status().as_u16();
            (code, response.body_mut().read_to_string().unwrap())
        }
    }

    #[test]
    fn rejects_missing_or_wrong_tokens() {
        let fixture = Fixture::new();
        assert_eq!(fixture.get("/status", None).0, 401);
        assert_eq!(fixture.get("/status", Some("nope")).0, 401);
        assert_eq!(fixture.get("/status", Some(TOKEN)).0, 200);
        assert!(fixture.commands.try_recv().is_err());
    }

    #[test]
    fn the_position_and_sleep_timer_move_on_while_read() {
        let taken = Instant::now();
        let mut status = ApiStatus {
            playing: true,
            track: Some(ApiTrack {
                duration_ms: 10_000,
                ..ApiTrack::default()
            }),
            position_ms: 1_000,
            position_taken: Some(taken),
            sleep_deadline: Some(taken + Duration::from_secs(60)),
            ..ApiStatus::default()
        };
        let later = status.at(taken + Duration::from_millis(2_500));
        assert_eq!(later.position_ms, 3_500);
        assert_eq!(later.sleep_remaining_secs, Some(57));
        assert_eq!(status.at(taken + Duration::from_secs(30)).position_ms, 10_000);
        status.position_taken = None;
        assert_eq!(status.at(taken + Duration::from_secs(5)).position_ms, 1_000);
    }

    #[test]
    fn status_and_queue_reflect_shared_state() {
        let fixture = Fixture::new();
        {
            let mut status = fixture.status.write().unwrap();
            status.playing = true;
            status.repeat = Repeat::One;
            status.queue = vec![ApiTrack {
                id: 5,
                title: "Song".to_owned(),
                ..ApiTrack::default()
            }];
            status.queue_index = Some(0);
        }
        let (code, body) = fixture.get("/status", Some(TOKEN));
        assert_eq!(code, 200);
        let json: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(json["playing"], true);
        assert_eq!(json["repeat"], "one");
        let (_, queue) = fixture.get("/queue", Some(TOKEN));
        let json: serde_json::Value = serde_json::from_str(&queue).unwrap();
        assert_eq!(json["queue"][0]["id"], 5);
        assert_eq!(json["queue_index"], 0);
    }

    #[test]
    fn commands_are_forwarded() {
        let fixture = Fixture::new();
        let cases: [(&str, &str, ApiCommand); 12] = [
            ("/play", "", ApiCommand::Play),
            ("/pause", "", ApiCommand::Pause),
            ("/toggle", "", ApiCommand::Toggle),
            ("/next", "", ApiCommand::Next),
            ("/previous", "", ApiCommand::Previous),
            (
                "/seek",
                r#"{"ms":1500}"#,
                ApiCommand::Seek(Duration::from_millis(1500)),
            ),
            ("/volume", r#"{"volume":0.5}"#, ApiCommand::SetVolume(0.5)),
            ("/shuffle", "", ApiCommand::Shuffle(None)),
            (
                "/repeat",
                r#"{"mode":"all"}"#,
                ApiCommand::Repeat(Some(Repeat::All)),
            ),
            (
                "/queue",
                r#"{"ids":[1,2],"next":true}"#,
                ApiCommand::Enqueue {
                    ids: vec![1, 2],
                    next: true,
                },
            ),
            ("/play-track", r#"{"id":9}"#, ApiCommand::PlayTrack(9)),
            (
                "/rate",
                r#"{"id":9,"rating":7}"#,
                ApiCommand::Rate { id: 9, rating: 7 },
            ),
        ];
        for (path, body, expected) in cases {
            assert_eq!(fixture.post(path, body).0, 202, "{path}");
            assert_eq!(fixture.commands.try_recv().unwrap(), expected, "{path}");
        }
        assert_eq!(fixture.post("/sleep", r#"{"minutes":0}"#).0, 202);
        assert_eq!(
            fixture.commands.try_recv().unwrap(),
            ApiCommand::Sleep { minutes: 0 }
        );
    }

    #[test]
    fn bad_requests_are_rejected() {
        let fixture = Fixture::new();
        assert_eq!(fixture.post("/volume", r#"{"volume":2}"#).0, 400);
        assert_eq!(fixture.post("/seek", "").0, 400);
        assert_eq!(fixture.post("/seek", "{oops").0, 400);
        assert_eq!(fixture.post("/repeat", r#"{"mode":"sometimes"}"#).0, 400);
        assert_eq!(fixture.post("/rate", r#"{"id":1,"rating":11}"#).0, 400);
        assert_eq!(fixture.post("/queue", r#"{"ids":[]}"#).0, 400);
        assert_eq!(fixture.post("/status", "").0, 405);
        assert_eq!(fixture.get("/play", Some(TOKEN)).0, 405);
        assert_eq!(fixture.get("/nowhere", Some(TOKEN)).0, 404);
        assert!(fixture.commands.try_recv().is_err());
    }

    #[test]
    fn tokens_are_created_once() {
        let file = std::env::temp_dir().join(format!(
            "overture-api-secrets-{}.json",
            crate::random::token(6)
        ));
        let secrets = Secrets::file_only(file.clone());
        let settings = ApiSettings::default();
        let first = ensure_token(&secrets, &settings).unwrap();
        assert_eq!(first.expose().len(), 64);
        assert_eq!(
            ensure_token(&secrets, &settings).unwrap().expose(),
            first.expose()
        );
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn empty_tokens_are_refused() {
        let (sender, _commands) = async_channel::unbounded();
        let status = Arc::new(RwLock::new(ApiStatus::default()));
        assert!(ApiServer::start(0, Secret::new(""), status, sender, || {}).is_err());
    }
}
