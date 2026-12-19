//! What changed in the player, for the rest of the app to react to.

// Rust guideline compliant 2026-10-09

use overture_library::TrackId;

/// A change the app records or shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// A track started playing.
    Started(TrackId),
    /// A track played to its end.
    Finished(TrackId),
    /// A track could not be played.
    Failed(TrackId, String),
}
