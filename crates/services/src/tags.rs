//! Tags of files on file based providers, read over the network and cached.

// Rust guideline compliant 2026-10-09

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use overture_library::{MusicBrainz, Separators, Track, read_from_reader};
use overture_providers::{Provider, RemoteTrack, StreamOptions};
use serde::{Deserialize, Serialize};

/// Bytes fetched per request; tag headers usually fit in one or two blocks.
const BLOCK: u64 = 64 * 1024;
/// Blocks kept in memory per file (4 MiB), enough for embedded pictures lofty skips over.
const MAX_BLOCKS: usize = 64;

/// A reader that fetches fixed size blocks and keeps recent ones, so the many small
/// reads and seeks of a tag parser become a few range requests.
pub(crate) struct BlockReader<R> {
    inner: R,
    len: Option<u64>,
    position: u64,
    blocks: HashMap<u64, Arc<[u8]>>,
    order: VecDeque<u64>,
}

impl<R: Read + Seek> BlockReader<R> {
    /// Wraps `inner`; `len` is its size when already known.
    pub(crate) fn new(inner: R, len: Option<u64>) -> Self {
        Self {
            inner,
            len,
            position: 0,
            blocks: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn block(&mut self, index: u64) -> io::Result<Arc<[u8]>> {
        if let Some(block) = self.blocks.get(&index) {
            return Ok(Arc::clone(block));
        }
        self.inner.seek(SeekFrom::Start(index * BLOCK))?;
        let mut buffer = Vec::with_capacity(usize::try_from(BLOCK).unwrap_or(usize::MAX));
        (&mut self.inner).take(BLOCK).read_to_end(&mut buffer)?;
        let block: Arc<[u8]> = buffer.into();
        if self.order.len() == MAX_BLOCKS
            && let Some(oldest) = self.order.pop_front()
        {
            self.blocks.remove(&oldest);
        }
        self.order.push_back(index);
        self.blocks.insert(index, Arc::clone(&block));
        Ok(block)
    }

    fn len(&mut self) -> io::Result<u64> {
        if let Some(len) = self.len {
            return Ok(len);
        }
        let len = self.inner.seek(SeekFrom::End(0))?;
        self.len = Some(len);
        Ok(len)
    }
}

impl<R: Read + Seek> Read for BlockReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let index = self.position / BLOCK;
        let block = self.block(index)?;
        let offset = usize::try_from(self.position % BLOCK).unwrap_or(usize::MAX);
        let Some(available) = block.get(offset..) else {
            return Ok(0);
        };
        let count = available.len().min(buf.len());
        buf[..count].copy_from_slice(&available[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl<R: Read + Seek> Seek for BlockReader<R> {
    fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
        let position = match target {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len()?.checked_add_signed(delta),
        };
        let position = position
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        self.position = position;
        Ok(position)
    }
}

/// The tag fields of a track, as stored in the cache.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Tags {
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    genre: String,
    year: Option<u16>,
    track_no: Option<u32>,
    disc_no: Option<u32>,
    duration_ms: u64,
    sample_rate: Option<u32>,
    bit_depth: Option<u8>,
    bitrate: Option<u32>,
    channels: Option<u8>,
    gain_db: Option<f32>,
    album_gain_db: Option<f32>,
    track_peak: Option<f32>,
    album_peak: Option<f32>,
    artists: Vec<String>,
    album_artists: Vec<String>,
    composer: String,
    composers: Vec<String>,
    performers: Vec<String>,
    genres: Vec<String>,
    comment: String,
    disc_subtitle: String,
    bpm: Option<f32>,
    rating: Option<u8>,
    compilation: bool,
    has_lyrics: bool,
    musicbrainz: [Option<String>; 6],
}

fn strings(list: &[Arc<str>]) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

fn shared(list: &[String]) -> Arc<[Arc<str>]> {
    list.iter().map(|item| Arc::from(item.as_str())).collect()
}

fn text(value: &Option<Arc<str>>) -> Option<String> {
    value.as_deref().map(str::to_owned)
}

fn arc(value: &Option<String>) -> Option<Arc<str>> {
    value.as_deref().map(Arc::from)
}

impl Tags {
    /// Keeps the tag fields of `track`.
    pub(crate) fn from_track(track: &Track) -> Self {
        let mb = &track.musicbrainz;
        Self {
            title: track.title.to_string(),
            artist: track.artist.to_string(),
            album: track.album.to_string(),
            album_artist: track.album_artist.to_string(),
            genre: track.genre.to_string(),
            year: track.year,
            track_no: track.track_no,
            disc_no: track.disc_no,
            duration_ms: u64::try_from(track.duration.as_millis()).unwrap_or(u64::MAX),
            sample_rate: track.sample_rate,
            bit_depth: track.bit_depth,
            bitrate: track.bitrate,
            channels: track.channels,
            gain_db: track.gain_db,
            album_gain_db: track.album_gain_db,
            track_peak: track.track_peak,
            album_peak: track.album_peak,
            artists: strings(&track.artists),
            album_artists: strings(&track.album_artists),
            composer: track.composer.to_string(),
            composers: strings(&track.composers),
            performers: strings(&track.performers),
            genres: strings(&track.genres),
            comment: track.comment.to_string(),
            disc_subtitle: track.disc_subtitle.to_string(),
            bpm: track.bpm,
            rating: track.rating,
            compilation: track.compilation,
            has_lyrics: track.has_lyrics,
            musicbrainz: [
                text(&mb.recording),
                text(&mb.track),
                text(&mb.release),
                text(&mb.release_group),
                text(&mb.artist),
                text(&mb.album_artist),
            ],
        }
    }

    /// Writes the tag fields into `track`, keeping its identity and user data.
    pub(crate) fn apply(&self, track: &mut Track) {
        let [recording, mb_track, release, release_group, artist, album_artist] =
            &self.musicbrainz;
        track.title = self.title.as_str().into();
        track.artist = self.artist.as_str().into();
        track.album = self.album.as_str().into();
        track.album_artist = self.album_artist.as_str().into();
        track.genre = self.genre.as_str().into();
        track.year = self.year;
        track.track_no = self.track_no;
        track.disc_no = self.disc_no;
        track.duration = Duration::from_millis(self.duration_ms);
        track.sample_rate = self.sample_rate;
        track.bit_depth = self.bit_depth;
        track.bitrate = self.bitrate;
        track.channels = self.channels;
        track.gain_db = self.gain_db;
        track.album_gain_db = self.album_gain_db;
        track.track_peak = self.track_peak;
        track.album_peak = self.album_peak;
        track.artists = shared(&self.artists);
        track.album_artists = shared(&self.album_artists);
        track.composer = self.composer.as_str().into();
        track.composers = shared(&self.composers);
        track.performers = shared(&self.performers);
        track.genres = shared(&self.genres);
        track.comment = self.comment.as_str().into();
        track.disc_subtitle = self.disc_subtitle.as_str().into();
        track.bpm = self.bpm;
        track.rating = self.rating.or(track.rating);
        track.compilation = self.compilation;
        track.has_lyrics = self.has_lyrics || track.has_lyrics;
        track.musicbrainz = MusicBrainz {
            recording: arc(recording),
            track: arc(mb_track),
            release: arc(release),
            release_group: arc(release_group),
            artist: arc(artist),
            album_artist: arc(album_artist),
        };
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    stamp: String,
    tags: Tags,
}

/// Tags read from the files of one provider, keyed by remote id and invalidated
/// when the file's size or modification time changes.
#[derive(Debug)]
pub(crate) struct TagCache {
    path: PathBuf,
    entries: HashMap<String, Entry>,
    dirty: bool,
}

/// What identifies one version of a remote file.
fn stamp(remote: &RemoteTrack) -> String {
    format!(
        "{}:{}",
        remote.modified.unwrap_or_default(),
        remote.size.unwrap_or_default()
    )
}

impl TagCache {
    /// Loads the cache stored at `path`; a missing or damaged file starts empty.
    pub(crate) fn load(path: &Path) -> Self {
        let entries = fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path: path.to_owned(),
            entries,
            dirty: false,
        }
    }

    /// The cached tags of `remote`, if its file did not change since they were read.
    pub(crate) fn get(&self, remote: &RemoteTrack) -> Option<&Tags> {
        self.entries
            .get(&remote.id)
            .filter(|entry| entry.stamp == stamp(remote))
            .map(|entry| &entry.tags)
    }

    /// Remembers the tags read from `remote`.
    pub(crate) fn put(&mut self, remote: &RemoteTrack, tags: Tags) {
        self.entries.insert(
            remote.id.clone(),
            Entry {
                stamp: stamp(remote),
                tags,
            },
        );
        self.dirty = true;
    }

    /// Drops entries of files that are gone.
    pub(crate) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        let before = self.entries.len();
        self.entries.retain(|id, _| keep(id));
        self.dirty |= self.entries.len() != before;
    }

    /// Writes the cache back when it changed.
    pub(crate) fn save(&mut self) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec(&self.entries).map_err(io::Error::other)?;
        let partial = self.path.with_extension("part");
        fs::write(&partial, bytes)?;
        fs::rename(&partial, &self.path)?;
        self.dirty = false;
        Ok(())
    }
}

/// Reads the tags of `remote` by streaming the start (and, for some formats, the end)
/// of its file; `None` when the file cannot be opened or has no readable audio.
pub(crate) fn read_remote(
    provider: &dyn Provider,
    remote: &RemoteTrack,
    separators: &Separators,
) -> Option<Tags> {
    let reader = provider
        .open_stream(&remote.id, &StreamOptions::original())
        .ok()?;
    let len = reader.byte_len();
    // The extension guides lofty when the content alone is ambiguous.
    let name = remote.path.clone().unwrap_or_else(|| match &remote.format {
        Some(format) => format!("{}.{format}", remote.title),
        None => remote.title.clone(),
    });
    let track = read_from_reader(BlockReader::new(reader, len), Path::new(&name), separators)?;
    Some(Tags::from_track(&track))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// Counts how often the inner reader is asked for data.
    struct Counting {
        inner: Cursor<Vec<u8>>,
        seeks: usize,
    }

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl Seek for Counting {
        fn seek(&mut self, target: SeekFrom) -> io::Result<u64> {
            self.seeks += 1;
            self.inner.seek(target)
        }
    }

    #[test]
    fn block_reader_reads_like_the_inner_reader() {
        let data: Vec<u8> = (0..200_000_u32).map(|i| (i % 251) as u8).collect();
        let counting = Counting {
            inner: Cursor::new(data.clone()),
            seeks: 0,
        };
        let mut reader = BlockReader::new(counting, None);
        let mut head = [0_u8; 10];
        reader.read_exact(&mut head).unwrap();
        assert_eq!(head, data[..10]);
        reader.seek(SeekFrom::Start(65_530)).unwrap();
        let mut across = [0_u8; 20];
        reader.read_exact(&mut across).unwrap();
        assert_eq!(across, data[65_530..65_550], "reads span block boundaries");
        assert_eq!(reader.seek(SeekFrom::End(-5)).unwrap(), 199_995);
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, data[199_995..]);
        reader.seek(SeekFrom::Start(3)).unwrap();
        reader.read_exact(&mut head).unwrap();
        assert_eq!(head, data[3..13]);
        let seeks = reader.inner.seeks;
        // Blocks 0, 1, 3 plus the length probe; reading block 0 again is free.
        assert_eq!(seeks, 4);
        assert!(reader.seek(SeekFrom::Current(-100)).is_err());
    }

    #[test]
    fn cache_follows_file_changes() {
        let dir = std::env::temp_dir().join(format!("overture-tags-{}", std::process::id()));
        let path = dir.join("tags.json");
        drop(fs::remove_dir_all(&dir));
        let mut remote = RemoteTrack {
            id: "f1".into(),
            modified: Some(10),
            size: Some(100),
            ..RemoteTrack::default()
        };
        let mut cache = TagCache::load(&path);
        let tags = Tags {
            title: "Song".into(),
            duration_ms: 1000,
            ..Tags::default()
        };
        cache.put(&remote, tags.clone());
        cache.save().unwrap();
        let mut cache = TagCache::load(&path);
        assert_eq!(cache.get(&remote), Some(&tags));
        remote.size = Some(101);
        assert_eq!(cache.get(&remote), None, "a changed file is read again");
        cache.retain(|_| false);
        cache.save().unwrap();
        assert!(TagCache::load(&path).entries.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tags_round_trip_through_tracks() {
        let track = Track {
            title: "T".into(),
            artists: shared(&["A".to_owned(), "B".to_owned()]),
            duration: Duration::from_millis(1234),
            musicbrainz: MusicBrainz {
                release: Some("rel".into()),
                ..MusicBrainz::default()
            },
            ..Track::default()
        };
        let tags = Tags::from_track(&track);
        let mut copy = Track {
            remote_id: Some("keep".into()),
            ..Track::default()
        };
        tags.apply(&mut copy);
        assert_eq!(&*copy.title, "T");
        assert_eq!(copy.artists.len(), 2);
        assert_eq!(copy.duration, track.duration);
        assert_eq!(copy.musicbrainz, track.musicbrainz);
        assert_eq!(copy.remote_id.as_deref(), Some("keep"));
    }
}
