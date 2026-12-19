//! The scrobbling service: playback events in, submissions to every backend out.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{Entry, PlayTracker, Scrobble, ScrobblePolicy, ScrobbleQueue, TrackMeta, unix_now};
use crate::error::Error;
use crate::lastfm::{self, LastFm};
use crate::listenbrainz::{ListenBrainz, ListenType};

/// How many queued listens go into one ListenBrainz import.
///
/// The server accepts 1000, but smaller batches keep each request quick on slow links and
/// limit what one rejected batch has to resubmit one by one.
const LISTENBRAINZ_BATCH: usize = 100;

/// A service scrobbles are sent to.
#[derive(Clone)]
pub enum Backend {
    /// Last.fm, with the session key from the desktop authentication flow.
    LastFm { client: LastFm, session_key: String },
    /// ListenBrainz or a compatible server.
    ListenBrainz(ListenBrainz),
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LastFm { client, .. } => f
                .debug_struct("LastFm")
                .field("client", client)
                .field("session_key", &"…")
                .finish(),
            Self::ListenBrainz(client) => f.debug_tuple("ListenBrainz").field(client).finish(),
        }
    }
}

impl Backend {
    /// Returns a stable identifier used to key the offline queue.
    ///
    /// ListenBrainz-compatible servers are told apart by their API URL.
    #[must_use]
    pub fn id(&self) -> String {
        match self {
            Self::LastFm { .. } => "lastfm".to_owned(),
            Self::ListenBrainz(client) => format!("listenbrainz:{}", client.api_url()),
        }
    }

    fn batch_size(&self) -> usize {
        match self {
            Self::LastFm { .. } => lastfm::MAX_BATCH,
            Self::ListenBrainz(_) => LISTENBRAINZ_BATCH,
        }
    }

    fn now_playing(&self, track: &TrackMeta) -> Result<(), Error> {
        match self {
            Self::LastFm {
                client,
                session_key,
            } => client.update_now_playing(session_key, track),
            Self::ListenBrainz(client) => client.playing_now(track),
        }
    }

    fn submit(&self, scrobbles: &[Scrobble]) -> Result<(), Error> {
        match self {
            // Ignored scrobbles are final: Last.fm will never accept them, so they leave the
            // queue together with the accepted ones.
            Self::LastFm {
                client,
                session_key,
            } => client.scrobble(session_key, scrobbles).map(|_| ()),
            Self::ListenBrainz(client) => {
                let kind = if scrobbles.len() == 1 {
                    ListenType::Single
                } else {
                    ListenType::Import
                };
                client.submit(kind, scrobbles)
            }
        }
    }

    fn love(&self, track: &TrackMeta, loved: bool) -> Result<(), Error> {
        match self {
            Self::LastFm {
                client,
                session_key,
            } => {
                if loved {
                    client.love(session_key, &track.artist, &track.title)
                } else {
                    client.unlove(session_key, &track.artist, &track.title)
                }
            }
            Self::ListenBrainz(client) => client.love(track, loved).map(|_| ()),
        }
    }
}

/// How failed submissions are retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The wait after the first failure; it doubles with each further failure.
    pub initial: Duration,
    /// The longest wait between attempts.
    pub max: Duration,
}

impl Default for RetryPolicy {
    /// Thirty seconds doubling up to thirty minutes: quick recovery from short outages
    /// without hammering a service that is down for hours.
    fn default() -> Self {
        Self {
            initial: Duration::from_secs(30),
            max: Duration::from_secs(30 * 60),
        }
    }
}

impl RetryPolicy {
    /// Returns the wait before attempt number `failures + 1`.
    #[must_use]
    pub fn delay(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(20);
        self.initial
            .saturating_mul(1_u32 << doublings)
            .min(self.max)
    }
}

/// Everything a [`Scrobbler`] needs.
#[derive(Clone, Debug)]
pub struct ScrobblerConfig {
    /// The JSON-lines file holding scrobbles not yet accepted.
    pub queue_path: PathBuf,
    pub policy: ScrobblePolicy,
    pub retry: RetryPolicy,
    pub backends: Vec<Backend>,
}

impl ScrobblerConfig {
    /// Creates a configuration with default rules and no backends.
    #[must_use]
    pub fn new(queue_path: impl Into<PathBuf>) -> Self {
        Self {
            queue_path: queue_path.into(),
            policy: ScrobblePolicy::default(),
            retry: RetryPolicy::default(),
            backends: Vec::new(),
        }
    }
}

/// What the scrobbler is doing, for display in settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// Queued scrobbles over all backends.
    pub pending: usize,
    /// Scrobbles accepted since the scrobbler started.
    pub submitted: usize,
    /// The last failure, prefixed with the backend id; cleared by a fully successful flush.
    pub last_error: Option<String>,
    /// True when a backend rejected its credentials; the user must sign in again.
    pub auth_failed: bool,
}

enum Command {
    NowPlaying(TrackMeta),
    Submit(Scrobble),
    Love(TrackMeta, bool),
    Flush,
    SetBackends(Vec<Backend>),
    Shutdown,
}

/// Scrobbles to all configured backends from a background thread.
///
/// Feed it playback events from the player: [`Scrobbler::track_started`],
/// [`Scrobbler::paused`], [`Scrobbler::resumed`], [`Scrobbler::stopped`], and call
/// [`Scrobbler::tick`] on position updates so a track scrobbles as soon as it qualifies.
/// None of these calls block on the network: requests run on the worker thread, which keeps
/// unaccepted scrobbles in the queue file and retries them with exponential backoff. The
/// backlog left by an earlier run is submitted at start.
///
/// Dropping the scrobbler stops the worker after its current request.
pub struct Scrobbler {
    tracker: Mutex<PlayTracker>,
    commands: mpsc::Sender<Command>,
    status: Arc<Mutex<Status>>,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for Scrobbler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scrobbler")
            .field("status", &*lock(&self.status))
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // The guarded state stays consistent even if a holder panicked; keep scrobbling.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Scrobbler {
    /// Opens the queue and starts the worker thread.
    ///
    /// # Errors
    ///
    /// Fails when the queue file exists but cannot be read, or the thread cannot be spawned.
    pub fn start(config: ScrobblerConfig) -> Result<Self, Error> {
        let queue = ScrobbleQueue::open(&config.queue_path)?;
        let status = Arc::new(Mutex::new(Status {
            pending: queue.len(),
            ..Status::default()
        }));
        let (commands, receiver) = mpsc::channel();
        let worker = Worker {
            queue,
            backends: config.backends,
            retry: config.retry,
            failures: 0,
            retry_at: None,
            status: Arc::clone(&status),
        };
        let handle = thread::Builder::new()
            .name("overture-scrobbler".into())
            .spawn(move || worker.run(&receiver))?;
        Ok(Self {
            tracker: Mutex::new(PlayTracker::new(config.policy)),
            commands,
            status,
            worker: Some(handle),
        })
    }

    fn send(&self, command: Command) {
        // The worker only stops when the scrobbler is dropped, so this cannot fail while
        // `self` is alive; a lost command would only be a lost scrobble.
        let _ = self.commands.send(command);
    }

    fn send_scrobble(&self, scrobble: Option<Scrobble>) {
        if let Some(scrobble) = scrobble {
            self.send(Command::Submit(scrobble));
        }
    }

    /// Reports that `track` started playing; the previous track scrobbles if it qualified.
    pub fn track_started(&self, track: TrackMeta) {
        let previous = lock(&self.tracker).start(track.clone(), unix_now(), Instant::now());
        self.send_scrobble(previous);
        self.send(Command::NowPlaying(track));
    }

    /// Reports that playback paused.
    pub fn paused(&self) {
        let mut tracker = lock(&self.tracker);
        let now = Instant::now();
        let ready = tracker.poll(now);
        tracker.pause(now);
        drop(tracker);
        self.send_scrobble(ready);
    }

    /// Reports that playback resumed; the now-playing notice is renewed.
    pub fn resumed(&self) {
        let mut tracker = lock(&self.tracker);
        tracker.resume(Instant::now());
        let current = tracker.current().cloned();
        drop(tracker);
        if let Some(track) = current {
            self.send(Command::NowPlaying(track));
        }
    }

    /// Reports that playback stopped; the track scrobbles if it qualified.
    pub fn stopped(&self) {
        let scrobble = lock(&self.tracker).stop(Instant::now());
        self.send_scrobble(scrobble);
    }

    /// Scrobbles the current track as soon as it qualifies; call it on position updates.
    pub fn tick(&self) {
        let scrobble = lock(&self.tracker).poll(Instant::now());
        self.send_scrobble(scrobble);
    }

    /// Queues a scrobble directly, bypassing the play tracker (for example a manual import).
    pub fn submit(&self, scrobble: Scrobble) {
        self.send(Command::Submit(scrobble));
    }

    /// Loves or unloves a track on every backend.
    pub fn love(&self, track: TrackMeta, loved: bool) {
        self.send(Command::Love(track, loved));
    }

    /// Retries queued scrobbles now instead of waiting for the backoff to expire.
    pub fn flush(&self) {
        self.send(Command::Flush);
    }

    /// Replaces the backends, for example after the user signs in or out.
    pub fn set_backends(&self, backends: Vec<Backend>) {
        self.send(Command::SetBackends(backends));
    }

    /// Replaces the scrobble rules.
    pub fn set_policy(&self, policy: ScrobblePolicy) {
        lock(&self.tracker).set_policy(policy);
    }

    /// Returns a snapshot of the worker's state.
    #[must_use]
    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }
}

impl Drop for Scrobbler {
    fn drop(&mut self) {
        self.send(Command::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Worker {
    queue: ScrobbleQueue,
    backends: Vec<Backend>,
    retry: RetryPolicy,
    failures: u32,
    retry_at: Option<Instant>,
    status: Arc<Mutex<Status>>,
}

/// What submitting one backend's backlog ended with.
enum Outcome {
    Done,
    /// The backend is unreachable or refused the credentials; try again later.
    Retry,
}

impl Worker {
    fn run(mut self, commands: &mpsc::Receiver<Command>) {
        self.flush();
        loop {
            let command = match self.retry_at {
                Some(at) => {
                    match commands.recv_timeout(at.saturating_duration_since(Instant::now())) {
                        Ok(command) => command,
                        Err(RecvTimeoutError::Timeout) => {
                            self.retry_at = None;
                            self.flush();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                None => match commands.recv() {
                    Ok(command) => command,
                    Err(_) => break,
                },
            };
            match command {
                Command::NowPlaying(track) => {
                    for backend in &self.backends {
                        if let Err(error) = backend.now_playing(&track) {
                            self.record_error(&backend.id(), &error);
                        }
                    }
                }
                Command::Submit(scrobble) => {
                    self.enqueue(&scrobble);
                    // While backing off, the new scrobble waits for the scheduled retry.
                    if self.retry_at.is_none() {
                        self.flush();
                    }
                }
                Command::Love(track, loved) => {
                    for backend in &self.backends {
                        if let Err(error) = backend.love(&track, loved) {
                            self.record_error(&backend.id(), &error);
                        }
                    }
                }
                Command::Flush => {
                    self.failures = 0;
                    self.retry_at = None;
                    self.flush();
                }
                Command::SetBackends(backends) => {
                    self.backends = backends;
                    self.failures = 0;
                    self.retry_at = None;
                    self.flush();
                }
                Command::Shutdown => break,
            }
        }
    }

    fn enqueue(&mut self, scrobble: &Scrobble) {
        let ids: Vec<String> = self.backends.iter().map(Backend::id).collect();
        for id in ids {
            let entry = Entry {
                backend: id.clone(),
                scrobble: scrobble.clone(),
            };
            if let Err(error) = self.queue.push(entry) {
                self.record_error(&id, &error);
            }
        }
        lock(&self.status).pending = self.queue.len();
    }

    fn flush(&mut self) {
        let backends = self.backends.clone();
        let mut retry = false;
        let mut failed = false;
        for backend in &backends {
            match self.flush_backend(backend) {
                Ok(Outcome::Done) => {}
                Ok(Outcome::Retry) => retry = true,
                Err(()) => failed = true,
            }
        }
        if retry {
            self.failures = self.failures.saturating_add(1);
            self.retry_at = Some(Instant::now() + self.retry.delay(self.failures));
        } else {
            self.failures = 0;
            self.retry_at = None;
        }
        let mut status = lock(&self.status);
        status.pending = self.queue.len();
        if !retry && !failed {
            status.last_error = None;
            status.auth_failed = false;
        }
    }

    /// Submits one backend's backlog; `Err` means some scrobbles were rejected for good.
    fn flush_backend(&mut self, backend: &Backend) -> Result<Outcome, ()> {
        let id = backend.id();
        let mut rejected = false;
        loop {
            let batch = self.queue.batch(&id, backend.batch_size());
            if batch.is_empty() {
                return if rejected { Err(()) } else { Ok(Outcome::Done) };
            }
            match backend.submit(&batch) {
                Ok(()) => self.accepted(&id, &batch),
                Err(error) if error.is_retryable() || error.is_auth() => {
                    self.record_error(&id, &error);
                    return Ok(Outcome::Retry);
                }
                Err(error) => {
                    // A permanent rejection of a batch may come from a single bad entry:
                    // submit them one by one and drop only those rejected on their own.
                    self.record_error(&id, &error);
                    rejected = true;
                    if batch.len() == 1 {
                        self.drop_rejected(&id, &batch);
                        continue;
                    }
                    for scrobble in batch {
                        let single = [scrobble];
                        match backend.submit(&single) {
                            Ok(()) => self.accepted(&id, &single),
                            Err(error) if error.is_retryable() || error.is_auth() => {
                                self.record_error(&id, &error);
                                return Ok(Outcome::Retry);
                            }
                            Err(error) => {
                                self.record_error(&id, &error);
                                self.drop_rejected(&id, &single);
                            }
                        }
                    }
                }
            }
        }
    }

    fn accepted(&mut self, id: &str, scrobbles: &[Scrobble]) {
        if let Err(error) = self.queue.remove(id, scrobbles) {
            self.record_error(id, &error);
        }
        let mut status = lock(&self.status);
        status.submitted += scrobbles.len();
        status.pending = self.queue.len();
    }

    fn drop_rejected(&mut self, id: &str, scrobbles: &[Scrobble]) {
        if let Err(error) = self.queue.remove(id, scrobbles) {
            self.record_error(id, &error);
        }
        lock(&self.status).pending = self.queue.len();
    }

    fn record_error(&self, id: &str, error: &Error) {
        let mut status = lock(&self.status);
        status.last_error = Some(format!("{id}: {error}"));
        if error.is_auth() {
            status.auth_failed = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::lastfm::Credentials;
    use crate::test_support::{MockServer, Reply, temp_dir};

    fn scrobble(timestamp: u64) -> Scrobble {
        Scrobble {
            track: TrackMeta {
                artist: "Air".into(),
                title: "La femme d'argent".into(),
                duration: Some(Duration::from_secs(431)),
                ..TrackMeta::default()
            },
            timestamp,
        }
    }

    fn fast_retry() -> RetryPolicy {
        RetryPolicy {
            initial: Duration::from_millis(50),
            max: Duration::from_millis(200),
        }
    }

    fn wait_for(scrobbler: &Scrobbler, done: impl Fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let status = scrobbler.status();
            if done(&status) || Instant::now() > deadline {
                return status;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn backoff_doubles_up_to_max() {
        let retry = RetryPolicy {
            initial: Duration::from_secs(30),
            max: Duration::from_secs(100),
        };
        assert_eq!(retry.delay(1), Duration::from_secs(30));
        assert_eq!(retry.delay(2), Duration::from_secs(60));
        assert_eq!(retry.delay(3), Duration::from_secs(100));
        assert_eq!(retry.delay(u32::MAX), Duration::from_secs(100));
    }

    #[test]
    fn retries_after_server_error() {
        let server = MockServer::start(vec![
            Reply::json(500, "{}"),
            Reply::json(200, r#"{"status":"ok"}"#),
        ]);
        let path = temp_dir("scrobbler-retry").join("queue.jsonl");
        let mut config = ScrobblerConfig::new(&path);
        config.retry = fast_retry();
        config.backends = vec![Backend::ListenBrainz(
            ListenBrainz::new("tok").with_endpoints(server.base(), server.base()),
        )];
        let scrobbler = Scrobbler::start(config).unwrap();
        scrobbler.submit(scrobble(1));
        let status = wait_for(&scrobbler, |s| s.submitted == 1);
        assert_eq!(status.pending, 0);
        assert_eq!(status.submitted, 1);
        assert_eq!(status.last_error, None);
        drop(scrobbler);
        assert_eq!(server.requests().len(), 2);
        assert!(ScrobbleQueue::open(&path).unwrap().is_empty());
    }

    #[test]
    fn offline_scrobbles_survive_restart() {
        let path = temp_dir("scrobbler-offline").join("queue.jsonl");
        // Port 9 (discard) on localhost refuses connections: the backend is "offline".
        let offline =
            ListenBrainz::new("tok").with_endpoints("http://127.0.0.1:9", "http://127.0.0.1:9");
        let mut config = ScrobblerConfig::new(&path);
        config.retry = fast_retry();
        config.backends = vec![Backend::ListenBrainz(offline.clone())];
        let scrobbler = Scrobbler::start(config).unwrap();
        scrobbler.submit(scrobble(1));
        scrobbler.submit(scrobble(2));
        scrobbler.submit(scrobble(2));
        let status = wait_for(&scrobbler, |s| s.pending == 2 && s.last_error.is_some());
        assert_eq!(status.pending, 2);
        drop(scrobbler);

        // The next run submits the backlog from the file as one import.
        let server = MockServer::start(vec![Reply::json(200, r#"{"status":"ok"}"#)]);
        let mut config = ScrobblerConfig::new(&path);
        config.retry = fast_retry();
        config.backends = vec![Backend::ListenBrainz(
            ListenBrainz::new("tok").with_endpoints(server.base(), server.base()),
        )];
        // The queue is keyed by server URL; move the entries over to the new one.
        let mut queue = ScrobbleQueue::open(&path).unwrap();
        let old_id = Backend::ListenBrainz(offline).id();
        let moved: Vec<Scrobble> = queue.batch(&old_id, 10);
        queue.clear(&old_id).unwrap();
        let new_id = config.backends[0].id();
        for scrobble in moved {
            queue
                .push(Entry {
                    backend: new_id.clone(),
                    scrobble,
                })
                .unwrap();
        }
        drop(queue);
        let scrobbler = Scrobbler::start(config).unwrap();
        let status = wait_for(&scrobbler, |s| s.submitted == 2);
        assert_eq!(status.pending, 0);
        drop(scrobbler);
        let body: serde_json::Value = serde_json::from_str(&server.requests()[0].body).unwrap();
        assert_eq!(body["listen_type"], "import");
    }

    #[test]
    fn multiple_backends_and_rejections() {
        let lastfm_calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&lastfm_calls);
        let server = MockServer::with_handler(move |request| {
            if request.url.starts_with("/lastfm") {
                counter.fetch_add(1, Ordering::SeqCst);
                if request.form("method").as_deref() == Some("track.scrobble") {
                    return Reply::json(
                        200,
                        r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0},"scrobble":{"ignoredMessage":{"code":"0"}}}}"#,
                    );
                }
                return Reply::json(200, "{}");
            }
            // ListenBrainz rejects the listen for good.
            Reply::json(400, r#"{"code":400,"error":"bad listen"}"#)
        });
        let path = temp_dir("scrobbler-multi").join("queue.jsonl");
        let mut config = ScrobblerConfig::new(&path);
        config.retry = fast_retry();
        config.backends = vec![
            Backend::LastFm {
                client: LastFm::new(Credentials::new("k", "s"))
                    .with_endpoints(server.url("/lastfm/"), server.url("/auth/")),
                session_key: "sk".into(),
            },
            Backend::ListenBrainz(
                ListenBrainz::new("t").with_endpoints(server.url("/lb"), server.url("/lb")),
            ),
        ];
        let rendered = format!("{:?}", config.backends[0]);
        assert!(!rendered.contains("\"sk\""));
        let scrobbler = Scrobbler::start(config).unwrap();
        scrobbler.submit(scrobble(10));
        let status = wait_for(&scrobbler, |s| s.submitted == 1 && s.pending == 0);
        assert_eq!(status.submitted, 1);
        assert_eq!(status.pending, 0);
        assert!(status.last_error.unwrap().starts_with("listenbrainz:"));
        drop(scrobbler);
        assert_eq!(lastfm_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn short_plays_do_not_scrobble() {
        let server = MockServer::start(vec![Reply::json(200, "{}")]);
        let path = temp_dir("scrobbler-short").join("queue.jsonl");
        let mut config = ScrobblerConfig::new(&path);
        config.backends = vec![Backend::ListenBrainz(
            ListenBrainz::new("tok").with_endpoints(server.base(), server.base()),
        )];
        let scrobbler = Scrobbler::start(config).unwrap();
        scrobbler.track_started(scrobble(0).track);
        scrobbler.tick();
        scrobbler.stopped();
        drop(scrobbler);
        // Only the now-playing notice was sent.
        let requests = server.requests();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
        assert_eq!(body["listen_type"], "playing_now");
    }
}
