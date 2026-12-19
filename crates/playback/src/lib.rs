//! What is playing, what plays next, and the controls over both.
//!
//! [`Controller`] owns the audio [`overture_audio::Engine`] and the [`Queue`];
//! the interface calls it and reads [`PlayerState`] back each frame.

mod analyzer;
mod controller;
mod events;
pub mod gain;
mod queue;
mod state;

pub use analyzer::{Analyzer, Measured};
pub use controller::Controller;
pub use events::Change;
pub use queue::Queue;
pub use state::{PlayerState, Repeat};
