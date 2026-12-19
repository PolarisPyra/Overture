//! Decodes real files produced by the system's ffmpeg: Opus through
//! libopus, WavPack and TTA through the ffmpeg fallback, and Opus and MP3
//! served over HTTP (progressive download behind a `.pls` playlist, and an
//! ICY radio stream).
//!
//! The tests need `ffmpeg` on `PATH` (with libopus and libmp3lame) to
//! create their fixtures; without it they return early.

// Rust guideline compliant 2026-10-09

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::Duration,
};

use overture_audio::{Input, measure, probe, waveform};

/// Length of every generated fixture.
const SECONDS: f64 = 3.0;

/// A temporary directory removed when dropped.
struct Fixtures(PathBuf);

impl Fixtures {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("overture-audio-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        Self(dir)
    }

    /// Encodes a stereo 1 kHz sine at half scale into `name`; `None` without ffmpeg.
    fn sine(&self, name: &str, codec: &[&str]) -> Option<PathBuf> {
        let path = self.0.join(name);
        let source =
            format!("aevalsrc=0.5*sin(2*PI*1000*t)|0.5*sin(2*PI*1000*t):s=48000:d={SECONDS}");
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-hide_banner",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                &source,
            ])
            .args(codec)
            .arg(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?;
        status.success().then_some(path)
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn assert_close(actual: Duration, expected: f64, tolerance: f64) {
    let actual = actual.as_secs_f64();
    assert!(
        (actual - expected).abs() <= tolerance,
        "duration {actual} s, expected {expected} s"
    );
}

/// Checks the decoded audio is the half-scale sine all the way through.
fn assert_sine(input: &Input) {
    let peaks = waveform(input, 30).expect("the waveform decodes");
    assert_eq!(peaks.len(), 30);
    // Skip the codec's start-up and the fade at the very end.
    for (index, peak) in peaks[1..29].iter().enumerate() {
        assert!((0.4..0.62).contains(peak), "bucket {index}: peak {peak}");
    }
}

#[test]
fn opus_decodes_through_libopus() {
    let fixtures = Fixtures::new("opus");
    let Some(path) = fixtures.sine("sine.opus", &["-c:a", "libopus", "-b:a", "128k"]) else {
        return;
    };
    let info = probe(&Input::File(path.clone())).expect("the opus file probes");
    assert_eq!(info.codec, "opus");
    assert_eq!(info.sample_rate, 48_000);
    assert_eq!(info.channels, 2);
    assert_close(info.duration.expect("ogg declares a length"), SECONDS, 0.1);
    assert_sine(&Input::File(path.clone()));
    let loudness = measure(&path).expect("the opus file measures");
    // A half-scale sine is -9 dBFS RMS per channel; K-weighting adds 0.7 dB at
    // 1 kHz, two channels add 3 dB and BS.1770 subtracts 0.691: about -6 LUFS.
    assert!((-6.5..-5.5).contains(&loudness.lufs), "{}", loudness.lufs);
}

#[test]
fn wavpack_and_tta_decode_through_ffmpeg() {
    let fixtures = Fixtures::new("fallback");
    for (name, codec, expected) in [
        ("sine.wv", "wavpack", "wavpack"),
        ("sine.tta", "tta", "tta"),
    ] {
        let Some(path) = fixtures.sine(name, &["-c:a", codec]) else {
            return;
        };
        let info = probe(&Input::File(path.clone())).expect("the fallback probes");
        assert_eq!(info.codec, expected);
        assert_eq!((info.sample_rate, info.channels), (48_000, 2));
        assert_close(
            info.duration.expect("the container declares a length"),
            SECONDS,
            0.1,
        );
        assert_sine(&Input::File(path));
    }
}

/// Serves `files` over HTTP with byte ranges; `/radio` is an ICY stream of `radio`.
fn serve(listener: TcpListener, files: Vec<(&'static str, Vec<u8>)>, radio: Vec<u8>) {
    let files = Arc::new(files);
    let radio = Arc::new(radio);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let files = Arc::clone(&files);
            let radio = Arc::clone(&radio);
            thread::spawn(move || {
                let _ = respond(stream, &files, &radio);
            });
        }
    });
}

/// Bytes of audio between ICY metadata blocks.
const METAINT: usize = 4096;

fn respond(mut stream: TcpStream, files: &[(&str, Vec<u8>)], radio: &[u8]) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut range_start = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("range: bytes=") {
            range_start = value.trim().trim_end_matches('-').parse::<usize>().ok();
        }
    }
    if path == "/radio" {
        stream.write_all(
            b"HTTP/1.0 200 OK\r\nContent-Type: audio/mpeg\r\nicy-metaint: 4096\r\n\r\n",
        )?;
        let title = b"StreamTitle='Overture - Test';";
        let blocks = title.len().div_ceil(16);
        for (index, chunk) in radio.chunks(METAINT).enumerate() {
            stream.write_all(chunk)?;
            if chunk.len() == METAINT {
                if index == 0 {
                    let mut meta = vec![0; blocks * 16];
                    meta[..title.len()].copy_from_slice(title);
                    stream.write_all(&[u8::try_from(blocks).unwrap_or(0)])?;
                    stream.write_all(&meta)?;
                } else {
                    stream.write_all(&[0])?;
                }
            }
        }
        return Ok(());
    }
    let Some((_, body)) = files.iter().find(|(name, _)| *name == path) else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    };
    let start = range_start.unwrap_or(0).min(body.len());
    let header = if range_start.is_some() {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
            body.len() - start,
            body.len().saturating_sub(1),
            body.len()
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
            body.len()
        )
    };
    stream.write_all(header.as_bytes())?;
    stream.write_all(&body[start..])?;
    // Drain whatever the client still sends so the close is clean.
    let _ = reader.read(&mut [0; 1]);
    Ok(())
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("the fixture is readable")
}

#[test]
fn http_files_and_radio_streams_decode() {
    let fixtures = Fixtures::new("http");
    let Some(opus) = fixtures.sine("sine.opus", &["-c:a", "libopus"]) else {
        return;
    };
    let Some(mp3) = fixtures.sine("radio.mp3", &["-c:a", "libmp3lame", "-b:a", "128k"]) else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").expect("a local port is free");
    let base = format!(
        "http://{}",
        listener.local_addr().expect("the listener has an address")
    );
    let pls = format!("[playlist]\nNumberOfEntries=1\nFile1={base}/sine.opus\nTitle1=Sine\n");
    serve(
        listener,
        vec![("/sine.opus", read(&opus)), ("/list.pls", pls.into_bytes())],
        read(&mp3),
    );
    // The playlist is followed to the file, which downloads while it decodes.
    let file = Input::Url {
        url: format!("{base}/list.pls"),
        headers: Vec::new(),
        cache: Some(fixtures.0.join("cached.opus")),
    };
    let info = probe(&file).expect("the HTTP file probes");
    assert_eq!(info.codec, "opus");
    assert_close(
        info.duration.expect("the download has a length"),
        SECONDS,
        0.1,
    );
    assert_sine(&file);
    let radio = Input::Url {
        url: format!("{base}/radio"),
        headers: Vec::new(),
        cache: None,
    };
    let info = probe(&radio).expect("the radio stream probes");
    assert_eq!(info.codec, "mp3");
    assert!(info.duration.is_none(), "radio has no length");
}
