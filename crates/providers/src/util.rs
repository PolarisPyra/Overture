//! Small helpers shared by the providers: time parsing, hashing, randomness, file types.

// Rust guideline compliant 2026-10-09

use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{ProviderError, Result};

/// File extensions treated as playable audio by file based providers.
///
/// Matches the formats the audio crate decodes through symphonia plus Opus through libopus.
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "ogg", "oga", "opus", "m4a", "m4b", "mp4", "aac", "alac", "wav", "wave", "aif",
    "aiff", "aifc", "wv", "ape", "mka", "webm", "caf", "dsf", "dff", "mpc", "spx", "wma",
];

/// File names, without extension, recognized as folder artwork (lowercase).
pub(crate) const COVER_STEMS: &[&str] =
    &["cover", "folder", "front", "album", "albumart", "artwork"];

/// Image extensions recognized as folder artwork.
pub(crate) const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

/// Playlist extensions parsed by file based providers.
pub(crate) const PLAYLIST_EXTENSIONS: &[&str] = &["m3u", "m3u8"];

/// Returns the lowercase extension of a file name, without the dot.
#[must_use]
pub fn extension(name: &str) -> Option<String> {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let (stem, ext) = file.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// Returns `true` when the file name has an audio extension.
#[must_use]
pub fn is_audio_file(name: &str) -> bool {
    extension(name).is_some_and(|ext| AUDIO_EXTENSIONS.contains(&ext.as_str()))
}

/// Returns the file name without directories and extension.
pub(crate) fn file_stem(name: &str) -> &str {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    match file.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => file,
    }
}

/// Returns the MIME type for an audio or image extension.
#[must_use]
pub fn mime_for_extension(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" | "oga" => "audio/ogg",
        "opus" => "audio/opus",
        "m4a" | "m4b" | "mp4" | "alac" => "audio/mp4",
        "aac" => "audio/aac",
        "wav" | "wave" => "audio/wav",
        "aif" | "aiff" | "aifc" => "audio/aiff",
        "wv" => "audio/x-wavpack",
        "ape" => "audio/x-ape",
        "mka" => "audio/x-matroska",
        "webm" => "audio/webm",
        "wma" => "audio/x-ms-wma",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        _ => return None,
    })
}

/// Current Unix time in seconds.
pub(crate) fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Converts a [`SystemTime`] to Unix seconds.
pub(crate) fn system_time_unix(time: SystemTime) -> Option<i64> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    i64::try_from(secs).ok()
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Parses an RFC 3339 / ISO 8601 timestamp into Unix seconds.
///
/// Accepts fractional seconds of any length, `Z` or `±HH:MM` offsets, and a missing offset
/// (treated as UTC, which is what Jellyfin sends for some fields).
#[must_use]
pub fn parse_rfc3339(text: &str) -> Option<i64> {
    let text = text.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |range: std::ops::Range<usize>| -> Option<u32> { text.get(range)?.parse().ok() };
    let year = i64::from(num(0..4)?);
    let month = num(5..7)?;
    let day = num(8..10)?;
    let hour = num(11..13)?;
    let minute = num(14..16)?;
    let second = num(17..19)?;
    if bytes[4] != b'-' || bytes[7] != b'-' || !matches!(bytes[10], b'T' | b't' | b' ') {
        return None;
    }
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let mut rest = &text[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        rest = &fraction[digits..];
    }
    let offset_secs = match rest {
        "" | "Z" | "z" => 0,
        _ => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let offset = rest[1..].replace(':', "");
            if offset.len() != 4 {
                return None;
            }
            let hours: i64 = offset[..2].parse().ok()?;
            let minutes: i64 = offset[2..].parse().ok()?;
            sign * (hours * 3600 + minutes * 60)
        }
    };
    let days = days_from_civil(year, month, day);
    Some(
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset_secs,
    )
}

/// Formats Unix seconds as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub(crate) fn format_rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Inverse of days_from_civil (Howard Hinnant's civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Decides whether a paged listing has more pages.
///
/// `fetched` is the number of items received so far, `page_len` the size of the last page and
/// `total` the server reported total, when known. A short page always ends the listing so a
/// server reporting a wrong total cannot cause an endless loop.
pub(crate) fn has_more_pages(
    fetched: u64,
    page_len: usize,
    page_size: usize,
    total: Option<u64>,
) -> bool {
    if page_len == 0 {
        return false;
    }
    match total {
        Some(total) => fetched < total && page_len <= page_size,
        None => page_len >= page_size,
    }
}

/// Parses an HTTP date (RFC 1123, as used by WebDAV `getlastmodified`) into Unix seconds.
#[must_use]
pub fn parse_http_date(text: &str) -> Option<i64> {
    httpdate::parse_http_date(text.trim())
        .ok()
        .and_then(system_time_unix)
}

/// Lowercase hexadecimal encoding.
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// MD5 digest as lowercase hex.
pub(crate) fn md5_hex(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    hex(&Md5::digest(data))
}

/// Fills a buffer from the operating system's secure random source.
pub(crate) fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut buffer = vec![0_u8; len];
    getrandom::fill(&mut buffer)
        .map_err(|error| ProviderError::Io(std::io::Error::other(error.to_string())))?;
    Ok(buffer)
}

/// Random lowercase hex string of `len` bytes of entropy.
pub(crate) fn random_hex(len: usize) -> Result<String> {
    Ok(hex(&random_bytes(len)?))
}

/// Percent-encodes one path segment (RFC 3986 unreserved characters are kept).
pub(crate) fn encode_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Percent-encodes a slash separated path, keeping the slashes.
pub(crate) fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

/// Decodes percent escapes; invalid escapes are kept literally.
pub(crate) fn decode_percent(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
        {
            out.push(high << 4 | low);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Removes the query string from a URL so it can appear in error messages.
pub(crate) fn redact_url(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// Clamps a `u64` into `u32`.
pub(crate) fn clamp_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_rfc3339_round_trip() {
        assert_eq!(format_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_rfc3339(1_709_210_096), "2024-02-29T12:34:56Z");
        for secs in [-86_401_i64, 951_782_400, 4_102_444_799] {
            assert_eq!(parse_rfc3339(&format_rfc3339(secs)), Some(secs));
        }
    }

    #[test]
    fn pagination_stops_correctly() {
        // Total known: continue until reached.
        assert!(has_more_pages(100, 100, 100, Some(250)));
        assert!(!has_more_pages(250, 50, 100, Some(250)));
        // Total unknown: a short page ends the listing.
        assert!(has_more_pages(100, 100, 100, None));
        assert!(!has_more_pages(150, 50, 100, None));
        // An empty page always ends it, even if the server claims more.
        assert!(!has_more_pages(100, 0, 100, Some(1000)));
    }

    #[test]
    fn parses_rfc3339_variants() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2024-02-29T12:34:56Z"), Some(1_709_210_096));
        assert_eq!(
            parse_rfc3339("2024-02-29T12:34:56.1234567Z"),
            Some(1_709_210_096)
        );
        assert_eq!(
            parse_rfc3339("2024-02-29T14:34:56+02:00"),
            Some(1_709_210_096)
        );
        assert_eq!(
            parse_rfc3339("2024-02-29T07:34:56-0500"),
            Some(1_709_210_096)
        );
        assert_eq!(parse_rfc3339("2024-02-29T12:34:56"), Some(1_709_210_096));
        assert_eq!(parse_rfc3339("1969-12-31T23:59:59Z"), Some(-1));
        assert_eq!(parse_rfc3339("garbage"), None);
        assert_eq!(parse_rfc3339("2024-13-01T00:00:00Z"), None);
    }

    #[test]
    fn parses_http_dates() {
        assert_eq!(
            parse_http_date("Thu, 29 Feb 2024 12:34:56 GMT"),
            Some(1_709_210_096)
        );
        assert_eq!(parse_http_date("nope"), None);
    }

    #[test]
    fn file_names() {
        assert_eq!(extension("a/b/Song.FLAC").as_deref(), Some("flac"));
        assert_eq!(extension(".hidden"), None);
        assert_eq!(extension("noext"), None);
        assert!(is_audio_file("x/y.opus"));
        assert!(!is_audio_file("cover.jpg"));
        assert_eq!(file_stem("dir/01 - Intro.mp3"), "01 - Intro");
        assert_eq!(file_stem("README"), "README");
        assert_eq!(mime_for_extension("flac"), Some("audio/flac"));
    }

    #[test]
    fn hashing_and_encoding() {
        assert_eq!(md5_hex(b"sesame"), "c8dae1c50e092f3d877192fc555b1dcf");
        assert_eq!(hex(&[0, 255, 16]), "00ff10");
        assert_eq!(encode_segment("a b/ü"), "a%20b%2F%C3%BC");
        assert_eq!(encode_path("/Music/AC DC/x.mp3"), "/Music/AC%20DC/x.mp3");
        assert_eq!(
            decode_percent("/Music/AC%20DC/%C3%BC%zz"),
            "/Music/AC DC/ü%zz"
        );
        assert_eq!(redact_url("https://h/x?t=1"), "https://h/x");
        let a = random_hex(8).unwrap();
        assert_eq!(a.len(), 16);
        assert_ne!(a, random_hex(8).unwrap());
    }
}
