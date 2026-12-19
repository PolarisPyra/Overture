//! Song lyrics from an `.lrc` file next to the track or from its tags.

// Rust guideline compliant 2026-10-09

use std::{fs, path::Path, time::Duration};

use lofty::{file::TaggedFileExt, tag::ItemKey};

/// One line of lyrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    /// When the line starts, for synchronized lyrics.
    pub time: Option<Duration>,
    /// The words, possibly empty for an instrumental gap.
    pub text: String,
}

/// The lyrics of a track, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lyrics {
    /// Lines in the order they are sung.
    pub lines: Vec<LyricLine>,
}

impl Lyrics {
    /// Parses LRC text, or plain text with one lyric line per text line.
    ///
    /// Metadata tags such as `[ar:...]` are dropped; when any line is timed, untimed
    /// lines are dropped and the rest are sorted by time.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        parse(text)
    }

    /// Whether the lines carry timestamps.
    #[must_use]
    pub fn is_synced(&self) -> bool {
        self.lines.iter().any(|line| line.time.is_some())
    }

    /// The index of the line sung at `position`, for synchronized lyrics.
    #[must_use]
    pub fn line_at(&self, position: Duration) -> Option<usize> {
        self.lines
            .iter()
            .rposition(|line| line.time.is_some_and(|time| time <= position))
    }
}

/// The lyrics of the track at `path`: its `.lrc` sidecar, else the lyrics in its tags.
#[must_use]
pub fn lyrics_for(path: &Path) -> Option<Lyrics> {
    let lyrics = parse(&lyrics_text_for(path)?);
    (!lyrics.lines.is_empty()).then_some(lyrics)
}

/// The unparsed lyrics of the track at `path`: its `.lrc` sidecar, else the lyrics in its tags.
///
/// Callers that need more than [`Lyrics`] keeps, such as enhanced LRC word
/// timing, parse this text themselves. Blank text counts as no lyrics.
#[must_use]
pub fn lyrics_text_for(path: &Path) -> Option<String> {
    fs::read_to_string(path.with_extension("lrc"))
        .ok()
        .or_else(|| embedded(path))
        .filter(|text| !text.trim().is_empty())
}

fn embedded(path: &Path) -> Option<String> {
    let file = lofty::read_from_path(path).ok()?;
    file.tags()
        .iter()
        .find_map(|tag| tag.get_string(ItemKey::Lyrics).map(str::to_owned))
}

/// Parses LRC text; lines without timestamps are kept untimed.
fn parse(text: &str) -> Lyrics {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let stamp = &stripped[..end];
            rest = &stripped[end + 1..];
            match timestamp(stamp) {
                Some(time) => times.push(time),
                // `[ar:...]` and other metadata tags carry no words.
                None => {
                    times.clear();
                    rest = "";
                    break;
                }
            }
        }
        let words = rest.trim().to_owned();
        if times.is_empty() {
            if !words.is_empty() {
                lines.push(LyricLine {
                    time: None,
                    text: words,
                });
            }
        } else {
            for time in times {
                lines.push(LyricLine {
                    time: Some(time),
                    text: words.clone(),
                });
            }
        }
    }
    if lines.iter().any(|line| line.time.is_some()) {
        lines.retain(|line| line.time.is_some());
        lines.sort_by_key(|line| line.time);
    }
    Lyrics { lines }
}

/// `mm:ss`, `mm:ss.xx` or `mm:ss.xxx` as a duration.
fn timestamp(stamp: &str) -> Option<Duration> {
    let (minutes, seconds) = stamp.split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    let seconds: f64 = seconds.trim().parse().ok()?;
    (seconds.is_finite() && seconds >= 0.0)
        .then(|| Duration::from_secs(minutes * 60) + Duration::from_secs_f64(seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_synced_and_plain_text() {
        let synced = Lyrics::parse("[ar:Someone]\n[00:02.50]Second\n[00:01.00]First\n");
        assert!(synced.is_synced());
        assert_eq!(synced.lines[0].text, "First");
        assert_eq!(synced.lines[1].time, Some(Duration::from_millis(2_500)));
        let plain = Lyrics::parse("one\n\ntwo");
        assert!(!plain.is_synced());
        assert_eq!(plain.lines.len(), 2);
    }
}
