//! Writing edited tags to files and bringing the library up to date with them.

// Rust guideline compliant 2026-10-09

use std::path::{Path, PathBuf};

use gpui::{App, AsyncApp, Context, SharedString, WeakEntity};
use overture_library::{
    Database, DatabaseError, Library, ScanOptions, TrackId, reread,
    tag_edit::{TagEdit, write_tags},
};
use overture_system::database_file;

use super::Store;

/// Failures named in full in the toast; the rest are counted.
const NAMED_FAILURES: usize = 1;

/// How saving a batch of tag edits went.
#[derive(Debug, Default)]
struct Outcome {
    /// Files written.
    written: Vec<PathBuf>,
    /// Titles of the songs that could not be written, with why.
    failed: Vec<(SharedString, String)>,
}

impl Store {
    /// Whether the track `id` is a file whose tags the app can edit.
    #[must_use]
    pub fn tags_editable(&self, id: TrackId) -> bool {
        self.library
            .track(id)
            .is_some_and(|track| !track.is_remote() && !track.is_cue_segment())
    }

    /// Writes each edit to its track's file in the background, then rereads them.
    ///
    /// Tracks that are streamed or CUE segments are skipped; a toast reports the result.
    pub fn save_tags(&mut self, edits: Vec<(TrackId, TagEdit)>, cx: &mut Context<Self>) {
        let jobs: Vec<(PathBuf, SharedString, TagEdit)> = edits
            .into_iter()
            .filter(|(id, edit)| !edit.is_empty() && self.tags_editable(*id))
            .filter_map(|(id, edit)| {
                let track = self.library.track(id)?;
                Some((
                    track.path.clone(),
                    SharedString::from(std::sync::Arc::clone(&track.title)),
                    edit,
                ))
            })
            .collect();
        if jobs.is_empty() {
            return;
        }
        let saving = cx.background_executor().spawn(async move {
            let mut outcome = Outcome::default();
            for (path, title, edit) in jobs {
                match write_tags(&path, &edit) {
                    Ok(()) => outcome.written.push(path),
                    Err(error) => outcome.failed.push((title, error.to_string())),
                }
            }
            let library = if outcome.written.is_empty() {
                Ok(None)
            } else {
                refresh(&database_file(), &outcome.written).map(Some)
            };
            (outcome, library)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
            let (outcome, library) = saving.await;
            let _ = this.update(cx, |store, cx| {
                match library {
                    Ok(Some(library)) => store.replace_library(library, cx),
                    Ok(None) => {}
                    Err(error) => store.report(&error),
                }
                let message = saved_message(&outcome);
                let written = outcome.written;
                cx.defer(move |cx: &mut App| {
                    crate::covers::forget(&written, cx);
                    crate::components::toast::show(message, None, cx);
                });
            });
        })
        .detach();
    }
}

/// Stores the tags now in `paths` and returns the updated library.
fn refresh(database: &Path, paths: &[PathBuf]) -> Result<Library, DatabaseError> {
    let mut database = Database::open(database)?;
    let tracks = reread(paths, &ScanOptions::default());
    // Only tags were written: the measured loudness still holds.
    database.apply_retag(&tracks)?;
    database.tracks().map(Library::new)
}

/// The toast after saving: how many songs were saved and what failed.
fn saved_message(outcome: &Outcome) -> String {
    let saved = match outcome.written.len() {
        1 => "Saved the tags of 1 song".to_owned(),
        count => format!("Saved the tags of {count} songs"),
    };
    match outcome.failed.as_slice() {
        [] => saved,
        [(title, error)] if outcome.written.is_empty() => {
            format!("Could not save \u{201c}{title}\u{201d}: {error}")
        }
        failed => {
            let named: Vec<String> = failed
                .iter()
                .take(NAMED_FAILURES)
                .map(|(title, error)| format!("\u{201c}{title}\u{201d}: {error}"))
                .collect();
            let rest = failed.len() - named.len();
            let more = if rest > 0 {
                format!(" and {rest} more")
            } else {
                String::new()
            };
            format!(
                "{saved}; {} failed ({}{more})",
                failed.len(),
                named.join(", ")
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_count_saved_and_failed_songs() {
        let mut outcome = Outcome {
            written: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            failed: Vec::new(),
        };
        assert_eq!(saved_message(&outcome), "Saved the tags of 2 songs");
        outcome.failed = vec![
            ("One".into(), "locked".to_owned()),
            ("Two".into(), "locked".to_owned()),
        ];
        assert_eq!(
            saved_message(&outcome),
            "Saved the tags of 2 songs; 2 failed (\u{201c}One\u{201d}: locked and 1 more)"
        );
        outcome.written.clear();
        outcome.failed.truncate(1);
        assert_eq!(
            saved_message(&outcome),
            "Could not save \u{201c}One\u{201d}: locked"
        );
    }
}
