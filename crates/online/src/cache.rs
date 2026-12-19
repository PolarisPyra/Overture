//! A file-per-entry disk cache with expiry.

// Rust guideline compliant 2026-10-09

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use md5::{Digest, Md5};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::Error;

/// Caches byte blobs or JSON values on disk, each for a fixed time.
///
/// Each key maps to one file named after the MD5 hash of the key, so any string (a URL, an
/// artist name) is a valid key. Age is the file's modification time; entries older than the
/// time-to-live are treated as missing and removed by [`DiskCache::purge_expired`]. Writes go
/// through a temporary file and a rename, so readers never see partial entries.
#[derive(Clone, Debug)]
pub struct DiskCache {
    dir: PathBuf,
    ttl: Duration,
}

impl DiskCache {
    /// Creates a cache in `dir` (created on first write) whose entries live for `ttl`.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>, ttl: Duration) -> Self {
        Self {
            dir: dir.into(),
            ttl,
        }
    }

    /// Returns the directory holding the entries.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the file an entry is stored in, whether or not it exists.
    #[must_use]
    pub fn path_for(&self, key: &str) -> PathBuf {
        let digest = Md5::digest(key.as_bytes());
        let name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        self.dir.join(name)
    }

    fn is_fresh(&self, path: &Path) -> bool {
        fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age < self.ttl)
    }

    /// Returns a fresh entry's bytes, or `None` when it is missing, expired or unreadable.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let path = self.path_for(key);
        if !self.is_fresh(&path) {
            return None;
        }
        fs::read(path).ok()
    }

    /// Returns a fresh entry parsed as JSON; unparsable entries count as missing.
    #[must_use]
    pub fn get_json<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_slice(&self.get(key)?).ok()
    }

    /// Stores `bytes` under `key`, replacing any previous entry.
    ///
    /// # Errors
    ///
    /// Fails when the directory or the file cannot be written.
    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<(), Error> {
        fs::create_dir_all(&self.dir)?;
        let path = self.path_for(key);
        let temporary = path.with_extension("tmp");
        fs::write(&temporary, bytes)?;
        fs::rename(&temporary, &path)?;
        Ok(())
    }

    /// Stores `value` as JSON under `key`.
    ///
    /// # Errors
    ///
    /// Fails when the value cannot be serialized or the file cannot be written.
    pub fn put_json<T: Serialize>(&self, key: &str, value: &T) -> Result<(), Error> {
        let bytes = serde_json::to_vec(value)?;
        self.put(key, &bytes)
    }

    /// Removes an entry; a missing entry is not an error.
    ///
    /// # Errors
    ///
    /// Fails when the file exists but cannot be removed.
    pub fn remove(&self, key: &str) -> Result<(), Error> {
        match fs::remove_file(self.path_for(key)) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Deletes every expired entry and returns how many were removed.
    ///
    /// # Errors
    ///
    /// Fails when the directory exists but cannot be listed.
    pub fn purge_expired(&self) -> Result<usize, Error> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() && !self.is_fresh(&path) && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::temp_dir;

    #[test]
    fn stores_and_expires() {
        let dir = temp_dir("cache");
        let cache = DiskCache::new(&dir, Duration::from_secs(3600));
        assert_eq!(cache.get("k"), None);
        cache.put("k", b"value").unwrap();
        assert_eq!(cache.get("k").as_deref(), Some(&b"value"[..]));
        cache.put_json("j", &vec![1, 2]).unwrap();
        assert_eq!(cache.get_json::<Vec<i32>>("j"), Some(vec![1, 2]));
        cache.remove("k").unwrap();
        cache.remove("k").unwrap();
        assert_eq!(cache.get("k"), None);

        let expired = DiskCache::new(&dir, Duration::ZERO);
        assert_eq!(expired.get("j"), None);
        assert_eq!(expired.purge_expired().unwrap(), 1);
        assert_eq!(cache.get_json::<Vec<i32>>("j"), None);
    }
}
