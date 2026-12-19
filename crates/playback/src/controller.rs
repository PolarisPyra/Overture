//! The transport: loads tracks into the engine as the queue moves.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_audio::{DspSettings, Engine, Event, Ffmpeg, OutputConfig, Transition};
use overture_library::{Library, TrackId};

use crate::{
    events::Change,
    gain::{GainMode, GainSettings, album_successor, track_gain},
    queue::Queue,
    state::{PlayerState, Repeat},
};

/// How far into a track "previous" restarts it instead of going back, by default.
const RESTART_THRESHOLD: Duration = Duration::from_secs(3);

/// Owns the engine and the queue and keeps them in step.
#[derive(Debug)]
pub struct Controller {
    engine: Engine,
    queue: Queue,
    /// Token handed to the engine for the next load; each load gets a new one.
    next_token: u64,
    /// The track in the transport and its token.
    current: Option<(u64, TrackId)>,
    /// The track queued for gapless continuation and its token.
    upcoming: Option<(u64, TrackId)>,
    /// Position shown until the engine reports the current track as audible.
    anchor: Duration,
    playing: bool,
    volume: f32,
    shuffle: bool,
    repeat: Repeat,
    /// Whether tracks are brought to the same loudness.
    normalize: bool,
    /// How loudness is leveled while [`Controller::normalize`] is on.
    gain: GainSettings,
    /// How far into a track "previous" restarts it; zero always restarts.
    restart_after: Duration,
}

impl Controller {
    /// Starts the audio engine; `notify` runs on its thread when [`Controller::poll`] has work.
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            engine: Engine::new(notify),
            queue: Queue::default(),
            next_token: 1,
            current: None,
            upcoming: None,
            anchor: Duration::ZERO,
            playing: false,
            volume: 1.0,
            shuffle: false,
            repeat: Repeat::Off,
            normalize: true,
            gain: GainSettings::default(),
            restart_after: RESTART_THRESHOLD,
        }
    }

    /// The frames being played, for visualizers.
    #[must_use]
    pub fn scope(&self) -> overture_audio::Scope {
        self.engine.scope()
    }

    /// The queue in play order.
    #[must_use]
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Replaces the queue with `tracks` and plays from `start`.
    pub fn play(&mut self, library: &Library, tracks: Vec<TrackId>, start: usize) {
        self.queue.set(tracks, start, self.shuffle);
        self.load_current(library, Duration::ZERO, true);
    }

    /// Plays the queue entry at `index`.
    pub fn jump(&mut self, library: &Library, index: usize) {
        if self.queue.jump(index).is_some() {
            self.load_current(library, Duration::ZERO, true);
        }
    }

    /// Pauses or resumes.
    pub fn toggle(&mut self, library: &Library) {
        if self.current.is_none() {
            if self.queue.current().is_some() {
                self.load_current(library, self.anchor, true);
            }
            return;
        }
        self.playing = !self.playing;
        self.engine.set_paused(!self.playing);
    }

    /// Skips to the next track, wrapping when repeat is on.
    pub fn next(&mut self, library: &Library) {
        let repeat = if self.repeat == Repeat::One {
            Repeat::All
        } else {
            self.repeat
        };
        if self.queue.advance(repeat).is_some() {
            self.load_current(library, Duration::ZERO, self.playing);
        }
    }

    /// Restarts the track, or goes to the previous one near its start.
    pub fn previous(&mut self, library: &Library) {
        let restart =
            self.restart_after.is_zero() || self.state(library).position > self.restart_after;
        if restart || self.queue.position() == 0 {
            self.seek(library, Duration::ZERO);
            return;
        }
        self.queue.back();
        self.load_current(library, Duration::ZERO, self.playing);
    }

    /// Moves to `position` in the current track.
    pub fn seek(&mut self, library: &Library, position: Duration) {
        let Some((token, id)) = self.current else {
            return;
        };
        let Some(track) = library.index_of(id).map(|index| &library.tracks[index]) else {
            return;
        };
        self.anchor = position.min(track.duration);
        self.engine.seek(
            token,
            track.path.clone(),
            self.anchor,
            self.gain(library, track),
        );
        self.upcoming = None;
        self.queue_upcoming(library);
    }

    /// Sets output volume from 0 to 1.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume.clamp(0.0, 1.0);
        self.engine.set_volume(self.volume);
    }

    /// Turns volume normalization on or off, for the playing track too.
    pub fn set_normalize(&mut self, library: &Library, normalize: bool) {
        self.normalize = normalize;
        self.refresh_gains(library);
    }

    /// Sets how loudness is leveled while normalization is on, for the playing track too.
    pub fn set_gain(&mut self, library: &Library, settings: GainSettings) {
        self.gain = settings;
        self.refresh_gains(library);
    }

    /// Sets how far into a track "previous" restarts it; zero always restarts.
    pub fn set_restart_after(&mut self, threshold: Duration) {
        self.restart_after = threshold;
    }

    /// Sets how consecutive tracks are joined, from the next seam on.
    pub fn set_transition(&self, transition: Transition) {
        self.engine.set_transition(transition);
    }

    /// Replaces the equalizer, speed and the other sound processing settings.
    pub fn set_dsp(&self, settings: DspSettings) {
        self.engine.set_dsp(settings);
    }

    /// Switches the output device or its settings, keeping the playback position.
    pub fn set_output(&self, config: OutputConfig) {
        self.engine.set_output(config);
    }

    /// Sets the ffmpeg used for formats the built-in decoders cannot read.
    pub fn set_ffmpeg(&self, ffmpeg: Option<Ffmpeg>) {
        self.engine.set_ffmpeg(ffmpeg);
    }

    /// Reapplies the loudness adjustment of the current and next tracks.
    ///
    /// Call it when their measured loudness arrives; the playing track
    /// glides to its new level.
    pub fn refresh_gains(&self, library: &Library) {
        for (token, id) in [self.current, self.upcoming].into_iter().flatten() {
            if let Some(index) = library.index_of(id) {
                self.engine
                    .set_gain(token, self.gain(library, &library.tracks[index]));
            }
        }
    }

    /// The tracks loaded into the engine: the current one and the one after it.
    #[must_use]
    pub fn loaded(&self) -> [Option<TrackId>; 2] {
        [self.current, self.upcoming].map(|loaded| loaded.map(|(_, id)| id))
    }

    /// Turns shuffle on or off.
    pub fn set_shuffle(&mut self, library: &Library, shuffle: bool) {
        self.shuffle = shuffle;
        self.queue.set_shuffle(shuffle);
        self.queue_upcoming(library);
    }

    /// Sets the repeat mode.
    pub fn set_repeat(&mut self, library: &Library, repeat: Repeat) {
        self.repeat = repeat;
        self.queue_upcoming(library);
    }

    /// Inserts `tracks` after the current one.
    pub fn play_next(&mut self, library: &Library, tracks: &[TrackId]) {
        self.queue.play_next(tracks);
        self.queue_upcoming(library);
    }

    /// Appends `tracks` to the queue.
    pub fn enqueue(&mut self, library: &Library, tracks: &[TrackId]) {
        self.queue.append(tracks);
        self.queue_upcoming(library);
    }

    /// Removes the queue entry at `index`.
    pub fn remove(&mut self, library: &Library, index: usize) {
        self.queue.remove(index);
        self.queue_upcoming(library);
    }

    /// Removes the queue entries at `indices`; the current track stays.
    pub fn remove_many(&mut self, library: &Library, indices: &[usize]) {
        self.queue.remove_many(indices);
        self.queue_upcoming(library);
    }

    /// Inserts `tracks` before queue position `index`, keeping the current track current.
    pub fn insert_at(&mut self, library: &Library, index: usize, tracks: &[TrackId]) {
        self.queue.insert_at(index, tracks);
        self.queue_upcoming(library);
    }

    /// Moves the queue entries in `range` so the first ends up at `to`.
    pub fn move_range(&mut self, library: &Library, range: std::ops::Range<usize>, to: usize) {
        self.queue.move_range(range, to);
        self.queue_upcoming(library);
    }

    /// Removes every queue entry after the current one.
    pub fn clear_upcoming(&mut self, library: &Library) {
        self.queue.clear_upcoming();
        self.queue_upcoming(library);
    }

    /// Handles what the engine reported and returns what changed.
    pub fn poll(&mut self, library: &Library) -> Vec<Change> {
        let mut changes = Vec::new();
        for event in self.engine.take_events() {
            match event {
                Event::Advanced(token) => {
                    let Some((upcoming_token, id)) = self.upcoming else {
                        continue;
                    };
                    if upcoming_token != token {
                        continue;
                    }
                    if let Some((_, finished)) = self.current {
                        changes.push(Change::Finished(finished));
                    }
                    self.queue.advance(self.repeat);
                    self.current = self.upcoming.take();
                    self.anchor = Duration::ZERO;
                    changes.push(Change::Started(id));
                    self.queue_upcoming(library);
                }
                Event::Ended(token) => {
                    let Some((current_token, id)) = self.current else {
                        continue;
                    };
                    if current_token != token {
                        continue;
                    }
                    changes.push(Change::Finished(id));
                    self.current = None;
                    self.playing = false;
                    self.anchor = Duration::ZERO;
                    self.engine.set_paused(true);
                }
                Event::Failed(token, error) => {
                    let Some((current_token, id)) = self.current else {
                        changes.push(Change::Failed(TrackId(0), error.to_string()));
                        continue;
                    };
                    if current_token != token {
                        continue;
                    }
                    changes.push(Change::Failed(id, error.to_string()));
                    let repeat = if self.repeat == Repeat::One {
                        Repeat::Off
                    } else {
                        self.repeat
                    };
                    if self.queue.advance(repeat).is_some() && self.queue.current() != Some(id) {
                        self.load_current(library, Duration::ZERO, self.playing);
                    } else {
                        self.current = None;
                        self.playing = false;
                    }
                }
            }
        }
        changes
    }

    /// The player as it is now.
    #[must_use]
    pub fn state(&self, library: &Library) -> PlayerState {
        let status = self.engine.status();
        let id = self
            .current
            .map(|(_, id)| id)
            .or_else(|| self.queue.current());
        let audible = self
            .current
            .is_some_and(|(token, _)| status.token == Some(token));
        PlayerState {
            track: id,
            playing: self.playing,
            position: if audible {
                status.position
            } else {
                self.anchor
            },
            duration: id
                .and_then(|id| library.index_of(id))
                .map_or(Duration::ZERO, |index| library.tracks[index].duration),
            volume: self.volume,
            shuffle: self.shuffle,
            repeat: self.repeat,
            stream: if audible { status.info } else { None },
        }
    }

    /// Whether the current track is audible, so the position moves on its own.
    #[must_use]
    pub fn is_advancing(&self) -> bool {
        self.playing && self.current.is_some()
    }

    /// Loads the queue's current track at `start`.
    fn load_current(&mut self, library: &Library, start: Duration, play: bool) {
        let Some(id) = self.queue.current() else {
            return;
        };
        let Some(track) = library.index_of(id).map(|index| &library.tracks[index]) else {
            return;
        };
        let token = self.take_token();
        self.engine
            .load(token, track.path.clone(), start, self.gain(library, track));
        self.current = Some((token, id));
        self.upcoming = None;
        self.anchor = start;
        self.playing = play;
        self.engine.set_paused(!play);
        self.queue_upcoming(library);
    }

    /// Tells the engine which track follows the current one.
    fn queue_upcoming(&mut self, library: &Library) {
        if self.current.is_none() {
            return;
        }
        let next = self.queue.peek_next(self.repeat).and_then(|id| {
            library
                .index_of(id)
                .map(|index| (id, &library.tracks[index]))
        });
        match next {
            Some((id, track)) => {
                let token = self.take_token();
                self.upcoming = Some((token, id));
                self.engine.queue_next(Some((
                    token,
                    track.path.clone(),
                    self.gain(library, track),
                )));
            }
            None => {
                self.upcoming = None;
                self.engine.queue_next(None);
            }
        }
    }

    fn gain(&self, library: &Library, track: &overture_library::Track) -> f32 {
        let settings = GainSettings {
            mode: if self.normalize {
                self.gain.mode
            } else {
                GainMode::Off
            },
            ..self.gain
        };
        let in_album_order =
            settings.mode == GainMode::Auto && self.in_album_order(library, track.id);
        track_gain(track, &settings, in_album_order)
    }

    /// Whether the queue plays `id` right after or before its album neighbor.
    fn in_album_order(&self, library: &Library, id: TrackId) -> bool {
        let tracks = self.queue.tracks();
        let Some(at) = tracks.iter().position(|track| *track == id) else {
            return false;
        };
        let after_previous = at
            .checked_sub(1)
            .is_some_and(|before| album_successor(library, tracks[before], id));
        let before_next = tracks
            .get(at + 1)
            .is_some_and(|next| album_successor(library, id, *next));
        after_previous || before_next
    }

    fn take_token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token += 1;
        token
    }
}
