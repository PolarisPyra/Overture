//! Network sources: progressive downloads, internet radio and playlists.
//!
//! Files with a known length download in the background into a temporary
//! (or cache) file while they play. Reads wait for the bytes they need, and
//! a seek past what has arrived restarts the download there with an HTTP
//! `Range` request. Streams without a length, or with ICY metadata, are
//! internet radio: they play endlessly, reconnect when the connection
//! drops, and report the `StreamTitle` of what is on air.
//!
//! Every wait on the network can be interrupted by the engine, so a new
//! command never sits behind a stalled connection.

// Rust guideline compliant 2026-10-09

use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::engine::AudioError;

/// How long a connection may take to open.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the server may take to answer or to send the next bytes.
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(20);
/// Slice of a wait between checks for interruption.
const WAIT_SLICE: Duration = Duration::from_millis(50);
/// Longest wait for data before a read gives up.
const READ_PATIENCE: Duration = Duration::from_secs(30);
/// Bytes copied from the network at a time.
const CHUNK: usize = 64 * 1024;
/// A seek this close ahead of the download is waited for instead of restarting it.
const RESTART_DISTANCE: u64 = 512 * 1024;
/// Most bytes of a radio stream held ahead of the decoder.
const LIVE_BUFFER: usize = 2 * 1024 * 1024;
/// Attempts to reconnect before a source gives up.
const RETRIES: u32 = 5;
/// Pause between reconnection attempts.
const RETRY_DELAY: Duration = Duration::from_millis(750);
/// Deepest chain of playlists pointing at playlists.
const PLAYLIST_DEPTH: usize = 3;
/// Largest playlist read, in bytes.
const PLAYLIST_LIMIT: u64 = 1024 * 1024;

/// Extra request headers, such as an authorization token from the caller's config.
pub type Headers = Vec<(String, String)>;

/// Lets the engine abort waits on the network.
pub(crate) type Interrupt = Arc<AtomicBool>;

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RECEIVE_TIMEOUT))
        .timeout_recv_body(Some(RECEIVE_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into()
}

fn get(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    range: Option<u64>,
    icy: bool,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut request = agent.get(url).header("Accept-Encoding", "identity");
    if icy {
        request = request.header("Icy-MetaData", "1");
    }
    if let Some(start) = range {
        request = request.header("Range", format!("bytes={start}-"));
    }
    for (name, value) in headers {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request.call().map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    if status >= 400 {
        return Err(format!("HTTP {status}"));
    }
    Ok(response)
}

fn header<'a>(response: &'a ureq::http::Response<ureq::Body>, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}

fn body_reader(response: ureq::http::Response<ureq::Body>) -> ureq::BodyReader<'static> {
    response
        .into_body()
        .into_with_config()
        .limit(u64::MAX)
        .reader()
}

/// What opening a URL produced.
pub(crate) enum Remote {
    /// A file of known length, downloading while it plays.
    File(Progressive),
    /// An endless stream.
    Live(LiveStream),
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(file) => f.debug_tuple("File").field(file).finish(),
            Self::Live(live) => f.debug_tuple("Live").field(live).finish(),
        }
    }
}

/// Opens `url` with `headers`, choosing between download and live stream.
///
/// A file download goes to `cache` when given (through a `.part` file that
/// is renamed once complete), otherwise to a temporary file removed when the
/// source closes.
///
/// # Errors
///
/// Returns [`AudioError::Open`] when the server cannot be reached or refuses.
pub(crate) fn open(
    url: &str,
    headers: &[(String, String)],
    cache: Option<&Path>,
    interrupt: Interrupt,
) -> Result<(Remote, Option<String>), AudioError> {
    let agent = agent();
    let response = get(&agent, url, headers, None, true).map_err(AudioError::Open)?;
    let content_type = header(&response, "content-type").map(str::to_owned);
    let metaint =
        header(&response, "icy-metaint").and_then(|value| value.trim().parse::<usize>().ok());
    let length =
        header(&response, "content-length").and_then(|value| value.trim().parse::<u64>().ok());
    match (metaint, length) {
        (None, Some(total)) if total > 0 => {
            let file = Progressive::start(agent, url, headers, cache, total, response, interrupt)?;
            Ok((Remote::File(file), content_type))
        }
        _ => {
            let live = LiveStream::start(agent, url, headers, metaint, response, interrupt);
            Ok((Remote::Live(live), content_type))
        }
    }
}

/// Byte ranges already on disk, sorted and merged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    /// Records that `start..end` is on disk.
    pub(crate) fn insert(&mut self, start: u64, end: u64) {
        if start >= end {
            return;
        }
        self.0.push((start, end));
        self.0.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.0.len());
        for &(start, end) in &self.0 {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        self.0 = merged;
    }

    /// End of the downloaded run holding `position`, if it is on disk.
    pub(crate) fn available(&self, position: u64) -> Option<u64> {
        self.0
            .iter()
            .find(|(start, end)| *start <= position && position < *end)
            .map(|(_, end)| *end)
    }

    /// First byte at or after `from` (wrapping to 0) not yet on disk.
    pub(crate) fn first_gap(&self, from: u64, total: u64) -> Option<u64> {
        let gap_after = |from: u64| {
            let mut position = from;
            for &(start, end) in &self.0 {
                if start <= position && position < end {
                    position = end;
                }
            }
            (position < total).then_some(position)
        };
        gap_after(from.min(total)).or_else(|| gap_after(0))
    }
}

/// State shared by a download thread and its reader.
#[derive(Debug)]
struct Download {
    state: Mutex<DownloadState>,
    changed: Condvar,
}

#[derive(Debug)]
struct DownloadState {
    ranges: Ranges,
    total: u64,
    /// Where the reader needs bytes that are not on disk.
    want: Option<u64>,
    error: Option<String>,
    closed: bool,
    complete: bool,
}

impl Download {
    fn lock(&self) -> MutexGuard<'_, DownloadState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Deletes a temporary download when the last user is gone.
#[derive(Debug)]
struct PartFile {
    path: PathBuf,
    /// Where the finished file is kept; temporary downloads have none.
    keep: Option<PathBuf>,
    finished: AtomicBool,
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if self.keep.is_none() || !self.finished.load(Ordering::Acquire) {
            // Nothing else uses a temporary or incomplete file.
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A seekable reader over a file that downloads while it is read.
#[derive(Debug)]
pub(crate) struct Progressive {
    download: Arc<Download>,
    file: File,
    position: u64,
    total: u64,
    interrupt: Interrupt,
    _part: Arc<PartFile>,
}

impl Progressive {
    fn start(
        agent: ureq::Agent,
        url: &str,
        headers: &[(String, String)],
        cache: Option<&Path>,
        total: u64,
        first: ureq::http::Response<ureq::Body>,
        interrupt: Interrupt,
    ) -> Result<Self, AudioError> {
        let (path, writer) =
            create_part(cache).map_err(|error| AudioError::Open(error.to_string()))?;
        let part = Arc::new(PartFile {
            path: path.clone(),
            keep: cache.map(Path::to_path_buf),
            finished: AtomicBool::new(false),
        });
        let file = File::open(&path).map_err(|error| AudioError::Open(error.to_string()))?;
        let download = Arc::new(Download {
            state: Mutex::new(DownloadState {
                ranges: Ranges::default(),
                total,
                want: None,
                error: None,
                closed: false,
                complete: false,
            }),
            changed: Condvar::new(),
        });
        let job = DownloadJob {
            agent,
            url: url.to_owned(),
            headers: headers.to_vec(),
            download: Arc::clone(&download),
            writer,
            part: Arc::clone(&part),
        };
        thread::Builder::new()
            .name("overture-download".into())
            .spawn(move || job.run(first))
            .map_err(|error| AudioError::Open(error.to_string()))?;
        Ok(Self {
            download,
            file,
            position: 0,
            total,
            interrupt,
            _part: part,
        })
    }

    /// Length of the file in bytes.
    pub(crate) fn len(&self) -> u64 {
        self.total
    }
}

impl Drop for Progressive {
    fn drop(&mut self) {
        self.download.lock().closed = true;
        self.download.changed.notify_all();
    }
}

impl Read for Progressive {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() || self.position >= self.total {
            return Ok(0);
        }
        let mut waited = Duration::ZERO;
        let end = loop {
            let mut state = self.download.lock();
            if let Some(end) = state.ranges.available(self.position) {
                break end;
            }
            if let Some(error) = &state.error {
                return Err(io::Error::other(error.clone()));
            }
            if self.interrupt.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "interrupted"));
            }
            if waited >= READ_PATIENCE {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the download stalled",
                ));
            }
            if state.want != Some(self.position) {
                state.want = Some(self.position);
                self.download.changed.notify_all();
            }
            drop(
                self.download
                    .changed
                    .wait_timeout(state, WAIT_SLICE)
                    .unwrap_or_else(PoisonError::into_inner),
            );
            waited += WAIT_SLICE;
        };
        let count = (end - self.position).min(buffer.len() as u64) as usize;
        self.file.seek(SeekFrom::Start(self.position))?;
        let read = self.file.read(&mut buffer[..count])?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for Progressive {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.total.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.position = target;
        let mut state = self.download.lock();
        if target < self.total && state.ranges.available(target).is_none() {
            state.want = Some(target);
            self.download.changed.notify_all();
        }
        Ok(target)
    }
}

fn unique_suffix() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    format!("{}-{nanos}", std::process::id())
}

/// Creates the file a download writes to, returning its path and a writer.
fn create_part(cache: Option<&Path>) -> io::Result<(PathBuf, File)> {
    let path = match cache {
        Some(cache) => {
            if let Some(parent) = cache.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut name = cache.as_os_str().to_owned();
            name.push(format!(".{}.part", unique_suffix()));
            PathBuf::from(name)
        }
        None => std::env::temp_dir().join(format!("overture-stream-{}.part", unique_suffix())),
    };
    let writer = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok((path, writer))
}

/// The download thread's state.
struct DownloadJob {
    agent: ureq::Agent,
    url: String,
    headers: Headers,
    download: Arc<Download>,
    writer: File,
    part: Arc<PartFile>,
}

impl DownloadJob {
    fn run(mut self, first: ureq::http::Response<ureq::Body>) {
        let mut connection = Some((0, body_reader(first)));
        let mut failures = 0;
        loop {
            let (start, reader) = match connection.take() {
                Some(connection) => connection,
                None => {
                    let next = {
                        let state = self.download.lock();
                        if state.closed {
                            return;
                        }
                        state.ranges.first_gap(state.want.unwrap_or(0), state.total)
                    };
                    let Some(start) = next else {
                        self.finish();
                        return;
                    };
                    match get(&self.agent, &self.url, &self.headers, Some(start), false) {
                        Ok(response) => {
                            // A server that ignores ranges sends the whole file again.
                            let start = if response.status().as_u16() == 206 {
                                start
                            } else {
                                0
                            };
                            (start, body_reader(response))
                        }
                        Err(error) => {
                            if !self.retry(&mut failures, error) {
                                return;
                            }
                            continue;
                        }
                    }
                }
            };
            match self.copy(start, reader) {
                Ok(()) => failures = 0,
                Err(error) => {
                    if !self.retry(&mut failures, error) {
                        return;
                    }
                }
            }
        }
    }

    /// Waits before another attempt; `false` once attempts are used up or the reader left.
    fn retry(&self, failures: &mut u32, error: String) -> bool {
        *failures += 1;
        if *failures > RETRIES {
            self.download.lock().error = Some(error);
            self.download.changed.notify_all();
            return false;
        }
        thread::sleep(RETRY_DELAY);
        !self.download.lock().closed
    }

    /// Copies one connection to disk until it ends or a seek moves elsewhere.
    fn copy(&mut self, start: u64, mut reader: ureq::BodyReader<'static>) -> Result<(), String> {
        let mut buffer = vec![0; CHUNK];
        let mut position = start;
        self.writer
            .seek(SeekFrom::Start(start))
            .map_err(|error| error.to_string())?;
        loop {
            {
                let mut state = self.download.lock();
                if state.closed {
                    return Ok(());
                }
                if let Some(want) = state.want {
                    let covered = state.ranges.available(want).is_some();
                    if covered {
                        state.want = None;
                    } else if want < position || want > position + RESTART_DISTANCE {
                        // The reader jumped away: reconnect where it reads.
                        return Ok(());
                    }
                }
                // Skip over what an earlier connection already fetched.
                if let Some(end) = state.ranges.available(position)
                    && end > position
                    && position > start
                {
                    return Ok(());
                }
            }
            let read = match reader.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.to_string()),
            };
            self.writer
                .write_all(&buffer[..read])
                .map_err(|error| error.to_string())?;
            let mut state = self.download.lock();
            state.ranges.insert(position, position + read as u64);
            position += read as u64;
            drop(state);
            self.download.changed.notify_all();
        }
    }

    fn finish(&mut self) {
        let _ = self.writer.flush();
        let mut state = self.download.lock();
        state.complete = true;
        drop(state);
        if let Some(keep) = &self.part.keep
            && std::fs::rename(&self.part.path, keep).is_ok()
        {
            self.part.finished.store(true, Ordering::Release);
        }
        self.download.changed.notify_all();
    }
}

/// Splits ICY metadata blocks out of a radio stream.
#[derive(Debug, Clone)]
pub(crate) struct IcyDemuxer {
    metaint: usize,
    /// Audio bytes left before the next metadata block.
    until_meta: usize,
    /// Metadata bytes still to collect, once the length byte is read.
    meta_left: Option<usize>,
    meta: Vec<u8>,
}

impl IcyDemuxer {
    /// A demuxer for metadata every `metaint` audio bytes.
    pub(crate) fn new(metaint: usize) -> Self {
        Self {
            metaint,
            until_meta: metaint,
            meta_left: None,
            meta: Vec::new(),
        }
    }

    /// Splits `input`, appending audio to `audio`; returns a new stream title, if any.
    pub(crate) fn feed(&mut self, mut input: &[u8], audio: &mut Vec<u8>) -> Option<String> {
        let mut title = None;
        while !input.is_empty() {
            if let Some(left) = self.meta_left {
                let take = left.min(input.len());
                self.meta.extend_from_slice(&input[..take]);
                input = &input[take..];
                if take == left {
                    self.meta_left = None;
                    self.until_meta = self.metaint;
                    let text = String::from_utf8_lossy(&self.meta).into_owned();
                    self.meta.clear();
                    if let Some(found) = parse_stream_title(&text) {
                        title = Some(found);
                    }
                } else {
                    self.meta_left = Some(left - take);
                }
            } else if self.until_meta == 0 {
                let length = usize::from(input[0]) * 16;
                input = &input[1..];
                if length == 0 {
                    self.until_meta = self.metaint;
                } else {
                    self.meta_left = Some(length);
                }
            } else {
                let take = self.until_meta.min(input.len());
                audio.extend_from_slice(&input[..take]);
                input = &input[take..];
                self.until_meta -= take;
            }
        }
        title
    }
}

/// Reads the `StreamTitle` out of an ICY metadata block.
pub(crate) fn parse_stream_title(meta: &str) -> Option<String> {
    let start = meta.find("StreamTitle='")? + "StreamTitle='".len();
    let rest = &meta[start..];
    // Titles may hold apostrophes, so the value ends at "';" (or the block's end).
    let end = rest
        .find("';")
        .or_else(|| rest.rfind('\''))
        .unwrap_or(rest.len());
    let title = rest[..end].trim_matches(char::from(0)).trim();
    Some(title.to_owned())
}

/// State shared by a radio thread and its reader.
#[derive(Debug)]
struct Live {
    state: Mutex<LiveState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct LiveState {
    bytes: VecDeque<u8>,
    title: Option<String>,
    error: Option<String>,
    closed: bool,
}

impl Live {
    fn lock(&self) -> MutexGuard<'_, LiveState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An endless radio stream, with ICY titles split out.
#[derive(Debug)]
pub(crate) struct LiveStream {
    live: Arc<Live>,
    interrupt: Interrupt,
}

impl LiveStream {
    fn start(
        agent: ureq::Agent,
        url: &str,
        headers: &[(String, String)],
        metaint: Option<usize>,
        first: ureq::http::Response<ureq::Body>,
        interrupt: Interrupt,
    ) -> Self {
        let live = Arc::new(Live {
            state: Mutex::new(LiveState::default()),
            changed: Condvar::new(),
        });
        let shared = Arc::clone(&live);
        let url = url.to_owned();
        let headers = headers.to_vec();
        let spawned = thread::Builder::new()
            .name("overture-radio".into())
            .spawn(move || run_live(&agent, &url, &headers, &shared, metaint, first));
        if let Err(error) = spawned {
            live.lock().error = Some(error.to_string());
        }
        Self { live, interrupt }
    }

    /// A handle that reads titles after the stream moved into a decoder.
    pub(crate) fn titles(&self) -> Titles {
        Titles(Arc::clone(&self.live))
    }
}

/// Reads the titles a [`LiveStream`] announces.
#[derive(Debug, Clone)]
pub(crate) struct Titles(Arc<Live>);

impl Titles {
    /// The title on air, once per change.
    pub(crate) fn take(&self) -> Option<String> {
        self.0.lock().title.take()
    }
}

impl Drop for LiveStream {
    fn drop(&mut self) {
        self.live.lock().closed = true;
        self.live.changed.notify_all();
    }
}

impl Read for LiveStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        let mut waited = Duration::ZERO;
        let mut state = self.live.lock();
        loop {
            if !state.bytes.is_empty() {
                let count = buffer.len().min(state.bytes.len());
                for (slot, byte) in buffer.iter_mut().zip(state.bytes.drain(..count)) {
                    *slot = byte;
                }
                drop(state);
                self.live.changed.notify_all();
                return Ok(count);
            }
            if let Some(error) = &state.error {
                return Err(io::Error::other(error.clone()));
            }
            if self.interrupt.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "interrupted"));
            }
            if waited >= READ_PATIENCE {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the stream stalled",
                ));
            }
            state = self
                .live
                .changed
                .wait_timeout(state, WAIT_SLICE)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
            waited += WAIT_SLICE;
        }
    }
}

fn run_live(
    agent: &ureq::Agent,
    url: &str,
    headers: &[(String, String)],
    live: &Live,
    metaint: Option<usize>,
    first: ureq::http::Response<ureq::Body>,
) {
    let mut connection = Some((metaint, body_reader(first)));
    let mut failures = 0;
    let mut buffer = vec![0; CHUNK];
    let mut audio = Vec::with_capacity(CHUNK);
    loop {
        let (metaint, mut reader) = match connection.take() {
            Some(connection) => connection,
            None => match get(agent, url, headers, None, true) {
                Ok(response) => {
                    let metaint = header(&response, "icy-metaint")
                        .and_then(|value| value.trim().parse().ok());
                    (metaint, body_reader(response))
                }
                Err(error) => {
                    failures += 1;
                    if failures > RETRIES || live.lock().closed {
                        live.lock().error = Some(error);
                        live.changed.notify_all();
                        return;
                    }
                    thread::sleep(RETRY_DELAY);
                    continue;
                }
            },
        };
        let mut demuxer = metaint
            .filter(|interval| *interval > 0)
            .map(IcyDemuxer::new);
        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            failures = 0;
            audio.clear();
            let title = match &mut demuxer {
                Some(demuxer) => demuxer.feed(&buffer[..read], &mut audio),
                None => {
                    audio.extend_from_slice(&buffer[..read]);
                    None
                }
            };
            let mut state = live.lock();
            while state.bytes.len() + audio.len() > LIVE_BUFFER && !state.closed {
                state = live
                    .changed
                    .wait_timeout(state, WAIT_SLICE)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            if state.closed {
                return;
            }
            state.bytes.extend(&audio);
            if title.is_some() {
                state.title = title;
            }
            drop(state);
            live.changed.notify_all();
        }
        if live.lock().closed {
            return;
        }
        // The station dropped the connection: reconnect and keep playing.
        failures += 1;
        thread::sleep(RETRY_DELAY);
    }
}

/// A local file another component is still writing, such as an offline cache.
///
/// Reads past the current end wait until more arrives or `finished` is set.
#[derive(Debug)]
pub(crate) struct GrowingFile {
    file: File,
    position: u64,
    expected: Option<u64>,
    finished: Arc<AtomicBool>,
    interrupt: Interrupt,
}

impl GrowingFile {
    /// Opens `path`, which grows to `expected` bytes when that is known.
    ///
    /// # Errors
    ///
    /// Returns the error of opening the file.
    pub(crate) fn open(
        path: &Path,
        expected: Option<u64>,
        finished: Arc<AtomicBool>,
        interrupt: Interrupt,
    ) -> io::Result<Self> {
        Ok(Self {
            file: File::open(path)?,
            position: 0,
            expected,
            finished,
            interrupt,
        })
    }

    /// The final length, when known.
    pub(crate) fn expected_len(&self) -> Option<u64> {
        self.expected.or_else(|| {
            self.finished
                .load(Ordering::Acquire)
                .then(|| self.file.metadata().ok().map(|meta| meta.len()))
                .flatten()
        })
    }
}

impl Read for GrowingFile {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut waited = Duration::ZERO;
        loop {
            self.file.seek(SeekFrom::Start(self.position))?;
            let read = self.file.read(buffer)?;
            if read > 0 || buffer.is_empty() {
                self.position += read as u64;
                return Ok(read);
            }
            let complete = self.finished.load(Ordering::Acquire)
                || self
                    .expected
                    .is_some_and(|expected| self.position >= expected);
            if complete {
                return Ok(0);
            }
            if self.interrupt.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "interrupted"));
            }
            if waited >= READ_PATIENCE {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the file stopped growing",
                ));
            }
            thread::sleep(WAIT_SLICE);
            waited += WAIT_SLICE;
        }
    }
}

impl Seek for GrowingFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                let length = self.expected_len().unwrap_or(self.file.metadata()?.len());
                length.checked_add_signed(delta)
            }
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.position = target;
        Ok(target)
    }
}

/// Whether `url` is a plain `http://` or `https://` URL without control characters.
#[must_use]
pub(crate) fn is_http_url(url: &str) -> bool {
    let rest = if let Some(r) = url.get(..7).filter(|s| s.eq_ignore_ascii_case("http://")) {
        &url[r.len()..]
    } else if let Some(r) = url.get(..8).filter(|s| s.eq_ignore_ascii_case("https://")) {
        &url[r.len()..]
    } else {
        return false;
    };
    !rest.is_empty() && !url.bytes().any(|b| b < 0x20 || b == 0x7f)
}

/// Extracts `(scheme, lowercase_host, effective_port)` from an HTTP(S) URL.
fn url_origin(url: &str) -> Option<(&'static str, String, u16)> {
    let (scheme, default_port, rest) = if url
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
    {
        ("http", 80, &url[7..])
    } else if url
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        ("https", 443, &url[8..])
    } else {
        return None;
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
        let (addr, after) = stripped.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        (addr, port)
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        (h, p.parse::<u16>().ok()?)
    } else {
        (hostport, default_port)
    };
    (!host.is_empty()).then(|| (scheme, host.to_ascii_lowercase(), port))
}

/// Whether two HTTP(S) URLs share the same scheme, host, and port.
pub(crate) fn same_origin(a: &str, b: &str) -> bool {
    match (url_origin(a), url_origin(b)) {
        (Some(oa), Some(ob)) => oa == ob,
        _ => false,
    }
}

/// Strips credential headers (`Authorization`, `Cookie`) for cross-origin redirects.
pub(crate) fn strip_sensitive_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| {
            !name.eq_ignore_ascii_case("authorization") && !name.eq_ignore_ascii_case("cookie")
        })
        .cloned()
        .collect()
}

/// Entries of a `.pls` playlist, in `FileN` order.
#[must_use]
pub fn parse_pls(text: &str) -> Vec<String> {
    let mut entries: Vec<(u32, String)> = text
        .lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            let index = key.trim().strip_prefix("File")?.parse().ok()?;
            let value = value.trim();
            is_http_url(value).then(|| (index, value.to_owned()))
        })
        .collect();
    entries.sort_by_key(|(index, _)| *index);
    entries.into_iter().map(|(_, url)| url).collect()
}

/// Entries of an `.m3u` playlist, with relative entries resolved against `base`.
#[must_use]
pub fn parse_m3u(text: &str, base: Option<&str>) -> Vec<String> {
    text.lines()
        .map(|line| line.trim().trim_start_matches('\u{feff}'))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|entry| match base {
            Some(base) if !entry.contains("://") && !entry.contains(':') => join_url(base, entry),
            _ => entry.to_owned(),
        })
        .filter(|url| is_http_url(url))
        .collect()
}

fn join_url(base: &str, entry: &str) -> String {
    if let Some(path) = entry.strip_prefix('/') {
        // Absolute path: keep scheme and host.
        let host_end = base
            .find("://")
            .and_then(|scheme| base[scheme + 3..].find('/').map(|slash| scheme + 3 + slash))
            .unwrap_or(base.len());
        return format!("{}/{path}", &base[..host_end]);
    }
    let directory = base.rfind('/').map_or(base, |slash| &base[..=slash]);
    format!("{directory}{entry}")
}

/// Whether an `.m3u8` text is an HLS media playlist rather than a station list.
pub(crate) fn is_hls(text: &str) -> bool {
    text.contains("#EXT-X-")
}

/// What a playlist URL leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedStream {
    /// The URL to play.
    pub url: String,
    /// Whether it is HLS, which plays through the ffmpeg fallback.
    pub hls: bool,
}

/// Follows `.pls` and `.m3u` playlists to the stream they point at.
///
/// URLs that are not playlists come back unchanged. HLS playlists are
/// returned as they are, marked so they play through ffmpeg.
///
/// # Errors
///
/// Returns [`AudioError::Open`] when a playlist cannot be fetched or is empty.
pub fn resolve_stream(
    url: &str,
    headers: &[(String, String)],
) -> Result<ResolvedStream, AudioError> {
    if !is_http_url(url) {
        return Err(AudioError::Open("stream URL must use http or https".into()));
    }
    let agent = agent();
    let origin_url = url;
    let mut url = url.to_owned();
    let safe_headers = strip_sensitive_headers(headers);
    for _ in 0..PLAYLIST_DEPTH {
        let lower = url.to_ascii_lowercase();
        let path = lower.split(['?', '#']).next().unwrap_or(&lower);
        let by_name = [".pls", ".m3u", ".m3u8"]
            .iter()
            .any(|ext| path.ends_with(ext));
        if !by_name {
            return Ok(ResolvedStream { url, hls: false });
        }
        let hop_headers = if same_origin(origin_url, &url) {
            headers
        } else {
            &safe_headers
        };
        let response = get(&agent, &url, hop_headers, None, false).map_err(AudioError::Open)?;
        let text = response
            .into_body()
            .into_with_config()
            .limit(PLAYLIST_LIMIT)
            .read_to_string()
            .map_err(|error| AudioError::Open(error.to_string()))?;
        if is_hls(&text) {
            return Ok(ResolvedStream { url, hls: true });
        }
        let entries = if path.ends_with(".pls") || text.trim_start().starts_with("[playlist]") {
            parse_pls(&text)
        } else {
            parse_m3u(&text, Some(&url))
        };
        url = entries
            .into_iter()
            .next()
            .ok_or_else(|| AudioError::Open("the playlist is empty".into()))?;
        if !is_http_url(&url) {
            return Err(AudioError::Open(
                "playlist entry must use http or https".into(),
            ));
        }
    }
    Ok(ResolvedStream { url, hls: false })
}

/// The file extension Symphonia should assume for a MIME type.
pub(crate) fn extension_for(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next()?.trim().to_ascii_lowercase();
    Some(match mime.as_str() {
        "audio/mpeg" | "audio/mp3" | "audio/mpeg3" => "mp3",
        "audio/aac" | "audio/aacp" | "audio/x-aac" => "aac",
        "audio/ogg" | "application/ogg" | "audio/vorbis" | "audio/opus" => "ogg",
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => "m4a",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/aiff" | "audio/x-aiff" => "aiff",
        "audio/webm" | "audio/x-matroska" => "mka",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icy_metadata_is_split_from_audio() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[1; 8]);
        let meta = b"StreamTitle='Artist - It's Here';StreamUrl='';";
        let blocks = meta.len().div_ceil(16);
        stream.push(blocks as u8);
        stream.extend_from_slice(meta);
        stream.resize(stream.len() + blocks * 16 - meta.len(), 0);
        stream.extend_from_slice(&[2; 8]);
        stream.push(0);
        stream.extend_from_slice(&[3; 4]);
        // Feed byte by byte-ish to cross every boundary.
        let mut demuxer = IcyDemuxer::new(8);
        let mut audio = Vec::new();
        let mut titles = Vec::new();
        for chunk in stream.chunks(5) {
            titles.extend(demuxer.feed(chunk, &mut audio));
        }
        assert_eq!(titles, ["Artist - It's Here"]);
        let mut expected = vec![1; 8];
        expected.extend([2; 8]);
        expected.extend([3; 4]);
        assert_eq!(audio, expected);
    }

    #[test]
    fn stream_titles_parse_with_and_without_terminator() {
        assert_eq!(parse_stream_title("StreamTitle='A';").as_deref(), Some("A"));
        assert_eq!(parse_stream_title("StreamTitle='';").as_deref(), Some(""));
        assert_eq!(
            parse_stream_title("StreamTitle='B'\0\0").as_deref(),
            Some("B")
        );
        assert_eq!(parse_stream_title("StreamUrl='x';"), None);
    }

    #[test]
    fn playlists_parse() {
        let pls = "[playlist]\nNumberOfEntries=2\nFile2=http://b/stream\nTitle1=One\nFile1=http://a/stream\nVersion=2\n";
        assert_eq!(parse_pls(pls), ["http://a/stream", "http://b/stream"]);
        let m3u = "#EXTM3U\n#EXTINF:-1,Radio\nhttp://c/live.mp3\n\nrelative.aac\n/root.ogg\n";
        assert_eq!(
            parse_m3u(m3u, Some("https://host:8000/lists/radio.m3u")),
            [
                "http://c/live.mp3",
                "https://host:8000/lists/relative.aac",
                "https://host:8000/root.ogg"
            ]
        );
        assert!(is_hls("#EXTM3U\n#EXT-X-TARGETDURATION:10\n"));
        assert!(!is_hls(m3u));

        // Non-HTTP(S) schemes must never be accepted from playlists.
        let unsafe_pls = "[playlist]\nFile1=file:///etc/passwd\nFile2=concat:/etc/shadow\nFile3=https://ok/stream\n";
        assert_eq!(parse_pls(unsafe_pls), ["https://ok/stream"]);
        let unsafe_m3u = "#EXTM3U\nfile:///etc/passwd\nconcat:/a|/b\n-option\nhttps://ok/a.mp3\n";
        assert_eq!(
            parse_m3u(unsafe_m3u, Some("https://host/list.m3u")),
            ["https://host/-option", "https://ok/a.mp3"]
        );
        assert!(same_origin("https://a.example:443/x", "https://A.EXAMPLE/y"));
        assert!(!same_origin("https://a.example/x", "http://a.example/x"));
        assert!(!same_origin("https://a.example/x", "https://b.example/x"));
    }

    #[test]
    fn ranges_merge_and_find_gaps() {
        let mut ranges = Ranges::default();
        ranges.insert(0, 10);
        ranges.insert(20, 30);
        ranges.insert(10, 15);
        assert_eq!(ranges.0, [(0, 15), (20, 30)]);
        assert_eq!(ranges.available(12), Some(15));
        assert_eq!(ranges.available(15), None);
        assert_eq!(ranges.first_gap(0, 40), Some(15));
        assert_eq!(ranges.first_gap(22, 40), Some(30));
        ranges.insert(30, 40);
        assert_eq!(ranges.first_gap(22, 40), Some(15));
        ranges.insert(15, 20);
        assert_eq!(ranges.first_gap(0, 40), None);
    }

    #[test]
    fn growing_file_waits_for_its_writer() {
        let path = std::env::temp_dir().join(format!("overture-growing-{}", unique_suffix()));
        std::fs::write(&path, [1, 2, 3]).unwrap();
        let finished = Arc::new(AtomicBool::new(false));
        let mut reader = GrowingFile::open(
            &path,
            None,
            Arc::clone(&finished),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let writer_path = path.clone();
        let writer = thread::spawn(move || {
            thread::sleep(Duration::from_millis(120));
            let mut file = OpenOptions::new().append(true).open(writer_path).unwrap();
            file.write_all(&[4, 5]).unwrap();
            finished.store(true, Ordering::Release);
        });
        let mut all = Vec::new();
        reader.read_to_end(&mut all).unwrap();
        writer.join().unwrap();
        assert_eq!(all, [1, 2, 3, 4, 5]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn mime_types_map_to_extensions() {
        assert_eq!(extension_for("audio/mpeg"), Some("mp3"));
        assert_eq!(extension_for("audio/aacp; charset=x"), Some("aac"));
        assert_eq!(extension_for("text/html"), None);
    }
}
