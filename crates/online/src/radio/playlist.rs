//! Stream playlists: `.pls`, `.m3u`, `.m3u8` and `.xspf`, parsed and resolved from URLs.
//!
//! Radio stations often publish a small playlist instead of the stream itself. [`resolve`]
//! fetches a URL and tells a direct stream, an HLS stream and a playlist apart, and
//! [`stream_urls`] follows nested playlists down to playable URLs.

// Rust guideline compliant 2026-10-09

use std::io::Read;

use quick_xml::Reader;
use quick_xml::events::Event;
use url::Url;

use crate::error::Error;
use crate::http::Http;

/// The most bytes read from a response while looking for a playlist.
///
/// Playlists are tiny; this bounds the read when a server sends an endless stream with a
/// misleading content type.
pub const SNIFF_LIMIT: u64 = 256 * 1024;

/// How deep [`stream_urls`] follows playlists that point to other playlists.
pub const MAX_DEPTH: usize = 3;

/// One playlist item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// An absolute URL, made so with the playlist's own URL when it was relative.
    pub url: String,
    pub title: Option<String>,
}

/// A playlist format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pls,
    M3u,
    Xspf,
}

/// What a URL turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolved {
    /// A direct audio stream; the URL is the final one after redirects when known.
    Stream {
        url: String,
        content_type: Option<String>,
    },
    /// An HTTP Live Streaming playlist, which the player opens as a stream.
    Hls(String),
    /// A playlist of further URLs.
    Playlist(Vec<Entry>),
}

fn absolute(base: Option<&Url>, reference: &str) -> Option<String> {
    let reference = reference.trim();
    if reference.is_empty() {
        return None;
    }
    match Url::parse(reference) {
        Ok(url) => Some(url.into()),
        Err(_) => base
            .and_then(|base| base.join(reference).ok())
            .map(Into::into),
    }
}

/// Parses a `.pls` playlist; relative entries are resolved against `base`.
#[must_use]
pub fn parse_pls(text: &str, base: Option<&Url>) -> Vec<Entry> {
    let mut items: Vec<(u32, Option<String>, Option<String>)> = Vec::new();
    let mut slot = |index: u32| -> usize {
        if let Some(position) = items.iter().position(|item| item.0 == index) {
            position
        } else {
            items.push((index, None, None));
            items.len() - 1
        }
    };
    let mut found: Vec<(usize, bool, String)> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let (is_file, number) = if let Some(number) = key.strip_prefix("file") {
            (true, number)
        } else if let Some(number) = key.strip_prefix("title") {
            (false, number)
        } else {
            continue;
        };
        let Ok(index) = number.parse::<u32>() else {
            continue;
        };
        found.push((slot(index), is_file, value.trim().to_owned()));
    }
    for (position, is_file, value) in found {
        if is_file {
            items[position].1 = Some(value);
        } else {
            items[position].2 = Some(value).filter(|title| !title.is_empty());
        }
    }
    items.sort_by_key(|item| item.0);
    items
        .into_iter()
        .filter_map(|(_, file, title)| {
            Some(Entry {
                url: absolute(base, &file?)?,
                title,
            })
        })
        .collect()
}

/// Returns true when M3U text is an HTTP Live Streaming playlist rather than a list of streams.
#[must_use]
pub fn is_hls(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        [
            "#EXT-X-STREAM-INF",
            "#EXT-X-TARGETDURATION",
            "#EXT-X-MEDIA-SEQUENCE",
            "#EXT-X-VERSION",
        ]
        .iter()
        .any(|tag| line.starts_with(tag))
    })
}

/// Parses an M3U playlist, using `#EXTINF` titles; relative entries are resolved against `base`.
#[must_use]
pub fn parse_m3u(text: &str, base: Option<&Url>) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut title = None;
    for line in text.lines() {
        let line = line.trim().trim_start_matches('\u{feff}');
        if let Some(info) = line.strip_prefix("#EXTINF:") {
            // "#EXTINF:<length> [attributes],<title>"; the title may itself contain commas.
            title = info
                .split_once(',')
                .map(|(_, t)| t.trim().to_owned())
                .filter(|t| !t.is_empty());
        } else if line.is_empty() || line.starts_with('#') {
            continue;
        } else {
            if let Some(url) = absolute(base, line) {
                entries.push(Entry {
                    url,
                    title: title.take(),
                });
            }
            title = None;
        }
    }
    entries
}

/// Parses an XSPF playlist; relative locations are resolved against `base`.
///
/// # Errors
///
/// Fails when the document is not well-formed XML.
pub fn parse_xspf(text: &str, base: Option<&Url>) -> Result<Vec<Entry>, Error> {
    let mut reader = Reader::from_str(text);
    let mut entries = Vec::new();
    let mut path: Vec<String> = Vec::new();
    let mut location: Option<String> = None;
    let mut title: Option<String> = None;
    let mut buffer = String::new();
    loop {
        match reader.read_event()? {
            Event::Start(start) => {
                let name =
                    String::from_utf8_lossy(start.local_name().as_ref()).to_ascii_lowercase();
                if name == "track" {
                    location = None;
                    title = None;
                }
                path.push(name);
                buffer.clear();
            }
            Event::Text(content) => {
                buffer.push_str(&content.decode().map_err(|e| Error::parse(e.to_string()))?)
            }
            Event::CData(content) => {
                buffer.push_str(&content.decode().map_err(|e| Error::parse(e.to_string()))?)
            }
            Event::GeneralRef(reference) => {
                if let Ok(Some(c)) = reference.resolve_char_ref() {
                    buffer.push(c);
                } else {
                    let name = reference
                        .decode()
                        .map_err(|e| Error::parse(e.to_string()))?;
                    let resolved = quick_xml::escape::resolve_predefined_entity(&name);
                    buffer.push_str(resolved.unwrap_or_default());
                }
            }
            Event::End(_) => {
                let name = path.pop().unwrap_or_default();
                // Only direct children of <track> count; <extension> may hold its own fields.
                let in_track = path.last().is_some_and(|parent| parent == "track");
                match name.as_str() {
                    "location" if in_track && location.is_none() => {
                        location = Some(buffer.trim().to_owned())
                    }
                    "title" if in_track => {
                        title = Some(buffer.trim().to_owned()).filter(|t| !t.is_empty())
                    }
                    "track" => {
                        if let Some(url) = location.take().and_then(|l| absolute(base, &l)) {
                            entries.push(Entry {
                                url,
                                title: title.take(),
                            });
                        }
                    }
                    _ => {}
                }
                buffer.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(entries)
}

/// Guesses a playlist format from a content type, ignoring parameters and case.
#[must_use]
pub fn format_from_content_type(content_type: &str) -> Option<Format> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "audio/x-scpls" | "audio/scpls" | "application/pls+xml" => Some(Format::Pls),
        "audio/x-mpegurl"
        | "audio/mpegurl"
        | "application/x-mpegurl"
        | "application/vnd.apple.mpegurl"
        | "audio/m3u" => Some(Format::M3u),
        "application/xspf+xml" => Some(Format::Xspf),
        _ => None,
    }
}

/// Guesses a playlist format from a URL's file extension.
#[must_use]
pub fn format_from_url(url: &str) -> Option<Format> {
    let path = Url::parse(url).map_or_else(|_| url.to_owned(), |parsed| parsed.path().to_owned());
    let extension = path.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "pls" => Some(Format::Pls),
        "m3u" | "m3u8" => Some(Format::M3u),
        "xspf" => Some(Format::Xspf),
        _ => None,
    }
}

/// Guesses a playlist format from the start of a document.
#[must_use]
pub fn sniff(text: &str) -> Option<Format> {
    let head = text.trim_start_matches('\u{feff}').trim_start();
    let lower: String = head
        .chars()
        .take(512)
        .collect::<String>()
        .to_ascii_lowercase();
    if lower.starts_with("[playlist]") {
        Some(Format::Pls)
    } else if lower.starts_with("#extm3u") {
        Some(Format::M3u)
    } else if lower.contains("<playlist") && lower.contains("xspf") {
        Some(Format::Xspf)
    } else {
        None
    }
}

/// Parses `text` as `format`; an HLS playlist yields `Resolved::Hls(url)`.
///
/// # Errors
///
/// Fails when an XSPF document is not well-formed XML.
pub fn parse(format: Format, text: &str, url: &str) -> Result<Resolved, Error> {
    let base = Url::parse(url).ok();
    let entries = match format {
        Format::Pls => parse_pls(text, base.as_ref()),
        Format::M3u if is_hls(text) => return Ok(Resolved::Hls(url.to_owned())),
        Format::M3u => parse_m3u(text, base.as_ref()),
        Format::Xspf => parse_xspf(text, base.as_ref())?,
    };
    Ok(Resolved::Playlist(entries))
}

fn is_media(content_type: &str) -> bool {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    mime.starts_with("audio/")
        || mime.starts_with("video/")
        || mime == "application/ogg"
        || mime == "application/octet-stream"
}

/// Fetches `url` and says whether it is a stream, an HLS stream or a playlist.
///
/// A response with an audio content type is a stream and its body is not read. Otherwise
/// at most [`SNIFF_LIMIT`] bytes are read and the format is taken from the content type,
/// the URL extension or the content itself, in that order.
///
/// # Errors
///
/// Fails when the request fails, the server answers with an error status, or the answer
/// is neither media nor a playlist (an HTML page, for example).
pub fn resolve(http: &Http, url: &str) -> Result<Resolved, Error> {
    let mut response = http.agent().get(url).header("Icy-MetaData", "0").call()?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Error::status(status, String::new()));
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let declared = content_type.as_deref().and_then(format_from_content_type);
    if declared.is_none() && content_type.as_deref().is_some_and(is_media) {
        return Ok(Resolved::Stream {
            url: url.to_owned(),
            content_type,
        });
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(SNIFF_LIMIT)
        .read_to_end(&mut body)?;
    let text = String::from_utf8_lossy(&body);
    let format = declared
        .or_else(|| sniff(&text))
        .or_else(|| format_from_url(url));
    match format {
        Some(format) => parse(format, &text, url),
        None if content_type.is_none() => Ok(Resolved::Stream {
            url: url.to_owned(),
            content_type,
        }),
        None => Err(Error::invalid(format!(
            "{url} is neither a stream nor a playlist ({})",
            content_type.unwrap_or_default()
        ))),
    }
}

/// Resolves `url` to playable stream URLs, following nested playlists.
///
/// Entries that look like playlists (by extension) are fetched and expanded, up to
/// [`MAX_DEPTH`] levels; other entries are returned without connecting to them, so
/// resolving a playlist of live streams stays quick. Duplicates are removed.
///
/// # Errors
///
/// Fails when `url` itself cannot be resolved. Failing nested playlists are skipped.
pub fn stream_urls(http: &Http, url: &str) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    expand(http, resolve(http, url)?, 1, &mut out);
    Ok(out)
}

fn expand(http: &Http, resolved: Resolved, depth: usize, out: &mut Vec<String>) {
    let push = |url: String, out: &mut Vec<String>| {
        if !out.contains(&url) {
            out.push(url);
        }
    };
    match resolved {
        Resolved::Stream { url, .. } | Resolved::Hls(url) => push(url, out),
        Resolved::Playlist(entries) => {
            for entry in entries {
                if depth < MAX_DEPTH
                    && format_from_url(&entry.url).is_some()
                    && let Ok(nested) = resolve(http, &entry.url)
                {
                    expand(http, nested, depth + 1, out);
                } else if depth >= MAX_DEPTH && format_from_url(&entry.url).is_some() {
                    // Too deep: a playlist this nested is most likely a loop.
                } else {
                    push(entry.url, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply};

    fn entry(url: &str, title: Option<&str>) -> Entry {
        Entry {
            url: url.to_owned(),
            title: title.map(str::to_owned),
        }
    }

    #[test]
    fn pls() {
        let text = "[playlist]\nNumberOfEntries=3\nFile2=http://b.example/stream\nTitle2=Backup\nFile1=http://a.example:8000/live\nTitle1=Main\nLength1=-1\nfile3 = relative/path.mp3\nVersion=2\n";
        let base = Url::parse("http://host.example/dir/list.pls").unwrap();
        assert_eq!(
            parse_pls(text, Some(&base)),
            vec![
                entry("http://a.example:8000/live", Some("Main")),
                entry("http://b.example/stream", Some("Backup")),
                entry("http://host.example/dir/relative/path.mp3", None),
            ]
        );
    }

    #[test]
    fn m3u_and_hls() {
        let text = "#EXTM3U\n#EXTINF:-1 tvg-logo=\"x\",Radio One, Live\nhttp://one.example/stream\n\n# comment\nhttp://two.example/stream\n../up.aac\n";
        let base = Url::parse("https://host.example/a/b/list.m3u").unwrap();
        assert_eq!(
            parse_m3u(text, Some(&base)),
            vec![
                entry("http://one.example/stream", Some("Radio One, Live")),
                entry("http://two.example/stream", None),
                entry("https://host.example/a/up.aac", None),
            ]
        );
        assert!(!is_hls(text));
        let hls = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nchunklist.m3u8\n";
        assert!(is_hls(hls));
        assert_eq!(
            parse(Format::M3u, hls, "https://h/x.m3u8").unwrap(),
            Resolved::Hls("https://h/x.m3u8".into())
        );
        assert!(parse_m3u("relative.mp3", None).is_empty());
    }

    #[test]
    fn xspf() {
        let text = r#"<?xml version="1.0" encoding="UTF-8"?>
<playlist version="1" xmlns="http://xspf.org/ns/0/">
  <title>List</title>
  <trackList>
    <track><location>http://a.example/s?x=1&amp;y=2</location><title>A &amp; B</title></track>
    <track><title>No location</title></track>
    <track><location><![CDATA[stream.ogg]]></location></track>
  </trackList>
</playlist>"#;
        let base = Url::parse("http://host.example/list.xspf").unwrap();
        assert_eq!(
            parse_xspf(text, Some(&base)).unwrap(),
            vec![
                entry("http://a.example/s?x=1&y=2", Some("A & B")),
                entry("http://host.example/stream.ogg", None)
            ]
        );
        assert!(parse_xspf("<playlist><trackList><track></playlist>", None).is_err());
    }

    #[test]
    fn detection() {
        assert_eq!(
            format_from_content_type("audio/x-scpls; charset=utf-8"),
            Some(Format::Pls)
        );
        assert_eq!(
            format_from_content_type("application/vnd.apple.mpegurl"),
            Some(Format::M3u)
        );
        assert_eq!(format_from_content_type("audio/mpeg"), None);
        assert_eq!(
            format_from_url("http://h/listen.PLS?sid=1"),
            Some(Format::Pls)
        );
        assert_eq!(format_from_url("http://h.example/stream"), None);
        assert_eq!(sniff("\u{feff} [Playlist]\nFile1=x"), Some(Format::Pls));
        assert_eq!(
            sniff("<?xml version=\"1.0\"?><playlist xmlns=\"http://xspf.org/ns/0/\">"),
            Some(Format::Xspf)
        );
        assert_eq!(sniff("<html>"), None);
    }

    #[test]
    fn resolves_nested_playlists_over_http() {
        let server = MockServer::routes(vec![
            (
                "/radio.pls",
                Reply::bytes(
                    200,
                    "audio/x-scpls",
                    b"[playlist]\nFile1=inner.m3u\nFile2=http://direct.example/live\n".to_vec(),
                ),
            ),
            (
                "/inner.m3u",
                Reply::bytes(
                    200,
                    "text/plain",
                    b"#EXTM3U\nhttp://deep.example/a\nhttp://direct.example/live\n".to_vec(),
                ),
            ),
            ("/stream", Reply::bytes(200, "audio/mpeg", vec![0xff; 4096])),
            (
                "/page",
                Reply::bytes(200, "text/html", b"<html></html>".to_vec()),
            ),
            (
                "/hls.m3u8",
                Reply::bytes(
                    200,
                    "application/vnd.apple.mpegurl",
                    b"#EXTM3U\n#EXT-X-TARGETDURATION:10\nseg1.aac\n".to_vec(),
                ),
            ),
        ]);
        let http = Http::new();
        assert_eq!(
            stream_urls(&http, &server.url("/radio.pls")).unwrap(),
            vec![
                "http://deep.example/a".to_owned(),
                "http://direct.example/live".to_owned()
            ]
        );
        let stream = resolve(&http, &server.url("/stream")).unwrap();
        assert_eq!(
            stream,
            Resolved::Stream {
                url: server.url("/stream"),
                content_type: Some("audio/mpeg".into())
            }
        );
        assert_eq!(
            resolve(&http, &server.url("/hls.m3u8")).unwrap(),
            Resolved::Hls(server.url("/hls.m3u8"))
        );
        assert!(resolve(&http, &server.url("/page")).is_err());
        assert!(resolve(&http, &server.url("/missing")).is_err());
    }
}
