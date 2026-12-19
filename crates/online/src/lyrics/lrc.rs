//! The LRC lyrics format, including enhanced per-word timing.

// Rust guideline compliant 2026-10-09

use std::fmt::Write as _;
use std::time::Duration;

/// A word with its own start time, from enhanced LRC `<mm:ss.xx>` tags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub time: Duration,
    /// The word with its trailing space, if any, so words concatenate back into the line.
    pub text: String,
}

/// A timed lyrics line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// When the line starts, with the file's offset already applied.
    pub time: Duration,
    /// The line's text without any timing tags.
    pub text: String,
    /// Per-word timing; empty for plain LRC.
    pub words: Vec<Word>,
}

/// Parsed LRC lyrics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lrc {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// The `[offset:]` tag in milliseconds, as found; it is already applied to every time.
    pub offset_ms: i64,
    /// Lines sorted by time.
    pub lines: Vec<Line>,
}

/// Parses an LRC timestamp such as `01:02.34`, `01:02`, `01:02.345` or `01:02:34`.
fn parse_time(tag: &str) -> Option<Duration> {
    let (minutes, rest) = tag.trim().split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    let (seconds, fraction) = match rest.split_once(['.', ':']) {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    let seconds: u64 = seconds.trim().parse().ok()?;
    if seconds >= 60 {
        return None;
    }
    let millis = match fraction {
        Some(digits)
            if !digits.is_empty()
                && digits.len() <= 3
                && digits.bytes().all(|b| b.is_ascii_digit()) =>
        {
            let value: u64 = digits.parse().ok()?;
            match digits.len() {
                1 => value * 100,
                2 => value * 10,
                _ => value,
            }
        }
        Some(_) => return None,
        None => 0,
    };
    Some(Duration::from_millis(
        (minutes * 60 + seconds) * 1000 + millis,
    ))
}

/// Formats a time as an LRC timestamp, `mm:ss.xx`.
#[must_use]
pub fn format_time(time: Duration) -> String {
    let centis = time.as_millis() / 10;
    format!(
        "{:02}:{:02}.{:02}",
        centis / 6000,
        (centis / 100) % 60,
        centis % 100
    )
}

fn shift(time: Duration, offset_ms: i64) -> Duration {
    // A positive offset makes the lyrics appear sooner (LRC convention).
    let millis = i128::try_from(time.as_millis()).unwrap_or(i128::MAX) - i128::from(offset_ms);
    Duration::from_millis(u64::try_from(millis.max(0)).unwrap_or(u64::MAX))
}

/// Splits enhanced LRC text into words; returns the plain text and the timed words.
fn parse_words(text: &str) -> (String, Vec<Word>) {
    let mut words: Vec<Word> = Vec::new();
    let mut plain = String::with_capacity(text.len());
    let mut rest = text;
    let mut current: Option<Word> = None;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('<')
            && let Some(end) = after.find('>')
            && let Some(time) = parse_time(&after[..end])
        {
            if let Some(word) = current.take()
                && !word.text.is_empty()
            {
                words.push(word);
            }
            current = Some(Word {
                time,
                text: String::new(),
            });
            rest = &after[end + 1..];
            continue;
        }
        let c = rest.chars().next().unwrap_or_default();
        plain.push(c);
        if let Some(word) = &mut current {
            word.text.push(c);
        }
        rest = &rest[c.len_utf8()..];
    }
    if let Some(word) = current
        && !word.text.is_empty()
    {
        words.push(word);
    }
    (plain.trim().to_owned(), words)
}

/// Parses LRC text; lines without a time tag are ignored.
///
/// Metadata tags (`ti`, `ar`, `al`, `offset`) are read, several time tags on one line
/// produce one line each, and enhanced `<mm:ss.xx>` word tags become [`Line::words`]. The
/// offset is applied to every time. Text without any time tag gives no lines, which tells
/// unsynchronized lyrics apart.
#[must_use]
pub fn parse(text: &str) -> Lrc {
    let mut lrc = Lrc::default();
    let mut raw: Vec<(Duration, String, Vec<Word>)> = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim_start_matches('\u{feff}').trim();
        let mut times = Vec::new();
        while let Some(after) = rest.strip_prefix('[') {
            let Some(end) = after.find(']') else { break };
            let tag = &after[..end];
            if let Some(time) = parse_time(tag) {
                times.push(time);
            } else if let Some((key, value)) = tag.split_once(':') {
                let value = value.trim();
                let value_opt = (!value.is_empty()).then(|| value.to_owned());
                match key.trim().to_ascii_lowercase().as_str() {
                    "ti" => lrc.title = value_opt,
                    "ar" => lrc.artist = value_opt,
                    "al" => lrc.album = value_opt,
                    "offset" => lrc.offset_ms = value.trim_start_matches('+').parse().unwrap_or(0),
                    _ => {}
                }
            }
            rest = &after[end + 1..];
        }
        while !times.is_empty() {
            // Split mid-line `[mm:ss.xx]` tags (common when lines are joined without newlines).
            let mut split_at = None;
            let mut search = rest;
            let mut offset = 0;
            while let Some(open) = search.find('[') {
                let after = &search[open + 1..];
                if let Some(close) = after.find(']')
                    && parse_time(&after[..close]).is_some()
                {
                    split_at = Some(offset + open);
                    break;
                }
                offset += open + 1;
                search = after;
            }
            let (segment, remainder) = match split_at {
                Some(pos) => (&rest[..pos], &rest[pos..]),
                None => (rest, ""),
            };
            let (plain, words) = parse_words(segment);
            for time in &times {
                raw.push((*time, plain.clone(), words.clone()));
            }
            times.clear();
            rest = remainder;
            while let Some(after) = rest.strip_prefix('[') {
                let Some(end) = after.find(']') else { break };
                let Some(time) = parse_time(&after[..end]) else {
                    break;
                };
                times.push(time);
                rest = &after[end + 1..];
            }
        }
    }
    let offset = lrc.offset_ms;
    lrc.lines = raw
        .into_iter()
        .map(|(time, text, words)| Line {
            time: shift(time, offset),
            text,
            words: words
                .into_iter()
                .map(|word| Word {
                    time: shift(word.time, offset),
                    text: word.text,
                })
                .collect(),
        })
        .collect();
    // Stable, so lines sharing a time keep their file order.
    lrc.lines.sort_by_key(|line| line.time);
    lrc
}

impl Lrc {
    /// Returns true when there is at least one timed line.
    #[must_use]
    pub fn is_synced(&self) -> bool {
        !self.lines.is_empty()
    }

    /// Returns the index of the line being sung at `position`.
    #[must_use]
    pub fn line_at(&self, position: Duration) -> Option<usize> {
        let after = self.lines.partition_point(|line| line.time <= position);
        after.checked_sub(1)
    }

    /// Returns the lyrics as plain text, one line per timed line.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let lines: Vec<&str> = self.lines.iter().map(|line| line.text.as_str()).collect();
        lines.join("\n")
    }

    /// Writes the lyrics back as LRC with the offset folded into the times.
    #[must_use]
    pub fn to_lrc(&self) -> String {
        let mut out = String::new();
        for (key, value) in [
            ("ti", &self.title),
            ("ar", &self.artist),
            ("al", &self.album),
        ] {
            if let Some(value) = value {
                let _ = writeln!(out, "[{key}:{value}]");
            }
        }
        for line in &self.lines {
            let _ = write!(out, "[{}]", format_time(line.time));
            if line.words.is_empty() {
                out.push_str(&line.text);
            } else {
                for word in &line.words {
                    let _ = write!(out, "<{}>{}", format_time(word.time), word.text);
                }
            }
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[test]
    fn timestamps() {
        assert_eq!(parse_time("01:02.34"), Some(ms(62_340)));
        assert_eq!(parse_time("01:02.3"), Some(ms(62_300)));
        assert_eq!(parse_time("01:02.345"), Some(ms(62_345)));
        assert_eq!(parse_time("01:02"), Some(ms(62_000)));
        assert_eq!(parse_time("01:02:34"), Some(ms(62_340)));
        assert_eq!(parse_time("120:00.00"), Some(ms(7_200_000)));
        assert_eq!(parse_time("ar:Someone"), None);
        assert_eq!(parse_time("00:61.00"), None);
        assert_eq!(format_time(ms(62_345)), "01:02.34");
    }

    #[test]
    fn parses_metadata_offset_and_repeats() {
        let text = "\u{feff}[ti:Song]\n[ar:Artist]\n[offset:+500]\n[00:10.00]First\n[00:20.00][00:40.00]Chorus\nnot timed\n[00:30.00]Second\n";
        let lrc = parse(text);
        assert_eq!(lrc.title.as_deref(), Some("Song"));
        assert_eq!(lrc.artist.as_deref(), Some("Artist"));
        assert_eq!(lrc.offset_ms, 500);
        let times: Vec<u64> = lrc
            .lines
            .iter()
            .map(|l| u64::try_from(l.time.as_millis()).unwrap())
            .collect();
        assert_eq!(times, vec![9_500, 19_500, 29_500, 39_500]);
        assert_eq!(lrc.lines[3].text, "Chorus");
        assert_eq!(lrc.line_at(ms(0)), None);
        assert_eq!(lrc.line_at(ms(19_500)), Some(1));
        assert_eq!(lrc.line_at(ms(100_000)), Some(3));
        assert_eq!(lrc.plain_text(), "First\nChorus\nSecond\nChorus");

        let negative = parse("[offset:-1000]\n[00:01.00]x");
        assert_eq!(negative.lines[0].time, ms(2_000));
    }

    #[test]
    fn parses_enhanced_words() {
        let lrc = parse("[00:12.00]<00:12.00>Hello <00:12.50>big <00:13.10>world");
        let line = &lrc.lines[0];
        assert_eq!(line.text, "Hello big world");
        let words: Vec<(&str, Duration)> = line
            .words
            .iter()
            .map(|w| (w.text.as_str(), w.time))
            .collect();
        assert_eq!(
            words,
            vec![
                ("Hello ", ms(12_000)),
                ("big ", ms(12_500)),
                ("world", ms(13_100))
            ]
        );
        assert_eq!(parse(&lrc.to_lrc()), lrc);
    }

    #[test]
    fn plain_text_has_no_lines() {
        let lrc = parse("Just words\nNo timing");
        assert!(!lrc.is_synced());
    }

    #[test]
    fn round_trip_folds_offset() {
        let lrc = parse("[ti:T]\n[offset:250]\n[00:01.25]a\n");
        let written = lrc.to_lrc();
        assert_eq!(written, "[ti:T]\n[00:01.00]a\n");
    }

    #[test]
    fn splits_embedded_timestamps() {
        let lrc = parse(
            "[00:24.00]Metal![00:25.19] I got the fire, the fire of yore\n\
             [00:34.00]I'll ride the storm [Chorus] that will save us[00:37.55] Next line",
        );
        let items: Vec<(Duration, &str)> = lrc
            .lines
            .iter()
            .map(|l| (l.time, l.text.as_str()))
            .collect();
        assert_eq!(
            items,
            vec![
                (ms(24_000), "Metal!"),
                (ms(25_190), "I got the fire, the fire of yore"),
                (ms(34_000), "I'll ride the storm [Chorus] that will save us"),
                (ms(37_550), "Next line"),
            ]
        );
    }
}
