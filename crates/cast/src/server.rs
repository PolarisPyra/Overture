//! A small HTTP server exposing local tracks and artwork to renderers.
//!
//! Renderers pull media over HTTP. [`MediaServer`] serves registered resources under
//! unguessable tokens, so only what the player explicitly shares is reachable. It supports
//! `GET` and `HEAD`, byte `Range` requests (`206 Partial Content`), persistent
//! connections and the DLNA headers renderers expect (`transferMode.dlna.org`,
//! `contentFeatures.dlna.org`).
//!
//! Tracks in formats a renderer cannot play (DSD, Opus, APE, …) can be registered with a
//! [`Transcode`] target: they are converted on the fly by an `ffmpeg` child process and
//! streamed with chunked transfer encoding. Transcoded streams cannot be byte-seeked but
//! honor DLNA time seeking (`TimeSeekRange.dlna.org: npt=<start>-`).
//!
//! Each connection is handled on its own thread; the server stops when dropped.

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::fs::File;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::didl::{content_features, parse_time};
use crate::net::local_addr_for;

/// Idle time after which a persistent connection is closed.
const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound on a request head; protects against garbage on the port.
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// Maximum concurrent client connections accepted by the media server.
const MAX_CONNECTIONS: usize = 32;
/// Maximum concurrent ffmpeg transcoding subprocesses.
const MAX_TRANSCODES: usize = 4;
/// Chunk size used when streaming transcoder output.
const STREAM_CHUNK: usize = 64 * 1024;
/// Value of the `Server` header; DLNA renderers look for the `DLNADOC/1.50` token.
const SERVER_HEADER: &str = concat!(
    "Linux UPnP/1.0 DLNADOC/1.50 Overture/",
    env!("CARGO_PKG_VERSION")
);

/// Media server settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// Address to bind; `0.0.0.0` listens on every interface.
    pub bind: IpAddr,
    /// Port to bind; 0 picks a free port.
    pub port: u16,
    /// Path of the `ffmpeg` binary used for transcoding.
    pub ffmpeg: PathBuf,
}

impl ServerConfig {
    /// Listens on all IPv4 interfaces on a free port, using `/usr/bin/ffmpeg`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            ffmpeg: PathBuf::from("/usr/bin/ffmpeg"),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::new()
    }
}

/// A transcoding target format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transcode {
    /// Lossless FLAC (up to 24 bit / 192 kHz).
    Flac,
    /// 16-bit PCM WAV (up to 192 kHz).
    Wav,
    /// MP3 at 320 kbit/s (44.1 or 48 kHz).
    Mp3,
}

impl Transcode {
    /// MIME type of the produced stream.
    #[must_use]
    pub fn mime(self) -> &'static str {
        match self {
            Self::Flac => "audio/flac",
            Self::Wav => "audio/wav",
            Self::Mp3 => "audio/mpeg",
        }
    }

    /// File extension of the produced stream.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
        }
    }

    /// ffmpeg output arguments. `aformat` picks the closest allowed sample rate, which
    /// caps DSD and very high rates at a level renderers accept while keeping the rate
    /// family (44.1 vs 48 kHz).
    fn codec_args(self) -> &'static [&'static str] {
        match self {
            Self::Flac => &[
                "-af",
                "aformat=sample_fmts=s16|s32:sample_rates=44100|48000|88200|96000|176400|192000",
                "-c:a",
                "flac",
                "-f",
                "flac",
            ],
            Self::Wav => &[
                "-af",
                "aformat=sample_fmts=s16:sample_rates=44100|48000|88200|96000|176400|192000",
                "-c:a",
                "pcm_s16le",
                "-f",
                "wav",
            ],
            Self::Mp3 => &[
                "-af",
                "aformat=sample_rates=44100|48000",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "320k",
                "-f",
                "mp3",
            ],
        }
    }
}

/// An opaque handle to a registered resource.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Token(String);

impl Token {
    /// The token text as it appears in URLs.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone)]
enum Body {
    File(PathBuf),
    Bytes(Arc<[u8]>),
}

#[derive(Debug, Clone)]
struct Resource {
    body: Body,
    mime: String,
    transcode: Option<Transcode>,
    duration: Option<Duration>,
    /// Path segment under which the resource is served, e.g. `m/<token>.flac`.
    path: String,
}

impl Resource {
    fn served_mime(&self) -> &str {
        match self.transcode {
            Some(transcode) => transcode.mime(),
            None => &self.mime,
        }
    }
}

#[derive(Debug)]
struct Shared {
    resources: Mutex<HashMap<String, Resource>>,
    ffmpeg: PathBuf,
    stop: AtomicBool,
    counter: AtomicU64,
    active_connections: AtomicUsize,
    active_transcodes: AtomicUsize,
}

struct SlotGuard<'a>(&'a AtomicUsize);

impl<'a> SlotGuard<'a> {
    fn try_acquire(counter: &'a AtomicUsize, limit: usize) -> Option<Self> {
        let mut current = counter.load(Ordering::Acquire);
        loop {
            if current >= limit {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(counter)),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for SlotGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

struct OwnedSlotGuard(Arc<Shared>);

impl OwnedSlotGuard {
    fn try_acquire(shared: &Arc<Shared>) -> Option<Self> {
        let mut current = shared.active_connections.load(Ordering::Acquire);
        loop {
            if current >= MAX_CONNECTIONS {
                return None;
            }
            match shared.active_connections.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(Arc::clone(shared))),
                Err(actual) => current = actual,
            }
        }
    }
}

impl Drop for OwnedSlotGuard {
    fn drop(&mut self) {
        self.0.active_connections.fetch_sub(1, Ordering::Release);
    }
}

impl Shared {
    fn resources(&self) -> std::sync::MutexGuard<'_, HashMap<String, Resource>> {
        self.resources
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// The HTTP server renderers pull media from.
#[derive(Debug)]
pub struct MediaServer {
    shared: Arc<Shared>,
    addr: SocketAddr,
    acceptor: Option<JoinHandle<()>>,
}

impl MediaServer {
    /// Binds the server and starts accepting connections on a background thread.
    ///
    /// # Errors
    ///
    /// Returns an error when the address cannot be bound.
    pub fn start(config: ServerConfig) -> io::Result<Self> {
        let listener = TcpListener::bind((config.bind, config.port))?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            resources: Mutex::new(HashMap::new()),
            ffmpeg: config.ffmpeg,
            stop: AtomicBool::new(false),
            counter: AtomicU64::new(0),
            active_connections: AtomicUsize::new(0),
            active_transcodes: AtomicUsize::new(0),
        });
        let accept_shared = Arc::clone(&shared);
        let acceptor = thread::Builder::new()
            .name("cast-media-server".to_owned())
            .spawn(move || accept_loop(&listener, &accept_shared))?;
        Ok(Self {
            shared,
            addr,
            acceptor: Some(acceptor),
        })
    }

    /// The bound socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    fn register(
        &self,
        body: Body,
        mime: &str,
        transcode: Option<Transcode>,
        duration: Option<Duration>,
        prefix: &str,
        extension: Option<&str>,
    ) -> Token {
        let token = random_token(&self.shared.counter);
        let path = match extension.filter(|e| !e.is_empty()) {
            Some(ext) => format!("{prefix}/{token}.{ext}"),
            None => format!("{prefix}/{token}"),
        };
        let resource = Resource {
            body,
            mime: mime.to_owned(),
            transcode,
            duration,
            path,
        };
        self.shared.resources().insert(token.clone(), resource);
        Token(token)
    }

    /// Shares a local audio file, optionally transcoded, and returns its token.
    ///
    /// `mime` is the file's own type; `duration` (when known) is reported in DLNA
    /// time-seek responses of transcoded streams.
    pub fn add_track(
        &self,
        path: impl Into<PathBuf>,
        mime: &str,
        transcode: Option<Transcode>,
        duration: Option<Duration>,
    ) -> Token {
        let path = path.into();
        let extension = transcode
            .map(|t| t.extension().to_owned())
            .or_else(|| file_extension(&path));
        self.register(
            Body::File(path),
            mime,
            transcode,
            duration,
            "m",
            extension.as_deref(),
        )
    }

    /// Shares in-memory artwork (e.g. embedded cover art) and returns its token.
    pub fn add_artwork(&self, data: Vec<u8>, mime: &str) -> Token {
        let extension = image_extension(mime);
        self.register(Body::Bytes(data.into()), mime, None, None, "a", extension)
    }

    /// Shares an artwork file and returns its token.
    pub fn add_artwork_file(&self, path: impl Into<PathBuf>, mime: &str) -> Token {
        let extension = image_extension(mime);
        self.register(Body::File(path.into()), mime, None, None, "a", extension)
    }

    /// Stops sharing a resource.
    pub fn remove(&self, token: &Token) {
        self.shared.resources().remove(&token.0);
    }

    /// Stops sharing every resource.
    pub fn clear(&self) {
        self.shared.resources().clear();
    }

    /// The MIME type a renderer receives for `token` (the transcode target, if any).
    #[must_use]
    pub fn served_mime(&self, token: &Token) -> Option<String> {
        self.shared
            .resources()
            .get(&token.0)
            .map(|r| r.served_mime().to_owned())
    }

    /// The byte length served for `token`; `None` for transcoded streams.
    #[must_use]
    pub fn served_size(&self, token: &Token) -> Option<u64> {
        let resource = self.shared.resources().get(&token.0)?.clone();
        if resource.transcode.is_some() {
            return None;
        }
        match resource.body {
            Body::File(path) => std::fs::metadata(path).ok().map(|m| m.len()),
            Body::Bytes(bytes) => Some(bytes.len() as u64),
        }
    }

    /// The URL under which a renderer at `renderer` can fetch `token`.
    ///
    /// When bound to all interfaces, the host is the local address that routes to the
    /// renderer, so multi-homed machines hand out a reachable URL.
    ///
    /// # Errors
    ///
    /// Returns `NotFound` for unknown tokens and an error when no route to `renderer` exists.
    pub fn url(&self, token: &Token, renderer: IpAddr) -> io::Result<String> {
        let path = self
            .shared
            .resources()
            .get(&token.0)
            .map(|r| r.path.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown media token"))?;
        let host = if self.addr.ip().is_unspecified() {
            local_addr_for(renderer)?
        } else {
            self.addr.ip()
        };
        Ok(match host {
            IpAddr::V4(v4) => format!("http://{v4}:{}/{path}", self.addr.port()),
            IpAddr::V6(v6) => format!("http://[{v6}]:{}/{path}", self.addr.port()),
        })
    }
}

impl Drop for MediaServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // Wake the blocking accept() with a throwaway connection.
        let wake_ip = match self.addr.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            ip => ip,
        };
        let _ = TcpStream::connect_timeout(
            &SocketAddr::new(wake_ip, self.addr.port()),
            Duration::from_secs(1),
        );
        if let Some(acceptor) = self.acceptor.take() {
            let _ = acceptor.join();
        }
    }
}

fn random_token(counter: &AtomicU64) -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // Fall back to the std per-process random hasher keys mixed with a counter.
        for (i, chunk) in bytes.chunks_mut(8).enumerate() {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(counter.fetch_add(1, Ordering::Relaxed));
            hasher.write_usize(i);
            chunk.copy_from_slice(&hasher.finish().to_le_bytes());
        }
    }
    bytes.iter().fold(String::with_capacity(32), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn file_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

fn image_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

fn accept_loop(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = stream else { continue };
        let Some(conn_guard) = OwnedSlotGuard::try_acquire(shared) else {
            drop(stream);
            continue;
        };
        let shared = Arc::clone(shared);
        // A failed spawn drops the connection and releases its slot; the renderer will retry.
        let _ = thread::Builder::new()
            .name("cast-media-conn".to_owned())
            .spawn(move || {
                let _guard = conn_guard;
                let _ = serve_connection(stream, &shared);
            });
    }
}

/// A parsed HTTP request head.
#[derive(Debug)]
struct Request {
    method: String,
    path: String,
    http11: bool,
    headers: Vec<(String, String)>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn keep_alive(&self) -> bool {
        match self.header("Connection") {
            Some(c) if c.eq_ignore_ascii_case("close") => false,
            Some(c) if c.eq_ignore_ascii_case("keep-alive") => true,
            _ => self.http11,
        }
    }
}

/// Reads at most `remaining` bytes of a single line, returning `InvalidData` if exceeded.
fn read_bounded_line(
    reader: &mut impl BufRead,
    line: &mut String,
    remaining: usize,
) -> io::Result<usize> {
    line.clear();
    let n = reader
        .by_ref()
        .take((remaining + 1) as u64)
        .read_line(line)?;
    if n > remaining {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request head too large",
        ));
    }
    Ok(n)
}

fn read_request(reader: &mut impl BufRead) -> io::Result<Option<Request>> {
    let mut line = String::new();
    let mut total = 0;
    // Skip stray empty lines between pipelined requests.
    loop {
        let n = read_bounded_line(reader, &mut line, MAX_HEAD_BYTES.saturating_sub(total))?;
        if n == 0 {
            return Ok(None);
        }
        total += n;
        if !line.trim().is_empty() {
            break;
        }
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or("/").to_owned();
    let version = parts.next().unwrap_or("HTTP/1.0");
    let http11 = version != "HTTP/1.0";
    let mut headers = Vec::new();
    loop {
        let n = read_bounded_line(reader, &mut line, MAX_HEAD_BYTES.saturating_sub(total))?;
        total += n;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete request head",
            ));
        }
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    let path = target.split(['?', '#']).next().unwrap_or("/").to_owned();
    Ok(Some(Request {
        method,
        path,
        http11,
        headers,
    }))
}

fn serve_connection(stream: TcpStream, shared: &Shared) -> io::Result<()> {
    stream.set_read_timeout(Some(KEEP_ALIVE_TIMEOUT))?;
    stream.set_nodelay(true)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    while let Some(request) = read_request(&mut reader)? {
        let keep = handle(&request, &mut writer, shared)?;
        if !keep || !request.keep_alive() {
            break;
        }
    }
    Ok(())
}

/// A byte range to serve, as decided from a `Range` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteRange {
    /// Serve the whole resource (no or ignorable `Range`).
    Full,
    /// Serve bytes `start..=end`.
    Partial {
        /// First byte offset.
        start: u64,
        /// Last byte offset (inclusive).
        end: u64,
    },
    /// The range lies outside the resource (`416`).
    Unsatisfiable,
}

/// Interprets a `Range` header for a resource of `len` bytes.
///
/// Only the first range of a multi-range request is honored; syntactically invalid
/// headers are ignored as RFC 9110 permits.
#[must_use]
pub fn parse_range(header: Option<&str>, len: u64) -> ByteRange {
    let Some(spec) = header.and_then(|h| h.trim().strip_prefix("bytes=")) else {
        return ByteRange::Full;
    };
    let first = spec.split(',').next().unwrap_or_default().trim();
    let Some((start, end)) = first.split_once('-') else {
        return ByteRange::Full;
    };
    let (start, end) = (start.trim(), end.trim());
    if start.is_empty() {
        let Ok(suffix) = end.parse::<u64>() else {
            return ByteRange::Full;
        };
        if suffix == 0 || len == 0 {
            return ByteRange::Unsatisfiable;
        }
        return ByteRange::Partial {
            start: len.saturating_sub(suffix),
            end: len - 1,
        };
    }
    let Ok(start) = start.parse::<u64>() else {
        return ByteRange::Full;
    };
    let end = if end.is_empty() {
        None
    } else {
        match end.parse::<u64>() {
            Ok(e) if e >= start => Some(e),
            _ => return ByteRange::Full,
        }
    };
    if start >= len {
        return ByteRange::Unsatisfiable;
    }
    ByteRange::Partial {
        start,
        end: end.map_or(len - 1, |e| e.min(len - 1)),
    }
}

/// Parses the start of a DLNA `TimeSeekRange.dlna.org: npt=<start>-[<end>]` header.
#[must_use]
pub fn parse_npt_start(header: &str) -> Option<Duration> {
    let spec = header.trim().strip_prefix("npt=")?;
    let start = spec.split('-').next()?.trim();
    if start.contains(':') {
        return parse_time(start);
    }
    Duration::try_from_secs_f64(start.parse().ok()?).ok()
}

fn write_head(out: &mut impl Write, status: &str, headers: &[(&str, String)]) -> io::Result<()> {
    let mut head = format!("HTTP/1.1 {status}\r\nServer: {SERVER_HEADER}\r\n");
    for (name, value) in headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    head.push_str("\r\n");
    out.write_all(head.as_bytes())
}

fn simple_response(out: &mut impl Write, status: &str, keep_alive: bool) -> io::Result<bool> {
    let connection = if keep_alive { "keep-alive" } else { "close" };
    write_head(
        out,
        status,
        &[
            ("Content-Length", "0".to_owned()),
            ("Connection", connection.to_owned()),
        ],
    )?;
    out.flush()?;
    Ok(keep_alive)
}

/// Serves one request; returns whether the connection may be reused.
fn handle(request: &Request, out: &mut TcpStream, shared: &Shared) -> io::Result<bool> {
    let head_only = match request.method.as_str() {
        "GET" => false,
        "HEAD" => true,
        _ => return simple_response(out, "405 Method Not Allowed", request.keep_alive()),
    };
    let token = request
        .path
        .trim_start_matches('/')
        .split_once('/')
        .map(|(_, rest)| rest.split('.').next().unwrap_or(rest).to_owned());
    let resource = token.and_then(|t| shared.resources().get(&t).cloned());
    let Some(resource) = resource.filter(|r| request.path.trim_start_matches('/') == r.path) else {
        return simple_response(out, "404 Not Found", request.keep_alive());
    };
    let is_image = resource.mime.starts_with("image/");
    let transfer_mode = match request.header("transferMode.dlna.org") {
        Some(mode @ ("Streaming" | "Interactive" | "Background")) => mode.to_owned(),
        _ if is_image => "Interactive".to_owned(),
        _ => "Streaming".to_owned(),
    };
    if let Some(transcode) = resource.transcode {
        let Body::File(path) = &resource.body else {
            return simple_response(out, "500 Internal Server Error", false);
        };
        return stream_transcode(
            request,
            out,
            shared,
            path,
            transcode,
            resource.duration,
            transfer_mode,
            head_only,
        );
    }
    serve_static(request, out, &resource, transfer_mode, head_only)
}

fn serve_static(
    request: &Request,
    out: &mut TcpStream,
    resource: &Resource,
    transfer_mode: String,
    head_only: bool,
) -> io::Result<bool> {
    let keep_alive = request.keep_alive();
    let (mut reader, len): (Box<dyn ReadSeek>, u64) = match &resource.body {
        Body::File(path) => match File::open(path) {
            Ok(file) => {
                let len = file.metadata()?.len();
                (Box::new(file), len)
            }
            Err(_) => return simple_response(out, "404 Not Found", keep_alive),
        },
        Body::Bytes(bytes) => (
            Box::new(io::Cursor::new(Arc::clone(bytes))),
            bytes.len() as u64,
        ),
    };
    let range = parse_range(request.header("Range"), len);
    let mut headers = vec![
        ("Content-Type", resource.mime.clone()),
        ("Accept-Ranges", "bytes".to_owned()),
        ("transferMode.dlna.org", transfer_mode),
        (
            "contentFeatures.dlna.org",
            content_features(&resource.mime, false),
        ),
        ("Cache-Control", "no-cache".to_owned()),
        (
            "Connection",
            if keep_alive { "keep-alive" } else { "close" }.to_owned(),
        ),
    ];
    let (status, start, count) = match range {
        ByteRange::Full => ("200 OK", 0, len),
        ByteRange::Partial { start, end } => {
            headers.push(("Content-Range", format!("bytes {start}-{end}/{len}")));
            ("206 Partial Content", start, end - start + 1)
        }
        ByteRange::Unsatisfiable => {
            headers.push(("Content-Range", format!("bytes */{len}")));
            headers.push(("Content-Length", "0".to_owned()));
            write_head(out, "416 Range Not Satisfiable", &headers)?;
            out.flush()?;
            return Ok(keep_alive);
        }
    };
    headers.push(("Content-Length", count.to_string()));
    write_head(out, status, &headers)?;
    if !head_only {
        reader.seek(SeekFrom::Start(start))?;
        let copied = io::copy(&mut reader.take(count), out)?;
        if copied != count {
            // The file shrank underneath us; the declared length is now a lie.
            return Ok(false);
        }
    }
    out.flush()?;
    Ok(keep_alive)
}

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Kills and reaps the transcoder when the response ends, however it ends.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper; arguments are the request context"
)]
fn stream_transcode(
    request: &Request,
    out: &mut TcpStream,
    shared: &Shared,
    path: &Path,
    transcode: Transcode,
    duration: Option<Duration>,
    transfer_mode: String,
    head_only: bool,
) -> io::Result<bool> {
    let chunked = request.http11;
    let keep_alive = chunked && request.keep_alive();
    let seek = request
        .header("TimeSeekRange.dlna.org")
        .and_then(parse_npt_start);
    let mut headers = vec![
        ("Content-Type", transcode.mime().to_owned()),
        ("Accept-Ranges", "none".to_owned()),
        ("transferMode.dlna.org", transfer_mode),
        (
            "contentFeatures.dlna.org",
            content_features(transcode.mime(), true),
        ),
        ("Cache-Control", "no-cache".to_owned()),
        (
            "Connection",
            if keep_alive { "keep-alive" } else { "close" }.to_owned(),
        ),
    ];
    if chunked {
        headers.push(("Transfer-Encoding", "chunked".to_owned()));
    }
    if let Some(start) = seek {
        let start_secs = start.as_secs_f64();
        let value = match duration {
            Some(d) => format!("npt={start_secs:.3}-{0:.3}/{0:.3}", d.as_secs_f64()),
            None => format!("npt={start_secs:.3}-"),
        };
        headers.push(("TimeSeekRange.dlna.org", value));
    }
    if head_only {
        write_head(out, "200 OK", &headers)?;
        out.flush()?;
        return Ok(keep_alive);
    }
    let Some(_transcode_slot) = SlotGuard::try_acquire(&shared.active_transcodes, MAX_TRANSCODES)
    else {
        return simple_response(out, "503 Service Unavailable", false);
    };
    let mut command = Command::new(&shared.ffmpeg);
    command.args(["-nostdin", "-hide_banner", "-loglevel", "error"]);
    if let Some(start) = seek {
        command
            .arg("-ss")
            .arg(format!("{:.3}", start.as_secs_f64()));
    }
    command
        .arg("-i")
        .arg(path)
        .args(["-map", "0:a:0", "-vn"])
        .args(transcode.codec_args())
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(child) = command.spawn() else {
        return simple_response(out, "500 Internal Server Error", false);
    };
    let mut child = ChildGuard(child);
    let Some(mut stdout) = child.0.stdout.take() else {
        return simple_response(out, "500 Internal Server Error", false);
    };
    write_head(out, "200 OK", &headers)?;
    let mut buffer = vec![0u8; STREAM_CHUNK];
    loop {
        let n = match stdout.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunked {
            write!(out, "{n:x}\r\n")?;
            out.write_all(&buffer[..n])?;
            out.write_all(b"\r\n")?;
        } else {
            out.write_all(&buffer[..n])?;
        }
    }
    if chunked {
        out.write_all(b"0\r\n\r\n")?;
    }
    out.flush()?;
    let success = child.0.wait().is_ok_and(|s| s.success());
    // A failed transcode produced a truncated stream; do not reuse the connection.
    Ok(keep_alive && success)
}
