//! A polling session that turns renderer status into playback events.
//!
//! Renderers differ in how they report progress (UPnP and Kodi must be polled, Chromecast
//! pushes but is also polled here for uniformity). [`RendererSession`] owns a background
//! thread that polls [`Renderer::status`] and emits [`SessionEvent`]s: position updates,
//! state changes, track ends, gapless advances and errors.
//!
//! The event logic lives in [`Tracker`], a pure state machine that can be driven with
//! synthetic [`CastStatus`] values.

// Rust guideline compliant 2026-10-09

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_channel::{Receiver, Sender};

use crate::error::Result;
use crate::renderer::{CastMedia, CastStatus, PlaybackState, Renderer};

/// Consecutive failed polls after which the renderer is considered gone.
pub const MAX_CONSECUTIVE_ERRORS: u32 = 5;

/// Something that happened on the renderer.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    /// The transport state changed.
    StateChanged(PlaybackState),
    /// Playback progress, emitted on every successful poll.
    Position {
        /// Position within the current track.
        position: Duration,
        /// Track duration, when known.
        duration: Option<Duration>,
    },
    /// Volume or mute changed.
    Volume {
        /// Volume in `0.0..=1.0`, when exposed.
        volume: Option<f32>,
        /// Mute state, when exposed.
        muted: Option<bool>,
    },
    /// The renderer advanced gaplessly to the media queued with `set_next`.
    Advanced {
        /// URL of the media now playing.
        url: String,
    },
    /// The current track ended without a queued successor.
    Ended,
    /// Polling failed; emitted once per streak of failures.
    Error(String),
    /// Polling failed [`MAX_CONSECUTIVE_ERRORS`] times in a row; the session stopped.
    Disconnected,
}

/// Pure state machine deriving [`SessionEvent`]s from successive status snapshots.
#[derive(Debug, Clone, Default)]
pub struct Tracker {
    last_state: Option<PlaybackState>,
    last_volume: Option<(Option<f32>, Option<bool>)>,
    current_url: Option<String>,
    next_url: Option<String>,
    user_stopped: bool,
    errors: u32,
}

impl Tracker {
    /// Creates a tracker with no history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that `url` was loaded; clears any queued successor.
    pub fn loaded(&mut self, url: &str) {
        self.current_url = Some(url.to_owned());
        self.next_url = None;
        self.user_stopped = false;
    }

    /// Records the queued successor (`None` clears it).
    pub fn queued_next(&mut self, url: Option<&str>) {
        self.next_url = url.map(str::to_owned);
    }

    /// Records a user-requested stop, so the following `Stopped` state is not an end.
    pub fn stopped_by_user(&mut self) {
        self.user_stopped = true;
    }

    /// Consumes a status snapshot and returns the resulting events.
    pub fn observe(&mut self, status: &CastStatus) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        self.errors = 0;

        // Gapless advance: the renderer now plays what was queued as next.
        if let (Some(now), Some(next)) = (status.current_url.as_deref(), self.next_url.as_deref())
            && now == next
            && self.current_url.as_deref() != Some(now)
        {
            self.current_url = self.next_url.take();
            events.push(SessionEvent::Advanced {
                url: now.to_owned(),
            });
        }

        let previous = self.last_state;
        if previous != Some(status.state) {
            events.push(SessionEvent::StateChanged(status.state));
            let was_running = matches!(
                previous,
                Some(PlaybackState::Playing | PlaybackState::Buffering)
            );
            let ended = match status.state {
                PlaybackState::Finished => !self.user_stopped,
                PlaybackState::Stopped => was_running && !self.user_stopped,
                _ => false,
            };
            if ended {
                events.push(SessionEvent::Ended);
            }
            if status.state.is_active() {
                self.user_stopped = false;
            }
            self.last_state = Some(status.state);
        }

        events.push(SessionEvent::Position {
            position: status.position,
            duration: status.duration,
        });

        let volume = (status.volume, status.muted);
        if (volume.0.is_some() || volume.1.is_some()) && self.last_volume != Some(volume) {
            self.last_volume = Some(volume);
            events.push(SessionEvent::Volume {
                volume: volume.0,
                muted: volume.1,
            });
        }
        events
    }

    /// Consumes a polling failure and returns the resulting events.
    pub fn failed(&mut self, message: &str) -> Vec<SessionEvent> {
        self.errors = self.errors.saturating_add(1);
        let mut events = Vec::new();
        if self.errors == 1 {
            events.push(SessionEvent::Error(message.to_owned()));
        }
        if self.errors == MAX_CONSECUTIVE_ERRORS {
            events.push(SessionEvent::Disconnected);
        }
        events
    }

    /// Returns true once the failure streak reached [`MAX_CONSECUTIVE_ERRORS`].
    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        self.errors >= MAX_CONSECUTIVE_ERRORS
    }
}

#[derive(Debug)]
struct Shared {
    renderer: Arc<dyn Renderer>,
    tracker: Mutex<Tracker>,
    stop: AtomicBool,
}

impl Shared {
    fn tracker(&self) -> MutexGuard<'_, Tracker> {
        self.tracker.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Controls a renderer and reports its playback through an event channel.
///
/// Commands block on the network; call them off the UI thread. Dropping the session
/// stops polling (the thread finishes its in-flight request, then exits).
#[derive(Debug)]
pub struct RendererSession {
    shared: Arc<Shared>,
    events: Receiver<SessionEvent>,
    poller: Option<JoinHandle<()>>,
}

impl RendererSession {
    /// Starts polling `renderer` every `poll_interval`.
    ///
    /// # Errors
    ///
    /// Returns an error when the polling thread cannot be spawned.
    pub fn start(renderer: Arc<dyn Renderer>, poll_interval: Duration) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            renderer,
            tracker: Mutex::new(Tracker::new()),
            stop: AtomicBool::new(false),
        });
        let (sender, events) = async_channel::unbounded();
        let poll_shared = Arc::clone(&shared);
        let poller = thread::Builder::new()
            .name("cast-session".to_owned())
            .spawn(move || poll_loop(&poll_shared, &sender, poll_interval))?;
        Ok(Self {
            shared,
            events,
            poller: Some(poller),
        })
    }

    /// The event stream; clone it to consume events on another thread or executor.
    #[must_use]
    pub fn events(&self) -> &Receiver<SessionEvent> {
        &self.events
    }

    /// The controlled renderer.
    #[must_use]
    pub fn renderer(&self) -> &Arc<dyn Renderer> {
        &self.shared.renderer
    }

    fn wake(&self) {
        if let Some(poller) = &self.poller {
            poller.thread().unpark();
        }
    }

    /// Loads `media` at `start`, optionally starting playback.
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> Result<()> {
        self.shared.renderer.load(media, start, autoplay)?;
        self.shared.tracker().loaded(&media.url);
        self.wake();
        Ok(())
    }

    /// Queues `media` for gapless playback after the current track (`None` clears it).
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error (e.g. unsupported).
    pub fn set_next(&self, media: Option<&CastMedia>) -> Result<()> {
        self.shared.renderer.set_next(media)?;
        self.shared
            .tracker()
            .queued_next(media.map(|m| m.url.as_str()));
        Ok(())
    }

    /// Resumes playback.
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn play(&self) -> Result<()> {
        self.shared.renderer.play()?;
        self.wake();
        Ok(())
    }

    /// Pauses playback.
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn pause(&self) -> Result<()> {
        self.shared.renderer.pause()?;
        self.wake();
        Ok(())
    }

    /// Stops playback; the resulting stop is not reported as [`SessionEvent::Ended`].
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn stop(&self) -> Result<()> {
        // Marked before the call so a poll racing with the stop does not report an end.
        self.shared.tracker().stopped_by_user();
        self.shared.renderer.stop()?;
        self.wake();
        Ok(())
    }

    /// Seeks within the current track.
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn seek(&self, position: Duration) -> Result<()> {
        self.shared.renderer.seek(position)?;
        self.wake();
        Ok(())
    }

    /// Sets the volume in `0.0..=1.0`.
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn set_volume(&self, volume: f32) -> Result<()> {
        self.shared.renderer.set_volume(volume)?;
        self.wake();
        Ok(())
    }

    /// Mutes or unmutes.
    ///
    /// # Errors
    ///
    /// Propagates the renderer's error.
    pub fn set_mute(&self, muted: bool) -> Result<()> {
        self.shared.renderer.set_mute(muted)?;
        self.wake();
        Ok(())
    }
}

impl Drop for RendererSession {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // Not joined: an in-flight status request may take up to the HTTP timeout.
        self.wake();
    }
}

fn poll_loop(shared: &Shared, sender: &Sender<SessionEvent>, interval: Duration) {
    while !shared.stop.load(Ordering::Acquire) {
        let result = shared.renderer.status();
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        let (events, disconnected) = {
            let mut tracker = shared.tracker();
            let events = match &result {
                Ok(status) => tracker.observe(status),
                Err(e) => tracker.failed(&e.to_string()),
            };
            (events, tracker.is_disconnected())
        };
        for event in events {
            if sender.try_send(event).is_err() {
                // Every receiver is gone; nobody listens any more.
                return;
            }
        }
        if disconnected {
            return;
        }
        thread::park_timeout(interval);
    }
}
