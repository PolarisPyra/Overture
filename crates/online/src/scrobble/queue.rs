//! The persistent queue of scrobbles waiting to be accepted by a backend.

// Rust guideline compliant 2026-10-09

use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::Scrobble;
use crate::error::Error;

/// A scrobble waiting for one backend.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Entry {
    /// The [`super::Backend::id`] of the backend that has not accepted it yet.
    pub backend: String,
    pub scrobble: Scrobble,
}

impl Entry {
    /// Returns true when both entries describe the same listen for the same backend.
    fn same_listen(&self, other: &Self) -> bool {
        self.backend == other.backend
            && self.scrobble.timestamp == other.scrobble.timestamp
            && self.scrobble.track.artist == other.scrobble.track.artist
            && self.scrobble.track.title == other.scrobble.track.title
    }
}

/// Scrobbles not yet accepted, stored one JSON object per line.
///
/// New entries are appended to the file; removals rewrite it through a temporary file and a
/// rename, so a crash never loses the queue. Lines that cannot be parsed (for example a line
/// cut short by a crash) are skipped when the file is opened. The same listen is never queued
/// twice for the same backend.
#[derive(Debug)]
pub struct ScrobbleQueue {
    path: PathBuf,
    entries: Vec<Entry>,
}

impl ScrobbleQueue {
    /// Opens the queue stored at `path`; a missing file is an empty queue.
    ///
    /// # Errors
    ///
    /// Fails when the file exists but cannot be read.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, Error> {
        let path = path.into();
        let entries = match fs::read_to_string(&path) {
            Ok(text) => text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .filter_map(|line| serde_json::from_str::<Entry>(line).ok())
                .collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self { path, entries })
    }

    /// Returns where the queue is stored.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the number of queued entries over all backends.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns true when nothing is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns every queued entry, oldest first.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Queues an entry and appends it to the file; returns false for a duplicate.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be written; the entry is then not queued.
    pub fn push(&mut self, entry: Entry) -> Result<bool, Error> {
        if self.entries.iter().any(|queued| queued.same_listen(&entry)) {
            return Ok(false);
        }
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_string(&entry)?;
        line.push('\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        self.entries.push(entry);
        Ok(true)
    }

    /// Returns up to `max` of the oldest scrobbles queued for `backend`.
    #[must_use]
    pub fn batch(&self, backend: &str, max: usize) -> Vec<Scrobble> {
        self.entries
            .iter()
            .filter(|entry| entry.backend == backend)
            .take(max)
            .map(|entry| entry.scrobble.clone())
            .collect()
    }

    /// Returns how many scrobbles are queued for `backend`.
    #[must_use]
    pub fn count(&self, backend: &str) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.backend == backend)
            .count()
    }

    /// Removes `scrobbles` queued for `backend` and rewrites the file.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be rewritten; the entries are removed from memory anyway
    /// and the file is rewritten by the next successful change.
    pub fn remove(&mut self, backend: &str, scrobbles: &[Scrobble]) -> Result<(), Error> {
        let before = self.entries.len();
        self.entries
            .retain(|entry| entry.backend != backend || !scrobbles.contains(&entry.scrobble));
        if self.entries.len() == before {
            return Ok(());
        }
        self.rewrite()
    }

    /// Removes everything queued for `backend`, for example after the user signs out.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be rewritten.
    pub fn clear(&mut self, backend: &str) -> Result<(), Error> {
        self.entries.retain(|entry| entry.backend != backend);
        self.rewrite()
    }

    fn rewrite(&self) -> Result<(), Error> {
        let mut name = self.path.file_name().unwrap_or_default().to_os_string();
        name.push(".tmp");
        let temporary = self.path.with_file_name(name);
        {
            let mut writer = BufWriter::new(fs::File::create(&temporary)?);
            for entry in &self.entries {
                serde_json::to_writer(&mut writer, entry)?;
                writer.write_all(b"\n")?;
            }
            writer.flush()?;
            writer.get_ref().sync_all()?;
        }
        fs::rename(&temporary, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scrobble::TrackMeta;
    use crate::test_support::temp_dir;

    fn entry(backend: &str, timestamp: u64) -> Entry {
        Entry {
            backend: backend.into(),
            scrobble: Scrobble {
                track: TrackMeta {
                    artist: "A".into(),
                    title: "T".into(),
                    ..TrackMeta::default()
                },
                timestamp,
            },
        }
    }

    #[test]
    fn persists_dedupes_and_removes() {
        let path = temp_dir("queue").join("scrobbles.jsonl");
        let mut queue = ScrobbleQueue::open(&path).unwrap();
        assert!(queue.is_empty());
        assert!(queue.push(entry("lastfm", 1)).unwrap());
        assert!(queue.push(entry("lastfm", 2)).unwrap());
        assert!(queue.push(entry("listenbrainz", 1)).unwrap());
        assert!(!queue.push(entry("lastfm", 1)).unwrap());

        let mut reopened = ScrobbleQueue::open(&path).unwrap();
        assert_eq!(reopened.len(), 3);
        assert_eq!(reopened.count("lastfm"), 2);
        let batch = reopened.batch("lastfm", 1);
        assert_eq!(batch[0].timestamp, 1);
        reopened.remove("lastfm", &batch).unwrap();

        let again = ScrobbleQueue::open(&path).unwrap();
        assert_eq!(
            again.entries(),
            &[entry("lastfm", 2), entry("listenbrainz", 1)]
        );
    }

    #[test]
    fn skips_corrupt_lines() {
        let path = temp_dir("queue-corrupt").join("q.jsonl");
        let good = serde_json::to_string(&entry("lastfm", 7)).unwrap();
        fs::write(&path, format!("{good}\n{{\"backend\":\"lastfm\",\"scr\n")).unwrap();
        let queue = ScrobbleQueue::open(&path).unwrap();
        assert_eq!(queue.len(), 1);
    }
}
