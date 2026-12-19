//! The audio engine as the controller sees it, so tests can stand in for it.

// Rust guideline compliant 2026-10-09

use std::fmt;

use overture_audio::{
    DspSettings, Engine, EngineEvent, Event, Ffmpeg, OutputConfig, Status, TrackRequest,
    Transition,
};

/// What the controller asks of the audio engine.
pub(crate) trait Backend: fmt::Debug {
    fn play(&self, request: TrackRequest);
    fn queue(&self, next: Option<TrackRequest>);
    fn seek_track(&self, request: TrackRequest);
    fn set_gain(&self, token: u64, gain_db: f32);
    fn set_paused(&self, paused: bool);
    fn set_volume(&self, volume: f32);
    fn set_dsp(&self, settings: DspSettings);
    fn set_transition(&self, transition: Transition);
    fn set_output(&self, config: OutputConfig);
    fn set_ffmpeg(&self, ffmpeg: Option<Ffmpeg>);
    fn status(&self) -> Status;
    fn take_events(&self) -> Vec<Event>;
    fn take_engine_events(&self) -> Vec<EngineEvent>;
}

impl Backend for Engine {
    fn play(&self, request: TrackRequest) {
        Self::play(self, request);
    }

    fn queue(&self, next: Option<TrackRequest>) {
        Self::queue(self, next);
    }

    fn seek_track(&self, request: TrackRequest) {
        Self::seek_track(self, request);
    }

    fn set_gain(&self, token: u64, gain_db: f32) {
        Self::set_gain(self, token, gain_db);
    }

    fn set_paused(&self, paused: bool) {
        Self::set_paused(self, paused);
    }

    fn set_volume(&self, volume: f32) {
        Self::set_volume(self, volume);
    }

    fn set_dsp(&self, settings: DspSettings) {
        Self::set_dsp(self, settings);
    }

    fn set_transition(&self, transition: Transition) {
        Self::set_transition(self, transition);
    }

    fn set_output(&self, config: OutputConfig) {
        Self::set_output(self, config);
    }

    fn set_ffmpeg(&self, ffmpeg: Option<Ffmpeg>) {
        Self::set_ffmpeg(self, ffmpeg);
    }

    fn status(&self) -> Status {
        Self::status(self)
    }

    fn take_events(&self) -> Vec<Event> {
        Self::take_events(self)
    }

    fn take_engine_events(&self) -> Vec<EngineEvent> {
        Self::take_engine_events(self)
    }
}
