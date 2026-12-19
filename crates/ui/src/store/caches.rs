//! The caches Overture keeps on disk: how big they are, and emptying them.

// Rust guideline compliant 2026-10-09

use std::path::{Path, PathBuf};

use gpui::{AsyncApp, Context, WeakEntity};

use super::Store;

/// One cache folder and what it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheUsage {
    /// What the cache is for.
    pub label: &'static str,
    /// What emptying it costs.
    pub note: &'static str,
    /// Where it lives.
    pub folder: PathBuf,
    /// Bytes its files take.
    pub bytes: u64,
    /// How many files it holds.
    pub files: u64,
}

/// The caches the app writes, with what emptying each one costs.
fn caches() -> [(&'static str, &'static str, PathBuf); 4] {
    [
        (
            "Artwork",
            "Covers prepared for the desktop's media controls.",
            overture_system::artwork_cache_dir(),
        ),
        (
            "Lyrics",
            "Lyrics fetched online; they are fetched again when needed.",
            overture_system::lyrics_cache_dir(),
        ),
        (
            "Artist images",
            "Pictures of artists fetched online.",
            overture_system::artist_images_dir(),
        ),
        (
            "Waveforms",
            "Seek bar waveforms measured from your tracks.",
            overture_system::waveforms_dir(),
        ),
    ]
}

/// Bytes and file count of everything under `folder`; a missing folder is empty.
fn measure(folder: &Path) -> (u64, u64) {
    let mut bytes = 0;
    let mut files = 0;
    let mut pending = vec![folder.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => pending.push(entry.path()),
                Ok(meta) => {
                    bytes += meta.len();
                    files += 1;
                }
                Err(_) => {}
            }
        }
    }
    (bytes, files)
}

/// Measures every cache.
fn usage() -> Vec<CacheUsage> {
    caches()
        .into_iter()
        .map(|(label, note, folder)| {
            let (bytes, files) = measure(&folder);
            CacheUsage {
                label,
                note,
                folder,
                bytes,
                files,
            }
        })
        .collect()
}

/// Deletes what is inside `folder`, keeping the folder itself.
fn empty(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // A file that cannot be removed stays and is counted by the next measurement.
        let _ = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
    }
}

impl Store {
    /// The caches as last measured by [`Store::refresh_cache_usage`].
    #[must_use]
    pub fn cache_usage(&self) -> &[CacheUsage] {
        &self.shell.caches
    }

    /// Measures the caches in the background.
    pub fn refresh_cache_usage(&mut self, cx: &mut Context<Self>) {
        let measuring = cx.background_executor().spawn(async move { usage() });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let caches = measuring.await;
            let _ = this.update(cx, |store, cx| {
                store.shell.caches = caches;
                cx.notify();
            });
        })
        .detach();
    }

    /// Empties the cache in `folder`, which must be one of [`Store::cache_usage`], then measures again.
    pub fn clear_cache(&mut self, folder: &Path, cx: &mut Context<Self>) {
        let Some(folder) = caches()
            .into_iter()
            .map(|(_, _, known)| known)
            .find(|known| known == folder)
        else {
            return;
        };
        let clearing = cx.background_executor().spawn(async move {
            empty(&folder);
            usage()
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let caches = clearing.await;
            let _ = this.update(cx, |store, cx| {
                store.shell.caches = caches;
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emptying_keeps_the_folder_and_removes_what_is_inside() {
        let root = std::env::temp_dir().join(format!("overture-cache-test-{}", std::process::id()));
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("a.bin"), [0_u8; 10]).unwrap();
        std::fs::write(root.join("nested/b.bin"), [0_u8; 5]).unwrap();
        assert_eq!(measure(&root), (15, 2));
        empty(&root);
        assert!(root.is_dir());
        assert_eq!(measure(&root), (0, 0));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_missing_folder_measures_as_empty() {
        assert_eq!(measure(Path::new("/nonexistent/overture-cache")), (0, 0));
    }
}
