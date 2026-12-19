//! Converting tracks to other audio formats with ffmpeg.
//!
//! [`convert`] runs one ffmpeg process per track and reports progress from
//! its `-progress` output. The audio is encoded into a hidden temporary file
//! next to the target. Tags and cover art are then copied onto that file with
//! Lofty, mapped to the target format's own tag. Only then is the file renamed
//! into place, so a cancelled or failed conversion never leaves a partial
//! file behind.
//!
//! [`target_paths`] names the output files from a pattern such as
//! `{album_artist}/{album}/{track} {title}`, keeping names valid on every file
//! system and distinct within one batch.

// Rust guideline compliant 2026-10-09

use std::{
    collections::HashSet,
    ffi::OsString,
    fmt, fs,
    io::{self, BufRead, BufReader, Cursor, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

use lofty::{
    config::WriteOptions,
    file::{AudioFile, TaggedFileExt},
    picture::{Picture, PictureType},
    tag::{Accessor, ItemKey, Tag},
};

use crate::{artwork::cover_for, models::Track};

/// The pattern offered when nothing was chosen before.
pub const DEFAULT_PATTERN: &str = "{album_artist}/{album}/{track} {title}";
/// Placeholders a pattern may use, with what each stands for.
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("title", "Title"),
    ("artist", "Track artist"),
    ("album_artist", "Album artist"),
    ("album", "Album"),
    ("track", "Track number, two digits"),
    ("disc", "Disc number"),
    ("year", "Year"),
    ("genre", "Genre"),
    ("composer", "Composer"),
    ("filename", "Original file name without extension"),
];
/// How often a running conversion checks whether it was cancelled.
const POLL: Duration = Duration::from_millis(50);
/// FLAC compression level: the slowest and smallest, since conversion runs once.
const FLAC_LEVEL: &str = "8";
/// The family of rates CD audio belongs to; its multiples are converted down within it.
const CD_RATE: u32 = 44_100;
/// Longest file or folder name written, in bytes, below the common 255 byte limit.
const MAX_NAME: usize = 200;
/// Characters not allowed in a file name on at least one common file system.
const RESERVED: &[char] = &['/', '\\', ':', '*', '?', '"', '<', '>', '|'];
/// Error lines of ffmpeg kept for the message of a failed conversion.
const ERROR_LINES: usize = 3;

/// An audio format conversions can produce.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Codec {
    /// FLAC, lossless.
    Flac,
    /// Apple Lossless in an MP4 container.
    Alac,
    /// Uncompressed PCM in a WAV file.
    Wav,
    /// MP3 encoded by LAME.
    Mp3,
    /// Opus in an Ogg container.
    Opus,
    /// Vorbis in an Ogg container.
    Vorbis,
    /// AAC in an MP4 container.
    Aac,
}

impl Codec {
    /// Every codec, lossless ones first.
    pub const ALL: [Self; 7] = [
        Self::Flac,
        Self::Alac,
        Self::Wav,
        Self::Mp3,
        Self::Aac,
        Self::Opus,
        Self::Vorbis,
    ];

    /// The name shown to people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Flac => "FLAC",
            Self::Alac => "ALAC",
            Self::Wav => "WAV",
            Self::Mp3 => "MP3",
            Self::Opus => "Opus",
            Self::Vorbis => "Vorbis",
            Self::Aac => "AAC",
        }
    }

    /// The stable identifier stored in settings.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Alac => "alac",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Vorbis => "vorbis",
            Self::Aac => "aac",
        }
    }

    /// The codec stored as `id`, if any.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|codec| codec.id() == id)
    }

    /// The extension of files it writes, without the dot.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Alac | Self::Aac => "m4a",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Vorbis => "ogg",
        }
    }

    /// Whether it keeps the audio bit for bit.
    #[must_use]
    pub fn lossless(self) -> bool {
        matches!(self, Self::Flac | Self::Alac | Self::Wav)
    }

    /// The qualities offered, best first.
    #[must_use]
    pub fn qualities(self) -> &'static [Quality] {
        match self {
            Self::Flac | Self::Alac | Self::Wav => &[Quality::Lossless],
            Self::Mp3 => &[
                Quality::Vbr(0),
                Quality::Vbr(2),
                Quality::Vbr(4),
                Quality::Kbps(320),
                Quality::Kbps(256),
                Quality::Kbps(192),
                Quality::Kbps(128),
            ],
            Self::Aac => &[
                Quality::Kbps(320),
                Quality::Kbps(256),
                Quality::Kbps(192),
                Quality::Kbps(128),
            ],
            Self::Opus => &[
                Quality::Kbps(256),
                Quality::Kbps(192),
                Quality::Kbps(160),
                Quality::Kbps(128),
                Quality::Kbps(96),
                Quality::Kbps(64),
            ],
            Self::Vorbis => &[
                Quality::Vbr(8),
                Quality::Vbr(6),
                Quality::Vbr(5),
                Quality::Vbr(4),
            ],
        }
    }

    /// The quality chosen when none was before: transparent for most listeners.
    #[must_use]
    pub fn default_quality(self) -> Quality {
        match self {
            Self::Flac | Self::Alac | Self::Wav => Quality::Lossless,
            Self::Mp3 => Quality::Vbr(0),
            Self::Aac => Quality::Kbps(256),
            Self::Opus => Quality::Kbps(160),
            Self::Vorbis => Quality::Vbr(6),
        }
    }

    /// `quality` when this codec offers it, else its default.
    #[must_use]
    pub fn quality_or_default(self, quality: Quality) -> Quality {
        if self.qualities().contains(&quality) {
            quality
        } else {
            self.default_quality()
        }
    }

    /// How `quality` is described for this codec.
    #[must_use]
    pub fn quality_label(self, quality: Quality) -> String {
        match (self, quality) {
            (_, Quality::Lossless) => "Lossless".to_owned(),
            (Self::Mp3, Quality::Vbr(level)) => {
                let approx = match level {
                    0 => 245,
                    1 => 225,
                    2 => 190,
                    3 => 175,
                    4 => 165,
                    _ => 130,
                };
                format!("V{level} VBR (~{approx} kbit/s)")
            }
            (Self::Vorbis, Quality::Vbr(level)) => {
                let approx = match level {
                    0..=4 => 128,
                    5 => 160,
                    6 => 192,
                    7 => 224,
                    8 => 256,
                    _ => 320,
                };
                format!("q{level} VBR (~{approx} kbit/s)")
            }
            (_, Quality::Vbr(level)) => format!("VBR {level}"),
            (_, Quality::Kbps(kbps)) => format!("{kbps} kbit/s"),
        }
    }

    /// The ffmpeg muxer writing its container.
    fn muxer(self) -> &'static str {
        match self {
            Self::Flac => "flac",
            Self::Alac | Self::Aac => "ipod",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Opus => "opus",
            Self::Vorbis => "ogg",
        }
    }
}

impl fmt::Display for Codec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// How much a lossy codec may discard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quality {
    /// Everything is kept.
    Lossless,
    /// Variable bitrate at an encoder quality level: 0 is best for MP3, 10 for Vorbis.
    Vbr(u8),
    /// A target bitrate in kbit/s.
    Kbps(u16),
}

impl Quality {
    /// The stable identifier stored in settings, such as `vbr:0` or `kbps:320`.
    #[must_use]
    pub fn id(self) -> String {
        match self {
            Self::Lossless => "lossless".to_owned(),
            Self::Vbr(level) => format!("vbr:{level}"),
            Self::Kbps(kbps) => format!("kbps:{kbps}"),
        }
    }

    /// The quality stored as `id`, if it is well formed.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        match id.split_once(':') {
            None if id == "lossless" => Some(Self::Lossless),
            Some(("vbr", level)) => level.parse().ok().map(Self::Vbr),
            Some(("kbps", kbps)) => kbps.parse().ok().map(Self::Kbps),
            _ => None,
        }
    }
}

/// Bit depths lossless output can be limited to.
pub const BIT_DEPTHS: [u8; 2] = [16, 24];
/// Sample rates output can be limited to, in Hz.
pub const SAMPLE_RATES: [u32; 3] = [44_100, 48_000, 96_000];

/// What a conversion produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConvertOptions {
    /// Target format.
    pub codec: Codec,
    /// Target quality, one of [`Codec::qualities`].
    pub quality: Quality,
    /// Highest sample rate written; faster sources are resampled, staying within their family.
    pub max_rate: Option<u32>,
    /// Highest bit depth of lossless output; deeper sources are dithered down.
    pub max_bits: Option<u8>,
    /// Whether cover art is embedded, taken from the source or its folder.
    pub embed_art: bool,
    /// Whether existing files are replaced; otherwise they are skipped.
    pub overwrite: bool,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            codec: Codec::Mp3,
            quality: Codec::Mp3.default_quality(),
            max_rate: None,
            max_bits: None,
            embed_art: true,
            overwrite: false,
        }
    }
}

/// Why one track was not converted.
#[derive(Debug)]
pub enum ConvertError {
    /// The user stopped the conversion.
    Cancelled,
    /// The target exists and overwriting is off.
    Exists,
    /// The track streams from a remote provider and has no local file.
    Remote,
    /// The target is the source file itself.
    SameFile,
    /// Reading or writing files failed.
    Io(io::Error),
    /// ffmpeg could not start or failed; holds what it reported.
    Ffmpeg(String),
    /// The tags could not be written to the converted file.
    Tags(String),
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled"),
            Self::Exists => f.write_str("the file already exists"),
            Self::Remote => f.write_str("only local files can be converted"),
            Self::SameFile => f.write_str("the target is the source file"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Ffmpeg(message) => write!(f, "ffmpeg: {message}"),
            Self::Tags(message) => write!(f, "cannot write tags: {message}"),
        }
    }
}

impl std::error::Error for ConvertError {}

impl From<io::Error> for ConvertError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Why a file name pattern is rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatternError {
    /// Nothing is left to name the file.
    Empty,
    /// A `{` without its `}`, or the reverse.
    Unbalanced,
    /// A placeholder that is not one of [`PLACEHOLDERS`].
    Unknown(String),
    /// The pattern leaves the output folder, by being absolute or using `..`.
    Escapes,
}

impl fmt::Display for PatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the pattern names no file"),
            Self::Unbalanced => f.write_str("a { has no matching }"),
            Self::Unknown(name) => write!(f, "{{{name}}} is not a placeholder"),
            Self::Escapes => f.write_str("the pattern must stay inside the output folder"),
        }
    }
}

impl std::error::Error for PatternError {}

/// One piece of a parsed pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    Field(&'static str),
    Separator,
}

/// Splits `pattern` into text, placeholders and folder separators.
fn parse(pattern: &str) -> Result<Vec<Piece>, PatternError> {
    let trimmed = pattern.trim();
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(PatternError::Escapes);
    }
    let mut pieces = Vec::new();
    let mut text = String::new();
    let mut chars = trimmed.chars();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        Some('{') | None => return Err(PatternError::Unbalanced),
                        Some(c) => name.push(c),
                    }
                }
                let field = PLACEHOLDERS
                    .iter()
                    .find(|(known, _)| *known == name.trim())
                    .map(|(known, _)| *known)
                    .ok_or(PatternError::Unknown(name))?;
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(Piece::Field(field));
            }
            '}' => return Err(PatternError::Unbalanced),
            '/' | '\\' => {
                if !text.is_empty() {
                    pieces.push(Piece::Text(std::mem::take(&mut text)));
                }
                pieces.push(Piece::Separator);
            }
            c => text.push(c),
        }
    }
    if !text.is_empty() {
        pieces.push(Piece::Text(text));
    }
    let climbs = pieces
        .split(|piece| *piece == Piece::Separator)
        .any(|segment| {
            let literal = segment.iter().all(|piece| matches!(piece, Piece::Text(_)));
            let text: String = segment
                .iter()
                .filter_map(|piece| match piece {
                    Piece::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            literal && text.trim() == ".."
        });
    if climbs {
        return Err(PatternError::Escapes);
    }
    let names_something = pieces.iter().any(|piece| match piece {
        Piece::Field(_) => true,
        Piece::Text(text) => !text.trim().is_empty(),
        Piece::Separator => false,
    });
    if !names_something {
        return Err(PatternError::Empty);
    }
    Ok(pieces)
}

/// Checks `pattern` without naming any file.
///
/// # Errors
///
/// Returns the first problem found, as described by [`PatternError`].
pub fn check_pattern(pattern: &str) -> Result<(), PatternError> {
    parse(pattern).map(drop)
}

/// The value of placeholder `field` for `track`, empty when unknown.
fn value(field: &str, track: &Track) -> String {
    match field {
        "title" => track.title.to_string(),
        "artist" => track.artist.to_string(),
        "album_artist" => track.album_artist.to_string(),
        "album" => track.album.to_string(),
        "track" => track
            .track_no
            .map(|no| format!("{no:02}"))
            .unwrap_or_default(),
        "disc" => track.disc_no.map(|no| no.to_string()).unwrap_or_default(),
        "year" => track.year.map(|year| year.to_string()).unwrap_or_default(),
        "genre" => track.genre.to_string(),
        "composer" => track.composer.to_string(),
        "filename" => track
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Makes `name` safe as one file or folder name on every common file system.
///
/// Reserved characters become `_`, runs of spaces collapse, and separators
/// left dangling by empty placeholders (as in `"- Title"`) are trimmed, which
/// also turns `..` into nothing. Names are cut to [`MAX_NAME`] bytes on a
/// character boundary.
fn sanitize(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if RESERVED.contains(&c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed
        .trim_start_matches([' ', '.', '-', '_'])
        .trim_end_matches([' ', '.', '-', '_']);
    let mut end = trimmed.len().min(MAX_NAME);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_owned()
}

/// The relative path, without extension, `pieces` give `track`.
fn render(pieces: &[Piece], track: &Track) -> PathBuf {
    let mut path = PathBuf::new();
    for segment in pieces.split(|piece| *piece == Piece::Separator) {
        let raw: String = segment
            .iter()
            .map(|piece| match piece {
                Piece::Text(text) => text.clone(),
                Piece::Field(field) => value(field, track),
                Piece::Separator => String::new(),
            })
            .collect();
        let name = sanitize(&raw);
        if !name.is_empty() {
            path.push(name);
        }
    }
    if path.as_os_str().is_empty() {
        path.push(sanitize(&value("filename", track)));
    }
    if path.as_os_str().is_empty() {
        path.push(format!("Track {}", track.id.0));
    }
    path
}

/// Where each of `tracks` is written: in `folder`, named by `pattern`.
///
/// Tracks that would share a name get " (2)", " (3)" and so on, so no file of
/// the batch overwrites another; names differing only in case count as the
/// same, as they do on case-insensitive file systems.
///
/// # Errors
///
/// Returns why `pattern` is not usable.
pub fn target_paths(
    tracks: &[&Track],
    folder: &Path,
    pattern: &str,
    codec: Codec,
) -> Result<Vec<PathBuf>, PatternError> {
    let pieces = parse(pattern)?;
    let mut taken = HashSet::new();
    Ok(tracks
        .iter()
        .map(|track| {
            let base = folder.join(render(&pieces, track));
            let mut candidate = with_extension(&base, None, codec);
            let mut copy = 2_u32;
            while !taken.insert(candidate.to_string_lossy().to_lowercase()) {
                candidate = with_extension(&base, Some(copy), codec);
                copy += 1;
            }
            candidate
        })
        .collect())
}

/// `base` with the codec's extension, numbered when `copy` is set.
///
/// The extension is appended rather than replacing anything after a dot, since
/// titles such as "Vol. 2" contain dots.
fn with_extension(base: &Path, copy: Option<u32>, codec: Codec) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    if let Some(copy) = copy {
        name.push(format!(" ({copy})"));
    }
    name.push(".");
    name.push(codec.extension());
    PathBuf::from(name)
}

/// The rate to resample `source` to so it does not exceed `max`, if any.
///
/// Rates in the CD family (multiples of 44.1 kHz) stay in it, so 88.2 kHz
/// becomes 44.1 kHz under a 48 kHz limit rather than an uneven 48 kHz.
#[must_use]
pub fn output_rate(source: Option<u32>, max: Option<u32>) -> Option<u32> {
    let (source, max) = (source?, max?);
    if source <= max {
        return None;
    }
    if source % CD_RATE == 0 {
        let mut rate = source;
        while rate > max && rate % 2 == 0 && rate / 2 >= CD_RATE {
            rate /= 2;
        }
        if rate <= max {
            return Some(rate);
        }
    }
    Some(max)
}

/// The bit depth of lossless output: 16 or 24, as deep as the source (16 when unknown) and at most `max`.
#[must_use]
pub fn output_bits(source: Option<u8>, max: Option<u8>) -> u8 {
    let source = if source.unwrap_or(16) > 16 { 24 } else { 16 };
    match max {
        Some(max) if max <= 16 => 16,
        _ => source,
    }
}

/// The ffmpeg arguments converting `track` into `output`.
fn arguments(track: &Track, output: &Path, options: &ConvertOptions) -> Vec<OsString> {
    let mut args: Vec<OsString> = Vec::new();
    let push = |args: &mut Vec<OsString>, values: &[&str]| {
        args.extend(values.iter().map(OsString::from));
    };
    push(
        &mut args,
        &["-hide_banner", "-nostdin", "-v", "error", "-y"],
    );
    if track.start > Duration::ZERO {
        push(&mut args, &["-ss", &seconds(track.start)]);
    }
    args.push("-i".into());
    args.push(track.path.clone().into_os_string());
    if let Some(end) = track.end.filter(|end| *end > track.start) {
        push(&mut args, &["-t", &seconds(end - track.start)]);
    }
    push(
        &mut args,
        &[
            "-map",
            "0:a:0",
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
        ],
    );

    let codec = options.codec;
    let bits = output_bits(track.bit_depth, options.max_bits);
    let dither = codec.lossless() && bits == 16 && track.bit_depth.is_some_and(|bits| bits > 16);
    let mut resample = Vec::new();
    if let Some(rate) = output_rate(track.sample_rate, options.max_rate) {
        resample.push(format!("osr={rate}"));
    }
    if dither {
        resample.push("osf=s16".to_owned());
        resample.push("dither_method=triangular".to_owned());
    }
    if !resample.is_empty() {
        push(
            &mut args,
            &["-af", &format!("aresample={}", resample.join(":"))],
        );
    }

    let quality = codec.quality_or_default(options.quality);
    match codec {
        Codec::Flac => {
            push(
                &mut args,
                &["-c:a", "flac", "-compression_level", FLAC_LEVEL],
            );
            if bits == 16 {
                push(&mut args, &["-sample_fmt", "s16"]);
            } else {
                push(
                    &mut args,
                    &["-sample_fmt", "s32", "-bits_per_raw_sample", "24"],
                );
            }
        }
        Codec::Alac => {
            push(&mut args, &["-c:a", "alac"]);
            if bits == 16 {
                push(&mut args, &["-sample_fmt", "s16p"]);
            } else {
                push(
                    &mut args,
                    &["-sample_fmt", "s32p", "-bits_per_raw_sample", "24"],
                );
            }
        }
        Codec::Wav => push(
            &mut args,
            &["-c:a", if bits == 16 { "pcm_s16le" } else { "pcm_s24le" }],
        ),
        Codec::Mp3 => {
            push(&mut args, &["-c:a", "libmp3lame"]);
            match quality {
                Quality::Vbr(level) => push(&mut args, &["-q:a", &level.to_string()]),
                Quality::Kbps(kbps) => push(&mut args, &["-b:a", &format!("{kbps}k")]),
                Quality::Lossless => {}
            }
        }
        Codec::Opus => {
            push(&mut args, &["-c:a", "libopus", "-vbr", "on"]);
            if let Quality::Kbps(kbps) = quality {
                push(&mut args, &["-b:a", &format!("{kbps}k")]);
            }
        }
        Codec::Vorbis => {
            push(&mut args, &["-c:a", "libvorbis"]);
            if let Quality::Vbr(level) = quality {
                push(&mut args, &["-q:a", &level.to_string()]);
            }
        }
        Codec::Aac => {
            push(&mut args, &["-c:a", "aac"]);
            if let Quality::Kbps(kbps) = quality {
                push(&mut args, &["-b:a", &format!("{kbps}k")]);
            }
        }
    }
    if matches!(codec, Codec::Alac | Codec::Aac) {
        push(&mut args, &["-movflags", "+faststart"]);
    }
    push(
        &mut args,
        &["-f", codec.muxer(), "-progress", "pipe:1", "-nostats"],
    );
    args.push(output.as_os_str().to_owned());
    args
}

/// `duration` as seconds for ffmpeg, to the microsecond.
fn seconds(duration: Duration) -> String {
    format!("{}.{:06}", duration.as_secs(), duration.subsec_micros())
}

/// The encoded position in a line of ffmpeg's `-progress` output.
///
/// Both `out_time_us` and the misnamed `out_time_ms` are microseconds.
fn progress_position(line: &str) -> Option<Duration> {
    let (key, value) = line.split_once('=')?;
    if key != "out_time_us" && key != "out_time_ms" {
        return None;
    }
    value.trim().parse::<u64>().ok().map(Duration::from_micros)
}

/// The hidden file a conversion to `target` writes before it is complete.
///
/// It keeps the real extension so Lofty knows the format when tagging it.
fn partial_path(target: &Path) -> PathBuf {
    let stem = target
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = target
        .extension()
        .map(|extension| extension.to_string_lossy().into_owned())
        .unwrap_or_default();
    target.with_file_name(format!(".{stem}.partial.{extension}"))
}

/// Converts `track` to `target` with the ffmpeg at `ffmpeg`.
///
/// `progress` receives the finished fraction, from 0 to 1, as encoding
/// advances. Setting `cancel` stops ffmpeg within [`POLL`]. Folders on the way
/// to `target` are created.
///
/// # Errors
///
/// Returns why the file was not written; nothing is left behind then.
pub fn convert(
    ffmpeg: &Path,
    track: &Track,
    target: &Path,
    options: &ConvertOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), ConvertError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(ConvertError::Cancelled);
    }
    if track.is_remote() {
        return Err(ConvertError::Remote);
    }
    if same_file(&track.path, target) {
        return Err(ConvertError::SameFile);
    }
    if !options.overwrite && target.exists() {
        return Err(ConvertError::Exists);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let partial = partial_path(target);
    let result = encode(ffmpeg, track, &partial, options, cancel, progress)
        .and_then(|()| {
            if cancel.load(Ordering::Relaxed) {
                return Err(ConvertError::Cancelled);
            }
            copy_tags(track, &partial, options.embed_art).map_err(ConvertError::Tags)
        })
        .and_then(|()| fs::rename(&partial, target).map_err(ConvertError::Io));
    if result.is_err() {
        // The partial file may not exist yet; there is nothing to report then.
        let _ = fs::remove_file(&partial);
    } else {
        progress(1.0);
    }
    result
}

/// Whether `a` and `b` name the same file, also through links.
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Runs ffmpeg writing `output`, reporting progress and honoring `cancel`.
fn encode(
    ffmpeg: &Path,
    track: &Track,
    output: &Path,
    options: &ConvertOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<(), ConvertError> {
    let mut child = Command::new(ffmpeg)
        .args(arguments(track, output, options))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| ConvertError::Ffmpeg(error.to_string()))?;
    let (sender, positions) = mpsc::channel();
    let stdout = child.stdout.take();
    let reader = thread::spawn(move || {
        let Some(stdout) = stdout else { return };
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(position) = progress_position(&line)
                && sender.send(position).is_err()
            {
                return;
            }
        }
    });
    let stderr = child.stderr.take();
    let errors = thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stderr) = stderr {
            // A read error only loses the message, not the outcome.
            let _ = stderr.read_to_string(&mut text);
        }
        text
    });
    let length = track.duration.as_secs_f32();
    let mut report = |position: Duration| {
        if length > 0.0 {
            progress((position.as_secs_f32() / length).clamp(0.0, 1.0));
        }
    };
    let status = loop {
        if cancel.load(Ordering::Relaxed) {
            // Killing fails only when ffmpeg already exited, which is fine.
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let _ = errors.join();
            return Err(ConvertError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if let Ok(position) = positions.recv_timeout(POLL) {
            report(position);
        }
    };
    let _ = reader.join();
    for position in positions.try_iter() {
        report(position);
    }
    let message = errors.join().unwrap_or_default();
    if status.success() {
        return Ok(());
    }
    let lines: Vec<&str> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(ERROR_LINES)..].join("; ");
    Err(ConvertError::Ffmpeg(if tail.is_empty() {
        format!("exited with {status}")
    } else {
        tail
    }))
}

/// Copies the tags and, when `embed_art` is set, the cover of `track` onto `target`.
///
/// Items are mapped to the target's own tag format by Lofty; items it cannot
/// hold are dropped. CUE segments and files Lofty cannot read take their tags
/// from the library instead, since the file's own tags describe the whole disc
/// or are missing.
fn copy_tags(track: &Track, target: &Path, embed_art: bool) -> Result<(), String> {
    let mut output = lofty::read_from_path(target).map_err(|error| error.to_string())?;
    let tag_type = output.primary_tag_type();
    let source = lofty::read_from_path(&track.path).ok();
    let source_tag = source
        .as_ref()
        .and_then(|file| file.primary_tag().or_else(|| file.first_tag()));
    let mut tag = source_tag.map_or_else(
        || Tag::new(tag_type),
        |source| {
            let mut tag = source.clone();
            tag.re_map(tag_type);
            tag
        },
    );
    if track.is_cue_segment() || source_tag.is_none() {
        library_tags(&mut tag, track);
    }
    let mut pictures: Vec<Picture> = tag.pictures().to_vec();
    for picture in &pictures {
        tag.remove_picture_type(picture.pic_type());
    }
    if embed_art {
        if pictures.is_empty()
            && let Some(bytes) = cover_for(&track.path)
            && let Ok(mut picture) = Picture::from_reader(&mut Cursor::new(bytes))
        {
            picture.set_pic_type(PictureType::CoverFront);
            pictures.push(picture);
        }
        for picture in pictures {
            tag.push_picture(picture);
        }
    }
    output.insert_tag(tag);
    output
        .save_to_path(target, WriteOptions::default())
        .map_err(|error| error.to_string())
}

/// Writes what the library knows about `track` into `tag`.
fn library_tags(tag: &mut Tag, track: &Track) {
    for (key, value) in [
        (ItemKey::TrackTitle, &track.title),
        (ItemKey::TrackArtist, &track.artist),
        (ItemKey::AlbumTitle, &track.album),
        (ItemKey::AlbumArtist, &track.album_artist),
        (ItemKey::Genre, &track.genre),
        (ItemKey::Composer, &track.composer),
        (ItemKey::Comment, &track.comment),
    ] {
        tag.remove_key(key);
        if !value.is_empty() {
            tag.insert_text(key, value.to_string());
        }
    }
    tag.remove_key(ItemKey::TrackNumber);
    if let Some(no) = track.track_no {
        tag.set_track(no);
    }
    tag.remove_key(ItemKey::DiscNumber);
    if let Some(no) = track.disc_no {
        tag.set_disk(no);
    }
    tag.remove_key(ItemKey::Year);
    tag.remove_key(ItemKey::RecordingDate);
    if let Some(year) = track.year {
        tag.insert_text(ItemKey::Year, year.to_string());
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Component, sync::Arc};

    use super::*;
    use crate::models::TrackId;

    fn track(id: i64, title: &str, album: &str, no: Option<u32>) -> Track {
        Track {
            id: TrackId(id),
            path: PathBuf::from(format!("/music/source {id}.flac")),
            title: Arc::from(title),
            artist: Arc::from("Artist"),
            album: Arc::from(album),
            album_artist: Arc::from("Album Artist"),
            track_no: no,
            ..Track::default()
        }
    }

    /// Whether every component of `path` below `root` is a plain name.
    fn stays_inside(path: &Path, root: &str) -> bool {
        path.strip_prefix(root).is_ok_and(|relative| {
            relative
                .components()
                .all(|component| matches!(component, Component::Normal(_)))
        })
    }

    fn joined(args: Vec<OsString>) -> String {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn patterns_name_files_inside_the_folder() {
        let one = track(1, "Intro: Part 1/2", "Vol. 2", Some(3));
        let paths = target_paths(&[&one], Path::new("/out"), DEFAULT_PATTERN, Codec::Mp3).unwrap();
        assert_eq!(
            paths,
            vec![PathBuf::from(
                "/out/Album Artist/Vol. 2/03 Intro_ Part 1_2.mp3"
            )]
        );
        let untitled = track(2, "", "", None);
        let paths = target_paths(
            &[&untitled],
            Path::new("/out"),
            "{album}/{track} - {title}",
            Codec::Flac,
        )
        .unwrap();
        assert_eq!(paths, vec![PathBuf::from("/out/source 2.flac")]);
    }

    #[test]
    fn clashing_names_are_numbered() {
        let a = track(1, "Same", "Album", Some(1));
        let b = track(2, "Same", "Album", Some(1));
        let c = track(3, "same", "album", Some(1));
        let paths = target_paths(&[&a, &b, &c], Path::new("/out"), "{title}", Codec::Opus).unwrap();
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/out/Same.opus"),
                PathBuf::from("/out/Same (2).opus"),
                PathBuf::from("/out/same (3).opus"),
            ]
        );
    }

    #[test]
    fn bad_patterns_are_refused() {
        assert_eq!(check_pattern("{title"), Err(PatternError::Unbalanced));
        assert_eq!(check_pattern("title}"), Err(PatternError::Unbalanced));
        assert_eq!(
            check_pattern("{name}"),
            Err(PatternError::Unknown("name".to_owned()))
        );
        assert_eq!(check_pattern("/{title}"), Err(PatternError::Escapes));
        assert_eq!(check_pattern("../{title}"), Err(PatternError::Escapes));
        assert_eq!(check_pattern("  "), Err(PatternError::Empty));
        assert_eq!(check_pattern(DEFAULT_PATTERN), Ok(()));
        let dots = track(1, "..", "..", None);
        let paths =
            target_paths(&[&dots], Path::new("/out"), "{album}/{title}", Codec::Wav).unwrap();
        assert!(stays_inside(&paths[0], "/out"));
    }

    #[test]
    fn rates_and_depths_only_go_down() {
        assert_eq!(output_rate(Some(44_100), Some(48_000)), None);
        assert_eq!(output_rate(Some(96_000), None), None);
        assert_eq!(output_rate(Some(88_200), Some(48_000)), Some(44_100));
        assert_eq!(output_rate(Some(176_400), Some(96_000)), Some(88_200));
        assert_eq!(output_rate(Some(96_000), Some(48_000)), Some(48_000));
        assert_eq!(output_rate(Some(96_000), Some(44_100)), Some(44_100));
        assert_eq!(output_bits(Some(24), Some(16)), 16);
        assert_eq!(output_bits(Some(16), Some(24)), 16);
        assert_eq!(output_bits(Some(32), None), 24);
        assert_eq!(output_bits(None, None), 16);
    }

    #[test]
    fn arguments_select_encoder_quality_and_segment() {
        let mut segment = track(1, "Song", "Album", Some(1));
        segment.cue_no = 2;
        segment.start = Duration::from_millis(61_500);
        segment.end = Some(Duration::from_secs(120));
        segment.sample_rate = Some(96_000);
        segment.bit_depth = Some(24);
        let options = ConvertOptions {
            codec: Codec::Flac,
            quality: Quality::Lossless,
            max_rate: Some(48_000),
            max_bits: Some(16),
            ..ConvertOptions::default()
        };
        let args = joined(arguments(&segment, Path::new("/o.flac"), &options));
        assert!(args.contains("-ss 61.500000 -i /music/source 1.flac -t 58.500000"));
        assert!(args.contains("-af aresample=osr=48000:osf=s16:dither_method=triangular"));
        assert!(args.contains("-c:a flac -compression_level 8 -sample_fmt s16"));
        assert!(args.ends_with("-f flac -progress pipe:1 -nostats /o.flac"));

        let mp3 = ConvertOptions {
            codec: Codec::Mp3,
            quality: Quality::Kbps(320),
            ..ConvertOptions::default()
        };
        let args = joined(arguments(
            &track(2, "a", "b", None),
            Path::new("/o.mp3"),
            &mp3,
        ));
        assert!(args.contains("-c:a libmp3lame -b:a 320k"));
        assert!(!args.contains("-ss"));
        assert!(!args.contains("aresample"));
    }

    #[test]
    fn progress_lines_are_parsed() {
        assert_eq!(
            progress_position("out_time_us=1500000"),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(
            progress_position("out_time_ms=2000000"),
            Some(Duration::from_secs(2))
        );
        assert_eq!(progress_position("out_time=00:00:01.50"), None);
        assert_eq!(progress_position("progress=end"), None);
    }

    #[test]
    fn codecs_round_trip_ids_and_fall_back_to_defaults() {
        for codec in Codec::ALL {
            assert_eq!(Codec::from_id(codec.id()), Some(codec));
            assert!(codec.qualities().contains(&codec.default_quality()));
            for &quality in codec.qualities() {
                assert_eq!(Quality::from_id(&quality.id()), Some(quality));
            }
        }
        assert_eq!(
            Codec::Opus.quality_or_default(Quality::Vbr(0)),
            Quality::Kbps(160)
        );
        assert_eq!(
            Codec::Mp3.quality_label(Quality::Vbr(0)),
            "V0 VBR (~245 kbit/s)"
        );
    }

    /// Converts a generated tone end to end when ffmpeg is installed.
    #[test]
    fn converts_with_tags_and_art_when_ffmpeg_is_installed() {
        let Some(ffmpeg) = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join("ffmpeg"))
                .find(|path| path.is_file())
        }) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("overture-convert-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("tone.flac");
        let status = Command::new(&ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi"])
            .args(["-i", "sine=frequency=440:duration=2"])
            .args(["-metadata", "title=Tone", "-metadata", "artist=Generator"])
            .arg(&source)
            .status()
            .unwrap();
        assert!(status.success());
        fs::write(dir.join("cover.png"), PNG).unwrap();
        let tone = Track {
            id: TrackId(1),
            path: source.clone(),
            title: Arc::from("Tone"),
            duration: Duration::from_secs(2),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            ..Track::default()
        };
        let target = dir.join("out/Tone.mp3");
        let mut seen = Vec::new();
        convert(
            &ffmpeg,
            &tone,
            &target,
            &ConvertOptions::default(),
            &AtomicBool::new(false),
            &mut |fraction| seen.push(fraction),
        )
        .unwrap();
        assert_eq!(seen.last().copied(), Some(1.0));
        let file = lofty::read_from_path(&target).unwrap();
        let tag = file.primary_tag().unwrap();
        assert_eq!(tag.title().as_deref(), Some("Tone"));
        assert_eq!(tag.artist().as_deref(), Some("Generator"));
        assert_eq!(tag.pictures().len(), 1);
        assert!(!partial_path(&target).exists());

        let again = convert(
            &ffmpeg,
            &tone,
            &target,
            &ConvertOptions::default(),
            &AtomicBool::new(false),
            &mut |_| {},
        );
        assert!(matches!(again, Err(ConvertError::Exists)));

        for codec in [Codec::Opus, Codec::Alac, Codec::Vorbis, Codec::Wav] {
            let out = dir.join(format!("out/Tone.{}", codec.extension()));
            let options = ConvertOptions {
                codec,
                quality: codec.default_quality(),
                overwrite: true,
                ..ConvertOptions::default()
            };
            convert(
                &ffmpeg,
                &tone,
                &out,
                &options,
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap_or_else(|error| panic!("{codec}: {error}"));
            let file = lofty::read_from_path(&out).unwrap();
            let tag = file.primary_tag().unwrap();
            assert_eq!(tag.title().as_deref(), Some("Tone"), "{codec}");
        }

        let cancelled_target = dir.join("out/Cancelled.opus");
        let cancelled = convert(
            &ffmpeg,
            &tone,
            &cancelled_target,
            &ConvertOptions {
                codec: Codec::Opus,
                quality: Codec::Opus.default_quality(),
                ..ConvertOptions::default()
            },
            &AtomicBool::new(true),
            &mut |_| {},
        );
        assert!(matches!(cancelled, Err(ConvertError::Cancelled)));
        assert!(!cancelled_target.exists());
        assert!(!partial_path(&cancelled_target).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A 1×1 PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
}
