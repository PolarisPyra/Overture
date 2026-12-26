//! Reading tags and audio properties from one file with Lofty, or with `ffprobe` as a fallback.

// Rust guideline compliant 2026-10-09

use std::{
    io::{BufReader, Read, Seek},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use lofty::{
    config::{ParseOptions, ParsingMode},
    file::{AudioFile, FileType, TaggedFile, TaggedFileExt},
    probe::Probe,
    tag::{Accessor, ItemKey, Tag},
};

use crate::{
    models::{MusicBrainz, Track, TrackId, VARIOUS_ARTISTS},
    split::Separators,
};

/// Extensions indexed as audio, lowercase.
///
/// Lofty reads tags of most of them; the rest (`dsf`, `dff`, `tta`, `wma`,
/// `webm`, `mka`, `caf`) are probed with `ffprobe` when it is available.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "flac", "mp3", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac", "alac", "wav", "aif", "aiff",
    "mka", "caf", "ape", "wv", "dsf", "dff", "mpc", "tta", "wma", "webm", "spx",
];

/// Shown when a track names no artist.
pub(crate) const UNKNOWN_ARTIST: &str = "Unknown Artist";

/// Shown when a track names no album.
pub(crate) const UNKNOWN_ALBUM: &str = "Unknown Album";

/// Gain offset from EBU R128 (-23 LUFS) to the ReplayGain reference (-18 LUFS), in dB.
const R128_TO_REPLAYGAIN_DB: f32 = 5.0;

/// How files are read during a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOptions {
    /// How multi-value artist and genre tags are split.
    pub separators: Separators,
    /// The `ffprobe` program used for files Lofty cannot read; `None` skips such files.
    pub ffprobe: Option<PathBuf>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            separators: Separators::default(),
            ffprobe: Some(PathBuf::from("ffprobe")),
        }
    }
}

/// Whether `path` names a file the library indexes as audio.
pub(crate) fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(extension))
        })
}

/// Reads the tags of `path`, or `None` when it is not a readable audio file.
///
/// `mtime` and `size` are stored with the track to detect later changes;
/// `added_at` is when it first appeared.
pub(crate) fn read(
    path: &Path,
    mtime: i64,
    size: i64,
    added_at: i64,
    options: &ScanOptions,
) -> Option<Track> {
    let parse_options = ParseOptions::new()
        .read_cover_art(false)
        .parsing_mode(ParsingMode::Relaxed);
    let mut track = match Probe::open(path).and_then(|probe| probe.options(parse_options).read()) {
        Ok(file) => from_lofty(path, &file, &options.separators),
        Err(_) => from_ffprobe(path, options)?,
    };
    track.mtime = mtime;
    track.size = size;
    track.added_at = added_at;
    track.has_lyrics |= path.with_extension("lrc").is_file();
    (track.duration > Duration::ZERO).then_some(track)
}

/// Reads tags and audio properties from `reader`, the contents of a file named `name`.
///
/// For audio that is not on disk, such as files streamed from a network share: cover
/// art is skipped, so only the tag and header bytes Lofty needs are read. `name` gives
/// the fallback title and the path of the returned track. Returns `None` when Lofty
/// cannot parse the data or it has no duration.
#[must_use]
pub fn read_from_reader<R: Read + Seek>(
    reader: R,
    name: &Path,
    separators: &Separators,
) -> Option<Track> {
    let options = ParseOptions::new().read_cover_art(false);
    let file = lofty::probe::Probe::new(reader)
        .options(options)
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    let track = from_lofty(name, &file, separators);
    (track.duration > Duration::ZERO).then_some(track)
}

/// Trims `value` and returns it unless empty.
fn text(value: &str) -> Option<Arc<str>> {
    let value = value.trim();
    (!value.is_empty()).then(|| Arc::from(value))
}

/// The file name without extension, as a fallback title.
fn file_title(path: &Path) -> Arc<str> {
    Arc::from(
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
    )
}

/// Every non-empty value of `keys` in `tag`, in order.
pub(crate) fn values<'a>(tag: Option<&'a Tag>, keys: &[ItemKey]) -> Vec<&'a str> {
    let Some(tag) = tag else {
        return Vec::new();
    };
    keys.iter()
        .flat_map(|key| tag.get_strings(*key))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect()
}

/// Display text for a multi-value field: the values joined with `; `.
fn joined(values: &[&str]) -> Option<Arc<str>> {
    (!values.is_empty()).then(|| Arc::from(values.join("; ")))
}

/// Builds a track from a file Lofty parsed.
fn from_lofty(path: &Path, file: &TaggedFile, separators: &Separators) -> Track {
    let properties = file.properties();
    let tag = file.primary_tag().or_else(|| file.first_tag());
    let string = |key: ItemKey| tag.and_then(|tag| tag.get_string(key)).and_then(text);
    let number = |key: ItemKey| string(key).and_then(|value| decibels(&value));

    let artist_values = values(tag, &[ItemKey::TrackArtist]);
    let all_artists = values(tag, &[ItemKey::TrackArtist, ItemKey::TrackArtists]);
    let album_artist_values = values(tag, &[ItemKey::AlbumArtist, ItemKey::AlbumArtists]);
    let composer_values = values(tag, &[ItemKey::Composer]);
    let genre_values = values(tag, &[ItemKey::Genre]);
    let compilation = string(ItemKey::FlagCompilation)
        .is_some_and(|flag| matches!(&*flag, "1" | "true" | "True" | "TRUE"));

    let artist = joined(&artist_values)
        .or_else(|| joined(&all_artists))
        .unwrap_or_else(|| Arc::from(UNKNOWN_ARTIST));
    let artists = separators.split_artists(all_artists.iter().copied());
    let album_artist = joined(&album_artist_values).unwrap_or_else(|| {
        if compilation {
            Arc::from(VARIOUS_ARTISTS)
        } else {
            Arc::clone(&artist)
        }
    });
    let album_artists = if album_artist_values.is_empty() {
        separators.split_artists([&*album_artist])
    } else {
        separators.split_artists(album_artist_values.iter().copied())
    };
    let genres = separators.split_genres(genre_values.iter().copied());
    let track_gain = number(ItemKey::ReplayGainTrackGain)
        .or_else(|| r128(string(ItemKey::R128TrackGain).as_deref()));
    let album_gain = number(ItemKey::ReplayGainAlbumGain)
        .or_else(|| r128(string(ItemKey::R128AlbumGain).as_deref()));
    let rating = tag
        .and_then(tagged_rating)
        .or_else(|| fmps_rating(path, file.file_type()));
    let has_lyrics = tag.is_some_and(|tag| {
        tag.get_string(ItemKey::Lyrics).is_some() || tag.get_string(ItemKey::UnsyncLyrics).is_some()
    });

    Track {
        id: TrackId(0),
        path: path.to_path_buf(),
        title: tag
            .and_then(|tag| tag.title())
            .and_then(|title| text(&title))
            .unwrap_or_else(|| file_title(path)),
        album: tag
            .and_then(|tag| tag.album())
            .and_then(|album| text(&album))
            .unwrap_or_else(|| Arc::from(UNKNOWN_ALBUM)),
        genre: joined(&genre_values).unwrap_or_else(|| Arc::from("")),
        year: tag.and_then(year),
        track_no: tag.and_then(Accessor::track),
        disc_no: tag.and_then(Accessor::disk),
        duration: properties.duration(),
        sample_rate: properties.sample_rate(),
        bit_depth: properties.bit_depth(),
        gain_db: track_gain,
        composer: joined(&composer_values).unwrap_or_else(|| Arc::from("")),
        composers: separators
            .split_artists(composer_values.iter().copied())
            .into(),
        performers: separators
            .split_artists(values(tag, &[ItemKey::Performer]))
            .into(),
        comment: tag
            .and_then(|tag| tag.comment())
            .and_then(|comment| text(&comment))
            .unwrap_or_else(|| Arc::from("")),
        disc_subtitle: string(ItemKey::SetSubtitle).unwrap_or_else(|| Arc::from("")),
        bpm: string(ItemKey::Bpm)
            .or_else(|| string(ItemKey::IntegerBpm))
            .and_then(|bpm| bpm.trim().parse::<f32>().ok())
            .filter(|bpm| bpm.is_finite() && *bpm > 0.0),
        album_gain_db: album_gain,
        album_peak: number(ItemKey::ReplayGainAlbumPeak),
        track_peak: number(ItemKey::ReplayGainTrackPeak),
        rating,
        compilation,
        has_lyrics,
        bitrate: properties
            .audio_bitrate()
            .or_else(|| properties.overall_bitrate())
            .filter(|rate| *rate > 0),
        channels: properties.channels(),
        musicbrainz: MusicBrainz {
            recording: string(ItemKey::MusicBrainzRecordingId),
            track: string(ItemKey::MusicBrainzTrackId),
            release: string(ItemKey::MusicBrainzReleaseId),
            release_group: string(ItemKey::MusicBrainzReleaseGroupId),
            artist: string(ItemKey::MusicBrainzArtistId),
            album_artist: string(ItemKey::MusicBrainzReleaseArtistId),
        },
        artist,
        artists: artists.into(),
        album_artist,
        album_artists: album_artists.into(),
        genres: genres.into(),
        ..Track::default()
    }
}

/// The release year, from the date tag or a bare year field.
pub(crate) fn year(tag: &Tag) -> Option<u16> {
    tag.date().map(|date| date.year).or_else(|| {
        [
            ItemKey::Year,
            ItemKey::RecordingDate,
            ItemKey::OriginalReleaseDate,
        ]
        .into_iter()
        .find_map(|key| tag.get_string(key))
        .and_then(leading_year)
    })
}

/// The four-digit year at the start of a date such as `1999-03-01`.
fn leading_year(value: &str) -> Option<u16> {
    value.trim().get(..4).and_then(|value| value.parse().ok())
}

/// A ReplayGain value parsed from text such as `-6.5 dB` or `0.98`.
fn decibels(value: &str) -> Option<f32> {
    let number = value.trim();
    let number = number
        .strip_suffix("dB")
        .or_else(|| number.strip_suffix("db"))
        .or_else(|| number.strip_suffix("DB"))
        .unwrap_or(number)
        .trim();
    number.parse::<f32>().ok().filter(|value| value.is_finite())
}

/// Converts an Opus `R128_*_GAIN` value (Q7.8 dB relative to -23 LUFS) to ReplayGain dB.
fn r128(value: Option<&str>) -> Option<f32> {
    let raw: i16 = value?.trim().parse().ok()?;
    Some(f32::from(raw) / 256.0 + R128_TO_REPLAYGAIN_DB)
}

/// The rating in the generic tag: a Lofty popularimeter or a bare Vorbis `RATING` number.
fn tagged_rating(tag: &Tag) -> Option<u8> {
    tag.get_strings(ItemKey::Popularimeter)
        .find_map(parse_rating)
}

/// Parses a rating to the 0–10 scale.
///
/// Accepts Lofty's `email|stars|count` popularimeter text (whole stars), FMPS
/// fractions (`0.0`–`1.0`), five-star numbers, ten-point numbers, percentages
/// and raw ID3 POPM bytes (`1`–`255`).
pub(crate) fn parse_rating(value: &str) -> Option<u8> {
    let value = value.trim();
    let mut parts = value.split('|');
    if let (Some(_), Some(stars), Some(_)) = (parts.next(), parts.next(), parts.next()) {
        let stars: u8 = stars.trim().parse().ok()?;
        return (1..=5).contains(&stars).then_some(stars * 2);
    }
    let number: f32 = value.parse().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let scaled = if value.contains('.') && number <= 1.0 {
        number * 10.0
    } else if number <= 5.0 {
        number * 2.0
    } else if number <= 10.0 {
        number
    } else if number <= 100.0 {
        number / 10.0
    } else if number <= 255.0 {
        number * 10.0 / 255.0
    } else {
        return None;
    };
    // The value is clamped to 0..=10 first, so the cast cannot truncate.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=10"
    )]
    let rating = scaled.round().clamp(0.0, 10.0) as u8;
    Some(rating)
}

/// The `FMPS_RATING` value (0.0–1.0) of Vorbis-comment and ID3v2 files.
///
/// Lofty's generic tag drops this key, so the file is parsed again for its
/// tags only (no audio properties or pictures).
fn fmps_rating(path: &Path, file_type: FileType) -> Option<u8> {
    let options = ParseOptions::new()
        .read_properties(false)
        .read_cover_art(false)
        .parsing_mode(ParsingMode::Relaxed);
    let mut reader = BufReader::new(std::fs::File::open(path).ok()?);
    let raw: Option<String> = match file_type {
        FileType::Flac => {
            let file = lofty::flac::FlacFile::read_from(&mut reader, options).ok()?;
            file.vorbis_comments()
                .and_then(|tag| tag.get("FMPS_RATING").map(str::to_owned))
        }
        FileType::Vorbis => {
            let file = lofty::ogg::VorbisFile::read_from(&mut reader, options).ok()?;
            file.vorbis_comments().get("FMPS_RATING").map(str::to_owned)
        }
        FileType::Opus => {
            let file = lofty::ogg::OpusFile::read_from(&mut reader, options).ok()?;
            file.vorbis_comments().get("FMPS_RATING").map(str::to_owned)
        }
        FileType::Speex => {
            let file = lofty::ogg::SpeexFile::read_from(&mut reader, options).ok()?;
            file.vorbis_comments().get("FMPS_RATING").map(str::to_owned)
        }
        FileType::Mpeg => {
            let file = lofty::mpeg::MpegFile::read_from(&mut reader, options).ok()?;
            file.id3v2()
                .and_then(|tag| tag.get_user_text("FMPS_Rating").map(str::to_owned))
        }
        _ => None,
    };
    let raw = raw?;
    // FMPS ratings are always fractions; a bare "1" means full marks.
    let number: f32 = raw.trim().parse().ok()?;
    parse_rating(&format!("{:.3}", number.clamp(0.0, 1.0)))
}

/// Reads a file Lofty cannot parse with `ffprobe`, when configured.
fn from_ffprobe(path: &Path, options: &ScanOptions) -> Option<Track> {
    let program = options.ffprobe.as_ref()?;
    let output = Command::new(program)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-i",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_ffprobe(
        path,
        &String::from_utf8_lossy(&output.stdout),
        &options.separators,
    )
}

/// Builds a track from `ffprobe -print_format json -show_format -show_streams` output.
pub(crate) fn parse_ffprobe(path: &Path, json: &str, separators: &Separators) -> Option<Track> {
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    let format = root.get("format")?;
    let stream = root
        .get("streams")
        .and_then(serde_json::Value::as_array)
        .and_then(|streams| {
            streams.iter().find(|stream| {
                stream.get("codec_type").and_then(|kind| kind.as_str()) == Some("audio")
            })
        })?;
    let number = |value: Option<&serde_json::Value>| -> Option<f64> {
        let value = value?;
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
    };
    let seconds = number(format.get("duration"))
        .or_else(|| number(stream.get("duration")))
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)?;
    // Tag keys vary in case between containers, so they are looked up case-insensitively.
    let tags: Vec<(String, String)> = [format.get("tags"), stream.get("tags")]
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_object)
        .flat_map(|map| {
            map.iter().filter_map(|(key, value)| {
                value
                    .as_str()
                    .map(|value| (key.to_lowercase(), value.to_owned()))
            })
        })
        .collect();
    let tag = |key: &str| {
        tags.iter()
            .find(|(name, _)| name == key)
            .and_then(|(_, value)| text(value))
    };
    let integer = |value: Option<f64>| -> Option<u32> {
        let value = value.filter(|value| value.is_finite() && *value >= 0.0)?;
        // Bounded to u32 by the comparison above and the min below.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "range checked"
        )]
        let value = value.min(f64::from(u32::MAX)) as u32;
        Some(value)
    };
    let artist = tag("artist").unwrap_or_else(|| Arc::from(UNKNOWN_ARTIST));
    let album_artist = tag("album_artist")
        .or_else(|| tag("albumartist"))
        .unwrap_or_else(|| Arc::clone(&artist));
    let genre = tag("genre").unwrap_or_else(|| Arc::from(""));
    let composer = tag("composer").unwrap_or_else(|| Arc::from(""));
    let first_number = |value: Option<Arc<str>>| {
        value.and_then(|value| value.split('/').next().and_then(|n| n.trim().parse().ok()))
    };
    Some(Track {
        path: path.to_path_buf(),
        title: tag("title").unwrap_or_else(|| file_title(path)),
        album: tag("album").unwrap_or_else(|| Arc::from(UNKNOWN_ALBUM)),
        artists: separators.split_artists([&*artist]).into(),
        album_artists: separators.split_artists([&*album_artist]).into(),
        genres: separators.split_genres([&*genre]).into(),
        composers: separators.split_artists([&*composer]).into(),
        year: tag("date")
            .or_else(|| tag("year"))
            .and_then(|date| leading_year(&date)),
        track_no: first_number(tag("track")),
        disc_no: first_number(tag("disc")),
        duration: Duration::try_from_secs_f64(seconds).ok()?,
        sample_rate: integer(number(stream.get("sample_rate"))),
        bit_depth: integer(number(stream.get("bits_per_raw_sample")))
            .or_else(|| integer(number(stream.get("bits_per_sample"))))
            .and_then(|bits| u8::try_from(bits).ok())
            .filter(|bits| *bits > 0),
        bitrate: integer(number(stream.get("bit_rate")).or_else(|| number(format.get("bit_rate"))))
            .map(|bits| bits / 1000)
            .filter(|kbps| *kbps > 0),
        channels: integer(number(stream.get("channels")))
            .and_then(|count| u8::try_from(count).ok()),
        gain_db: tag("replaygain_track_gain").and_then(|value| decibels(&value)),
        album_gain_db: tag("replaygain_album_gain").and_then(|value| decibels(&value)),
        track_peak: tag("replaygain_track_peak").and_then(|value| decibels(&value)),
        album_peak: tag("replaygain_album_peak").and_then(|value| decibels(&value)),
        comment: tag("comment").unwrap_or_else(|| Arc::from("")),
        rating: tag("fmps_rating")
            .or_else(|| tag("rating"))
            .and_then(|value| parse_rating(&value)),
        artist,
        album_artist,
        genre,
        composer,
        ..Track::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One second of 8 kHz mono 16-bit silence as a WAV file.
    fn wav() -> Vec<u8> {
        let data = vec![0_u8; 16_000];
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + 16_000_u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&8_000_u32.to_le_bytes());
        bytes.extend_from_slice(&16_000_u32.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&16_000_u32.to_le_bytes());
        bytes.extend_from_slice(&data);
        bytes
    }

    #[test]
    fn reads_tracks_from_any_reader() {
        let track = read_from_reader(
            std::io::Cursor::new(wav()),
            Path::new("Remote Song.wav"),
            &Separators::default(),
        )
        .unwrap();
        assert_eq!(&*track.title, "Remote Song");
        assert_eq!(track.duration, Duration::from_secs(1));
        assert_eq!(track.sample_rate, Some(8_000));
        assert!(
            read_from_reader(
                std::io::Cursor::new(b"not audio".to_vec()),
                Path::new("x.wav"),
                &Separators::default()
            )
            .is_none()
        );
    }

    #[test]
    fn ratings_map_to_ten_points() {
        assert_eq!(parse_rating("foo@bar|4|0"), Some(8));
        assert_eq!(parse_rating("0.7"), Some(7));
        assert_eq!(parse_rating("1.0"), Some(10));
        assert_eq!(parse_rating("3"), Some(6));
        assert_eq!(parse_rating("9"), Some(9));
        assert_eq!(parse_rating("80"), Some(8));
        assert_eq!(parse_rating("255"), Some(10));
        assert_eq!(parse_rating("128"), Some(5));
        assert_eq!(parse_rating("-1"), None);
        assert_eq!(parse_rating("x"), None);
    }

    #[test]
    fn decibels_and_r128_parse() {
        assert_eq!(decibels("-6.5 dB"), Some(-6.5));
        assert_eq!(decibels("0.988"), Some(0.988));
        assert_eq!(r128(Some("-512")), Some(3.0));
        assert_eq!(r128(Some("x")), None);
    }

    #[test]
    fn extensions_are_case_insensitive() {
        assert!(is_audio(Path::new("/a/b.FLAC")));
        assert!(is_audio(Path::new("/a/b.dsf")));
        assert!(!is_audio(Path::new("/a/b.txt")));
    }

    #[test]
    fn ffprobe_json_becomes_a_track() {
        let json = r#"{
            "streams": [
                {"codec_type": "video"},
                {"codec_type": "audio", "sample_rate": "2822400", "channels": 2,
                 "bits_per_raw_sample": "1", "bit_rate": "5644800"}
            ],
            "format": {"duration": "201.5", "bit_rate": "5650000",
                       "tags": {"TITLE": "Song", "ARTIST": "A; B", "track": "3/12",
                                "date": "2004-05-01", "GENRE": "Jazz"}}
        }"#;
        let track =
            parse_ffprobe(Path::new("/m/x.dsf"), json, &Separators::default()).expect("parsed");
        assert_eq!(&*track.title, "Song");
        assert_eq!(track.artists.len(), 2);
        assert_eq!(track.track_no, Some(3));
        assert_eq!(track.year, Some(2004));
        assert_eq!(track.sample_rate, Some(2_822_400));
        assert_eq!(track.bitrate, Some(5644));
        assert_eq!(track.duration, Duration::from_secs_f64(201.5));
        assert_eq!(&*track.genre, "Jazz");
    }

    #[test]
    fn ffprobe_without_duration_is_rejected() {
        let json = r#"{"streams": [{"codec_type": "audio"}], "format": {}}"#;
        assert!(parse_ffprobe(Path::new("/x.wma"), json, &Separators::default()).is_none());
    }
}
