//! Fixes offered by the library health page: forgetting songs whose files are gone and moving copies to the trash.

// Rust guideline compliant 2026-10-09

use std::path::{Path, PathBuf};

use gpui::{App, AsyncApp, Context, WeakEntity};
use overture_library::{Database, DatabaseError, Library, TrackId};
use overture_system::database_file;

use super::Store;

impl Store {
    /// Removes the tracks `ids` from the library, leaving their files alone.
    ///
    /// Streamed tracks are skipped. The next scan adds any file that still
    /// exists in a music folder again.
    pub fn forget_tracks(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let paths = self.local_paths(ids);
        if paths.is_empty() {
            return;
        }
        let count = paths.len();
        self.drop_paths(paths, cx, move |cx| {
            crate::components::toast::show(removed_message(count), None, cx);
        });
    }

    /// Moves the files of tracks `ids` to the system trash, then removes them from the library.
    ///
    /// Files that cannot be trashed stay in the library; a toast reports the result.
    pub fn trash_tracks(&mut self, ids: &[TrackId], cx: &mut Context<Self>) {
        let paths = self.local_paths(ids);
        if paths.is_empty() {
            return;
        }
        let trashing = cx.background_executor().spawn(async move {
            let mut trashed = Vec::new();
            let mut failed = Vec::new();
            for path in paths {
                match trash::delete(&path) {
                    Ok(()) => trashed.push(path),
                    Err(error) => failed.push((path, error.to_string())),
                }
            }
            (trashed, failed)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (trashed, failed) = trashing.await;
            let message = trashed_message(trashed.len(), &failed);
            let _ = this.update(cx, |store, cx| {
                if trashed.is_empty() {
                    cx.defer(move |cx: &mut App| crate::components::toast::show(message, None, cx));
                } else {
                    store.drop_paths(trashed, cx, move |cx| {
                        crate::components::toast::show(message, None, cx);
                    });
                }
            });
        })
        .detach();
    }

    /// Paths of the local tracks among `ids`.
    fn local_paths(&self, ids: &[TrackId]) -> Vec<PathBuf> {
        ids.iter()
            .filter_map(|&id| self.library.track(id))
            .filter(|track| !track.is_remote())
            .map(|track| track.path.clone())
            .collect()
    }

    /// Deletes `paths` from the database in the background, reloads the library, then runs `done`.
    fn drop_paths(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut App) + 'static,
    ) {
        let dropping = cx
            .background_executor()
            .spawn(async move { without(&database_file(), &paths) });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let library = dropping.await;
            let _ = this.update(cx, |store, cx| {
                match library {
                    Ok(library) => store.replace_library(library, cx),
                    Err(error) => store.report(&error),
                }
                cx.defer(done);
            });
        })
        .detach();
    }
}

/// Deletes the tracks at `paths` from the database and returns what is left.
fn without(database: &Path, paths: &[PathBuf]) -> Result<Library, DatabaseError> {
    let mut database = Database::open(database)?;
    database.apply_scan(&[], paths)?;
    database.tracks().map(Library::new)
}

/// The toast after removing `count` songs from the library.
fn removed_message(count: usize) -> String {
    match count {
        1 => "Removed 1 song from the library".to_owned(),
        count => format!("Removed {count} songs from the library"),
    }
}

/// The toast after trashing: how many files moved and the first failure.
fn trashed_message(trashed: usize, failed: &[(PathBuf, String)]) -> String {
    let moved = match trashed {
        1 => "Moved 1 file to the trash".to_owned(),
        count => format!("Moved {count} files to the trash"),
    };
    match failed {
        [] => moved,
        [(path, error), rest @ ..] => {
            let name = path.file_name().map_or_else(
                || path.display().to_string(),
                |name| name.to_string_lossy().into_owned(),
            );
            let more = match rest.len() {
                0 => String::new(),
                count => format!(" and {count} more"),
            };
            if trashed == 0 {
                format!("Could not move \u{201c}{name}\u{201d} to the trash: {error}{more}")
            } else {
                format!("{moved}; could not move \u{201c}{name}\u{201d}: {error}{more}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_count_files() {
        assert_eq!(removed_message(1), "Removed 1 song from the library");
        assert_eq!(removed_message(3), "Removed 3 songs from the library");
        assert_eq!(trashed_message(2, &[]), "Moved 2 files to the trash");
        let failed = vec![
            (PathBuf::from("/music/a.flac"), "denied".to_owned()),
            (PathBuf::from("/music/b.flac"), "denied".to_owned()),
        ];
        assert_eq!(
            trashed_message(0, &failed[..1]),
            "Could not move \u{201c}a.flac\u{201d} to the trash: denied"
        );
        assert_eq!(
            trashed_message(1, &failed),
            "Moved 1 file to the trash; could not move \u{201c}a.flac\u{201d}: denied and 1 more"
        );
    }
}
