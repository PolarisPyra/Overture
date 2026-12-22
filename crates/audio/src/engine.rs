//! The decoder thread and the handle the application drives it with.
//!
//! One worker thread opens tracks, decodes them, converts them to the
//! device format, joins consecutive tracks (gapless, crossfade or smart
//! transition), runs the DSP chain and feeds the ring the device callback
//! reads from. Every [`Engine`] method returns at once.

// Rust guideline compliant 2026-10-09

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    buffer::Shared,
    chain::{Chain, DspHandle, DspSettings},
    decoder::{Input, OpenContext, Source},
    device::{self, FormatRequest, OutputConfig, OutputInfo},
    dsp::{db_to_amplitude, remix},
    ffmpeg::Ffmpeg,
    format::StreamInfo,
    resampler::Resampler,
    transition::{FadePlan, Transition, envelope, equal_power, smart_plan},
};

/// How long the decoder sleeps when the ring is full or there is nothing to do.
///
/// Commands wake it immediately, so this only paces refilling: 5 ms is half
/// a device period, so the ring never runs low between checks.
const IDLE_WAIT: Duration = Duration::from_millis(5);

/// How long the decoder sleeps while a track plays and the ring is full.
///
/// The ring holds [`crate::buffer::RING_MS`] of audio, so waking every 40 ms
/// keeps it more than nine tenths full, at an eighth of the wakeups of
/// [`IDLE_WAIT`]. Commands still wake the decoder at once.
const REFILL_WAIT: Duration = Duration::from_millis(40);

/// How long the decoder sleeps while nothing plays and the stream still runs.
///
/// Only paces noticing that a pause has lasted [`HALT_AFTER`] and reacting to
/// a lost device; commands wake the decoder at once.
const RESTING_WAIT: Duration = Duration::from_millis(250);

/// How long a pause lasts before the device stream itself is paused.
///
/// Well past the fade the output callback plays into a pause, so the stream
/// stops on silence. Short pauses keep the stream running, so resuming one
/// costs no device restart.
const HALT_AFTER: Duration = Duration::from_secs(1);

/// How long a gain change on a playing track takes to settle, so it fades instead of jumping.
const GAIN_RAMP: Duration = Duration::from_millis(400);

/// Frames mixed per step; about 43 ms at 48 kHz.
const BLOCK_FRAMES: usize = 2048;

/// How long before a track's end (plus any fade) the next one is opened.
///
/// Five seconds covers a slow network open or disk wake-up.
const PREPARE_AHEAD: Duration = Duration::from_secs(5);

/// Spacing of position marks while the DSP chain changes the playback speed.
const MARK_INTERVAL: Duration = Duration::from_millis(250);

/// Fade used by smart transitions when no analysis is available.
const DEFAULT_SMART_FADE: Duration = Duration::from_secs(6);

/// Extra audio analyzed beyond the longest smart fade, for its silence detection.
const ANALYSIS_MARGIN: Duration = Duration::from_secs(4);

/// Format the device is opened with before any track asks for one.
const INITIAL_FORMAT: FormatRequest = FormatRequest {
    rate: 48_000,
    channels: 2,
    bits: None,
    dop: false,
};

/// Why audio could not be played.
#[derive(Debug, Clone, thiserror::Error)]
pub enum AudioError {
    /// The file could not be opened.
    #[error("cannot open file: {0}")]
    Open(String),
    /// The file holds no audio Symphonia can decode.
    #[error("cannot decode: {0}")]
    Decode(String),
    /// No output device could be opened.
    #[error("audio device: {0}")]
    Device(String),
}

/// Something the application should react to, tagged with the track's token.
#[derive(Debug, Clone)]
pub enum Event {
    /// The queued next track became audible (at the seam, or as its fade begins).
    Advanced(u64),
    /// The track finished and nothing was queued after it.
    Ended(u64),
    /// The track could not be played.
    Failed(u64, AudioError),
}

/// Engine news beyond the track lifecycle of [`Event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// A radio stream announced a new title (ICY `StreamTitle`).
    StreamTitle {
        /// The track playing the stream.
        token: u64,
        /// The announced title, usually "Artist - Title".
        title: String,
    },
    /// The output device was (re)opened.
    OutputChanged {
        /// Id of the device now playing.
        device: String,
        /// The format it runs at.
        info: OutputInfo,
    },
    /// The configured output could not be used as asked; a fallback plays instead.
    OutputFallback {
        /// The device that was asked for, `None` for the default.
        requested: Option<String>,
        /// What went wrong.
        reason: String,
    },
}

/// What is audible right now.
#[derive(Debug, Clone, Copy, Default)]
pub struct Status {
    /// Token of the audible track, if any.
    pub token: Option<u64>,
    /// Playback position within that track (relative to its range start).
    pub position: Duration,
    /// Whether output is paused.
    pub paused: bool,
    /// What the audible track holds.
    pub info: Option<StreamInfo>,
    /// What the output device runs at, once open.
    pub output: Option<OutputInfo>,
}

/// One track to play, with everything the engine needs to know about it.
#[derive(Debug, Clone)]
pub struct TrackRequest {
    /// Identifies the track in [`Status`] and events.
    pub token: u64,
    /// Where the audio comes from.
    pub input: Input,
    /// Where the track begins in the input; non-zero for CUE sheet tracks.
    pub start: Duration,
    /// Where the track ends in the input; `None` plays to the end.
    pub end: Option<Duration>,
    /// Where to begin playing, relative to `start`.
    pub position: Duration,
    /// Loudness adjustment, in dB.
    pub gain_db: f32,
    /// Whether this track continues the previous one (same album): always joined gaplessly.
    pub continuous: bool,
}

impl TrackRequest {
    /// A request to play all of `input` from the beginning at unity gain.
    #[must_use]
    pub fn new(token: u64, input: impl Into<Input>) -> Self {
        Self {
            token,
            input: input.into(),
            start: Duration::ZERO,
            end: None,
            position: Duration::ZERO,
            gain_db: 0.0,
            continuous: false,
        }
    }
}

/// A request from the application to the decoder thread.
#[derive(Debug)]
enum Command {
    Play(TrackRequest),
    Queue(Option<TrackRequest>),
    Seek(TrackRequest),
    SetGain(u64, f32),
    SetTransition(Transition),
    SetOutput(OutputConfig),
    SetFfmpeg(Option<Ffmpeg>),
    /// Look at the pause state again, to stop or restart the device stream.
    Wake,
}

/// Where a track's audio begins in the device's frame count.
#[derive(Debug, Clone, Copy)]
struct Mark {
    frame: u64,
    token: u64,
    offset: Duration,
    info: StreamInfo,
    /// Track seconds per device second (the DSP speed).
    scale: f64,
}

/// The timeline of audible tracks, shared with [`Engine::status`].
#[derive(Debug, Default)]
struct Timeline {
    marks: Vec<Mark>,
    /// Device frame at which the last track ends, once it has been fully decoded.
    end: Option<(u64, u64)>,
    device_rate: u32,
    output: Option<OutputInfo>,
}

/// Queues of events for the application.
#[derive(Debug, Default)]
struct Events {
    track: Vec<Event>,
    engine: Vec<EngineEvent>,
}

/// The audio engine: decoding on its own thread, output on the device's.
///
/// Every method returns immediately; the work happens on the decoder thread.
#[derive(Debug)]
pub struct Engine {
    commands: Sender<Command>,
    shared: Arc<Shared>,
    timeline: Arc<Mutex<Timeline>>,
    events: Arc<Mutex<Events>>,
    dsp: DspHandle,
    /// Aborts network waits of the track being replaced.
    interrupt: Arc<AtomicBool>,
}

impl Engine {
    /// Starts the decoder thread and opens the default output device.
    ///
    /// `notify` is called from the decoder thread whenever [`Engine::take_events`]
    /// or [`Engine::take_engine_events`] has something new. ffmpeg is looked
    /// up on `PATH` for formats Symphonia cannot read.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with_output(OutputConfig::default(), notify)
    }

    /// Starts the decoder thread playing on the output described by `config`.
    ///
    /// # Panics
    ///
    /// Panics if the operating system cannot start a thread.
    pub fn with_output(config: OutputConfig, notify: impl Fn() + Send + Sync + 'static) -> Self {
        let (commands, receiver) = mpsc::channel();
        let shared = Arc::new(Shared::new());
        let timeline = Arc::new(Mutex::new(Timeline::default()));
        let events = Arc::new(Mutex::new(Events::default()));
        let dsp = DspHandle::default();
        let interrupt = Arc::new(AtomicBool::new(false));
        let worker = Worker::new(WorkerParts {
            commands: receiver,
            shared: Arc::clone(&shared),
            timeline: Arc::clone(&timeline),
            events: Arc::clone(&events),
            notify: Arc::new(notify),
            dsp: dsp.clone(),
            interrupt: Arc::clone(&interrupt),
            config,
        });
        thread::Builder::new()
            .name("overture-audio".into())
            .spawn(move || worker.run())
            .expect("the audio thread starts");
        Self {
            commands,
            shared,
            timeline,
            events,
            dsp,
            interrupt,
        }
    }

    /// The frames being played, for visualizers.
    #[must_use]
    pub fn scope(&self) -> crate::Scope {
        self.shared.scope.clone()
    }

    /// Plays `path` from `start`, replacing whatever was playing.
    ///
    /// `token` identifies the track in [`Status`] and [`Event`]s, `gain_db`
    /// is its loudness adjustment.
    pub fn load(&self, token: u64, path: PathBuf, start: Duration, gain_db: f32) {
        self.play(TrackRequest {
            position: start,
            gain_db,
            ..TrackRequest::new(token, path)
        });
    }

    /// Plays `request`, replacing whatever was playing.
    pub fn play(&self, request: TrackRequest) {
        self.interrupt.store(true, Ordering::Release);
        self.send(Command::Play(request));
    }

    /// Sets the track to continue with, gaplessly, when the current one ends.
    pub fn queue_next(&self, next: Option<(u64, PathBuf, f32)>) {
        self.queue(next.map(|(token, path, gain_db)| TrackRequest {
            gain_db,
            ..TrackRequest::new(token, path)
        }));
    }

    /// Sets the track that follows the current one, joined by the current [`Transition`].
    pub fn queue(&self, next: Option<TrackRequest>) {
        self.send(Command::Queue(next));
    }

    /// Moves track `token` (the file at `path`) to `position`.
    ///
    /// The path lets the engine reopen the track when it has already been
    /// decoded to the end.
    pub fn seek(&self, token: u64, path: PathBuf, position: Duration, gain_db: f32) {
        self.seek_track(TrackRequest {
            position,
            gain_db,
            ..TrackRequest::new(token, path)
        });
    }

    /// Moves track `request.token` to `request.position`, reopening it when needed.
    ///
    /// Radio streams cannot seek; the request is ignored for them.
    pub fn seek_track(&self, request: TrackRequest) {
        self.interrupt.store(true, Ordering::Release);
        self.send(Command::Seek(request));
    }

    /// Changes the loudness adjustment of track `token` to `gain_db`.
    ///
    /// Applies to the track being decoded, gliding over a fraction of a
    /// second, or to the queued next track. Audio already handed to the
    /// device keeps its old gain, so the change is heard within half a second.
    pub fn set_gain(&self, token: u64, gain_db: f32) {
        self.send(Command::SetGain(token, gain_db));
    }

    /// Pauses or resumes output, within one device period.
    pub fn set_paused(&self, paused: bool) {
        self.shared.set_paused(paused);
        // The decoder pauses and restarts the device stream itself.
        self.send(Command::Wake);
    }

    /// Sets output volume from 0 to 1, within one device period.
    pub fn set_volume(&self, volume: f32) {
        self.shared.set_volume(volume);
    }

    /// The live DSP settings; changes through it apply within one block.
    #[must_use]
    pub fn dsp(&self) -> DspHandle {
        self.dsp.clone()
    }

    /// Replaces every DSP setting.
    pub fn set_dsp(&self, settings: DspSettings) {
        self.dsp.set(settings);
    }

    /// Sets how consecutive tracks are joined, from the next seam on.
    pub fn set_transition(&self, transition: Transition) {
        self.send(Command::SetTransition(transition.clamped()));
    }

    /// Switches the output device or its settings, keeping the playback position.
    ///
    /// Outcomes are reported as [`EngineEvent::OutputChanged`] and
    /// [`EngineEvent::OutputFallback`].
    pub fn set_output(&self, config: OutputConfig) {
        self.interrupt.store(true, Ordering::Release);
        self.send(Command::SetOutput(config));
    }

    /// Sets the ffmpeg used for formats Symphonia cannot read; `None` disables it.
    pub fn set_ffmpeg(&self, ffmpeg: Option<Ffmpeg>) {
        self.send(Command::SetFfmpeg(ffmpeg));
    }

    /// What is audible right now.
    #[must_use]
    pub fn status(&self) -> Status {
        let consumed = self.shared.consumed();
        let timeline = self.timeline.lock().unwrap_or_else(PoisonError::into_inner);
        let paused = self.shared.paused();
        let Some(mark) = timeline
            .marks
            .iter()
            .rev()
            .find(|mark| mark.frame <= consumed)
        else {
            return Status {
                paused,
                output: timeline.output,
                ..Status::default()
            };
        };
        let rate = f64::from(timeline.device_rate.max(1));
        let elapsed = Duration::from_secs_f64((consumed - mark.frame) as f64 / rate * mark.scale);
        Status {
            token: Some(mark.token),
            position: mark.offset + elapsed,
            paused,
            info: Some(mark.info),
            output: timeline.output,
        }
    }

    /// Takes the track events gathered since the last call.
    #[must_use]
    pub fn take_events(&self) -> Vec<Event> {
        std::mem::take(
            &mut self
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .track,
        )
    }

    /// Takes the engine events (titles, output changes) gathered since the last call.
    #[must_use]
    pub fn take_engine_events(&self) -> Vec<EngineEvent> {
        std::mem::take(
            &mut self
                .events
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .engine,
        )
    }

    fn send(&self, command: Command) {
        // The worker only stops when the engine is dropped, so sending cannot fail.
        let _ = self.commands.send(command);
    }
}

/// One track being decoded and converted to the device format.
struct Deck {
    request: TrackRequest,
    source: Source,
    info: StreamInfo,
    resampler: Resampler,
    /// Whether frames go to the device untouched (DoP).
    raw: bool,
    source_channels: usize,
    out_channels: usize,
    out_rate: u32,
    gain: f32,
    target_gain: f32,
    ramp_frames: u64,
    decoded: Vec<f32>,
    converted: Vec<f32>,
    /// Device-format frames decoded but not handed out yet.
    pending: Vec<f32>,
    /// Source frames left before the range end, if it has one.
    limit: Option<u64>,
    /// Device frames handed out.
    emitted: u64,
    /// Whether the source has no more frames.
    finished: bool,
}

impl Deck {
    fn new(
        request: TrackRequest,
        source: Source,
        out_rate: u32,
        out_channels: u16,
        raw: bool,
    ) -> Self {
        let info = source.info();
        let frame_rate = source.frame_rate();
        let opened_at = request.start + request.position;
        let limit = request.end.map(|end| {
            (end.saturating_sub(opened_at).as_secs_f64() * f64::from(frame_rate)) as u64
        });
        let gain = if raw {
            1.0
        } else {
            db_to_amplitude(request.gain_db)
        };
        Self {
            resampler: Resampler::new(frame_rate, out_rate, usize::from(source.channels())),
            source_channels: usize::from(source.channels()),
            out_channels: usize::from(out_channels),
            out_rate,
            raw,
            info,
            source,
            request,
            gain,
            target_gain: gain,
            ramp_frames: 0,
            decoded: Vec::new(),
            converted: Vec::new(),
            pending: Vec::new(),
            limit,
            emitted: 0,
            finished: false,
        }
    }

    fn token(&self) -> u64 {
        self.request.token
    }

    /// Position of the next frame handed out, relative to the range start.
    fn position(&self) -> Duration {
        self.request.position
            + Duration::from_secs_f64(self.emitted as f64 / f64::from(self.out_rate))
    }

    /// Time left until the range end, when the length is known.
    fn remaining(&self) -> Option<Duration> {
        let end = self.request.end.or(self.info.duration)?;
        let length = end.saturating_sub(self.request.start);
        Some(length.saturating_sub(self.position()))
    }

    /// Whether every frame has been handed out.
    fn is_drained(&self) -> bool {
        self.finished && self.pending.is_empty()
    }

    /// Stops the track `trim` before its end.
    fn trim_tail(&mut self, trim: Duration) {
        let Some(remaining) = self.remaining() else {
            return;
        };
        let keep = remaining.saturating_sub(trim).as_secs_f64();
        let pending = (self.pending.len() / self.out_channels) as f64 / f64::from(self.out_rate);
        let decode = (keep - pending).max(0.0) * f64::from(self.source.frame_rate());
        self.limit = Some(
            self.limit
                .map_or(decode as u64, |limit| limit.min(decode as u64)),
        );
    }

    fn set_gain(&mut self, gain_db: f32) {
        if self.raw {
            return;
        }
        self.target_gain = db_to_amplitude(gain_db);
        self.ramp_frames = (GAIN_RAMP.as_secs_f64() * f64::from(self.out_rate)).max(1.0) as u64;
    }

    /// Hands out up to `frames` device frames, appending them to `out`.
    ///
    /// Returns how many were handed out; fewer means the track ended.
    fn pull(&mut self, frames: usize, out: &mut Vec<f32>) -> Result<usize, AudioError> {
        let wanted = frames * self.out_channels;
        while self.pending.len() < wanted && !self.finished {
            if let Err(error) = self.decode() {
                self.finished = true;
                return Err(error);
            }
        }
        let count = wanted.min(self.pending.len());
        out.extend(self.pending.drain(..count));
        let handed = count / self.out_channels;
        self.emitted += handed as u64;
        Ok(handed)
    }

    fn decode(&mut self) -> Result<(), AudioError> {
        self.decoded.clear();
        if self.limit == Some(0) || !self.source.next(&mut self.decoded)? {
            self.finished = true;
            return Ok(());
        }
        if let Some(limit) = &mut self.limit {
            let frames = (self.decoded.len() / self.source_channels) as u64;
            if frames >= *limit {
                self.decoded
                    .truncate(*limit as usize * self.source_channels);
                self.finished = true;
            }
            *limit = limit.saturating_sub(frames);
        }
        if self.raw {
            self.pending.extend_from_slice(&self.decoded);
            return Ok(());
        }
        self.converted.clear();
        self.resampler.process(&self.decoded, &mut self.converted);
        let start = self.gain;
        if self.ramp_frames > 0 {
            let frames = (self.converted.len() / self.source_channels) as u64;
            if frames >= self.ramp_frames {
                self.gain = self.target_gain;
                self.ramp_frames = 0;
            } else {
                let progress = frames as f32 / self.ramp_frames as f32;
                self.gain += (self.target_gain - self.gain) * progress;
                self.ramp_frames -= frames;
            }
        }
        remix(
            &self.converted,
            self.source_channels,
            self.out_channels,
            (start, self.gain),
            &mut self.pending,
        );
        Ok(())
    }
}

/// The next track, opened in the background with its fade analysis.
struct Prepared {
    token: u64,
    source: Result<Source, AudioError>,
    plan: Option<FadePlan>,
}

/// A background open of the next track.
struct Preparing {
    token: u64,
    receiver: Receiver<Prepared>,
    interrupt: Arc<AtomicBool>,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        self.interrupt.store(true, Ordering::Release);
    }
}

/// An overlap in progress.
#[derive(Debug, Clone, Copy)]
struct Fade {
    total: u64,
    done: u64,
}

/// What the worker starts with.
struct WorkerParts {
    commands: Receiver<Command>,
    shared: Arc<Shared>,
    timeline: Arc<Mutex<Timeline>>,
    events: Arc<Mutex<Events>>,
    notify: Arc<dyn Fn() + Send + Sync>,
    dsp: DspHandle,
    interrupt: Arc<AtomicBool>,
    config: OutputConfig,
}

/// The decoder thread's state.
struct Worker {
    commands: Receiver<Command>,
    shared: Arc<Shared>,
    timeline: Arc<Mutex<Timeline>>,
    events: Arc<Mutex<Events>>,
    notify: Arc<dyn Fn() + Send + Sync>,
    dsp: DspHandle,
    interrupt: Arc<AtomicBool>,
    config: OutputConfig,
    ffmpeg: Option<Ffmpeg>,
    transition: Transition,
    device_lost: Arc<AtomicBool>,
    output: Option<device::Output>,
    /// When the decoder first saw the current pause.
    paused_since: Option<Instant>,
    chain: Option<Chain>,
    current: Option<Deck>,
    /// The next track, fading in over `current`.
    incoming: Option<Deck>,
    fade: Option<Fade>,
    /// The track to continue with.
    next: Option<TrackRequest>,
    preparing: Option<Preparing>,
    prepared: Option<(Source, Option<FadePlan>)>,
    /// A deck waiting for the ring to drain so the device can change format.
    gate: Option<Deck>,
    /// Frames pushed into the ring since the stream started.
    written: u64,
    /// Device frames since the last position mark.
    since_mark: u64,
    block: Vec<f32>,
    other: Vec<f32>,
    /// Device-format frames waiting for room in the ring.
    mixed: Vec<f32>,
    /// Device frames at which queued tracks become audible.
    advances: Vec<(u64, u64)>,
}

impl Worker {
    fn new(parts: WorkerParts) -> Self {
        Self {
            commands: parts.commands,
            shared: parts.shared,
            timeline: parts.timeline,
            events: parts.events,
            notify: parts.notify,
            dsp: parts.dsp,
            interrupt: parts.interrupt,
            config: parts.config,
            ffmpeg: Ffmpeg::locate(),
            transition: Transition::Gapless,
            device_lost: Arc::new(AtomicBool::new(false)),
            output: None,
            paused_since: None,
            chain: None,
            current: None,
            incoming: None,
            fade: None,
            next: None,
            preparing: None,
            prepared: None,
            gate: None,
            written: 0,
            since_mark: 0,
            block: Vec::with_capacity(BLOCK_FRAMES * 8),
            other: Vec::with_capacity(BLOCK_FRAMES * 8),
            mixed: Vec::with_capacity(16 * 1024),
            advances: Vec::new(),
        }
    }

    fn run(mut self) {
        self.reopen(INITIAL_FORMAT);
        loop {
            self.settle_stream();
            let command = if self.has_work() {
                match self.commands.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => return,
                }
            } else if let Some(wait) = self.idle_wait() {
                match self.commands.recv_timeout(wait) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            } else {
                match self.commands.recv() {
                    Ok(command) => Some(command),
                    Err(_) => return,
                }
            };
            if let Some(command) = command {
                if !matches!(command, Command::Wake) {
                    self.interrupt.store(false, Ordering::Release);
                }
                self.handle(command);
                continue;
            }
            if self.device_lost.swap(false, Ordering::AcqRel) {
                self.switch_output(self.config.clone());
            }
            self.check_events();
            self.fill();
        }
    }

    /// How long to wait for a command when there is no decoding to do, or `None` to wait for one.
    ///
    /// A ring draining before a format change is watched closely, so the new
    /// format starts on time. A paused, stopped stream waits for the command
    /// that resumes it.
    fn idle_wait(&self) -> Option<Duration> {
        let Some(output) = &self.output else {
            return Some(RESTING_WAIT);
        };
        if self.gate.is_some() {
            Some(IDLE_WAIT)
        } else if !self.shared.paused() {
            Some(REFILL_WAIT)
        } else if output.is_halted() {
            None
        } else {
            Some(RESTING_WAIT)
        }
    }

    /// Pauses the device stream once a pause has lasted [`HALT_AFTER`], and restarts it on resume.
    fn settle_stream(&mut self) {
        let Some(output) = &mut self.output else {
            return;
        };
        if !self.shared.paused() {
            self.paused_since = None;
            if output.resume().is_err() {
                self.device_lost.store(true, Ordering::Release);
            }
            return;
        }
        let since = *self.paused_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= HALT_AFTER {
            output.halt();
        }
    }

    /// Whether there is decoding to do and room to put it.
    fn has_work(&self) -> bool {
        let Some(output) = &self.output else {
            return false;
        };
        self.gate.is_none()
            && (self.current.is_some() || !self.mixed.is_empty())
            && output.producer.slots() >= usize::from(output.format.channels) * 1024
    }

    fn context(&self) -> OpenContext {
        OpenContext {
            ffmpeg: self.ffmpeg.clone(),
            dop: self.config.settings.dop && self.config.settings.exclusive,
            interrupt: Arc::clone(&self.interrupt),
        }
    }

    /// The device format a source asks for.
    fn request_for(source: &Source) -> FormatRequest {
        FormatRequest {
            rate: source.frame_rate(),
            channels: source.channels(),
            bits: source.info().bits_per_sample,
            dop: source.is_dop(),
        }
    }

    /// Whether the open device must change format to play `source`.
    fn needs_reopen(&self, source: &Source) -> bool {
        self.output.as_ref().is_none_or(|output| {
            output.plan_for(&self.config.settings, &Self::request_for(source)) != Some(output.plan)
        })
    }

    /// Opens the device for `request`, dropping the old stream first.
    fn reopen(&mut self, request: FormatRequest) {
        // An exclusive device must be released before it can be opened again.
        self.output = None;
        let lost = Arc::clone(&self.device_lost);
        let notify = Arc::clone(&self.notify);
        let opened = device::open(&self.config, &request, &self.shared, move || {
            lost.store(true, Ordering::Release);
            notify();
        });
        match opened {
            Ok(opened) => {
                let output = opened.output;
                let format = output.format;
                {
                    let mut timeline = self.timeline();
                    timeline.device_rate = format.sample_rate;
                    timeline.output = Some(output.info);
                }
                // A fresh ring starts empty: everything written so far is gone.
                self.written = self.shared.consumed();
                self.shared.flush_to(self.written);
                self.mixed.clear();
                let channels = usize::from(format.channels);
                if !self
                    .chain
                    .as_ref()
                    .is_some_and(|chain| chain.fits(channels, format.sample_rate))
                {
                    self.chain = Some(Chain::new(channels, format.sample_rate));
                }
                if let Some(reason) = opened.fallback {
                    self.push_engine_event(EngineEvent::OutputFallback {
                        requested: self.config.device.clone(),
                        reason,
                    });
                }
                self.push_engine_event(EngineEvent::OutputChanged {
                    device: output.device.clone(),
                    info: output.info,
                });
                self.output = Some(output);
            }
            Err(error) => {
                self.timeline().output = None;
                self.push_event(Event::Failed(0, error));
            }
        }
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Play(request) => {
                self.stop();
                self.start(request);
            }
            Command::Queue(next) => {
                if self.next.as_ref().map(|next| next.token) != next.as_ref().map(|next| next.token)
                {
                    self.preparing = None;
                    self.prepared = None;
                }
                self.next = next;
            }
            Command::SetGain(token, gain_db) => {
                for deck in [&mut self.current, &mut self.incoming, &mut self.gate]
                    .into_iter()
                    .flatten()
                {
                    if deck.token() == token {
                        deck.set_gain(gain_db);
                    }
                }
                if let Some(next) = self.next.as_mut().filter(|next| next.token == token) {
                    next.gain_db = gain_db;
                }
            }
            Command::Seek(request) => self.seek(request),
            Command::SetTransition(transition) => {
                self.transition = transition;
                self.preparing = None;
                self.prepared = None;
            }
            Command::SetOutput(config) => self.switch_output(config),
            Command::SetFfmpeg(ffmpeg) => self.ffmpeg = ffmpeg,
            // The loop settles the stream before it waits again.
            Command::Wake => {}
        }
    }

    fn seek(&mut self, request: TrackRequest) {
        // A seek into the track fading in cancels the fade; the old one goes.
        if self
            .incoming
            .as_ref()
            .is_some_and(|deck| deck.token() == request.token)
        {
            self.current = self.incoming.take();
            self.fade = None;
        }
        if self.incoming.is_some()
            && self
                .current
                .as_ref()
                .is_some_and(|deck| deck.token() == request.token)
        {
            self.cancel_fade();
        }
        let in_place = self
            .current
            .as_ref()
            .is_some_and(|deck| deck.token() == request.token);
        if !in_place {
            // The track was fully decoded, or its successor already started:
            // reopen it at the new position.
            self.stop();
            self.start(request);
            return;
        }
        let Some(deck) = self.current.as_mut() else {
            return;
        };
        if deck.source.is_live() {
            return;
        }
        let position = request.position;
        let target = deck.request.start + position;
        if let Err(error) = deck.source.seek(target) {
            let token = deck.token();
            self.current = None;
            self.report_failure(token, error);
            return;
        }
        let rate = deck.out_rate;
        let channels = deck.source.channels();
        let frame_rate = deck.source.frame_rate();
        deck.resampler = Resampler::new(frame_rate, rate, usize::from(channels));
        deck.request.position = position;
        deck.emitted = 0;
        deck.pending.clear();
        deck.finished = false;
        deck.limit = deck
            .request
            .end
            .map(|end| (end.saturating_sub(target).as_secs_f64() * f64::from(frame_rate)) as u64);
        let token = deck.token();
        let info = deck.info;
        self.flush();
        self.timeline().marks.clear();
        self.push_mark(token, position, info);
    }

    /// Puts the fading-in track back in the queue and keeps playing the current one.
    fn cancel_fade(&mut self) {
        if let Some(incoming) = self.incoming.take() {
            let mut request = incoming.request;
            request.position = Duration::ZERO;
            self.next = Some(request);
        }
        self.fade = None;
        self.preparing = None;
        self.prepared = None;
        self.advances.clear();
    }

    /// Stops everything and forgets what was playing.
    fn stop(&mut self) {
        self.flush();
        self.current = None;
        self.incoming = None;
        self.fade = None;
        self.gate = None;
        self.preparing = None;
        self.prepared = None;
        self.timeline().marks.clear();
    }

    /// Drops everything in the ring that has not been played yet.
    fn flush(&mut self) {
        self.mixed.clear();
        self.advances.clear();
        self.shared.flush_to(self.written);
        self.timeline().end = None;
        if let Some(chain) = &mut self.chain {
            chain.reset();
        }
    }

    /// Opens `request` and starts it right away.
    fn start(&mut self, request: TrackRequest) {
        let opened = self.open(&request);
        match opened {
            Ok(source) => {
                if self.needs_reopen(&source) {
                    self.reopen(Self::request_for(&source));
                }
                if let Some(deck) = self.deck(request, source) {
                    self.begin(deck);
                }
            }
            Err(error) => self.report_failure(request.token, error),
        }
    }

    fn open(&self, request: &TrackRequest) -> Result<Source, AudioError> {
        Source::open_input(
            &request.input,
            request.start + request.position,
            &self.context(),
        )
    }

    /// Builds a deck for the open device, reopening DSD as PCM when DoP cannot play.
    fn deck(&mut self, request: TrackRequest, mut source: Source) -> Option<Deck> {
        let output = self.output.as_ref()?;
        let raw = source.is_dop() && output.plan.raw;
        if source.is_dop() && !raw {
            let context = OpenContext {
                dop: false,
                ..self.context()
            };
            match Source::open_input(&request.input, request.start + request.position, &context) {
                Ok(pcm) => source = pcm,
                Err(error) => {
                    self.report_failure(request.token, error);
                    return None;
                }
            }
        }
        let output = self.output.as_ref()?;
        Some(Deck::new(
            request,
            source,
            output.format.sample_rate,
            output.format.channels,
            raw,
        ))
    }

    /// Makes `deck` the current track from the next frame written.
    fn begin(&mut self, deck: Deck) {
        let (token, position, info) = (deck.token(), deck.position(), deck.info);
        self.push_mark(token, position, info);
        self.current = Some(deck);
    }

    /// Reports a failure unless it was caused by an interruption.
    fn report_failure(&self, token: u64, error: AudioError) {
        if !self.interrupt.load(Ordering::Acquire) {
            self.push_event(Event::Failed(token, error));
        }
    }

    /// Moves playback to the output `config` describes, at the audible position.
    fn switch_output(&mut self, config: OutputConfig) {
        let status = self.audible();
        self.config = config;
        let request = self
            .current
            .as_ref()
            .map_or(INITIAL_FORMAT, |deck| Self::request_for(&deck.source));
        let Some(mut deck) = self.current.take() else {
            self.stop();
            self.reopen(request);
            return;
        };
        if self.incoming.is_some() {
            self.cancel_fade();
        }
        self.gate = None;
        self.flush();
        self.timeline().marks.clear();
        self.reopen(request);
        let live = deck.source.is_live();
        let mut request = deck.request.clone();
        if let Some((token, position)) = status
            && token == deck.token()
        {
            request.position = position;
        }
        if live {
            // Radio cannot rewind: carry on from the live edge on the new device.
            deck.request.position = request.position;
            if let Some(output) = &self.output {
                let raw = deck.raw;
                let source = deck.source;
                let new = Deck::new(
                    deck.request,
                    source,
                    output.format.sample_rate,
                    output.format.channels,
                    raw,
                );
                self.begin(new);
            }
            return;
        }
        drop(deck);
        self.start(request);
    }

    /// The audible track and position, as [`Engine::status`] sees it.
    fn audible(&self) -> Option<(u64, Duration)> {
        let consumed = self.shared.consumed();
        let timeline = self.timeline();
        let mark = timeline
            .marks
            .iter()
            .rev()
            .find(|mark| mark.frame <= consumed)?;
        let rate = f64::from(timeline.device_rate.max(1));
        let elapsed = Duration::from_secs_f64((consumed - mark.frame) as f64 / rate * mark.scale);
        Some((mark.token, mark.offset + elapsed))
    }

    /// Decodes, mixes and pushes until the ring is full or there is nothing to play.
    fn fill(&mut self) {
        loop {
            if !self.push_mixed() {
                return;
            }
            if self.gate.is_some() {
                self.open_gate();
                return;
            }
            if !self.produce() {
                return;
            }
        }
    }

    /// Pushes waiting frames; `false` when the ring is full or there is no device.
    fn push_mixed(&mut self) -> bool {
        let Some(output) = &mut self.output else {
            return false;
        };
        let channels = usize::from(output.format.channels);
        if self.mixed.is_empty() {
            return true;
        }
        let room = output.producer.slots() / channels * channels;
        let count = room.min(self.mixed.len());
        if count > 0
            && let Ok(chunk) = output.producer.write_chunk_uninit(count)
        {
            let written = chunk.fill_from_iter(self.mixed.drain(..count));
            self.written += (written / channels) as u64;
        }
        self.mixed.is_empty()
    }

    /// Starts the deck waiting at the gate once the ring has drained.
    fn open_gate(&mut self) {
        if self.shared.consumed() < self.written {
            return;
        }
        let Some(deck) = self.gate.take() else { return };
        let request = deck.request;
        drop(deck.source);
        self.timeline().end = None;
        self.reopen_and_start(request);
    }

    fn reopen_and_start(&mut self, request: TrackRequest) {
        match self.open(&request) {
            Ok(source) => {
                self.reopen(Self::request_for(&source));
                let token = request.token;
                if let Some(deck) = self.deck(request, source) {
                    self.begin(deck);
                    self.advances.push((self.written, token));
                }
            }
            Err(error) => self.report_failure(request.token, error),
        }
    }

    /// Mixes one block into `mixed`; `false` when there was nothing to do.
    fn produce(&mut self) -> bool {
        let Some(output) = &self.output else {
            return false;
        };
        let channels = usize::from(output.format.channels);
        let rate = output.format.sample_rate;
        let raw = output.plan.raw;
        self.poll_prepared();
        let Some(current) = &self.current else {
            return false;
        };
        if let Some(title) = current.source.take_title() {
            let token = current.token();
            self.push_engine_event(EngineEvent::StreamTitle { token, title });
        }
        self.maybe_prepare();
        self.maybe_start_fade(rate);
        if let Some(chain) = &mut self.chain {
            chain.sync(&self.dsp);
        }
        let chain_active = !raw
            && self
                .chain
                .as_ref()
                .is_some_and(|chain| !chain.is_bypassed());
        if chain_active && self.since_mark >= (MARK_INTERVAL.as_secs_f64() * f64::from(rate)) as u64
        {
            let head = self.incoming.as_ref().or(self.current.as_ref());
            if let Some(deck) = head {
                let (token, position, info) = (deck.token(), deck.position(), deck.info);
                self.push_mark(token, position, info);
            }
        }
        self.block.clear();
        let result = if self.fade.is_some() {
            self.mix_fade(channels)
        } else {
            self.current
                .as_mut()
                .map_or(Ok(0), |deck| deck.pull(BLOCK_FRAMES, &mut self.block))
        };
        if let Err(error) = result {
            let failed = self.current.as_ref().map(Deck::token);
            if let Some(token) = failed {
                self.report_failure(token, error);
            }
        }
        let frames = self.block.len() / channels;
        if raw {
            self.mixed.extend_from_slice(&self.block);
        } else if let Some(chain) = &mut self.chain {
            chain.process(&self.block, &mut self.mixed);
            if chain.take_skipped() > 0 {
                // Skipped silence moved the track ahead: re-anchor the position.
                self.since_mark = u64::MAX / 2;
            }
        } else {
            self.mixed.extend_from_slice(&self.block);
        }
        self.since_mark = self.since_mark.saturating_add(frames as u64);
        if self.fade.is_none() && self.current.as_ref().is_some_and(Deck::is_drained) {
            self.track_ended();
        }
        true
    }

    /// Fills `block` with the overlap of the outgoing and incoming tracks.
    fn mix_fade(&mut self, channels: usize) -> Result<usize, AudioError> {
        let Some(mut fade) = self.fade else {
            return Ok(0);
        };
        let frames = BLOCK_FRAMES.min((fade.total - fade.done) as usize).max(1);
        self.other.clear();
        let mut result = Ok(frames);
        if let Some(current) = &mut self.current
            && let Err(error) = current.pull(frames, &mut self.other)
        {
            result = Err(error);
        }
        self.other.resize(frames * channels, 0.0);
        let mut incoming_result = Ok(0);
        if let Some(incoming) = &mut self.incoming {
            incoming_result = incoming.pull(frames, &mut self.block);
        }
        self.block.resize(frames * channels, 0.0);
        for (index, (frame, old)) in self
            .block
            .chunks_exact_mut(channels)
            .zip(self.other.chunks_exact(channels))
            .enumerate()
        {
            let progress = (fade.done + index as u64) as f64 / fade.total as f64;
            let (fade_out, fade_in) = equal_power(progress);
            for (sample, previous) in frame.iter_mut().zip(old) {
                *sample = (f64::from(*sample) * fade_in + f64::from(*previous) * fade_out) as f32;
            }
        }
        fade.done += frames as u64;
        if fade.done >= fade.total {
            self.fade = None;
            self.current = self.incoming.take();
        } else {
            self.fade = Some(fade);
        }
        if let Err(error) = incoming_result {
            let token = self
                .incoming
                .as_ref()
                .or(self.current.as_ref())
                .map(Deck::token);
            if let Some(token) = token {
                self.report_failure(token, error);
            }
        }
        result
    }

    /// Joins the drained current track to the next one gaplessly, or ends playback.
    fn track_ended(&mut self) {
        let Some(ended) = self.current.take() else {
            return;
        };
        let Some(next) = self.next.take() else {
            self.preparing = None;
            if let Some(chain) = &mut self.chain {
                chain.finish(&mut self.mixed);
            }
            let channels = self
                .output
                .as_ref()
                .map_or(2, |output| usize::from(output.format.channels));
            let end = self.written + (self.mixed.len() / channels) as u64;
            self.timeline().end = Some((end, ended.token()));
            return;
        };
        let source = match self.prepared.take() {
            Some((source, _)) => Ok(source),
            None => {
                if let Some(preparing) = self.preparing.take()
                    && preparing.token == next.token
                {
                    preparing.interrupt.store(true, Ordering::Relaxed);
                    match preparing.receiver.recv_timeout(Duration::from_millis(50)) {
                        Ok(prepared) => prepared.source,
                        Err(_) => self.open(&next),
                    }
                } else {
                    self.open(&next)
                }
            }
        };
        self.preparing = None;
        let source = match source {
            Ok(source) => source,
            Err(error) => {
                self.report_failure(next.token, error);
                return;
            }
        };
        if self.needs_reopen(&source) {
            // A new device format: let the ring play out, then reopen.
            if let Some(chain) = &mut self.chain {
                chain.finish(&mut self.mixed);
            }
            if let Some(deck) = self.deck(next, source) {
                self.gate = Some(deck);
            }
            return;
        }
        let channels = self
            .output
            .as_ref()
            .map_or(2, |output| usize::from(output.format.channels));
        let frame = self.written + (self.mixed.len() / channels) as u64;
        if let Some(deck) = self.deck(next, source) {
            self.advances.push((frame, deck.token()));
            self.begin(deck);
        }
    }

    /// Opens the next track in the background shortly before it is needed.
    fn maybe_prepare(&mut self) {
        if self.preparing.is_some() || self.prepared.is_some() || self.incoming.is_some() {
            return;
        }
        let (Some(current), Some(next)) = (&self.current, &self.next) else {
            return;
        };
        let Some(remaining) = current.remaining() else {
            return;
        };
        if remaining > PREPARE_AHEAD + self.transition.max_overlap() {
            return;
        }
        let interrupt = Arc::new(AtomicBool::new(false));
        let context = OpenContext {
            interrupt: Arc::clone(&interrupt),
            ..self.context()
        };
        let smart = match self.transition {
            Transition::Smart { max } if !next.continuous => Some((current.request.clone(), max)),
            _ => None,
        };
        let request = next.clone();
        let (sender, receiver) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("overture-prepare".into())
            .spawn(move || {
                let source =
                    Source::open_input(&request.input, request.start + request.position, &context);
                let plan =
                    smart.and_then(|(current, max)| analyze(&current, &request, max, &context));
                let _ = sender.send(Prepared {
                    token: request.token,
                    source,
                    plan,
                });
            });
        if spawned.is_ok() {
            self.preparing = Some(Preparing {
                token: next.token,
                receiver,
                interrupt,
            });
        }
    }

    /// Collects a finished background open.
    fn poll_prepared(&mut self) {
        let Some(preparing) = &self.preparing else {
            return;
        };
        let prepared = match preparing.receiver.try_recv() {
            Ok(prepared) => prepared,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.preparing = None;
                return;
            }
        };
        self.preparing = None;
        if self.next.as_ref().map(|next| next.token) != Some(prepared.token) {
            return;
        }
        match prepared.source {
            Ok(source) => self.prepared = Some((source, prepared.plan)),
            // Opening again at the seam reports the error if it persists.
            Err(_) => self.prepared = None,
        }
    }

    /// Begins the overlap with the next track once the current one is close enough to its end.
    fn maybe_start_fade(&mut self, rate: u32) {
        if self.fade.is_some() || self.transition == Transition::Gapless {
            return;
        }
        let (Some(current), Some(next)) = (&self.current, &self.next) else {
            return;
        };
        if next.continuous || current.raw {
            return;
        }
        let Some((source, plan)) = &self.prepared else {
            return;
        };
        if source.is_dop() || self.needs_reopen(source) {
            return;
        }
        let Some(remaining) = current.remaining() else {
            return;
        };
        let plan = match self.transition {
            Transition::Crossfade(length) => FadePlan {
                trim_tail: Duration::ZERO,
                skip_head: Duration::ZERO,
                fade: length,
            },
            Transition::Smart { max } => plan.unwrap_or(FadePlan {
                trim_tail: Duration::ZERO,
                skip_head: Duration::ZERO,
                fade: max.min(DEFAULT_SMART_FADE),
            }),
            Transition::Gapless => return,
        };
        let audible = remaining.saturating_sub(plan.trim_tail);
        if audible > plan.fade {
            return;
        }
        let Some(next) = self.next.take() else { return };
        let Some((mut source, _)) = self.prepared.take() else {
            return;
        };
        let mut next = next;
        if !plan.skip_head.is_zero() && next.position.is_zero() {
            let target = next.start + plan.skip_head;
            if source.seek(target).is_ok() {
                next.position = plan.skip_head;
            }
        }
        if let Some(current) = &mut self.current {
            current.trim_tail(plan.trim_tail);
        }
        let Some(deck) = self.deck(next, source) else {
            return;
        };
        let total = (audible.as_secs_f64() * f64::from(rate)).max(1.0) as u64;
        let channels = self
            .output
            .as_ref()
            .map_or(2, |output| usize::from(output.format.channels));
        let frame = self.written + (self.mixed.len() / channels) as u64;
        let (token, position, info) = (deck.token(), deck.position(), deck.info);
        self.advances.push((frame, token));
        self.push_mark(token, position, info);
        self.incoming = Some(deck);
        self.fade = Some(Fade { total, done: 0 });
    }

    /// Records that `token` at `offset` begins at the next frame written.
    fn push_mark(&mut self, token: u64, offset: Duration, info: StreamInfo) {
        let channels = self
            .output
            .as_ref()
            .map_or(2, |output| usize::from(output.format.channels));
        let frame = self.written + (self.mixed.len() / channels) as u64;
        let scale = match (&self.chain, &self.output) {
            (Some(chain), Some(output)) if !output.plan.raw => chain.speed(),
            _ => 1.0,
        };
        self.since_mark = 0;
        let mut timeline = self.timeline();
        // Marks are pushed at increasing frames; a later one at the same frame replaces it.
        timeline.marks.retain(|mark| mark.frame < frame);
        timeline.marks.push(Mark {
            frame,
            token,
            offset,
            info,
            scale,
        });
    }

    /// Reports track changes and the end of playback once they are audible.
    fn check_events(&mut self) {
        let consumed = self.shared.consumed();
        let (ended, advanced) = {
            let mut timeline = self.timeline();
            let ended = match timeline.end {
                Some((frame, token)) if consumed >= frame => {
                    timeline.end = None;
                    Some(token)
                }
                _ => None,
            };
            // Only the newest mark already audible matters for the status.
            if let Some(index) = timeline
                .marks
                .iter()
                .rposition(|mark| mark.frame <= consumed)
            {
                timeline.marks.drain(..index);
            }
            drop(timeline);
            let advanced: Vec<u64> = self
                .advances
                .iter()
                .filter(|(frame, _)| *frame <= consumed)
                .map(|(_, token)| *token)
                .collect();
            self.advances.retain(|(frame, _)| *frame > consumed);
            (ended, advanced)
        };
        for token in advanced {
            self.push_event(Event::Advanced(token));
        }
        if let Some(token) = ended {
            self.push_event(Event::Ended(token));
        }
    }

    fn push_event(&self, event: Event) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .track
            .push(event);
        (self.notify)();
    }

    fn push_engine_event(&self, event: EngineEvent) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .engine
            .push(event);
        (self.notify)();
    }

    fn timeline(&self) -> MutexGuard<'_, Timeline> {
        self.timeline.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Plans a smart fade from the end of `current` and the start of `next`.
///
/// Only local files are analyzed; streams would cost a second download.
fn analyze(
    current: &TrackRequest,
    next: &TrackRequest,
    max: Duration,
    context: &OpenContext,
) -> Option<FadePlan> {
    if !matches!(current.input, Input::File(_)) || !matches!(next.input, Input::File(_)) {
        return None;
    }
    let context = OpenContext {
        dop: false,
        ..context.clone()
    };
    let window = max + ANALYSIS_MARGIN;
    let probe = Source::open_input(&current.input, Duration::ZERO, &context).ok()?;
    let end = current.end.or(probe.info().duration)?;
    drop(probe);
    let from = end.saturating_sub(window).max(current.start);
    let mut tail_source = Source::open_input(&current.input, from, &context).ok()?;
    let tail = decode_span(&mut tail_source, end.saturating_sub(from))?;
    let mut head_source =
        Source::open_input(&next.input, next.start + next.position, &context).ok()?;
    let head = decode_span(&mut head_source, window)?;
    let tail = envelope(
        &tail,
        usize::from(tail_source.channels()),
        tail_source.frame_rate(),
    );
    let head = envelope(
        &head,
        usize::from(head_source.channels()),
        head_source.frame_rate(),
    );
    Some(smart_plan(&tail, &head, max))
}

/// Decodes up to `length` of `source`.
fn decode_span(source: &mut Source, length: Duration) -> Option<Vec<f32>> {
    let channels = usize::from(source.channels());
    let wanted = (length.as_secs_f64() * f64::from(source.frame_rate())) as usize * channels;
    let mut samples = Vec::with_capacity(wanted);
    while samples.len() < wanted {
        if !source.next(&mut samples).ok()? {
            break;
        }
    }
    samples.truncate(wanted);
    Some(samples)
}
