//! Noticing changes to the music folder while the app runs.

// Rust guideline compliant 2026-10-09

use std::path::Path;

use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::tags;

/// Watches the music folder; dropping it stops watching.
#[derive(Debug)]
pub struct Watcher {
    _inner: RecommendedWatcher,
}

/// Calls `changed` from a background thread whenever an audio or CUE file under `root` changes.
///
/// Returns `None` when the platform cannot watch the folder.
pub fn watch(root: &Path, changed: impl Fn() + Send + 'static) -> Option<Watcher> {
    let mut inner = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event
            && !event.kind.is_access()
            && event.paths.iter().any(|path| {
                tags::is_audio(path)
                    || path
                        .extension()
                        .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"))
            })
        {
            changed();
        }
    })
    .ok()?;
    inner.watch(root, RecursiveMode::Recursive).ok()?;
    Some(Watcher { _inner: inner })
}
