//! Finding audio files under a folder and reading the ones that changed.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use rayon::prelude::*;
use walkdir::WalkDir;

use crate::{
    cue::{self, CueSheet},
    models::Track,
    tags::{self, ScanOptions},
};

/// How far a scan has got, for the progress shown while it runs.
#[derive(Debug, Default)]
pub struct ScanProgress {
    /// Files found that need reading.
    pub total: AtomicUsize,
    /// Files read so far.
    pub done: AtomicUsize,
}

/// Walks `root` with default [`ScanOptions`]; see [`scan_with`].
#[must_use]
pub fn scan(
    root: &Path,
    known: &HashMap<PathBuf, (i64, i64)>,
    progress: &ScanProgress,
) -> (Vec<Track>, Vec<PathBuf>) {
    scan_with(root, known, progress, &ScanOptions::default())
}

/// The CUE sheet covering one audio file.
struct Cover {
    sheet: Arc<CueSheet>,
    file: usize,
    mtime: i64,
}

/// Walks `root` and reads every audio file that `known` does not already hold unchanged.
///
/// `known` maps each stored path to its modification time and size. Returns
/// the new or changed tracks, and the stored paths that are gone. Files are
/// read in parallel on the Rayon pool.
///
/// An audio file named by a `.cue` sheet in its folder becomes one track per
/// CUE entry instead of one whole-file track; such tracks store the newer of the
/// file's and the sheet's modification times, so editing the sheet rescans them.
#[must_use]
pub fn scan_with(
    root: &Path,
    known: &HashMap<PathBuf, (i64, i64)>,
    progress: &ScanProgress,
    options: &ScanOptions,
) -> (Vec<Track>, Vec<PathBuf>) {
    let now = seconds(SystemTime::now());
    let mut audio = Vec::new();
    let mut sheets = Vec::new();
    for entry in WalkDir::new(root).follow_links(true).into_iter().flatten() {
        if !entry.file_type().is_file() {
            continue;
        }
        if is_apple_double(entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let is_cue = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"));
        if !is_cue && !tags::is_audio(path) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let mtime = metadata.modified().map_or(0, seconds);
        let size = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
        if is_cue {
            sheets.push((entry.into_path(), mtime));
        } else {
            audio.push((entry.into_path(), mtime, size));
        }
    }
    let mut covers: HashMap<PathBuf, Cover> = HashMap::new();
    for (sheet_path, mtime) in sheets {
        let Ok(sheet) = cue::read_cue(&sheet_path) else {
            continue;
        };
        let sheet = Arc::new(sheet);
        for (file, entry) in sheet.files.iter().enumerate() {
            if entry.tracks.is_empty() {
                continue;
            }
            if let Some(target) = cue::resolve(&sheet_path, &entry.name) {
                covers.insert(
                    target,
                    Cover {
                        sheet: Arc::clone(&sheet),
                        file,
                        mtime,
                    },
                );
            }
        }
    }
    let mut seen = HashSet::with_capacity(audio.len());
    let mut changed = Vec::new();
    for (path, mtime, size) in audio {
        let mtime = covers
            .get(&path)
            .map_or(mtime, |cover| mtime.max(cover.mtime));
        if known.get(&path) != Some(&(mtime, size)) {
            changed.push((path.clone(), mtime, size));
        }
        seen.insert(path);
    }
    progress.total.store(changed.len(), Ordering::Relaxed);
    if changed.is_empty() {
        let gone = known
            .keys()
            .filter(|path| path.starts_with(root) && !seen.contains(*path))
            .cloned()
            .collect();
        return (Vec::new(), gone);
    }
    let tracks = on_passing_pool(|| {
        changed
            .par_iter()
            .flat_map_iter(|(path, mtime, size)| {
                let whole = tags::read(path, *mtime, *size, now, options);
                progress.done.fetch_add(1, Ordering::Relaxed);
                let Some(whole) = whole else {
                    return Vec::new();
                };
                let segments = covers.get(path).map(|cover| {
                    cue::split_tracks(&cover.sheet, cover.file, &whole, &options.separators)
                });
                match segments {
                    Some(segments) if !segments.is_empty() => segments,
                    _ => vec![whole],
                }
            })
            .collect()
    });
    let gone = known
        .keys()
        .filter(|path| path.starts_with(root) && !seen.contains(*path))
        .cloned()
        .collect();
    (tracks, gone)
}

/// Rereads the audio files at `paths` after they changed, as a scan would.
///
/// For files edited by the app itself, so the library catches up without
/// walking the music folders. Files that are gone or unreadable are left out;
/// CUE sheets are not consulted, so pass only files no sheet covers.
#[must_use]
pub fn reread(paths: &[PathBuf], options: &ScanOptions) -> Vec<Track> {
    let now = seconds(SystemTime::now());
    let read = |path: &PathBuf| {
        let metadata = std::fs::metadata(path).ok()?;
        let mtime = metadata.modified().map_or(0, seconds);
        let size = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
        tags::read(path, mtime, size, now, options)
    };
    if paths.len() <= 1 {
        return paths.iter().filter_map(read).collect();
    }
    on_passing_pool(|| paths.par_iter().filter_map(read).collect())
}

/// Runs `work` on a thread pool that lives only as long as `work` does.
///
/// Rayon's global pool, once anything touches it, keeps a thread per core
/// alive for the rest of the process. Scans and health checks are rare, so
/// their threads should go when the work is done: the pool is dropped on
/// return and its threads exit. When the pool cannot be built, as when the
/// process is out of threads, `work` runs on rayon's global pool instead.
pub(crate) fn on_passing_pool<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    match rayon::ThreadPoolBuilder::new()
        .thread_name(|index| format!("overture-scan-{index}"))
        .build()
    {
        Ok(pool) => pool.install(work),
        Err(_) => work(),
    }
}

/// Seconds since the epoch of `time`.
fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
    })
}

/// Whether `name` is a macOS AppleDouble sidecar such as `._song.flac`.
///
/// Copies from macOS leave one beside each file. They hold Finder metadata,
/// never audio, so reading them fails on every scan and costs startup time.
fn is_apple_double(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b"._")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_double_sidecars_are_not_read() {
        let root = std::env::temp_dir().join(format!("overture-scan-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("._song.flac"), b"Mac OS X metadata").unwrap();
        let progress = ScanProgress::default();

        let (tracks, removed) = scan(&root, &HashMap::new(), &progress);

        std::fs::remove_dir_all(&root).unwrap();
        assert!(tracks.is_empty());
        assert!(removed.is_empty());
        assert_eq!(
            progress.total.load(Ordering::Relaxed),
            0,
            "the sidecar was queued for reading"
        );
    }

    #[test]
    fn apple_double_matches_only_the_dot_underscore_prefix() {
        assert!(is_apple_double(std::ffi::OsStr::new("._1. sins.flac")));
        assert!(!is_apple_double(std::ffi::OsStr::new("1. sins.flac")));
        assert!(!is_apple_double(std::ffi::OsStr::new(".hidden.flac")));
    }
}
