//! Lyrics of library tracks: read from the track or found on LRCLIB, timed per word.
//!
//! Lyrics come from a `.lrc` file beside the track or its tags first. When those
//! are missing or unsynced, LRCLIB is asked on its own, and its
//! answers (and misses) are kept on disk. Every synced line is split into words
//! with start and end times: real ones from enhanced LRC, else estimated from the
//! line length, so the view can sweep through each word as it is sung.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{AsyncApp, Context, SharedString, WeakEntity};
use overture_library::{TrackId, lyrics_text_for};
use overture_online::{
    DiskCache, Http,
    lyrics::{Lrclib, LyricsQuery, lrc},
};
use overture_system::settings::LyricsSettings;

use super::Store;

/// Tracks whose lyrics are kept in memory before the cache starts over.
///
/// LRCLIB answers also live on disk, so a dropped entry costs a file read,
/// not a network lookup; a few dozen covers the queue around the playing track.
const CACHE_LIMIT: usize = 48;
/// How long lyrics found on LRCLIB are kept on disk.
const FOUND_TTL: Duration = Duration::from_secs(180 * 24 * 60 * 60);
/// How long a track LRCLIB had nothing for is not asked about again.
const MISS_TTL: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// How long LRCLIB may take to answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);
/// How long after a failed lookup the track is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(90);
/// A pause this long before the first line, or between lines, shows as a gap.
const MIN_GAP: Duration = Duration::from_secs(5);
/// Characters sung per second, to estimate word times when a line has none.
const CHARS_PER_SECOND: f32 = 11.0;
/// Shortest time a line is estimated to take.
const MIN_LINE_SECONDS: f32 = 0.9;
/// Pauses up to this long after a line are taken as the line being held.
const HELD_SECONDS: f32 = 7.0;

/// Where the lyrics of a track stand.
#[derive(Debug, Clone, PartialEq)]
pub enum LyricsStatus {
    /// They are being read or looked up.
    Loading,
    /// The track has lyrics, synced or plain.
    Ready(Arc<TrackLyrics>),
    /// The track is known to have no words.
    Instrumental,
    /// The track has none, or is not in the library.
    Missing,
}

/// Where a track's lyrics came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LyricsSource {
    /// A `.lrc` file beside the track or its tags.
    Track,
    /// The LRCLIB database.
    Lrclib,
}

/// A stretch of a word sung from `start` to `end`, carrying `weight` of its width.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Piece {
    start: Duration,
    end: Duration,
    weight: f32,
}

/// A word of a lyric line, as drawn: text between spaces.
#[derive(Debug, Clone, PartialEq)]
pub struct LyricWord {
    /// The word without surrounding spaces.
    pub text: SharedString,
    /// Whether a space separates this word from the following word.
    pub space_after: bool,
    /// Syllables or the whole word, in the order they are sung.
    pieces: Vec<Piece>,
}

impl LyricWord {
    /// How much of the word is sung at `at`, from 0 to 1, by width.
    #[must_use]
    pub fn progress(&self, at: Duration) -> f32 {
        let total: f32 = self.pieces.iter().map(|piece| piece.weight).sum();
        if total <= 0.0 {
            return 0.0;
        }
        let sung: f32 = self
            .pieces
            .iter()
            .map(|piece| piece.weight * fraction(at, piece.start, piece.end))
            .sum();
        (sung / total).clamp(0.0, 1.0)
    }

    /// When the word starts.
    #[must_use]
    pub fn start(&self) -> Duration {
        self.pieces
            .first()
            .map_or(Duration::ZERO, |piece| piece.start)
    }

    /// When the word is fully sung.
    #[must_use]
    pub fn end(&self) -> Duration {
        self.pieces.last().map_or(Duration::ZERO, |piece| piece.end)
    }
}

/// One line of lyrics.
#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    /// When the line starts; zero for unsynced lyrics.
    pub start: Duration,
    /// When the next line starts, or the track ends.
    pub end: Duration,
    /// The full text of the line, empty for an instrumental gap.
    pub text: SharedString,
    /// Whether the words carry real per-word timestamps (enhanced LRC).
    pub word_synced: bool,
    /// The words of the line; empty for an instrumental gap.
    pub words: Vec<LyricWord>,
}

impl LyricLine {
    /// Whether the line stands for a pause in the singing.
    #[must_use]
    pub fn is_gap(&self) -> bool {
        self.words.is_empty()
    }

    /// When the last word is fully sung.
    #[must_use]
    pub fn sung_until(&self) -> Duration {
        self.words.last().map_or(self.end, LyricWord::end)
    }
}

/// The lyrics of a track, ready to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackLyrics {
    /// The lines in the order they are sung.
    pub lines: Vec<LyricLine>,
    /// Whether the lines carry times.
    pub synced: bool,
    /// Where they came from.
    pub source: LyricsSource,
}

impl TrackLyrics {
    /// The index of the line sung at `at`, for synced lyrics.
    #[must_use]
    pub fn line_at(&self, at: Duration) -> Option<usize> {
        if !self.synced {
            return None;
        }
        self.lines.iter().rposition(|line| line.start <= at)
    }

    /// Parses LRC text, or plain text with one line per text line.
    ///
    /// `length` is the track's duration and closes the last line. Returns
    /// `None` when the text holds no words.
    #[must_use]
    pub fn parse(text: &str, length: Duration, source: LyricsSource) -> Option<Self> {
        let parsed = lrc::parse(text);
        let lyrics = if parsed.lines.is_empty() {
            Self {
                lines: plain_lines(text),
                synced: false,
                source,
            }
        } else {
            Self {
                lines: synced_lines(&parsed.lines, length),
                synced: true,
                source,
            }
        };
        lyrics
            .lines
            .iter()
            .any(|line| !line.is_gap())
            .then_some(lyrics)
    }
}

/// A finished lookup.
#[derive(Debug, Clone)]
enum Entry {
    /// Lyrics were found.
    Found(Arc<TrackLyrics>),
    /// The track has no words.
    Instrumental,
    /// Nothing was found.
    Missing,
    /// LRCLIB could not be reached at this time; the track is tried again later.
    Failed(Instant),
}

/// Lyrics read so far, by track.
#[derive(Debug, Default)]
pub(super) struct LyricsCache {
    /// Finished lookups.
    entries: HashMap<TrackId, Entry>,
    /// Tracks being looked up.
    pending: HashSet<TrackId>,
    /// The LRCLIB client, made on the first online lookup.
    client: Option<Lrclib>,
}

/// What to look a track up by.
struct Lookup {
    path: PathBuf,
    length: Duration,
    query: LyricsQuery,
    online: Option<(Lrclib, LookupCaches)>,
}

/// The disk caches of LRCLIB answers.
struct LookupCaches {
    found: DiskCache,
    missing: DiskCache,
}

/// What LRCLIB had for a track.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Online {
    Synced(String),
    Plain(String),
    Instrumental,
    Nothing,
}

impl Store {
    /// Where the lyrics of track `id` stand; call [`Store::load_lyrics`] to read them.
    #[must_use]
    pub fn lyrics_status(&self, id: TrackId) -> LyricsStatus {
        let cache = &self.shell.lyrics;
        match cache.entries.get(&id) {
            Some(Entry::Found(lyrics)) => LyricsStatus::Ready(Arc::clone(lyrics)),
            Some(Entry::Instrumental) => LyricsStatus::Instrumental,
            Some(Entry::Missing | Entry::Failed(_)) => LyricsStatus::Missing,
            None if cache.pending.contains(&id) || self.library.index_of(id).is_some() => {
                LyricsStatus::Loading
            }
            None => LyricsStatus::Missing,
        }
    }

    /// Starts looking up the lyrics of track `id` unless they are known or being looked up.
    ///
    /// A lookup that failed for want of a connection is tried again after a
    /// while. Views are notified once the lyrics are in.
    pub fn load_lyrics(&mut self, id: TrackId, cx: &mut Context<Self>) {
        let cache = &mut self.shell.lyrics;
        match cache.entries.get(&id) {
            Some(Entry::Failed(at)) if at.elapsed() >= RETRY_AFTER => {
                cache.entries.remove(&id);
            }
            Some(_) => return,
            None => {}
        }
        if cache.pending.contains(&id) {
            return;
        }
        let Some(track) = self
            .library
            .index_of(id)
            .and_then(|index| self.library.tracks.get(index))
        else {
            return;
        };
        let mut query = LyricsQuery::new(track.artist.as_ref(), track.title.as_ref());
        if !track.album.trim().is_empty() {
            query = query.with_album(track.album.as_ref());
        }
        if !track.duration.is_zero() {
            query = query.with_duration(track.duration);
        }
        // Lookups are automatic: lyrics missing from the files always come from LRCLIB.
        let online = Some({
            let client = cache
                .client
                .get_or_insert_with(|| Lrclib::new().with_http(Http::with_timeout(REQUEST_TIMEOUT)))
                .clone();
            let dir = overture_system::lyrics_cache_dir();
            let caches = LookupCaches {
                found: DiskCache::new(dir.join("lrclib"), FOUND_TTL),
                missing: DiskCache::new(dir.join("lrclib-missing"), MISS_TTL),
            };
            (client, caches)
        });
        let lookup = Lookup {
            path: track.path.clone(),
            length: track.duration,
            query,
            online,
        };
        let settings = self.config.lyrics;
        cache.pending.insert(id);
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let entry = cx
                .background_executor()
                .spawn(async move { look_up(&lookup, &settings) })
                .await;
            let _ = this.update(cx, |store, cx| {
                let cache = &mut store.shell.lyrics;
                cache.pending.remove(&id);
                if cache.entries.len() >= CACHE_LIMIT {
                    cache.entries.clear();
                }
                cache.entries.insert(id, entry);
                cx.notify();
            });
        })
        .detach();
    }

    /// Changes how lyrics are found and shown, and saves the settings.
    ///
    /// Turning online lookups on forgets the tracks that had no lyrics, so
    /// they are looked up again.
    pub fn set_lyrics_settings(
        &mut self,
        change: impl FnOnce(&mut LyricsSettings),
        cx: &mut Context<Self>,
    ) {
        let before = self.config.lyrics;
        change(&mut self.config.lyrics);
        if self.config.lyrics == before {
            return;
        }
        if self.config.lyrics.fetch_online != before.fetch_online
            || self.config.lyrics.prefer_synced != before.prefer_synced
        {
            self.shell
                .lyrics
                .entries
                .retain(|_, entry| matches!(entry, Entry::Found(lyrics) if lyrics.synced));
            if let Some(id) = self.player.track {
                self.load_lyrics(id, cx);
            }
        }
        self.save_later(cx);
        cx.notify();
    }
}

/// Finds the lyrics of a track: in its files first, then on LRCLIB.
///
/// Synced lyrics from LRCLIB win over plain ones from the track unless
/// `settings` say otherwise.
fn look_up(lookup: &Lookup, settings: &LyricsSettings) -> Entry {
    let local = lyrics_text_for(&lookup.path)
        .and_then(|text| TrackLyrics::parse(&text, lookup.length, LyricsSource::Track));
    if local.as_ref().is_some_and(|lyrics| lyrics.synced) {
        return found(local);
    }
    let Some((client, caches)) = &lookup.online else {
        return found(local);
    };
    if local.is_some() && !settings.prefer_synced {
        return found(local);
    }
    let online = match ask_lrclib(client, caches, &lookup.query) {
        Ok(online) => online,
        Err(()) if local.is_some() => return found(local),
        Err(()) => return Entry::Failed(Instant::now()),
    };
    let parse = |text: &str| TrackLyrics::parse(text, lookup.length, LyricsSource::Lrclib);
    match online {
        Online::Synced(text) => found(parse(&text).or(local)),
        Online::Plain(text) => found(local.or_else(|| parse(&text))),
        Online::Instrumental if local.is_none() => Entry::Instrumental,
        Online::Instrumental | Online::Nothing => found(local),
    }
}

/// The entry for `lyrics`, missing when there are none.
fn found(lyrics: Option<TrackLyrics>) -> Entry {
    lyrics.map_or(Entry::Missing, |lyrics| Entry::Found(Arc::new(lyrics)))
}

/// LRCLIB's lyrics for `query`, from the disk cache when it was asked before.
///
/// Fails when LRCLIB cannot be reached; nothing is cached then.
fn ask_lrclib(client: &Lrclib, caches: &LookupCaches, query: &LyricsQuery) -> Result<Online, ()> {
    let key = cache_key(query);
    if let Some(bytes) = caches.found.get(&key)
        && let Some(online) = decode(&String::from_utf8_lossy(&bytes))
    {
        return Ok(online);
    }
    if caches.missing.get(&key).is_some() {
        return Ok(Online::Nothing);
    }
    let result = client.get(query).map_err(|error| {
        log::info!("lyrics lookup failed: {error}");
    })?;
    let online = match result {
        Some(result) => match (result.synced, result.plain) {
            (Some(synced), _) if !lrc::parse(&synced).lines.is_empty() => Online::Synced(synced),
            (_, Some(plain)) => Online::Plain(plain),
            _ if result.instrumental => Online::Instrumental,
            _ => Online::Nothing,
        },
        None => Online::Nothing,
    };
    // A full disk or a read-only cache only costs a lookup next time.
    let _ = match &online {
        Online::Nothing => caches.missing.put(&key, b""),
        found => caches.found.put(&key, encode(found).as_bytes()),
    };
    Ok(online)
}

/// The cache key of a lookup: what LRCLIB is asked, folded to lowercase.
fn cache_key(query: &LyricsQuery) -> String {
    format!(
        "{}\u{1f}{}\u{1f}{}\u{1f}{}",
        query.artist.trim().to_lowercase(),
        query.title.trim().to_lowercase(),
        query.album.as_deref().unwrap_or("").trim().to_lowercase(),
        query.duration.map_or(0, |duration| duration.as_secs()),
    )
}

/// An LRCLIB answer as cache file text: its kind on the first line, then the lyrics.
fn encode(online: &Online) -> String {
    match online {
        Online::Synced(text) => format!("synced\n{text}"),
        Online::Plain(text) => format!("plain\n{text}"),
        Online::Instrumental => "instrumental\n".to_owned(),
        Online::Nothing => "nothing\n".to_owned(),
    }
}

/// Reads cache file text written by [`encode`].
fn decode(text: &str) -> Option<Online> {
    let (kind, body) = text.split_once('\n').unwrap_or((text, ""));
    match kind {
        "synced" => Some(Online::Synced(body.to_owned())),
        "plain" => Some(Online::Plain(body.to_owned())),
        "instrumental" => Some(Online::Instrumental),
        "nothing" => Some(Online::Nothing),
        _ => None,
    }
}

/// How far `at` is through the span from `start` to `end`, from 0 to 1.
fn fraction(at: Duration, start: Duration, end: Duration) -> f32 {
    if at <= start {
        0.0
    } else if at >= end {
        1.0
    } else {
        (at - start).as_secs_f32() / (end - start).as_secs_f32()
    }
}

/// Unsynced lines: one per non-empty text line, without LRC tags.
fn plain_lines(text: &str) -> Vec<LyricLine> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_tag_line(line))
        .map(|line| LyricLine {
            start: Duration::ZERO,
            end: Duration::ZERO,
            text: line.to_owned().into(),
            word_synced: false,
            words: split_words(line)
                .into_iter()
                .map(|(text, space_after)| LyricWord {
                    text: text.into(),
                    space_after,
                    pieces: Vec::new(),
                })
                .collect(),
        })
        .collect()
}

/// Whether `line` is an LRC metadata tag such as `[ar:Someone]`.
fn is_tag_line(line: &str) -> bool {
    line.starts_with('[') && line.ends_with(']') && line.contains(':')
}

/// Synced lines with per-word times and gaps for long pauses.
fn synced_lines(lines: &[lrc::Line], length: Duration) -> Vec<LyricLine> {
    let mut out: Vec<LyricLine> = Vec::with_capacity(lines.len() + 4);
    let gap_at = |start: Duration| LyricLine {
        start,
        end: start,
        text: SharedString::default(),
        word_synced: false,
        words: Vec::new(),
    };
    if let Some(first) = lines.iter().find(|line| !line.text.trim().is_empty())
        && first.time >= MIN_GAP
    {
        out.push(gap_at(Duration::ZERO));
    }
    for (index, line) in lines.iter().enumerate() {
        let next = lines
            .get(index + 1)
            .map_or_else(|| length.max(line.time + MIN_GAP), |next| next.time);
        let span = next.saturating_sub(line.time);
        if line.text.trim().is_empty() {
            // Empty lines mark pauses; short ones only space the text.
            if span >= MIN_GAP && out.last().is_some_and(|last| !last.is_gap()) {
                out.push(gap_at(line.time));
            }
            continue;
        }
        let (words, word_synced) = timed_words(line, span);
        let sung = words.last().map_or(line.time, LyricWord::end);
        out.push(LyricLine {
            start: line.time,
            end: next,
            text: line.text.trim().to_owned().into(),
            word_synced,
            words,
        });
        let rest = next.saturating_sub(sung);
        let followed_by_gap = lines
            .get(index + 1)
            .is_some_and(|next| next.text.trim().is_empty());
        if rest >= MIN_GAP + Duration::from_secs(1) && !followed_by_gap && index + 1 < lines.len() {
            out.push(gap_at(sung + Duration::from_millis(600)));
        }
    }
    // Lines end where the next one starts.
    for index in 0..out.len() {
        let end = out
            .get(index + 1)
            .map_or_else(|| length.max(out[index].start), |next| next.start);
        out[index].end = end;
    }
    out
}

/// The words of `line`, and whether they came from real enhanced LRC timestamps.
fn timed_words(line: &lrc::Line, span: Duration) -> (Vec<LyricWord>, bool) {
    let joined: String = line.words.iter().map(|word| word.text.as_str()).collect();
    if !line.words.is_empty() && joined.trim() == line.text.trim() {
        return (enhanced_words(line, span), true);
    }
    let words = split_words(&line.text);
    let chars: usize = words.iter().map(|(word, _)| word.chars().count() + 1).sum();
    #[expect(clippy::cast_precision_loss, reason = "lines are short")]
    let natural = (chars as f32 / CHARS_PER_SECOND).max(MIN_LINE_SECONDS);
    let span_seconds = span.as_secs_f32();
    let sung = if span_seconds <= HELD_SECONDS {
        natural.max(span_seconds * 0.6).min(span_seconds)
    } else {
        natural.min(span_seconds)
    };
    let mut at = line.time;
    let words = words
        .into_iter()
        .map(|(text, space_after)| {
            let weight = text.chars().count() + 1;
            #[expect(clippy::cast_precision_loss, reason = "lines are short")]
            let length = Duration::from_secs_f32(sung * weight as f32 / chars.max(1) as f32);
            let piece = Piece {
                start: at,
                end: at + length,
                weight: 1.0,
            };
            at += length;
            LyricWord {
                text: text.into(),
                space_after,
                pieces: vec![piece],
            }
        })
        .collect();
    (words, false)
}

/// Words from enhanced LRC syllables: syllables join until one ends in a space.
fn enhanced_words(line: &lrc::Line, span: Duration) -> Vec<LyricWord> {
    let line_end = line.time + span;
    let mut words: Vec<LyricWord> = Vec::new();
    let mut open = false;
    for (index, syllable) in line.words.iter().enumerate() {
        let end = line.words.get(index + 1).map_or_else(
            || {
                #[expect(clippy::cast_precision_loss, reason = "syllables are short")]
                let natural = (syllable.text.chars().count() as f32 / CHARS_PER_SECOND * 2.0)
                    .max(MIN_LINE_SECONDS * 0.5);
                (syllable.time + Duration::from_secs_f32(natural)).min(line_end)
            },
            |next| next.time,
        );
        let end = end.max(syllable.time);
        let trimmed = syllable.text.trim();
        if !trimmed.is_empty() {
            #[expect(clippy::cast_precision_loss, reason = "syllables are short")]
            let piece = Piece {
                start: syllable.time,
                end,
                weight: trimmed.chars().count() as f32,
            };
            let joins = open && !syllable.text.starts_with(char::is_whitespace);
            if !joins
                && let Some(prev) = words.last_mut()
                && syllable.text.starts_with(char::is_whitespace)
            {
                prev.space_after = true;
            }
            match words.last_mut() {
                Some(word) if joins => {
                    word.text = format!("{}{trimmed}", word.text).into();
                    word.pieces.push(piece);
                }
                _ => words.push(LyricWord {
                    text: trimmed.to_owned().into(),
                    space_after: false,
                    pieces: vec![piece],
                }),
            }
            open = true;
        }
        if syllable.text.ends_with(char::is_whitespace) {
            if let Some(prev) = words.last_mut() {
                prev.space_after = true;
            }
            open = false;
        }
    }
    words
}

/// Splits `line` into the words drawn as units, with whether a space follows each.
///
/// Text in scripts written without spaces, such as Chinese or Japanese, is split
/// into single characters so long lines can still wrap.
fn split_words(line: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for word in line.split_whitespace() {
        if word.chars().any(is_wide) {
            let mut latin = String::new();
            for c in word.chars() {
                if is_wide(c) {
                    if !latin.is_empty() {
                        out.push((std::mem::take(&mut latin), false));
                    }
                    out.push((c.to_string(), false));
                } else {
                    latin.push(c);
                }
            }
            if !latin.is_empty() {
                out.push((latin, false));
            }
            if let Some(last) = out.last_mut() {
                last.1 = true;
            }
        } else {
            out.push((word.to_owned(), true));
        }
    }
    out
}

/// Whether `c` belongs to a script written without spaces between words.
fn is_wide(c: char) -> bool {
    matches!(u32::from(c),
        0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FFFF)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(seconds: f32) -> Duration {
        Duration::from_secs_f32(seconds)
    }

    #[test]
    fn plain_text_is_unsynced() {
        let lyrics = TrackLyrics::parse(
            "[ar:Band]\nHello there\n\nSecond line\n",
            secs(100.0),
            LyricsSource::Track,
        )
        .unwrap();
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].words[1].text.as_ref(), "there");
        assert_eq!(lyrics.line_at(secs(5.0)), None);
    }

    #[test]
    fn estimated_words_sweep_in_order() {
        let text = "[00:01.00]one two three\n[00:04.00]next\n";
        let lyrics = TrackLyrics::parse(text, secs(10.0), LyricsSource::Track).unwrap();
        assert!(lyrics.synced);
        let line = &lyrics.lines[0];
        assert!(!line.word_synced);
        assert_eq!(line.text.as_ref(), "one two three");
        assert_eq!(line.words.len(), 3);
        assert_eq!(line.words[0].start(), secs(1.0));
        assert!(line.words[0].end() <= line.words[1].start());
        assert!(line.sung_until() <= secs(4.0));
        assert!(line.words[0].progress(secs(0.5)) < f32::EPSILON);
        assert!((line.words[2].progress(secs(4.0)) - 1.0).abs() < f32::EPSILON);
        assert_eq!(lyrics.line_at(secs(4.5)), Some(1));
    }

    #[test]
    fn enhanced_syllables_join_into_words() {
        let text =
            "[00:01.00]<00:01.00>beau<00:01.50>ti<00:02.00>ful <00:03.00>day\n[00:05.00]end\n";
        let lyrics = TrackLyrics::parse(text, secs(10.0), LyricsSource::Track).unwrap();
        assert!(lyrics.lines[0].word_synced);
        let words = &lyrics.lines[0].words;
        assert_eq!(words.len(), 2);
        assert_eq!(words[0].text.as_ref(), "beautiful");
        assert!(words[0].space_after);
        assert_eq!(words[1].start(), secs(3.0));
        assert!(!words[1].space_after);
        let halfway = words[0].progress(secs(1.5));
        assert!((halfway - 4.0 / 9.0).abs() < 0.01, "{halfway}");
    }

    #[test]
    fn long_pauses_become_gaps() {
        let text = "[00:08.00]first\n[00:10.00]\n[00:30.00]after the break\n";
        let lyrics = TrackLyrics::parse(text, secs(60.0), LyricsSource::Track).unwrap();
        let gaps: Vec<bool> = lyrics.lines.iter().map(LyricLine::is_gap).collect();
        assert_eq!(gaps, [true, false, true, false]);
        assert_eq!(lyrics.lines[0].end, secs(8.0));
        assert_eq!(lyrics.lines[2].start, secs(10.0));
        assert_eq!(lyrics.lines[3].end, secs(60.0));
    }

    #[test]
    fn wide_scripts_split_per_character() {
        let words = split_words("你好 world");
        assert_eq!(words[0], ("你".to_owned(), false));
        assert_eq!(words[1], ("好".to_owned(), true));
        assert_eq!(words[2], ("world".to_owned(), true));
    }

    #[test]
    fn cache_text_round_trips() {
        for online in [
            Online::Synced("[00:01.00]a".to_owned()),
            Online::Plain("a\nb".to_owned()),
            Online::Instrumental,
            Online::Nothing,
        ] {
            assert_eq!(decode(&encode(&online)), Some(online));
        }
        assert_eq!(decode("garbage"), None);
    }
}
