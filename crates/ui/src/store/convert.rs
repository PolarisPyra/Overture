//! Converting tracks in the background with a few ffmpeg workers.
//!
//! [`Store::start_conversion`] hands the tracks to worker threads, each running
//! one ffmpeg process at a time through [`overture_library::convert`]. The
//! workers report into shared counters; a light task copies them into a
//! [`ConvertProgress`] for the dialog and finishes with a toast.

// Rust guideline compliant 2026-10-09

use std::{
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use gpui::{App, AsyncApp, Context, SharedString, Task, WeakEntity};
use overture_library::{
    Track, TrackId,
    convert::{self, Codec, ConvertError, ConvertOptions, Quality, check_pattern, target_paths},
};
use overture_system::settings::ConvertSettings;

use super::Store;

/// Most ffmpeg processes run at once; encoders are single threaded, disks are not infinitely fast.
const MAX_WORKERS: usize = 4;
/// How often the dialog's view of the workers is refreshed.
const REFRESH: Duration = Duration::from_millis(100);

/// What the converter has done so far, as the dialog shows it.
#[derive(Debug, Clone, Default)]
pub struct ConvertProgress {
    /// Tracks in the batch.
    pub total: usize,
    /// Tracks written.
    pub converted: usize,
    /// Tracks skipped because their file already existed.
    pub skipped: usize,
    /// Titles of tracks that failed, with why.
    pub failed: Vec<(SharedString, SharedString)>,
    /// Titles being converted now, with how far along each is, from 0 to 1.
    pub active: Vec<(SharedString, f32)>,
    /// The folder files are written to.
    pub folder: PathBuf,
    /// Whether every worker has stopped.
    pub finished: bool,
    /// Whether the user stopped the batch.
    pub cancelled: bool,
}

impl ConvertProgress {
    /// Tracks finished one way or another.
    #[must_use]
    pub fn done(&self) -> usize {
        self.converted + self.skipped + self.failed.len()
    }

    /// How much of the batch is done, from 0 to 1, counting partly converted tracks.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 1.0;
        }
        let partial: f32 = self.active.iter().map(|(_, fraction)| fraction).sum();
        #[expect(
            clippy::cast_precision_loss,
            reason = "track counts are far below 2^24"
        )]
        let fraction = (self.done() as f32 + partial) / self.total as f32;
        fraction.clamp(0.0, 1.0)
    }
}

/// What the workers share with the refresh task.
#[derive(Debug, Default)]
struct Shared {
    converted: usize,
    skipped: usize,
    failed: Vec<(SharedString, SharedString)>,
    /// One slot per worker: the title it converts and how far along it is.
    active: Vec<Option<(SharedString, f32)>>,
    /// Workers that ran out of tracks.
    stopped: usize,
}

/// The running or last finished conversion.
#[derive(Debug, Default)]
pub(super) struct ConvertState {
    progress: Option<ConvertProgress>,
    cancel: Option<Arc<AtomicBool>>,
    task: Option<Task<()>>,
}

impl Drop for ConvertState {
    fn drop(&mut self) {
        // Stops the workers, and with them ffmpeg, when the store goes away.
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The converter options `settings` describe, falling back to defaults for unknown values.
#[must_use]
pub fn convert_options(settings: &ConvertSettings) -> ConvertOptions {
    let codec = Codec::from_id(&settings.codec).unwrap_or(Codec::Mp3);
    let quality = Quality::from_id(&settings.quality).map_or_else(
        || codec.default_quality(),
        |quality| codec.quality_or_default(quality),
    );
    ConvertOptions {
        codec,
        quality,
        max_rate: settings.max_rate,
        max_bits: settings.max_bits,
        embed_art: settings.embed_art,
        overwrite: settings.overwrite,
    }
}

impl Store {
    /// The running or last finished conversion, until it is dismissed.
    #[must_use]
    pub fn conversion(&self) -> Option<&ConvertProgress> {
        self.shell.convert.progress.as_ref()
    }

    /// Whether a conversion is running.
    #[must_use]
    pub fn converting(&self) -> bool {
        self.conversion().is_some_and(|progress| !progress.finished)
    }

    /// The ffmpeg to convert with: the one set for playback, else the one on `PATH`.
    #[must_use]
    pub fn ffmpeg_path(&self) -> Option<PathBuf> {
        self.config
            .output
            .ffmpeg_path
            .clone()
            .filter(|path| path.is_file())
            .or_else(|| overture_audio::Ffmpeg::locate().map(|ffmpeg| ffmpeg.ffmpeg))
    }

    /// Converts the local tracks among `ids` as `settings` say, remembering them for next time.
    ///
    /// # Errors
    ///
    /// Returns why the batch cannot start: one is already running, ffmpeg is
    /// missing, no folder is chosen or the pattern is invalid.
    pub fn start_conversion(
        &mut self,
        ids: &[TrackId],
        settings: ConvertSettings,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.converting() {
            return Err("A conversion is already running.".to_owned());
        }
        let ffmpeg = self.ffmpeg_path().ok_or_else(|| {
            "ffmpeg was not found. Install it or set its path in Settings.".to_owned()
        })?;
        let folder = settings
            .folder
            .clone()
            .ok_or_else(|| "Choose a folder for the converted files.".to_owned())?;
        check_pattern(&settings.pattern).map_err(|error| format!("File names: {error}."))?;
        let tracks: Vec<Track> = ids
            .iter()
            .filter_map(|&id| self.library.track(id).cloned())
            .collect();
        if tracks.is_empty() {
            return Err("None of these songs are in the library any more.".to_owned());
        }
        let options = convert_options(&settings);
        let borrowed: Vec<&Track> = tracks.iter().collect();
        let targets = target_paths(&borrowed, &folder, &settings.pattern, options.codec)
            .map_err(|error| format!("File names: {error}."))?;

        self.config.convert = settings;
        self.save_later(cx);

        let workers = thread::available_parallelism()
            .map_or(2, std::num::NonZero::get)
            .clamp(1, MAX_WORKERS)
            .min(tracks.len());
        let cancel = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(Shared {
            active: vec![None; workers],
            ..Shared::default()
        }));
        let jobs: Arc<Vec<(Track, PathBuf)>> = Arc::new(tracks.into_iter().zip(targets).collect());
        let next = Arc::new(AtomicUsize::new(0));
        for slot in 0..workers {
            let (jobs, next, shared, cancel) = (
                Arc::clone(&jobs),
                Arc::clone(&next),
                Arc::clone(&shared),
                Arc::clone(&cancel),
            );
            let (ffmpeg, options) = (ffmpeg.clone(), options.clone());
            thread::spawn(move || work(slot, &jobs, &next, &shared, &cancel, &ffmpeg, &options));
        }
        self.shell.convert.progress = Some(ConvertProgress {
            total: jobs.len(),
            folder,
            ..ConvertProgress::default()
        });
        self.shell.convert.cancel = Some(cancel);
        self.shell.convert.task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    cx.background_executor().timer(REFRESH).await;
                    let finished = this.update(cx, |store, cx| {
                        store.refresh_conversion(&shared, workers, cx)
                    });
                    if finished.unwrap_or(true) {
                        break;
                    }
                }
            },
        ));
        cx.notify();
        Ok(())
    }

    /// Stops the running conversion; files already written stay.
    pub fn cancel_conversion(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = &self.shell.convert.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if let Some(progress) = &mut self.shell.convert.progress
            && !progress.finished
        {
            progress.cancelled = true;
        }
        cx.notify();
    }

    /// Forgets a finished conversion, so the converter offers a new one.
    pub fn dismiss_conversion(&mut self, cx: &mut Context<Self>) {
        if !self.converting() {
            self.shell.convert = ConvertState::default();
            cx.notify();
        }
    }

    /// Copies what the workers report; returns whether all of them stopped.
    fn refresh_conversion(
        &mut self,
        shared: &Mutex<Shared>,
        workers: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(progress) = &mut self.shell.convert.progress else {
            return true;
        };
        let shared = shared.lock().unwrap_or_else(PoisonError::into_inner);
        progress.converted = shared.converted;
        progress.skipped = shared.skipped;
        progress.failed.clone_from(&shared.failed);
        progress.active = shared.active.iter().flatten().cloned().collect();
        let finished = shared.stopped >= workers;
        drop(shared);
        if finished {
            progress.finished = true;
            progress.active.clear();
            self.shell.convert.cancel = None;
            let message = summary(progress);
            let folder = progress.folder.clone();
            cx.defer(move |cx: &mut App| {
                crate::components::toast::show_action(
                    message,
                    "Show files",
                    Rc::new(move |cx: &mut App| cx.open_with_system(&folder)),
                    cx,
                );
            });
        }
        cx.notify();
        finished
    }
}

/// One line saying how a finished batch went.
#[must_use]
pub fn summary(progress: &ConvertProgress) -> String {
    let songs = |count: usize| {
        if count == 1 {
            "1 song".to_owned()
        } else {
            format!("{count} songs")
        }
    };
    let mut parts = vec![if progress.cancelled {
        format!("Stopped after converting {}", songs(progress.converted))
    } else {
        format!("Converted {}", songs(progress.converted))
    }];
    if progress.skipped > 0 {
        parts.push(format!("{} already there", progress.skipped));
    }
    if !progress.failed.is_empty() {
        parts.push(format!("{} failed", progress.failed.len()));
    }
    parts.join(", ")
}

/// One worker: converts the next unclaimed job until none are left or the batch is cancelled.
fn work(
    slot: usize,
    jobs: &[(Track, PathBuf)],
    next: &AtomicUsize,
    shared: &Mutex<Shared>,
    cancel: &AtomicBool,
    ffmpeg: &std::path::Path,
    options: &ConvertOptions,
) {
    let lock = || shared.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let index = next.fetch_add(1, Ordering::Relaxed);
        let Some((track, target)) = jobs.get(index) else {
            break;
        };
        let title = SharedString::from(track.title.to_string());
        lock().active[slot] = Some((title.clone(), 0.0));
        let result = convert::convert(ffmpeg, track, target, options, cancel, &mut |fraction| {
            if let Some((_, done)) = &mut lock().active[slot] {
                *done = fraction;
            }
        });
        let mut state = lock();
        state.active[slot] = None;
        match result {
            Ok(()) => state.converted += 1,
            Err(ConvertError::Exists) => state.skipped += 1,
            Err(ConvertError::Cancelled) => {}
            Err(error) => state
                .failed
                .push((title, SharedString::from(error.to_string()))),
        }
    }
    lock().stopped += 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_settings_fall_back_to_defaults() {
        let settings = ConvertSettings {
            codec: "opus".to_owned(),
            quality: "vbr:0".to_owned(),
            ..ConvertSettings::default()
        };
        let options = convert_options(&settings);
        assert_eq!(options.codec, Codec::Opus);
        assert_eq!(options.quality, Codec::Opus.default_quality());
        let options = convert_options(&ConvertSettings {
            codec: "wma".to_owned(),
            ..ConvertSettings::default()
        });
        assert_eq!(options.codec, Codec::Mp3);
        assert_eq!(options.quality, Quality::Vbr(0));
    }

    #[test]
    fn summaries_and_fractions() {
        let mut progress = ConvertProgress {
            total: 4,
            converted: 2,
            skipped: 1,
            active: vec![("Song".into(), 0.5)],
            ..ConvertProgress::default()
        };
        assert!((progress.fraction() - 0.875).abs() < f32::EPSILON);
        progress.failed.push(("Bad".into(), "broken".into()));
        assert_eq!(
            summary(&progress),
            "Converted 2 songs, 1 already there, 1 failed"
        );
        progress.cancelled = true;
        progress.skipped = 0;
        progress.failed.clear();
        progress.converted = 1;
        assert_eq!(summary(&progress), "Stopped after converting 1 song");
    }
}
