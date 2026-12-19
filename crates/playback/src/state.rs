//! The player state the interface draws.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use overture_audio::StreamInfo;
use overture_library::TrackId;
use serde::{Deserialize, Serialize};

/// What happens at the end of the queue or of a track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Repeat {
    /// Stop after the last track.
    #[default]
    Off,
    /// Start the queue over after the last track.
    All,
    /// Play the same track again.
    One,
}

impl Repeat {
    /// The next mode in the order the repeat button cycles through.
    #[must_use]
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
}

/// A snapshot of the player, read once per frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlayerState {
    /// The track in the transport, playing or paused.
    pub track: Option<TrackId>,
    /// Whether audio is playing.
    pub playing: bool,
    /// Position within the track.
    pub position: Duration,
    /// Length of the track.
    pub duration: Duration,
    /// Output volume from 0 to 1.
    pub volume: f32,
    /// Whether the queue plays in shuffled order.
    pub shuffle: bool,
    /// Repeat mode.
    pub repeat: Repeat,
    /// What the audible file holds, once it is playing.
    pub stream: Option<StreamInfo>,
}
