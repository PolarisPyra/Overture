//! Fallback decoding through an external ffmpeg process.
//!
//! Formats Symphonia does not read (Monkey's Audio, WavPack, DSD, Musepack,
//! TTA, WMA and anything else that fails to probe) are decoded by ffmpeg,
//! which writes raw little-endian `f32` frames to a pipe. Seeking restarts
//! the process at the new position. Streams are described with ffprobe when
//! it is installed, otherwise by reading what `ffmpeg -i` prints.

// Rust guideline compliant 2026-10-09

use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::Duration,
};

use crate::engine::AudioError;

/// PCM rate DSD is converted to by default (DSD64 divided by 16).
pub const DEFAULT_DSD_RATE: u32 = 176_400;
/// Bytes read from the pipe at a time; 16 KiB is 2048 stereo frames.
const READ_BYTES: usize = 16 * 1024;

/// Where ffmpeg lives and how it converts DSD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ffmpeg {
    /// The `ffmpeg` executable.
    pub ffmpeg: PathBuf,
    /// The `ffprobe` executable, when installed.
    pub ffprobe: Option<PathBuf>,
    /// PCM rate for DSD sources: 176 400 or 88 200 Hz.
    pub dsd_rate: u32,
}

impl Ffmpeg {
    /// Finds `ffmpeg` and `ffprobe` on `PATH`.
    #[must_use]
    pub fn locate() -> Option<Self> {
        let ffmpeg = find_on_path("ffmpeg")?;
        Some(Self::new(ffmpeg))
    }

    /// Uses the ffmpeg at `ffmpeg`, with the ffprobe next to it if there is one.
    #[must_use]
    pub fn new(ffmpeg: PathBuf) -> Self {
        let ffprobe = ffmpeg
            .parent()
            .map(|dir| dir.join(probe_name(&ffmpeg)))
            .filter(|path| path.is_file())
            .or_else(|| find_on_path("ffprobe"));
        Self {
            ffmpeg,
            ffprobe,
            dsd_rate: DEFAULT_DSD_RATE,
        }
    }

    /// Describes the first audio stream of `input` (a path or URL).
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Open`] when the tools cannot run and
    /// [`AudioError::Decode`] when the input holds no audio.
    pub fn probe(&self, input: &str) -> Result<Probe, AudioError> {
        self.probe_with(input, &[])
    }

    /// Like [`Ffmpeg::probe`], sending `headers` when `input` is a URL.
    pub(crate) fn probe_with(
        &self,
        input: &str,
        headers: &[(String, String)],
    ) -> Result<Probe, AudioError> {
        let whitelist = protocol_whitelist_args(input);
        if let Some(ffprobe) = &self.ffprobe {
            let output = Command::new(ffprobe)
                .args(whitelist)
                .args(header_args(headers))
                .args(["-v", "error", "-select_streams", "a:0", "-show_entries"])
                .arg("stream=codec_name,sample_rate,channels,bits_per_raw_sample,bits_per_sample:format=duration")
                .args(["-of", "default=noprint_wrappers=1"])
                .arg("-i")
                .arg(input)
                .stdin(Stdio::null())
                .output()
                .map_err(|error| AudioError::Open(format!("ffprobe: {error}")))?;
            if let Some(probe) = parse_ffprobe(&String::from_utf8_lossy(&output.stdout)) {
                return Ok(probe);
            }
        }
        let output = Command::new(&self.ffmpeg)
            .args(["-hide_banner", "-nostdin"])
            .args(whitelist)
            .args(header_args(headers))
            .arg("-i")
            .arg(input)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| AudioError::Open(format!("ffmpeg: {error}")))?;
        parse_ffmpeg_info(&String::from_utf8_lossy(&output.stderr))
            .ok_or_else(|| AudioError::Decode(format!("ffmpeg finds no audio in {input}")))
    }

    /// The rate and channels ffmpeg is asked to deliver for `probe`.
    pub(crate) fn output_format(&self, probe: &Probe) -> (u32, u16) {
        let rate = if probe.is_dsd() {
            self.dsd_rate
        } else {
            probe.sample_rate
        };
        (rate, probe.channels.max(1))
    }
}

/// What ffprobe or ffmpeg report about an audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    /// Short codec name, such as `ape` or `dsd_lsbf_planar`.
    pub codec: &'static str,
    /// Native sample rate.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u16,
    /// Bits per sample when the codec declares them.
    pub bits_per_sample: Option<u32>,
    /// Length, when known.
    pub duration: Option<Duration>,
}

impl Probe {
    /// Whether the stream is 1-bit DSD.
    #[must_use]
    pub fn is_dsd(&self) -> bool {
        self.codec.starts_with("dsd")
    }
}

/// A running ffmpeg process decoding one input.
#[derive(Debug)]
pub(crate) struct FfmpegSource {
    config: Ffmpeg,
    input: String,
    headers: Vec<(String, String)>,
    child: Child,
    stdout: ChildStdout,
    channels: usize,
    rate: u32,
    bytes: Vec<u8>,
    /// Bytes of an incomplete sample carried to the next read.
    carry: usize,
    produced: u64,
}

impl FfmpegSource {
    /// Starts decoding `input` from `start`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Open`] when ffmpeg cannot be started.
    pub(crate) fn open(
        config: &Ffmpeg,
        input: &str,
        headers: &[(String, String)],
        probe: &Probe,
        start: Duration,
    ) -> Result<Self, AudioError> {
        let (rate, channels) = config.output_format(probe);
        let (child, stdout) = spawn(config, input, headers, rate, channels, start)?;
        Ok(Self {
            config: config.clone(),
            input: input.to_owned(),
            headers: headers.to_vec(),
            child,
            stdout,
            channels: usize::from(channels),
            rate,
            bytes: vec![0; READ_BYTES],
            carry: 0,
            produced: 0,
        })
    }

    /// Restarts decoding at `position`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Open`] when ffmpeg cannot be restarted.
    pub(crate) fn seek(&mut self, position: Duration) -> Result<(), AudioError> {
        let channels = u16::try_from(self.channels).unwrap_or(2);
        let (child, stdout) = spawn(
            &self.config,
            &self.input,
            &self.headers,
            self.rate,
            channels,
            position,
        )?;
        stop(&mut self.child);
        self.child = child;
        self.stdout = stdout;
        self.carry = 0;
        self.produced = 0;
        Ok(())
    }

    /// Appends the next frames to `out`; returns `false` at the end.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Decode`] when ffmpeg fails before producing audio.
    pub(crate) fn next(&mut self, out: &mut Vec<f32>) -> Result<bool, AudioError> {
        let frame_bytes = 4 * self.channels;
        loop {
            let read = match self.stdout.read(&mut self.bytes[self.carry..]) {
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(AudioError::Decode(error.to_string())),
            };
            if read == 0 {
                let status = self
                    .child
                    .wait()
                    .map_err(|error| AudioError::Decode(error.to_string()))?;
                if !status.success() && self.produced == 0 {
                    return Err(AudioError::Decode(format!(
                        "ffmpeg could not decode {}",
                        self.input
                    )));
                }
                return Ok(false);
            }
            let filled = self.carry + read;
            let whole = filled / frame_bytes * frame_bytes;
            if whole == 0 {
                self.carry = filled;
                continue;
            }
            out.extend(
                self.bytes[..whole]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|bytes| f32::from_le_bytes(*bytes)),
            );
            self.bytes.copy_within(whole..filled, 0);
            self.carry = filled - whole;
            self.produced += (whole / frame_bytes) as u64;
            return Ok(true);
        }
    }
}

impl Drop for FfmpegSource {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

fn stop(child: &mut Child) {
    // The process may have exited already; either way it must not linger.
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn(
    config: &Ffmpeg,
    input: &str,
    headers: &[(String, String)],
    rate: u32,
    channels: u16,
    start: Duration,
) -> Result<(Child, ChildStdout), AudioError> {
    let mut command = Command::new(&config.ffmpeg);
    command.args(["-nostdin", "-hide_banner", "-v", "error"]);
    command.args(protocol_whitelist_args(input));
    command.args(header_args(headers));
    if !start.is_zero() {
        command
            .arg("-ss")
            .arg(format!("{:.6}", start.as_secs_f64()));
    }
    command
        .arg("-i")
        .arg(input)
        .args([
            "-map",
            "0:a:0",
            "-vn",
            "-f",
            "f32le",
            "-acodec",
            "pcm_f32le",
        ])
        .arg("-ac")
        .arg(channels.to_string())
        .arg("-ar")
        .arg(rate.to_string())
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| AudioError::Open(format!("cannot start ffmpeg: {error}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AudioError::Open("ffmpeg has no output pipe".into()))?;
    Ok((child, stdout))
}

/// Restricts remote URL inputs to network protocols so playlists/HLS cannot read local files.
fn protocol_whitelist_args(input: &str) -> &'static [&'static str] {
    if crate::http::is_http_url(input) {
        &["-protocol_whitelist", "http,https,tcp,tls,crypto"]
    } else {
        &[]
    }
}

/// The `-headers` option carrying `headers` to an HTTP input, if any.
fn header_args(headers: &[(String, String)]) -> Vec<String> {
    let joined: String = headers
        .iter()
        .filter(|(name, value)| {
            !name.is_empty()
                && !name.contains(['\r', '\n', '\0', ':'])
                && !value.contains(['\r', '\n', '\0'])
        })
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect();
    if joined.is_empty() {
        Vec::new()
    } else {
        vec!["-headers".to_owned(), joined]
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn probe_name(ffmpeg: &Path) -> OsString {
    let name = ffmpeg
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    OsString::from(name.replacen("ffmpeg", "ffprobe", 1))
}

/// Codec names this crate knows, so they can be reported as `&'static str`.
const CODECS: &[&str] = &[
    "aac",
    "ac3",
    "alac",
    "ape",
    "dsd_lsbf",
    "dsd_lsbf_planar",
    "dsd_msbf",
    "dsd_msbf_planar",
    "dst",
    "dts",
    "eac3",
    "flac",
    "mlp",
    "mp2",
    "mp3",
    "musepack7",
    "musepack8",
    "opus",
    "pcm_s16be",
    "pcm_s16le",
    "pcm_s24be",
    "pcm_s24le",
    "pcm_s32le",
    "pcm_f32le",
    "pcm_u8",
    "speex",
    "truehd",
    "tta",
    "vorbis",
    "wavpack",
    "wmalossless",
    "wmapro",
    "wmav1",
    "wmav2",
    "wmavoice",
    "tak",
    "shorten",
    "ra_144",
    "ra_288",
    "cook",
    "atrac3",
    "amr_nb",
    "amr_wb",
];

fn codec_name(name: &str) -> &'static str {
    CODECS
        .iter()
        .copied()
        .find(|known| *known == name)
        .unwrap_or("ffmpeg")
}

/// Reads `key=value` lines printed by ffprobe.
pub(crate) fn parse_ffprobe(text: &str) -> Option<Probe> {
    let mut codec = None;
    let mut rate = None;
    let mut channels = None;
    let mut bits = None;
    let mut duration = None;
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        match key {
            "codec_name" => codec = Some(codec_name(value)),
            "sample_rate" => rate = value.parse::<u32>().ok().filter(|rate| *rate > 0),
            "channels" => channels = value.parse::<u16>().ok().filter(|channels| *channels > 0),
            "bits_per_raw_sample" | "bits_per_sample" => {
                if let Ok(value) = value.parse::<u32>()
                    && value > 0
                {
                    bits = Some(value);
                }
            }
            "duration" => {
                duration = value
                    .parse::<f64>()
                    .ok()
                    .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            }
            _ => {}
        }
    }
    let codec = codec?;
    let bits = if codec.starts_with("dsd") {
        Some(1)
    } else {
        bits
    };
    Some(Probe {
        codec,
        sample_rate: rate?,
        channels: channels.unwrap_or(2),
        bits_per_sample: bits,
        duration,
    })
}

/// Reads the stream description `ffmpeg -i` prints to stderr.
pub(crate) fn parse_ffmpeg_info(text: &str) -> Option<Probe> {
    let duration = text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("Duration: ")?;
        let stamp = rest.split(',').next()?.trim();
        let mut parts = stamp.split(':');
        let hours: f64 = parts.next()?.parse().ok()?;
        let minutes: f64 = parts.next()?.parse().ok()?;
        let seconds: f64 = parts.next()?.parse().ok()?;
        Duration::try_from_secs_f64(hours * 3600.0 + minutes * 60.0 + seconds).ok()
    });
    let stream = text.lines().find_map(|line| {
        let line = line.trim();
        line.starts_with("Stream #").then_some(())?;
        line.split_once("Audio: ").map(|(_, rest)| rest)
    })?;
    let fields: Vec<&str> = stream.split(',').map(str::trim).collect();
    let codec = codec_name(fields.first()?.split_whitespace().next()?);
    let rate = fields
        .iter()
        .find_map(|field| field.strip_suffix(" Hz")?.trim().parse::<u32>().ok())?;
    let channels = fields.get(2).map_or(2, |layout| channel_count(layout));
    let bits = fields.get(3).and_then(|format| {
        let digits: String = format.chars().filter(char::is_ascii_digit).collect();
        digits
            .parse::<u32>()
            .ok()
            .filter(|bits| *bits > 0 && *bits <= 64)
    });
    Some(Probe {
        codec,
        sample_rate: rate,
        channels,
        bits_per_sample: if codec.starts_with("dsd") {
            Some(1)
        } else {
            bits
        },
        duration,
    })
}

fn channel_count(layout: &str) -> u16 {
    let layout = layout.split('(').next().unwrap_or(layout).trim();
    match layout {
        "mono" => 1,
        "stereo" | "downmix" => 2,
        "2.1" | "3.0" => 3,
        "quad" | "4.0" | "3.1" => 4,
        "5.0" | "4.1" => 5,
        "5.1" | "6.0" => 6,
        "6.1" | "7.0" => 7,
        "7.1" => 8,
        other => other
            .strip_suffix(" channels")
            .and_then(|count| count.trim().parse().ok())
            .unwrap_or(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ffprobe_output() {
        let text = "codec_name=wavpack\nsample_rate=96000\nchannels=2\nbits_per_sample=0\nbits_per_raw_sample=24\nduration=12.500000\n";
        let probe = parse_ffprobe(text).unwrap();
        assert_eq!(probe.codec, "wavpack");
        assert_eq!(
            (probe.sample_rate, probe.channels, probe.bits_per_sample),
            (96_000, 2, Some(24))
        );
        assert_eq!(probe.duration, Some(Duration::from_millis(12_500)));
        assert!(parse_ffprobe("duration=N/A\n").is_none());
    }

    #[test]
    fn reads_ffmpeg_banner() {
        let text = "Input #0, ape, from 'a.ape':\n  Duration: 00:03:21.45, start: 0.000000, bitrate: 905 kb/s\n  Stream #0:0: Audio: ape (APE  / 0x2045), 44100 Hz, stereo, s16p\n";
        let probe = parse_ffmpeg_info(text).unwrap();
        assert_eq!(probe.codec, "ape");
        assert_eq!(
            (probe.sample_rate, probe.channels, probe.bits_per_sample),
            (44_100, 2, Some(16))
        );
        assert_eq!(probe.duration, Some(Duration::from_millis(201_450)));
        let dsd = "  Stream #0:0: Audio: dsd_lsbf_planar, 352800 Hz, 5.1(side), fltp, 16934 kb/s\n";
        let probe = parse_ffmpeg_info(dsd).unwrap();
        assert!(probe.is_dsd());
        assert_eq!((probe.channels, probe.bits_per_sample), (6, Some(1)));
        assert!(parse_ffmpeg_info("Stream #0:0: Video: h264").is_none());
    }

    #[test]
    fn dsd_is_converted_at_the_configured_rate() {
        let mut config = Ffmpeg::new(PathBuf::from("/nonexistent/ffmpeg"));
        let probe =
            parse_ffmpeg_info("Stream #0:0: Audio: dsd_msbf, 352800 Hz, stereo, fltp").unwrap();
        assert_eq!(config.output_format(&probe), (DEFAULT_DSD_RATE, 2));
        config.dsd_rate = 88_200;
        assert_eq!(config.output_format(&probe).0, 88_200);
    }
}
