//! Lyrics parsing: LRC files and plain text.
//!
//! [`parse_lrc`] understands the common LRC dialect: `[mm:ss.xx]` line tags (several per
//! line), the `[offset:±ms]` header, metadata headers such as `[ar:]` and `[la:]`, and
//! enhanced word timestamps (`<mm:ss.xx>`) which are stripped. Text without any time tag is
//! returned as unsynced lyrics.

// Rust guideline compliant 2026-10-09

use crate::model::{LyricLine, Lyrics};

/// Parses LRC or plain text lyrics.
///
/// # Examples
///
/// ```
/// let lyrics = overture_providers::parse_lrc("[00:01.50]Hello\n[00:03.00]World");
/// assert!(lyrics.synced);
/// assert_eq!(lyrics.lines[1].start_ms, Some(3000));
/// ```
#[must_use]
pub fn parse_lrc(text: &str) -> Lyrics {
    let mut offset_ms: i64 = 0;
    let mut language = None;
    let mut timed: Vec<(u64, String)> = Vec::new();
    let mut untimed: Vec<String> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        let mut rest = line;
        let mut stamps = Vec::new();
        let mut header = false;
        while let Some(inner) = rest.strip_prefix('[') {
            let Some(end) = inner.find(']') else { break };
            let tag = &inner[..end];
            if let Some(ms) = parse_timestamp(tag) {
                stamps.push(ms);
            } else if let Some((key, value)) = tag.split_once(':') {
                header = true;
                match key.trim().to_ascii_lowercase().as_str() {
                    "offset" => offset_ms = value.trim().parse().unwrap_or(0),
                    "la" | "lang" | "language" if !value.trim().is_empty() => {
                        language = Some(value.trim().to_owned());
                    }
                    _ => {}
                }
            } else {
                break;
            }
            rest = &inner[end + 1..];
        }
        let content = strip_word_stamps(rest).trim().to_owned();
        if stamps.is_empty() {
            if !header {
                untimed.push(content);
            }
        } else {
            for stamp in stamps {
                timed.push((stamp, content.clone()));
            }
        }
    }

    if timed.is_empty() {
        while untimed.last().is_some_and(String::is_empty) {
            untimed.pop();
        }
        while untimed.first().is_some_and(String::is_empty) {
            untimed.remove(0);
        }
        return Lyrics {
            synced: false,
            lines: untimed
                .into_iter()
                .map(|text| LyricLine {
                    start_ms: None,
                    text,
                })
                .collect(),
            language,
        };
    }

    timed.sort_by_key(|(start, _)| *start);
    Lyrics {
        synced: true,
        lines: timed
            .into_iter()
            .map(|(start, text)| LyricLine {
                // A positive LRC offset makes lyrics appear earlier.
                start_ms: Some(start.saturating_add_signed(-offset_ms)),
                text,
            })
            .collect(),
        language,
    }
}

/// Parses `mm:ss`, `mm:ss.xx`, `mm:ss.xxx` or `mm:ss:xx` into milliseconds.
fn parse_timestamp(tag: &str) -> Option<u64> {
    let (minutes, rest) = tag.split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    let (seconds, fraction) = match rest.split_once(['.', ':']) {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    if seconds.len() > 2 || seconds.is_empty() || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    let millis = match fraction {
        None => 0,
        Some(fraction) => {
            if fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let digits: String = fraction.chars().chain("000".chars()).take(3).collect();
            digits.parse::<u64>().ok()?
        }
    };
    Some(minutes * 60_000 + seconds * 1000 + millis)
}

fn strip_word_stamps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('>') {
            Some(end) if parse_timestamp(&after[..end]).is_some() => rest = &after[end + 1..],
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_lrc() {
        let lyrics = parse_lrc(
            "[ar:Someone]\n[la:en]\n[offset:+100]\n[00:12.34]First\n[00:05.00][01:00.5]Chorus\n[00:20]<00:20.10>Word <00:20.50>by word",
        );
        assert!(lyrics.synced);
        assert_eq!(lyrics.language.as_deref(), Some("en"));
        let starts: Vec<_> = lyrics.lines.iter().map(|l| l.start_ms.unwrap()).collect();
        assert_eq!(starts, vec![4900, 12240, 19900, 60400]);
        assert_eq!(lyrics.lines[0].text, "Chorus");
        assert_eq!(lyrics.lines[2].text, "Word by word");
    }

    #[test]
    fn plain_text_is_unsynced() {
        let lyrics = parse_lrc("\nLine one\n\nLine <b>two</b>\n\n");
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 3);
        assert_eq!(lyrics.lines[2].text, "Line <b>two</b>");
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_timestamp("01:02.5"), Some(62_500));
        assert_eq!(parse_timestamp("01:02.345"), Some(62_345));
        assert_eq!(parse_timestamp("01:02:34"), Some(62_340));
        assert_eq!(parse_timestamp("ar:Name"), None);
    }
}
