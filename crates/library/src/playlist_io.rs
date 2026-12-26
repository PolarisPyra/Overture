//! Reading and writing M3U, M3U8, PLS and XSPF playlists.

// Rust guideline compliant 2026-10-09

use std::{
    collections::HashMap,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use crate::models::{Library, TrackId};

/// A playlist file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistFormat {
    /// `.m3u` / `.m3u8`, plain or extended.
    M3u,
    /// `.pls`.
    Pls,
    /// `.xspf` (XML Shareable Playlist Format).
    Xspf,
}

impl PlaylistFormat {
    /// The format of `path`, from its extension.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_string_lossy().to_lowercase();
        match extension.as_str() {
            "m3u" | "m3u8" => Some(Self::M3u),
            "pls" => Some(Self::Pls),
            "xspf" => Some(Self::Xspf),
            _ => None,
        }
    }

    /// The file extension written for the format.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::M3u => "m3u8",
            Self::Pls => "pls",
            Self::Xspf => "xspf",
        }
    }

    /// The format's name as shown to people.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::M3u => "M3U",
            Self::Pls => "PLS",
            Self::Xspf => "XSPF",
        }
    }
}

/// One entry of an imported playlist.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaylistEntry {
    /// The file path or URL, as written.
    pub location: String,
    /// Title, when the file gives one.
    pub title: Option<String>,
    /// Artist, when the file gives one.
    pub artist: Option<String>,
    /// Length, when the file gives one.
    pub duration: Option<Duration>,
}

/// Parses playlist text of `format`.
#[must_use]
pub fn parse(format: PlaylistFormat, text: &str) -> Vec<PlaylistEntry> {
    match format {
        PlaylistFormat::M3u => parse_m3u(text),
        PlaylistFormat::Pls => parse_pls(text),
        PlaylistFormat::Xspf => parse_xspf(text),
    }
}

/// Parses M3U or M3U8 text, using `#EXTINF` lines for duration, artist and title.
#[must_use]
pub fn parse_m3u(text: &str) -> Vec<PlaylistEntry> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut entries = Vec::new();
    let mut pending: Option<PlaylistEntry> = None;
    for line in text.lines().map(str::trim) {
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            let (seconds, label) = info.split_once(',').unwrap_or((info, ""));
            // Attributes such as tvg-id="x" may follow the length.
            let seconds = seconds.split_whitespace().next().unwrap_or("");
            let duration = seconds
                .parse::<f64>()
                .ok()
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            let label = label.trim();
            let (artist, title) = match label.split_once(" - ") {
                Some((artist, title)) => (Some(artist.trim().to_owned()), title.trim().to_owned()),
                None => (None, label.to_owned()),
            };
            pending = Some(PlaylistEntry {
                location: String::new(),
                title: (!title.is_empty()).then_some(title),
                artist,
                duration,
            });
        } else if line.is_empty() || line.starts_with('#') {
            continue;
        } else {
            let mut entry = pending.take().unwrap_or_default();
            line.clone_into(&mut entry.location);
            entries.push(entry);
        }
    }
    entries
}

/// Parses PLS text (`FileN=`, `TitleN=`, `LengthN=`).
#[must_use]
pub fn parse_pls(text: &str) -> Vec<PlaylistEntry> {
    let mut by_number: HashMap<u32, PlaylistEntry> = HashMap::new();
    for line in text.lines().map(str::trim) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        let split = key.find(|c: char| c.is_ascii_digit()).unwrap_or(key.len());
        let (name, number) = key.split_at(split);
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        let entry = by_number.entry(number).or_default();
        match name {
            "file" => value.clone_into(&mut entry.location),
            "title" => entry.title = Some(value.to_owned()).filter(|title| !title.is_empty()),
            "length" => {
                entry.duration = value
                    .parse::<f64>()
                    .ok()
                    .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                    .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
            }
            _ => {}
        }
    }
    let mut numbered: Vec<(u32, PlaylistEntry)> = by_number
        .into_iter()
        .filter(|(_, entry)| !entry.location.is_empty())
        .collect();
    numbered.sort_by_key(|(number, _)| *number);
    numbered.into_iter().map(|(_, entry)| entry).collect()
}

/// The text between `<tag>` and `</tag>` in `xml`, unescaped.
fn element(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after = &xml[start + open.len()..];
    // Skip attributes up to the end of the opening tag; a self-closing tag has no text.
    let end_of_open = after.find('>')?;
    if after[..end_of_open].ends_with('/') {
        return None;
    }
    let body = &after[end_of_open + 1..];
    let end = body.find(&close)?;
    let text = decode_entities(body[..end].trim());
    (!text.is_empty()).then_some(text)
}

/// Resolves the predefined XML entities, numeric references and CDATA in character data.
fn decode_entities(text: &str) -> String {
    if let Some(raw) = text
        .strip_prefix("<![CDATA[")
        .and_then(|inner| inner.strip_suffix("]]>"))
    {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp..];
        let Some(semi) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(character) => {
                out.push(character);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parses XSPF: each `<track>` with its `<location>`, `<title>`, `<creator>` and `<duration>` (ms).
#[must_use]
pub fn parse_xspf(text: &str) -> Vec<PlaylistEntry> {
    let mut entries = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("<track>").or_else(|| rest.find("<track ")) {
        let after = &rest[start..];
        let Some(end) = after.find("</track>") else {
            break;
        };
        let body = &after[..end];
        if let Some(location) = element(body, "location") {
            entries.push(PlaylistEntry {
                location,
                title: element(body, "title"),
                artist: element(body, "creator"),
                duration: element(body, "duration")
                    .and_then(|ms| ms.parse::<u64>().ok())
                    .map(Duration::from_millis),
            });
        }
        rest = &after[end + "</track>".len()..];
    }
    entries
}

/// Decodes `%XX` escapes in a URL path.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = text.get(index + 1..index + 3)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether `location` is a network URL rather than a file.
#[must_use]
pub fn is_url(location: &str) -> bool {
    location.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.eq_ignore_ascii_case("file") && scheme.chars().all(|c| c.is_ascii_alphanumeric())
    })
}

/// Turns a playlist location into a local path, resolving it against `base` when relative.
///
/// Returns `None` for network URLs.
#[must_use]
pub fn resolve_location(location: &str, base: &Path) -> Option<PathBuf> {
    if is_url(location) {
        return None;
    }
    let path = match location.strip_prefix("file://") {
        // `file:///music/a.flac` and `file://localhost/music/a.flac` both mean /music/a.flac.
        Some(rest) => percent_decode(rest.strip_prefix("localhost").unwrap_or(rest)),
        None => location.to_owned(),
    };
    let path = PathBuf::from(path.replace('\\', "/"));
    let joined = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    Some(normalize(&joined))
}

/// Removes `.` and `..` components without touching the file system.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Matches playlist entries to library tracks; returns matched ids and the count unmatched.
///
/// Entries match by exact path, then case-insensitive path, then by the
/// last two path components, then by artist and title.
#[must_use]
pub fn match_entries(
    library: &Library,
    entries: &[PlaylistEntry],
    base: &Path,
) -> (Vec<TrackId>, usize) {
    let by_path: HashMap<&Path, TrackId> = library
        .tracks
        .iter()
        .filter(|track| track.cue_no <= 1)
        .map(|track| (track.path.as_path(), track.id))
        .collect();
    let lower = |path: &Path| path.to_string_lossy().to_lowercase();
    let by_lower: HashMap<String, TrackId> = library
        .tracks
        .iter()
        .filter(|track| track.cue_no <= 1)
        .map(|track| (lower(&track.path), track.id))
        .collect();
    let tail = |path: &Path| -> Option<String> {
        let name = path.file_name()?.to_string_lossy().to_lowercase();
        let parent = path
            .parent()
            .and_then(Path::file_name)
            .map(|parent| parent.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        Some(format!("{parent}/{name}"))
    };
    let by_tail: HashMap<String, TrackId> = library
        .tracks
        .iter()
        .filter_map(|track| Some((tail(&track.path)?, track.id)))
        .collect();
    let by_title: HashMap<(String, String), TrackId> = library
        .tracks
        .iter()
        .map(|track| {
            (
                (track.artist.to_lowercase(), track.title.to_lowercase()),
                track.id,
            )
        })
        .collect();
    let by_stream: HashMap<&str, TrackId> = library
        .tracks
        .iter()
        .filter_map(|track| Some((track.stream_url.as_deref()?, track.id)))
        .collect();
    let mut matched = Vec::with_capacity(entries.len());
    let mut missing = 0;
    for entry in entries {
        let found = match resolve_location(&entry.location, base) {
            Some(path) => by_path
                .get(path.as_path())
                .or_else(|| by_lower.get(&lower(&path)))
                .or_else(|| tail(&path).and_then(|key| by_tail.get(&key)))
                .copied(),
            None => by_stream.get(entry.location.as_str()).copied(),
        }
        .or_else(|| {
            let title = entry.title.as_deref()?.to_lowercase();
            let artist = entry.artist.as_deref()?.to_lowercase();
            by_title.get(&(artist, title)).copied()
        });
        match found {
            Some(id) => matched.push(id),
            None => missing += 1,
        }
    }
    (matched, missing)
}

/// `target` relative to folder `base`, using `..` where needed; `None` across roots.
fn relative_to(target: &Path, base: &Path) -> Option<PathBuf> {
    let target: Vec<Component<'_>> = target.components().collect();
    let base: Vec<Component<'_>> = base.components().collect();
    if target.first() != base.first() {
        return None;
    }
    let common = target.iter().zip(&base).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..base.len() {
        out.push("..");
    }
    for component in &target[common..] {
        out.push(component);
    }
    Some(out)
}

/// Where `track` is written in a playlist at `playlist`.
///
/// Remote tracks give their stream URL when known. With `relative` set, local
/// paths are relative to the playlist's folder where possible.
fn location(track: &crate::models::Track, playlist: &Path, relative: bool) -> String {
    if track.is_remote() {
        return match track.stream_url.as_deref() {
            Some(url) => url.to_owned(),
            None => track.path.to_string_lossy().into_owned(),
        };
    }
    let base = playlist.parent().unwrap_or_else(|| Path::new(""));
    if relative {
        relative_to(&track.path, base)
            .unwrap_or_else(|| track.path.clone())
            .to_string_lossy()
            .into_owned()
    } else {
        track.path.to_string_lossy().into_owned()
    }
}

/// Writes `tracks` as a playlist of `format` at `playlist`; see [`export_m3u`].
///
/// `title` names the playlist where the format has room for it (XSPF).
#[must_use]
pub fn export(
    format: PlaylistFormat,
    library: &Library,
    tracks: &[TrackId],
    playlist: &Path,
    title: &str,
    relative: bool,
) -> String {
    match format {
        PlaylistFormat::M3u => export_m3u(library, tracks, playlist, relative),
        PlaylistFormat::Pls => export_pls(library, tracks, playlist, relative),
        PlaylistFormat::Xspf => export_xspf(library, tracks, playlist, title, relative),
    }
}

/// Writes PLS version 2 for `tracks`; see [`export_m3u`] for paths.
#[must_use]
pub fn export_pls(
    library: &Library,
    tracks: &[TrackId],
    playlist: &Path,
    relative: bool,
) -> String {
    let mut out = String::from("[playlist]\n");
    let mut count = 0;
    for track in tracks.iter().filter_map(|id| library.track(*id)) {
        count += 1;
        let file = location(track, playlist, relative);
        out.push_str(&format!(
            "File{count}={file}\nTitle{count}={} - {}\nLength{count}={}\n",
            track.artist,
            track.title,
            track.duration.as_secs()
        ));
    }
    out.push_str(&format!("NumberOfEntries={count}\nVersion=2\n"));
    out
}

/// Escapes text for XML character data and attributes.
fn escape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Percent-encodes a path for a URI, keeping `/` and unreserved characters.
fn percent_encode(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Writes XSPF for `tracks` titled `title`; see [`export_m3u`] for paths.
///
/// XSPF locations are URIs: absolute paths become `file://` URIs, relative
/// ones stay relative references, both percent-encoded.
#[must_use]
pub fn export_xspf(
    library: &Library,
    tracks: &[TrackId],
    playlist: &Path,
    title: &str,
    relative: bool,
) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<playlist version=\"1\" xmlns=\"http://xspf.org/ns/0/\">\n",
    );
    out.push_str(&format!(
        "  <title>{}</title>\n  <trackList>\n",
        escape_xml(title)
    ));
    for track in tracks.iter().filter_map(|id| library.track(*id)) {
        let written = location(track, playlist, relative);
        let uri = if is_url(&written) {
            written
        } else if Path::new(&written).is_absolute() {
            format!("file://{}", percent_encode(&written))
        } else {
            percent_encode(&written)
        };
        out.push_str("    <track>\n");
        out.push_str(&format!(
            "      <location>{}</location>\n",
            escape_xml(&uri)
        ));
        out.push_str(&format!(
            "      <title>{}</title>\n",
            escape_xml(&track.title)
        ));
        if !track.artist.is_empty() {
            out.push_str(&format!(
                "      <creator>{}</creator>\n",
                escape_xml(&track.artist)
            ));
        }
        if !track.album.is_empty() {
            out.push_str(&format!(
                "      <album>{}</album>\n",
                escape_xml(&track.album)
            ));
        }
        if !track.duration.is_zero() {
            out.push_str(&format!(
                "      <duration>{}</duration>\n",
                track.duration.as_millis()
            ));
        }
        out.push_str("    </track>\n");
    }
    out.push_str("  </trackList>\n</playlist>\n");
    out
}

/// Writes extended M3U for `tracks` (looked up in `library`; unknown ids are skipped).
///
/// With `relative` set, local paths are written relative to `playlist`'s folder
/// where possible, so the playlist keeps working when the folder moves. Remote
/// tracks are written as their stream URL when known.
#[must_use]
pub fn export_m3u(
    library: &Library,
    tracks: &[TrackId],
    playlist: &Path,
    relative: bool,
) -> String {
    let mut out = String::from("#EXTM3U\n");
    for track in tracks.iter().filter_map(|id| library.track(*id)) {
        let location = location(track, playlist, relative);
        out.push_str(&format!(
            "#EXTINF:{},{} - {}\n{location}\n",
            track.duration.as_secs(),
            track.artist,
            track.title
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::models::Track;

    fn library() -> Library {
        let track = |id: i64, path: &str, artist: &str, title: &str| Track {
            id: TrackId(id),
            path: PathBuf::from(path),
            artist: Arc::from(artist),
            title: Arc::from(title),
            duration: Duration::from_secs(61),
            ..Track::default()
        };
        Library::new(vec![
            track(1, "/music/A/One.flac", "A", "One"),
            track(2, "/music/B/Two.mp3", "B", "Two"),
            track(3, "/other/C/Three.ogg", "C", "Three"),
        ])
    }

    #[test]
    fn m3u_round_trips_with_relative_paths() {
        let library = library();
        let ids = [TrackId(2), TrackId(1), TrackId(3)];
        let text = export_m3u(&library, &ids, Path::new("/music/lists/mix.m3u8"), true);
        assert!(text.starts_with("#EXTM3U\n#EXTINF:61,B - Two\n../B/Two.mp3\n"));
        assert!(text.contains("../../other/C/Three.ogg"));
        let entries = parse_m3u(&text);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].artist.as_deref(), Some("B"));
        assert_eq!(entries[0].duration, Some(Duration::from_secs(61)));
        let (matched, missing) = match_entries(&library, &entries, Path::new("/music/lists"));
        assert_eq!(matched, ids);
        assert_eq!(missing, 0);
    }

    #[test]
    fn xspf_and_pls_round_trip() {
        let library = library();
        let ids = [TrackId(3), TrackId(1)];
        let playlist = Path::new("/music/lists/mix.xspf");
        let xspf = export_xspf(&library, &ids, playlist, "Rock & Roll", false);
        assert!(xspf.contains("<title>Rock &amp; Roll</title>"));
        let entries = parse_xspf(&xspf);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].location, "file:///other/C/Three.ogg");
        assert_eq!(entries[0].duration, Some(Duration::from_secs(61)));
        let (matched, missing) = match_entries(&library, &entries, Path::new("/music/lists"));
        assert_eq!((matched.as_slice(), missing), (ids.as_slice(), 0));
        let pls = export_pls(&library, &ids, Path::new("/music/lists/mix.pls"), true);
        let entries = parse_pls(&pls);
        let (matched, missing) = match_entries(&library, &entries, Path::new("/music/lists"));
        assert_eq!((matched.as_slice(), missing), (ids.as_slice(), 0));
    }

    #[test]
    fn xspf_locations_are_encoded_uris() {
        assert_eq!(percent_encode("/a b/ü#.flac"), "/a%20b/%C3%BC%23.flac");
        assert_eq!(
            resolve_location("file:///a%20b/%C3%BC%23.flac", Path::new("/")),
            Some(PathBuf::from("/a b/ü#.flac"))
        );
    }

    #[test]
    fn pls_orders_by_number() {
        let text = "[playlist]\nFile2=/music/B/Two.mp3\nFile1=/music/A/One.flac\nTitle1=One\nLength1=61\nNumberOfEntries=2\n";
        let entries = parse_pls(text);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].location, "/music/A/One.flac");
        assert_eq!(entries[0].title.as_deref(), Some("One"));
    }

    #[test]
    fn xspf_reads_file_urls() {
        let text = r#"<?xml version="1.0"?><playlist><trackList>
            <track><location>file:///music/A/One.flac</location><title>One</title></track>
            <track><location>file:///music/b/two.MP3</location></track>
            <track><location>http://radio/x</location><creator>Z</creator><title>Q &amp; A</title><duration>1500</duration></track>
            <track><location>/nowhere.flac</location><creator>C</creator><title>Three</title></track>
        </trackList></playlist>"#;
        let entries = parse_xspf(text);
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[2].title.as_deref(), Some("Q & A"));
        assert_eq!(entries[2].duration, Some(Duration::from_millis(1500)));
        let (matched, missing) = match_entries(&library(), &entries, Path::new("/"));
        assert_eq!(matched, [TrackId(1), TrackId(2), TrackId(3)]);
        assert_eq!(missing, 1);
    }

    #[test]
    fn locations_resolve() {
        assert_eq!(
            resolve_location("file:///a%20b/c.flac", Path::new("/x")),
            Some(PathBuf::from("/a b/c.flac"))
        );
        assert_eq!(
            resolve_location("..\\d\\e.mp3", Path::new("/x/y")),
            Some(PathBuf::from("/x/d/e.mp3"))
        );
        assert_eq!(resolve_location("https://host/s", Path::new("/")), None);
        assert_eq!(
            PlaylistFormat::from_path(Path::new("a.M3U8")),
            Some(PlaylistFormat::M3u)
        );
    }
}
