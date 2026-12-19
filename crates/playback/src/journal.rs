//! Where the player keeps its records: play history, resume points and saved queues.

// Rust guideline compliant 2026-10-09

use std::{
    collections::HashMap,
    fmt,
    path::Path,
    sync::{Arc, Mutex, PoisonError, mpsc},
    thread,
    time::Duration,
};

use overture_library::{
    Database, DatabaseError, PlayEnd, PlayId, ResumeKey, SavedQueue, TrackId,
};

/// Persistent records the player writes as it plays.
///
/// Writes are best effort: failures are reported through
/// [`Journal::take_errors`] instead of interrupting playback.
pub trait Journal: fmt::Debug {
    /// Records that `track` started at `started_at` (seconds since the epoch) and returns a play handle.
    fn start_play(&mut self, track: TrackId, started_at: i64, source: &str) -> u64;

    /// Ends play `play` after `listened`, counting it as `end` says.
    fn finish_play(&mut self, play: u64, listened: Duration, end: PlayEnd, now: i64);

    /// Remembers that `track` was left at `position`.
    fn set_resume(&mut self, track: TrackId, position: Duration, now: i64);

    /// Forgets where `track` was left.
    fn clear_resume(&mut self, track: TrackId);

    /// Where `track` was left, if anywhere.
    fn resume_point(&mut self, track: TrackId) -> Option<Duration>;

    /// Saves `queue` under its name, replacing any queue of that name.
    fn save_queue(&mut self, queue: &SavedQueue, now: i64);

    /// Every saved queue, most recently saved first.
    fn load_queues(&mut self) -> Vec<SavedQueue>;

    /// Deletes the queue named `name`.
    fn delete_queue(&mut self, name: &str);

    /// Failures since the last call, as messages.
    fn take_errors(&mut self) -> Vec<String>;
}

/// A request to the database thread.
enum Job {
    Start {
        play: u64,
        track: TrackId,
        started_at: i64,
        source: String,
    },
    Finish {
        play: u64,
        listened: Duration,
        end: PlayEnd,
        now: i64,
    },
    SetResume {
        track: TrackId,
        position: Duration,
        now: i64,
    },
    ClearResume(TrackId),
    Resume {
        track: TrackId,
        reply: mpsc::Sender<Option<Duration>>,
    },
    SaveQueue {
        queue: SavedQueue,
        now: i64,
    },
    LoadQueues {
        reply: mpsc::Sender<Vec<SavedQueue>>,
    },
    DeleteQueue(String),
}

/// A [`Journal`] writing to the library database on a thread of its own.
///
/// Writes return at once; reads wait for the thread. Dropping it waits for
/// pending writes.
pub struct DatabaseJournal {
    jobs: Option<mpsc::Sender<Job>>,
    errors: Arc<Mutex<Vec<String>>>,
    worker: Option<thread::JoinHandle<()>>,
    next_play: u64,
}

impl fmt::Debug for DatabaseJournal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DatabaseJournal")
            .field("next_play", &self.next_play)
            .finish_non_exhaustive()
    }
}

impl DatabaseJournal {
    /// Opens the library database at `path` on a connection of its own.
    ///
    /// # Errors
    ///
    /// Returns the [`DatabaseError`] that kept the database from opening.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        Database::open(path).map(Self::new)
    }

    /// Writes to `database`, which moves to the journal's thread.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    #[must_use]
    pub fn new(database: Database) -> Self {
        let (jobs, receiver) = mpsc::channel();
        let errors = Arc::new(Mutex::new(Vec::new()));
        let failures = Arc::clone(&errors);
        let worker = thread::Builder::new()
            .name("overture-journal".into())
            .spawn(move || run(database, &receiver, &failures))
            .expect("the journal thread starts");
        Self {
            jobs: Some(jobs),
            errors,
            worker: Some(worker),
            next_play: 1,
        }
    }

    fn send(&self, job: Job) {
        let sent = self.jobs.as_ref().is_some_and(|jobs| jobs.send(job).is_ok());
        if !sent {
            self.failures().push("the journal thread has stopped".to_owned());
        }
    }

    fn failures(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        // A list of messages stays valid whatever panicked while holding it.
        self.errors.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Journal for DatabaseJournal {
    fn start_play(&mut self, track: TrackId, started_at: i64, source: &str) -> u64 {
        let play = self.next_play;
        self.next_play += 1;
        self.send(Job::Start {
            play,
            track,
            started_at,
            source: source.to_owned(),
        });
        play
    }

    fn finish_play(&mut self, play: u64, listened: Duration, end: PlayEnd, now: i64) {
        self.send(Job::Finish {
            play,
            listened,
            end,
            now,
        });
    }

    fn set_resume(&mut self, track: TrackId, position: Duration, now: i64) {
        self.send(Job::SetResume {
            track,
            position,
            now,
        });
    }

    fn clear_resume(&mut self, track: TrackId) {
        self.send(Job::ClearResume(track));
    }

    fn resume_point(&mut self, track: TrackId) -> Option<Duration> {
        let (reply, answer) = mpsc::channel();
        self.send(Job::Resume { track, reply });
        answer.recv().ok().flatten()
    }

    fn save_queue(&mut self, queue: &SavedQueue, now: i64) {
        self.send(Job::SaveQueue {
            queue: queue.clone(),
            now,
        });
    }

    fn load_queues(&mut self) -> Vec<SavedQueue> {
        let (reply, answer) = mpsc::channel();
        self.send(Job::LoadQueues { reply });
        answer.recv().unwrap_or_default()
    }

    fn delete_queue(&mut self, name: &str) {
        self.send(Job::DeleteQueue(name.to_owned()));
    }

    fn take_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut *self.failures())
    }
}

impl Drop for DatabaseJournal {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            // A panicked worker has nothing left to flush.
            let _ = worker.join();
        }
    }
}

/// Carries out jobs until the journal is dropped.
fn run(mut database: Database, jobs: &mpsc::Receiver<Job>, errors: &Mutex<Vec<String>>) {
    let mut plays: HashMap<u64, PlayId> = HashMap::new();
    let report = |result: Result<(), DatabaseError>| {
        if let Err(error) = result {
            errors
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error.to_string());
        }
    };
    for job in jobs {
        match job {
            Job::Start {
                play,
                track,
                started_at,
                source,
            } => report(
                database
                    .start_play(track, started_at, &source)
                    .map(|id| drop(plays.insert(play, id))),
            ),
            Job::Finish {
                play,
                listened,
                end,
                now,
            } => {
                if let Some(id) = plays.remove(&play) {
                    report(database.finish_play(id, listened, end, now));
                }
            }
            Job::SetResume {
                track,
                position,
                now,
            } => report(database.set_resume(&ResumeKey::Track(track), Some(track), position, now)),
            Job::ClearResume(track) => report(database.clear_resume(&ResumeKey::Track(track))),
            Job::Resume { track, reply } => {
                let point = database.resume(&ResumeKey::Track(track));
                let position = point.as_ref().ok().cloned().flatten().map(|point| point.position);
                report(point.map(drop));
                // The asker may have given up; nothing to do then.
                let _ = reply.send(position);
            }
            Job::SaveQueue { queue, now } => report(database.save_queue(&queue, now)),
            Job::LoadQueues { reply } => {
                let queues = load_queues(&database);
                let saved = queues.as_ref().cloned().unwrap_or_default();
                report(queues.map(drop));
                // The asker may have given up; nothing to do then.
                let _ = reply.send(saved);
            }
            Job::DeleteQueue(name) => report(database.delete_queue(&name)),
        }
    }
}

fn load_queues(database: &Database) -> Result<Vec<SavedQueue>, DatabaseError> {
    let mut queues = Vec::new();
    for name in database.queue_names()? {
        if let Some(queue) = database.load_queue(&name)? {
            queues.push(queue);
        }
    }
    Ok(queues)
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, sync::Arc};

    use overture_library::Track;

    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let unique = format!(
            "overture-journal-{name}-{}-{}.db",
            std::process::id(),
            crate::queue::time_seed()
        );
        std::env::temp_dir().join(unique)
    }

    #[test]
    fn records_plays_resume_points_and_queues() {
        let path = temporary("records");
        let mut database = Database::open(&path).expect("the database opens");
        let song = Track {
            path: PathBuf::from("/music/song.flac"),
            title: Arc::from("Song"),
            duration: Duration::from_secs(200),
            ..Track::default()
        };
        database
            .apply_scan(&[song], &[])
            .expect("the track is stored");
        let id = database.tracks().expect("tracks load")[0].id;

        let mut journal = DatabaseJournal::new(database);
        let play = journal.start_play(id, 1_000, "queue");
        journal.finish_play(play, Duration::from_secs(150), PlayEnd::Completed, 1_200);
        assert_eq!(journal.resume_point(id), None);
        journal.set_resume(id, Duration::from_secs(42), 1_300);
        assert_eq!(journal.resume_point(id), Some(Duration::from_secs(42)));
        journal.clear_resume(id);
        assert_eq!(journal.resume_point(id), None);
        let queue = SavedQueue {
            name: "current".to_owned(),
            tracks: vec![id],
            original_positions: vec![0],
            speed: 1.0,
            ..SavedQueue::default()
        };
        journal.save_queue(&queue, 1_400);
        let loaded = journal.load_queues();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].tracks, vec![id]);
        journal.delete_queue("current");
        assert!(journal.load_queues().is_empty());
        assert!(journal.take_errors().is_empty());
        drop(journal);

        let database = Database::open(&path).expect("the database reopens");
        let plays = database.plays(0, i64::MAX).expect("plays load");
        assert_eq!(plays.len(), 1);
        assert!(plays[0].completed);
        assert_eq!(database.tracks().expect("tracks load")[0].play_count, 1);
        drop(database);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn failures_are_reported_not_raised() {
        let database = Database::open_in_memory().expect("the database opens");
        let mut journal = DatabaseJournal::new(database);
        // No such track: the insert is rejected by the foreign key.
        let play = journal.start_play(TrackId(404), 0, "queue");
        journal.finish_play(play, Duration::ZERO, PlayEnd::Stopped, 0);
        assert_eq!(journal.resume_point(TrackId(1)), None);
        assert!(!journal.take_errors().is_empty());
    }
}
