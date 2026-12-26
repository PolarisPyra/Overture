//! Opening and decoding one track, wherever it comes from.
//!
//! Symphonia decodes everything it supports (with libopus added for Opus).
//! DSD files play natively as DoP when the output allows it. Everything
//! else, including files Symphonia fails to probe and HLS streams, goes
//! through the ffmpeg fallback when ffmpeg is installed.

// Rust guideline compliant 2026-10-09

use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use symphonia::core::{
    audio::SampleBuffer,
    codecs::{CODEC_TYPE_NULL, CodecRegistry, Decoder, DecoderOptions},
    errors::Error as SymphoniaError,
    formats::{FormatOptions, FormatReader, SeekMode, SeekTo},
    io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions, ReadOnlySource},
    meta::MetadataOptions,
    probe::Hint,
    units::Time,
};

use crate::{
    dop::DsdReader,
    engine::AudioError,
    ffmpeg::{Ffmpeg, FfmpegSource},
    format::StreamInfo,
    http::{self, GrowingFile, Headers, Interrupt, Progressive, Remote, Titles},
};

/// Read-ahead of the file reader, in bytes.
///
/// Large enough that a FLAC frame or a handful of MP3 frames come from one
/// read, small enough that opening a file reads almost nothing before the
/// first packet decodes.
const READ_AHEAD: usize = 64 * 1024;

/// Extensions Symphonia cannot read, sent straight to ffmpeg.
const FFMPEG_EXTENSIONS: &[&str] = &[
    "ape", "wv", "wvc", "dsf", "dff", "mpc", "mp+", "mpp", "tta", "wma", "asf", "tak", "shn",
    "ac3", "dts", "ra", "rm", "amr", "spx", "mka", "webm", "m3u8",
];

/// Where a track's audio comes from.
#[derive(Debug, Clone)]
pub enum Input {
    /// A local file.
    File(PathBuf),
    /// An `http` or `https` URL: a file (downloaded while it plays) or a radio stream.
    Url {
        /// The address; `.pls` and `.m3u` playlists are followed.
        url: String,
        /// Extra request headers, such as authorization from the caller's
        /// configuration. The engine never invents credentials.
        headers: Headers,
        /// Where to keep the complete file once downloaded; `None` uses a temporary file.
        cache: Option<PathBuf>,
    },
    /// A local file another component is still writing.
    Growing {
        /// The file being written.
        path: PathBuf,
        /// Its final size, when known.
        expected_len: Option<u64>,
        /// Set by the writer once the file is complete.
        finished: Arc<AtomicBool>,
    },
}

impl Input {
    /// A short description for error messages.
    fn describe(&self) -> String {
        match self {
            Self::File(path) | Self::Growing { path, .. } => path.display().to_string(),
            Self::Url { url, .. } => url.clone(),
        }
    }
}

impl From<PathBuf> for Input {
    fn from(path: PathBuf) -> Self {
        Self::File(path)
    }
}

/// What opening a source may use.
#[derive(Debug, Clone, Default)]
pub(crate) struct OpenContext {
    /// The fallback decoder, when installed.
    pub(crate) ffmpeg: Option<Ffmpeg>,
    /// Whether DSD may be passed through as DoP.
    pub(crate) dop: bool,
    /// Aborts network waits.
    pub(crate) interrupt: Interrupt,
}

impl OpenContext {
    /// A context for offline work (analysis): ffmpeg from `PATH`, no DoP.
    pub(crate) fn offline() -> Self {
        Self {
            ffmpeg: Ffmpeg::locate(),
            dop: false,
            interrupt: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// The decoder behind a [`Source`].
enum Backend {
    Symphonia(Box<SymphoniaDecoder>),
    Ffmpeg(FfmpegSource),
    Dop(DsdReader),
}

/// An open track decoding into interleaved `f32` frames.
pub(crate) struct Source {
    backend: Backend,
    info: StreamInfo,
    /// Frames per second of what [`Source::next`] produces.
    frame_rate: u32,
    channels: u16,
    titles: Option<Titles>,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source")
            .field("info", &self.info)
            .field("frame_rate", &self.frame_rate)
            .finish_non_exhaustive()
    }
}

impl Source {
    /// Opens the local file at `path` and positions it at `start`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Open`] when the file cannot be read and
    /// [`AudioError::Decode`] when it holds no playable audio track.
    pub(crate) fn open(path: &Path, start: Duration) -> Result<Self, AudioError> {
        Self::open_input(
            &Input::File(path.to_path_buf()),
            start,
            &OpenContext::offline(),
        )
    }

    /// Opens `input` and positions it at `start`.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Open`] when the input cannot be read and
    /// [`AudioError::Decode`] when it holds no playable audio track.
    pub(crate) fn open_input(
        input: &Input,
        start: Duration,
        context: &OpenContext,
    ) -> Result<Self, AudioError> {
        let mut source = match input {
            Input::File(path) => Self::open_file(path, context)?,
            Input::Url {
                url,
                headers,
                cache,
            } => Self::open_url(url, headers, cache.as_deref(), context)?,
            Input::Growing {
                path,
                expected_len,
                finished,
            } => {
                let file = GrowingFile::open(
                    path,
                    *expected_len,
                    Arc::clone(finished),
                    Arc::clone(&context.interrupt),
                )
                .map_err(|error| AudioError::Open(error.to_string()))?;
                let hint = extension(path);
                Self::symphonia(Box::new(file), hint.as_deref(), false)?
            }
        };
        if !start.is_zero() {
            source.seek(start)?;
        }
        Ok(source)
    }

    fn open_file(path: &Path, context: &OpenContext) -> Result<Self, AudioError> {
        let extension = extension(path);
        let ext = extension.as_deref().unwrap_or("");
        if context.dop && matches!(ext, "dsf" | "dff") {
            // DST-compressed or damaged files fall through to ffmpeg's PCM path.
            if let Ok(reader) = DsdReader::open(path) {
                return Ok(Self::dop(reader));
            }
        }
        let input = path.to_string_lossy();
        if FFMPEG_EXTENSIONS.contains(&ext)
            && let Some(ffmpeg) = &context.ffmpeg
        {
            return Self::ffmpeg(ffmpeg, &input, &[], false);
        }
        let file = File::open(path).map_err(|error| AudioError::Open(error.to_string()))?;
        match Self::symphonia(Box::new(file), extension.as_deref(), false) {
            Ok(source) => Ok(source),
            Err(error) => match &context.ffmpeg {
                Some(ffmpeg) => Self::ffmpeg(ffmpeg, &input, &[], false).map_err(|_| error),
                None => Err(error),
            },
        }
    }

    fn open_url(
        url: &str,
        headers: &Headers,
        cache: Option<&Path>,
        context: &OpenContext,
    ) -> Result<Self, AudioError> {
        let resolved = http::resolve_stream(url, headers)?;
        let filtered;
        let effective_headers: &[(String, String)] = if http::same_origin(url, &resolved.url) {
            headers
        } else {
            filtered = http::strip_sensitive_headers(headers);
            &filtered
        };
        if resolved.hls {
            let ffmpeg = context
                .ffmpeg
                .as_ref()
                .ok_or_else(|| AudioError::Decode("HLS streams need ffmpeg".into()))?;
            return Self::ffmpeg(ffmpeg, &resolved.url, effective_headers, true);
        }
        let url = resolved.url;
        let (remote, content_type) =
            http::open(&url, effective_headers, cache, Arc::clone(&context.interrupt))?;
        let hint = content_type
            .as_deref()
            .and_then(http::extension_for)
            .map(str::to_owned)
            .or_else(|| url_extension(&url));
        let attempt = match remote {
            Remote::File(file) => Self::symphonia(Box::new(file), hint.as_deref(), false),
            Remote::Live(stream) => {
                let titles = stream.titles();
                let mut source =
                    Self::symphonia(Box::new(ReadOnlySource::new(stream)), hint.as_deref(), true)?;
                source.titles = Some(titles);
                return Ok(source);
            }
        };
        match (attempt, &context.ffmpeg) {
            (Ok(source), _) => Ok(source),
            (Err(error), Some(ffmpeg)) => {
                Self::ffmpeg(ffmpeg, &url, effective_headers, false).map_err(|_| error)
            }
            (Err(error), None) => Err(error),
        }
    }

    fn dop(reader: DsdReader) -> Self {
        let channels = u16::try_from(reader.channels()).unwrap_or(2);
        let info = StreamInfo {
            sample_rate: reader.dsd_rate(),
            channels,
            bits_per_sample: Some(1),
            codec: "dsd",
            duration: Some(reader.duration()),
            dop: true,
        };
        Self {
            frame_rate: reader.dop_rate(),
            channels,
            info,
            backend: Backend::Dop(reader),
            titles: None,
        }
    }

    fn ffmpeg(
        ffmpeg: &Ffmpeg,
        input: &str,
        headers: &[(String, String)],
        live: bool,
    ) -> Result<Self, AudioError> {
        let probe = ffmpeg.probe_with(input, headers)?;
        let (frame_rate, channels) = ffmpeg.output_format(&probe);
        let source = FfmpegSource::open(ffmpeg, input, headers, &probe, Duration::ZERO)?;
        let info = StreamInfo {
            // ffmpeg counts DSD in bytes per second; report the bit rate.
            sample_rate: if probe.is_dsd() {
                probe.sample_rate.saturating_mul(8)
            } else {
                probe.sample_rate
            },
            channels,
            bits_per_sample: probe.bits_per_sample,
            codec: probe.codec,
            duration: if live { None } else { probe.duration },
            dop: false,
        };
        Ok(Self {
            backend: Backend::Ffmpeg(source),
            info,
            frame_rate,
            channels,
            titles: None,
        })
    }

    fn symphonia(
        media: Box<dyn MediaSource>,
        extension: Option<&str>,
        live: bool,
    ) -> Result<Self, AudioError> {
        let decoder = SymphoniaDecoder::open(media, extension, live)?;
        let info = decoder.info;
        Ok(Self {
            backend: Backend::Symphonia(Box::new(decoder)),
            frame_rate: info.sample_rate,
            channels: info.channels,
            info,
            titles: None,
        })
    }

    /// What the track holds.
    pub(crate) fn info(&self) -> StreamInfo {
        self.info
    }

    /// Frames per second of the decoded frames.
    pub(crate) fn frame_rate(&self) -> u32 {
        self.frame_rate
    }

    /// Channels of the decoded frames.
    pub(crate) fn channels(&self) -> u16 {
        self.channels
    }

    /// Whether frames are DoP words that must reach the device untouched.
    pub(crate) fn is_dop(&self) -> bool {
        matches!(self.backend, Backend::Dop(_))
    }

    /// Whether this is an endless stream that cannot seek.
    pub(crate) fn is_live(&self) -> bool {
        self.info.duration.is_none() && self.titles.is_some()
    }

    /// A newly announced stream title, for radio.
    pub(crate) fn take_title(&self) -> Option<String> {
        self.titles.as_ref().and_then(Titles::take)
    }

    /// Moves to `position`, sample-accurately where the format allows.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Decode`] when the source cannot seek.
    pub(crate) fn seek(&mut self, position: Duration) -> Result<(), AudioError> {
        match &mut self.backend {
            Backend::Symphonia(decoder) => decoder.seek(position),
            Backend::Ffmpeg(source) => source.seek(position),
            Backend::Dop(reader) => reader
                .seek(position)
                .map_err(|error| AudioError::Decode(error.to_string())),
        }
    }

    /// Decodes the next frames, appending them interleaved to `out`.
    ///
    /// Returns `false` at the end. Damaged packets are skipped.
    ///
    /// # Errors
    ///
    /// Returns [`AudioError::Decode`] when reading fails for a reason other
    /// than reaching the end.
    pub(crate) fn next(&mut self, out: &mut Vec<f32>) -> Result<bool, AudioError> {
        match &mut self.backend {
            Backend::Symphonia(decoder) => decoder.next(out),
            Backend::Ffmpeg(source) => source.next(out),
            Backend::Dop(reader) => reader
                .next(out)
                .map_err(|error| AudioError::Decode(error.to_string())),
        }
    }
}

/// Describes `input` without playing it.
///
/// # Errors
///
/// Returns [`AudioError::Open`] when the input cannot be read and
/// [`AudioError::Decode`] when it holds no playable audio.
pub fn probe(input: &Input) -> Result<StreamInfo, AudioError> {
    Source::open_input(input, Duration::ZERO, &OpenContext::offline())
        .map(|source| source.info())
        .map_err(|error| match error {
            AudioError::Open(message) => {
                AudioError::Open(format!("{}: {message}", input.describe()))
            }
            other => other,
        })
}

/// The lowercase extension of `path`.
fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}

fn url_extension(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let name = path.rsplit('/').next()?;
    let (_, extension) = name.rsplit_once('.')?;
    (extension.len() <= 5).then(|| extension.to_ascii_lowercase())
}

/// Symphonia's codecs plus libopus.
fn codecs() -> CodecRegistry {
    let mut registry = CodecRegistry::new();
    symphonia::default::register_enabled_codecs(&mut registry);
    registry.register_all::<symphonia_adapter_libopus::OpusDecoder>();
    registry
}

/// A file decoding through Symphonia.
struct SymphoniaDecoder {
    reader: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    samples: Option<SampleBuffer<f32>>,
    /// Frames to drop from the start of the next decoded packets after a seek.
    discard: u64,
    info: StreamInfo,
    live: bool,
}

impl SymphoniaDecoder {
    fn open(
        media: Box<dyn MediaSource>,
        extension: Option<&str>,
        live: bool,
    ) -> Result<Self, AudioError> {
        let stream = MediaSourceStream::new(
            media,
            MediaSourceStreamOptions {
                buffer_len: READ_AHEAD,
            },
        );
        let mut hint = Hint::new();
        if let Some(extension) = extension {
            hint.with_extension(extension);
        }
        let format = FormatOptions {
            enable_gapless: true,
            ..FormatOptions::default()
        };
        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &format, &MetadataOptions::default())
            .map_err(decode_error)?;
        let reader = probed.format;
        let track = reader
            .tracks()
            .iter()
            .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| AudioError::Decode("no audio track".into()))?;
        let track_id = track.id;
        let params = &track.codec_params;
        let registry = codecs();
        let decoder = registry
            .make(params, &DecoderOptions::default())
            .map_err(decode_error)?;
        let duration = match (params.n_frames, params.time_base, params.sample_rate) {
            _ if live => None,
            (Some(frames), Some(base), _) => {
                let time = base.calc_time(frames);
                Duration::try_from_secs_f64(time.frac)
                    .ok()
                    .and_then(|frac| Duration::from_secs(time.seconds).checked_add(frac))
            }
            (Some(frames), None, Some(rate)) if rate > 0 => {
                Duration::try_from_secs_f64(frames as f64 / f64::from(rate)).ok()
            }
            _ => None,
        };
        let info = StreamInfo {
            sample_rate: params.sample_rate.unwrap_or(44_100),
            channels: params
                .channels
                .map_or(2, |channels| u16::try_from(channels.count()).unwrap_or(2))
                .max(1),
            bits_per_sample: params.bits_per_sample,
            codec: registry
                .get_codec(params.codec)
                .map_or("audio", |descriptor| descriptor.short_name),
            duration,
            dop: false,
        };
        Ok(Self {
            reader,
            decoder,
            track_id,
            samples: None,
            discard: 0,
            info,
            live,
        })
    }

    fn seek(&mut self, position: Duration) -> Result<(), AudioError> {
        if self.live {
            return Err(AudioError::Decode("live streams cannot seek".into()));
        }
        let seeked = self
            .reader
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time: Time::from(position.as_secs_f64()),
                    track_id: Some(self.track_id),
                },
            )
            .map_err(decode_error)?;
        self.decoder.reset();
        self.discard = seeked.required_ts.saturating_sub(seeked.actual_ts);
        Ok(())
    }

    fn next(&mut self, out: &mut Vec<f32>) -> Result<bool, AudioError> {
        loop {
            let packet = match self.reader.next_packet() {
                Ok(packet) => packet,
                Err(SymphoniaError::IoError(error))
                    if error.kind() == std::io::ErrorKind::UnexpectedEof =>
                {
                    return Ok(false);
                }
                Err(SymphoniaError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(error) => return Err(decode_error(error)),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(decoded) => decoded,
                Err(SymphoniaError::DecodeError(_)) => continue,
                Err(error) => return Err(decode_error(error)),
            };
            let spec = *decoded.spec();
            let channels = spec.channels.count();
            if channels == 0 || channels != usize::from(self.info.channels) {
                // A stream that changes layout midway (some radio) is remapped by the engine
                // only at open; skip the odd packet instead of misreading it.
                continue;
            }
            let frames = decoded.capacity() as u64;
            let buffer = match &mut self.samples {
                Some(buffer) if buffer.capacity() >= decoded.capacity() * channels => buffer,
                slot => slot.insert(SampleBuffer::new(frames, spec)),
            };
            buffer.copy_interleaved_ref(decoded);
            let mut samples = buffer.samples();
            if self.discard > 0 {
                let frames = (samples.len() / channels) as u64;
                let skip = self.discard.min(frames);
                self.discard -= skip;
                samples = &samples[skip as usize * channels..];
            }
            if !samples.is_empty() {
                out.extend_from_slice(samples);
                return Ok(true);
            }
        }
    }
}

impl MediaSource for Progressive {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        Some(self.len())
    }
}

impl MediaSource for GrowingFile {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        self.expected_len()
    }
}

/// Wraps a Symphonia error for callers of this crate.
fn decode_error(error: SymphoniaError) -> AudioError {
    AudioError::Decode(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_extensions_ignore_queries() {
        assert_eq!(
            url_extension("https://a/b/track.FLAC?token=1").as_deref(),
            Some("flac")
        );
        assert_eq!(url_extension("https://a/stream"), None);
    }

    #[test]
    fn missing_files_fail_to_open() {
        let error =
            Source::open(Path::new("/nonexistent/overture.flac"), Duration::ZERO).unwrap_err();
        assert!(matches!(error, AudioError::Open(_)), "{error}");
    }
}
