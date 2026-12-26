//! CUE sheets: one audio file (or several) split into virtual tracks by time offsets.

// Rust guideline compliant 2026-10-09

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use crate::{models::Track, split::Separators};

/// CUE frames per second: positions are written `mm:ss:ff` with 75 frames a second.
const FRAMES_PER_SECOND: u64 = 75;

/// A parsed CUE sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueSheet {
    /// Album title (`TITLE` before the first track).
    pub title: Option<String>,
    /// Album artist (`PERFORMER` before the first track).
    pub performer: Option<String>,
    /// Album composer (`SONGWRITER` before the first track).
    pub songwriter: Option<String>,
    /// `REM GENRE`.
    pub genre: Option<String>,
    /// `REM DATE`.
    pub date: Option<String>,
    /// `REM COMMENT`.
    pub comment: Option<String>,
    /// `REM DISCNUMBER`.
    pub disc: Option<u32>,
    /// The audio files the sheet describes, in order.
    pub files: Vec<CueFile>,
}

/// One `FILE` entry of a CUE sheet and its tracks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueFile {
    /// File name as written, usually relative to the sheet.
    pub name: String,
    /// The tracks inside this file.
    pub tracks: Vec<CueTrack>,
}

/// One `TRACK` entry of a CUE sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueTrack {
    /// Track number.
    pub number: u32,
    /// `TITLE`.
    pub title: Option<String>,
    /// `PERFORMER`.
    pub performer: Option<String>,
    /// `SONGWRITER`.
    pub songwriter: Option<String>,
    /// `ISRC`.
    pub isrc: Option<String>,
    /// `INDEX 01`: where the track starts in its file.
    pub start: Duration,
    /// `INDEX 00`: where the pregap before it starts, if given.
    pub pregap: Option<Duration>,
}

/// Decodes CUE sheet bytes: UTF-8 (with or without BOM), else Latin-1.
#[must_use]
pub fn decode(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        // Latin-1 maps every byte to the code point of the same value.
        Err(_) => bytes.iter().map(|&byte| char::from(byte)).collect(),
    }
}

/// Reads and parses the CUE sheet at `path`.
///
/// # Errors
///
/// Returns the I/O error when the file cannot be read.
pub fn read_cue(path: &Path) -> io::Result<CueSheet> {
    Ok(parse(&decode(&fs::read(path)?)))
}

/// Splits a CUE line into its command and arguments, honoring double quotes.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for character in line.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

/// Parses an `mm:ss:ff` position.
fn position(text: &str) -> Option<Duration> {
    let mut parts = text.split(':');
    let minutes: u64 = parts.next()?.trim().parse().ok()?;
    let seconds: u64 = parts.next()?.trim().parse().ok()?;
    let frames: u64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || seconds >= 60 || frames >= FRAMES_PER_SECOND {
        return None;
    }
    let total_secs = minutes.checked_mul(60)?.checked_add(seconds)?;
    Duration::from_secs(total_secs)
        .checked_add(Duration::from_millis(frames * 1000 / FRAMES_PER_SECOND))
}

/// Parses CUE sheet text. Unknown commands are ignored.
#[must_use]
pub fn parse(text: &str) -> CueSheet {
    let mut sheet = CueSheet::default();
    for line in text.lines() {
        let words = words(line.trim());
        let Some(command) = words.first() else {
            continue;
        };
        let argument = words.get(1).cloned().filter(|value| !value.is_empty());
        let track = sheet
            .files
            .last_mut()
            .and_then(|file| file.tracks.last_mut());
        match command.to_ascii_uppercase().as_str() {
            "FILE" => {
                if let Some(name) = argument {
                    sheet.files.push(CueFile {
                        name,
                        tracks: Vec::new(),
                    });
                }
            }
            "TRACK" => {
                let number = argument.and_then(|value| value.parse().ok()).unwrap_or(0);
                if let Some(file) = sheet.files.last_mut() {
                    file.tracks.push(CueTrack {
                        number,
                        ..CueTrack::default()
                    });
                }
            }
            "TITLE" => match track {
                Some(track) => track.title = argument,
                None => sheet.title = argument,
            },
            "PERFORMER" => match track {
                Some(track) => track.performer = argument,
                None => sheet.performer = argument,
            },
            "SONGWRITER" => match track {
                Some(track) => track.songwriter = argument,
                None => sheet.songwriter = argument,
            },
            "ISRC" => {
                if let Some(track) = track {
                    track.isrc = argument;
                }
            }
            "INDEX" => {
                let at = words.get(2).and_then(|value| position(value));
                if let (Some(track), Some(at)) = (track, at) {
                    match argument
                        .as_deref()
                        .and_then(|value| value.parse::<u32>().ok())
                    {
                        Some(0) => track.pregap = Some(at),
                        Some(1) => track.start = at,
                        _ => {}
                    }
                }
            }
            "REM" if track.is_none() => {
                let value = words
                    .get(2..)
                    .map(|rest| rest.join(" "))
                    .filter(|value| !value.is_empty());
                match argument.as_deref().map(str::to_ascii_uppercase).as_deref() {
                    Some("GENRE") => sheet.genre = value,
                    Some("DATE") => sheet.date = value,
                    Some("COMMENT") => sheet.comment = value,
                    Some("DISCNUMBER") => {
                        sheet.disc = value.and_then(|value| value.trim().parse().ok());
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    sheet
}

/// Finds the audio file a `FILE` entry names, relative to the sheet's folder.
///
/// Rippers often keep the sheet after converting `.wav` to `.flac`, so when
/// the named file is missing a file with the same stem and an audio extension is used.
#[must_use]
pub fn resolve(sheet_path: &Path, name: &str) -> Option<PathBuf> {
    let folder = sheet_path.parent()?;
    let normalized = name.replace('\\', "/");
    if normalized.is_empty() || normalized.contains(':') {
        return None;
    }
    let rel = Path::new(&normalized);
    if !rel
        .components()
        .all(|component| matches!(component, std::path::Component::Normal(_)))
    {
        return None;
    }
    let named = folder.join(rel);
    if named.is_file() {
        return Some(named);
    }
    let stem = rel.file_stem()?.to_string_lossy().to_lowercase();
    fs::read_dir(folder)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|candidate| {
            crate::tags::is_audio(candidate)
                && candidate
                    .file_stem()
                    .is_some_and(|other| other.to_string_lossy().to_lowercase() == stem)
        })
}

/// Splits `whole`, the track read from the file of `sheet.files[file]`, into its CUE tracks.
///
/// Each virtual track inherits the file's audio properties and tags, with the
/// sheet's titles, performers, genre and date taking precedence. Tracks are
/// numbered by their CUE number (`cue_no`), which is never 0.
#[must_use]
pub fn split_tracks(
    sheet: &CueSheet,
    file: usize,
    whole: &Track,
    separators: &Separators,
) -> Vec<Track> {
    let Some(entry) = sheet.files.get(file) else {
        return Vec::new();
    };
    let album_artist = sheet
        .performer
        .as_deref()
        .map(Arc::from)
        .unwrap_or_else(|| Arc::clone(&whole.album_artist));
    let year = sheet
        .date
        .as_deref()
        .and_then(|date| date.trim().get(..4))
        .and_then(|year| year.parse().ok())
        .or(whole.year);
    let genre: Arc<str> = sheet
        .genre
        .as_deref()
        .map(Arc::from)
        .unwrap_or_else(|| Arc::clone(&whole.genre));
    let mut out = Vec::with_capacity(entry.tracks.len());
    for (index, cue) in entry.tracks.iter().enumerate() {
        let end = entry.tracks.get(index + 1).map(|next| next.start);
        let stop = end.unwrap_or(whole.duration);
        if stop <= cue.start {
            continue;
        }
        let artist: Arc<str> = cue
            .performer
            .as_deref()
            .map(Arc::from)
            .unwrap_or_else(|| Arc::clone(&album_artist));
        let composer: Arc<str> = cue
            .songwriter
            .as_deref()
            .or(sheet.songwriter.as_deref())
            .map(Arc::from)
            .unwrap_or_else(|| Arc::clone(&whole.composer));
        let number = if cue.number == 0 {
            u32::try_from(index + 1).unwrap_or(u32::MAX)
        } else {
            cue.number
        };
        out.push(Track {
            title: cue
                .title
                .as_deref()
                .map_or_else(|| Arc::from(format!("Track {number:02}")), Arc::from),
            album: sheet
                .title
                .as_deref()
                .map_or_else(|| Arc::clone(&whole.album), Arc::from),
            artists: separators.split_artists([&*artist]).into(),
            album_artists: separators.split_artists([&*album_artist]).into(),
            composers: separators.split_artists([&*composer]).into(),
            genres: separators.split_genres([&*genre]).into(),
            artist,
            album_artist: Arc::clone(&album_artist),
            composer,
            genre: Arc::clone(&genre),
            year,
            track_no: Some(number),
            disc_no: sheet.disc.or(whole.disc_no),
            comment: sheet
                .comment
                .as_deref()
                .map_or_else(|| Arc::clone(&whole.comment), Arc::from),
            duration: stop - cue.start,
            cue_no: number,
            start: cue.start,
            end,
            // Track gain and peak describe the whole file, not this segment.
            gain_db: None,
            track_peak: None,
            ..whole.clone()
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &str = r#"REM GENRE "Progressive Rock"
REM DATE 1973
PERFORMER "Pink Floyd"
TITLE "The Dark Side of the Moon"
FILE "side a.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Speak to Me"
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Breathe"
    PERFORMER "Floyd"
    INDEX 00 01:05:00
    INDEX 01 01:07:37
FILE "side b.flac" WAVE
  TRACK 03 AUDIO
    TITLE "Money"
    INDEX 01 00:00:00
"#;

    #[test]
    fn parses_album_and_tracks() {
        let sheet = parse(SHEET);
        assert_eq!(sheet.title.as_deref(), Some("The Dark Side of the Moon"));
        assert_eq!(sheet.performer.as_deref(), Some("Pink Floyd"));
        assert_eq!(sheet.genre.as_deref(), Some("Progressive Rock"));
        assert_eq!(sheet.date.as_deref(), Some("1973"));
        assert_eq!(sheet.files.len(), 2);
        assert_eq!(sheet.files[0].name, "side a.flac");
        let breathe = &sheet.files[0].tracks[1];
        assert_eq!(breathe.number, 2);
        assert_eq!(breathe.performer.as_deref(), Some("Floyd"));
        assert_eq!(breathe.pregap, Some(Duration::from_secs(65)));
        // 37 frames are 493 ms at 75 frames a second.
        assert_eq!(breathe.start, Duration::from_millis(67_493));
        assert_eq!(sheet.files[1].tracks[0].title.as_deref(), Some("Money"));
    }

    #[test]
    fn splits_a_file_into_segments() {
        let sheet = parse(SHEET);
        let whole = Track {
            path: PathBuf::from("/m/side a.flac"),
            duration: Duration::from_secs(300),
            album: Arc::from("tag album"),
            sample_rate: Some(44_100),
            ..Track::default()
        };
        let tracks = split_tracks(&sheet, 0, &whole, &Separators::default());
        assert_eq!(tracks.len(), 2);
        assert_eq!(&*tracks[0].title, "Speak to Me");
        assert_eq!(&*tracks[0].artist, "Pink Floyd");
        assert_eq!(&*tracks[1].artist, "Floyd");
        assert_eq!(tracks[0].start, Duration::ZERO);
        assert_eq!(tracks[0].end, Some(Duration::from_millis(67_493)));
        assert_eq!(tracks[0].duration, Duration::from_millis(67_493));
        assert_eq!(tracks[1].end, None);
        assert_eq!(tracks[1].duration, Duration::from_millis(300_000 - 67_493));
        assert_eq!(tracks[1].cue_no, 2);
        assert_eq!(tracks[1].year, Some(1973));
        assert_eq!(&*tracks[1].album, "The Dark Side of the Moon");
        assert_eq!(tracks[1].sample_rate, Some(44_100));
        assert_eq!(&*tracks[1].genres[0], "Progressive Rock");
    }

    #[test]
    fn latin1_sheets_decode() {
        let bytes = b"TITLE \"Caf\xe9\"\n";
        assert_eq!(parse(&decode(bytes)).title.as_deref(), Some("Café"));
        let utf8 = "\u{feff}TITLE \"Café\"".as_bytes();
        assert_eq!(parse(&decode(utf8)).title.as_deref(), Some("Café"));
    }

    #[test]
    fn rejects_bad_positions() {
        assert_eq!(position("01:60:00"), None);
        assert_eq!(position("01:00:75"), None);
        assert_eq!(position("x"), None);
        assert_eq!(position("9999999999999999999:00:00"), None);
        assert_eq!(position("10:00:00"), Some(Duration::from_secs(600)));
    }

    #[test]
    fn resolve_rejects_traversal_and_absolute_paths() {
        let sheet = Path::new("/tmp/album/disc.cue");
        assert_eq!(resolve(sheet, "/etc/passwd"), None);
        assert_eq!(resolve(sheet, "../secret.flac"), None);
        assert_eq!(resolve(sheet, "..\\secret.flac"), None);
        assert_eq!(resolve(sheet, "C:\\music\\a.flac"), None);
    }
}
