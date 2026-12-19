//! The media server over real sockets on 127.0.0.1: ranges, HEAD, DLNA headers, transcoding.

// Rust guideline compliant 2026-10-09

mod common;

use std::io::{BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use overture_cast::server::{ByteRange, parse_npt_start, parse_range};
use overture_cast::{MediaServer, ServerConfig, Transcode};

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

/// A file in the temp directory, removed on drop.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, contents: &[u8]) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path = std::env::temp_dir().join(format!(
            "overture-cast-{}-{nanos}-{name}",
            std::process::id()
        ));
        std::fs::write(&path, contents).expect("write temp file");
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn server() -> MediaServer {
    MediaServer::start(ServerConfig {
        bind: LOCALHOST,
        port: 0,
        ..ServerConfig::default()
    })
    .expect("server starts")
}

fn path_of(url: &str) -> &str {
    let rest = url.strip_prefix("http://").expect("http url");
    &rest[rest.find('/').expect("path")..]
}

fn payload() -> Vec<u8> {
    (0..10_000u32).map(|i| (i % 251) as u8).collect()
}

#[test]
fn full_get_with_dlna_headers() {
    let file = TempFile::new("a.flac", &payload());
    let server = server();
    let token = server.add_track(&file.0, "audio/flac", None, None);
    let url = server.url(&token, LOCALHOST).expect("url");
    assert!(
        url.starts_with(&format!(
            "http://127.0.0.1:{}/m/",
            server.local_addr().port()
        )),
        "{url}"
    );
    assert!(url.ends_with(".flac"));
    assert_eq!(server.served_size(&token), Some(10_000));
    assert_eq!(server.served_mime(&token).as_deref(), Some("audio/flac"));

    let response = common::request(
        server.local_addr(),
        &format!(
            "GET {} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
            path_of(&url)
        ),
        false,
    );
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Type"), Some("audio/flac"));
    assert_eq!(response.header("Content-Length"), Some("10000"));
    assert_eq!(response.header("Accept-Ranges"), Some("bytes"));
    assert_eq!(response.header("transferMode.dlna.org"), Some("Streaming"));
    let features = response
        .header("contentFeatures.dlna.org")
        .expect("contentFeatures");
    assert!(features.contains("DLNA.ORG_OP=01"), "{features}");
    assert!(
        response
            .header("Server")
            .is_some_and(|s| s.contains("DLNADOC/1.50"))
    );
    assert_eq!(response.body, payload());
}

#[test]
fn range_requests_return_206() {
    let file = TempFile::new("b.mp3", &payload());
    let server = server();
    let token = server.add_track(&file.0, "audio/mpeg", None, None);
    let path = server.url(&token, LOCALHOST).expect("url");
    let path = path_of(&path);

    let response = common::request(
        server.local_addr(),
        &format!("GET {path} HTTP/1.1\r\nRange: bytes=100-199\r\n\r\n"),
        false,
    );
    assert_eq!(response.status, 206);
    assert_eq!(
        response.header("Content-Range"),
        Some("bytes 100-199/10000")
    );
    assert_eq!(response.header("Content-Length"), Some("100"));
    assert_eq!(response.body, payload()[100..200]);

    let response = common::request(
        server.local_addr(),
        &format!("GET {path} HTTP/1.1\r\nRange: bytes=9990-\r\n\r\n"),
        false,
    );
    assert_eq!(response.status, 206);
    assert_eq!(
        response.header("Content-Range"),
        Some("bytes 9990-9999/10000")
    );
    assert_eq!(response.body, payload()[9990..]);

    let response = common::request(
        server.local_addr(),
        &format!("GET {path} HTTP/1.1\r\nRange: bytes=-5\r\n\r\n"),
        false,
    );
    assert_eq!(response.status, 206);
    assert_eq!(
        response.header("Content-Range"),
        Some("bytes 9995-9999/10000")
    );

    let response = common::request(
        server.local_addr(),
        &format!("GET {path} HTTP/1.1\r\nRange: bytes=20000-\r\n\r\n"),
        false,
    );
    assert_eq!(response.status, 416);
    assert_eq!(response.header("Content-Range"), Some("bytes */10000"));
}

#[test]
fn head_has_headers_but_no_body_and_connection_is_reused() {
    let file = TempFile::new("c.flac", &payload());
    let server = server();
    let token = server.add_track(&file.0, "audio/flac", None, None);
    let path = server.url(&token, LOCALHOST).expect("url");
    let path = path_of(&path).to_owned();

    let mut stream = TcpStream::connect(server.local_addr()).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));

    stream
        .write_all(format!("HEAD {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        .expect("send HEAD");
    let head = common::read_response(&mut reader, true);
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Length"), Some("10000"));
    assert_eq!(head.header("Connection"), Some("keep-alive"));

    // The same connection serves the next request, so HEAD sent no body.
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nRange: bytes=0-3\r\n\r\n").as_bytes())
        .expect("send GET");
    let get = common::read_response(&mut reader, false);
    assert_eq!(get.status, 206);
    assert_eq!(get.body, payload()[..4]);
}

#[test]
fn artwork_unknown_tokens_and_methods() {
    let server = server();
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 0xFF, 0xD9];
    let token = server.add_artwork(jpeg.clone(), "image/jpeg");
    let url = server.url(&token, LOCALHOST).expect("url");
    assert!(url.ends_with(".jpg"));
    let response = common::request(
        server.local_addr(),
        &format!("GET {} HTTP/1.0\r\n\r\n", path_of(&url)),
        false,
    );
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Content-Type"), Some("image/jpeg"));
    assert_eq!(
        response.header("transferMode.dlna.org"),
        Some("Interactive")
    );
    assert_eq!(response.body, jpeg);

    let response = common::request(
        server.local_addr(),
        "GET /m/0123456789abcdef.flac HTTP/1.0\r\n\r\n",
        false,
    );
    assert_eq!(response.status, 404);
    let response = common::request(
        server.local_addr(),
        &format!("POST {} HTTP/1.0\r\n\r\n", path_of(&url)),
        false,
    );
    assert_eq!(response.status, 405);

    server.remove(&token);
    let response = common::request(
        server.local_addr(),
        &format!("GET {} HTTP/1.0\r\n\r\n", path_of(&url)),
        false,
    );
    assert_eq!(response.status, 404);
    assert!(server.url(&token, LOCALHOST).is_err());
}

#[test]
fn tokens_are_unguessable_and_unique() {
    let server = server();
    let a = server.add_artwork(vec![1], "image/png");
    let b = server.add_artwork(vec![1], "image/png");
    assert_ne!(a, b);
    assert_eq!(a.as_str().len(), 32);
    assert!(a.as_str().chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn range_header_parsing() {
    assert_eq!(parse_range(None, 100), ByteRange::Full);
    assert_eq!(
        parse_range(Some("bytes=0-0"), 100),
        ByteRange::Partial { start: 0, end: 0 }
    );
    assert_eq!(
        parse_range(Some("bytes=10-1000"), 100),
        ByteRange::Partial { start: 10, end: 99 }
    );
    assert_eq!(
        parse_range(Some("bytes=10-20, 30-40"), 100),
        ByteRange::Partial { start: 10, end: 20 }
    );
    assert_eq!(
        parse_range(Some("bytes=-200"), 100),
        ByteRange::Partial { start: 0, end: 99 }
    );
    assert_eq!(
        parse_range(Some("bytes=100-"), 100),
        ByteRange::Unsatisfiable
    );
    assert_eq!(parse_range(Some("bytes=-0"), 100), ByteRange::Unsatisfiable);
    assert_eq!(parse_range(Some("bytes=20-10"), 100), ByteRange::Full);
    assert_eq!(parse_range(Some("items=1-2"), 100), ByteRange::Full);
}

#[test]
fn npt_parsing() {
    assert_eq!(
        parse_npt_start("npt=12.5-"),
        Some(Duration::from_millis(12_500))
    );
    assert_eq!(
        parse_npt_start("npt=0:01:30.000-0:03:00.000"),
        Some(Duration::from_secs(90))
    );
    assert_eq!(parse_npt_start("bytes=1-"), None);
}

/// Writes a 16-bit stereo 44.1 kHz WAV file of `millis` of a square wave.
fn wav_bytes(millis: u32) -> Vec<u8> {
    let frames = 44_100 * millis / 1000;
    let data_len = frames * 4;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&44_100u32.to_le_bytes());
    out.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..frames {
        let sample: i16 = if (i / 50) % 2 == 0 { 8000 } else { -8000 };
        out.extend_from_slice(&sample.to_le_bytes());
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[test]
fn transcodes_with_ffmpeg_using_chunked_encoding() {
    let ffmpeg = Path::new("/usr/bin/ffmpeg");
    if !ffmpeg.exists() {
        eprintln!("skipping: {} not installed", ffmpeg.display());
        return;
    }
    let file = TempFile::new("d.wav", &wav_bytes(1000));
    let server = MediaServer::start(ServerConfig {
        bind: LOCALHOST,
        port: 0,
        ffmpeg: ffmpeg.to_path_buf(),
    })
    .expect("server starts");
    let token = server.add_track(
        &file.0,
        "audio/wav",
        Some(Transcode::Flac),
        Some(Duration::from_secs(1)),
    );
    assert_eq!(server.served_mime(&token).as_deref(), Some("audio/flac"));
    assert_eq!(server.served_size(&token), None);
    let url = server.url(&token, LOCALHOST).expect("url");
    assert!(url.ends_with(".flac"));

    let head = common::request(
        server.local_addr(),
        &format!("HEAD {} HTTP/1.1\r\n\r\n", path_of(&url)),
        true,
    );
    assert_eq!(head.status, 200);
    assert_eq!(head.header("Content-Type"), Some("audio/flac"));
    assert!(
        head.header("contentFeatures.dlna.org")
            .is_some_and(|f| f.contains("DLNA.ORG_OP=10;DLNA.ORG_CI=1"))
    );

    let response = common::request(
        server.local_addr(),
        &format!(
            "GET {} HTTP/1.1\r\nConnection: close\r\nTimeSeekRange.dlna.org: npt=0.5-\r\n\r\n",
            path_of(&url)
        ),
        false,
    );
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Transfer-Encoding"), Some("chunked"));
    assert_eq!(response.header("Content-Length"), None);
    assert_eq!(
        response.header("TimeSeekRange.dlna.org"),
        Some("npt=0.500-1.000/1.000")
    );
    assert!(response.body.starts_with(b"fLaC"), "not a FLAC stream");

    let mp3 = server.add_track(&file.0, "audio/wav", Some(Transcode::Mp3), None);
    let url = server.url(&mp3, LOCALHOST).expect("url");
    let response = common::request(
        server.local_addr(),
        &format!("GET {} HTTP/1.0\r\n\r\n", path_of(&url)),
        false,
    );
    assert_eq!(response.status, 200);
    assert_eq!(response.header("Transfer-Encoding"), None);
    assert!(response.body.len() > 1000);
}
