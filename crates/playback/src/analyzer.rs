//! Measuring track loudness on background threads, for volume normalization.

// Rust guideline compliant 2026-10-09

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
};

use overture_audio::{Loudness, measure};
use overture_library::TrackId;

/// The outcome of measuring one track.
#[derive(Debug, Clone, Copy)]
pub struct Measured {
    /// The track measured.
    pub id: TrackId,
    /// Its loudness, or `None` when the file could not be decoded.
    pub loudness: Option<Loudness>,
}

/// Work shared between the handle and its threads.
#[derive(Default)]
struct State {
    /// Tracks waiting, first measured first.
    queue: VecDeque<(TrackId, PathBuf)>,
    /// Tracks queued, being measured or done, so none is measured twice.
    seen: HashSet<TrackId>,
    results: Vec<Measured>,
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Measures queued tracks on a few low-key background threads.
///
/// Requests return immediately; results are collected with
/// [`Analyzer::take`] after `notify` runs.
pub struct Analyzer {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.shared.lock();
        f.debug_struct("Analyzer")
            .field("queued", &state.queue.len())
            .finish_non_exhaustive()
    }
}

impl Analyzer {
    /// Starts `workers` threads; `notify` runs on one of them after each result.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    pub fn new(workers: usize, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            ready: Condvar::new(),
            notify: Box::new(notify),
        });
        for index in 0..workers.max(1) {
            let shared = Arc::clone(&shared);
            thread::Builder::new()
                .name(format!("overture-loudness-{index}"))
                .spawn(move || work(&shared))
                .expect("a loudness thread starts");
        }
        Self { shared }
    }

    /// Queues `tracks` behind those already waiting, skipping any seen before.
    pub fn request(&self, tracks: impl IntoIterator<Item = (TrackId, PathBuf)>) {
        let mut state = self.shared.lock();
        for (id, path) in tracks {
            if state.seen.insert(id) {
                state.queue.push_back((id, path));
            }
        }
        drop(state);
        self.shared.ready.notify_all();
    }

    /// Measures `id` next, unless it is being measured or done already.
    pub fn prioritize(&self, id: TrackId, path: PathBuf) {
        let mut state = self.shared.lock();
        if let Some(index) = state.queue.iter().position(|(queued, _)| *queued == id) {
            if let Some(entry) = state.queue.remove(index) {
                state.queue.push_front(entry);
            }
        } else if state.seen.insert(id) {
            state.queue.push_front((id, path));
        } else {
            return;
        }
        drop(state);
        self.shared.ready.notify_one();
    }

    /// Drops the waiting tracks, so they can be requested again later.
    pub fn clear(&self) {
        let mut state = self.shared.lock();
        let dropped: Vec<TrackId> = state.queue.drain(..).map(|(id, _)| id).collect();
        for id in dropped {
            state.seen.remove(&id);
        }
    }

    /// Takes the results gathered since the last call.
    #[must_use]
    pub fn take(&self) -> Vec<Measured> {
        std::mem::take(&mut self.shared.lock().results)
    }
}

impl Drop for Analyzer {
    fn drop(&mut self) {
        self.shared.lock().stopped = true;
        self.shared.ready.notify_all();
    }
}

/// Measures queued tracks until the analyzer is dropped.
fn work(shared: &Shared) {
    loop {
        let (id, path) = {
            let mut state = shared.lock();
            loop {
                if state.stopped {
                    return;
                }
                if let Some(next) = state.queue.pop_front() {
                    break next;
                }
                state = shared
                    .ready
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let loudness = measure(&path).ok();
        let mut state = shared.lock();
        if state.stopped {
            return;
        }
        state.results.push(Measured { id, loudness });
        drop(state);
        (shared.notify)();
    }
}
