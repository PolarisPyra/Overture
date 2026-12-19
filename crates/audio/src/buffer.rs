//! State shared between the decoder thread and the device callback.

// Rust guideline compliant 2026-10-09

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::scope::Scope;

/// How long the ring between decoder and device holds, in milliseconds.
///
/// Commands never wait for the ring to drain (seeks flush it in the callback),
/// so this only bounds how long a decoder stall can be covered. Half a second
/// rides out disk wake-ups without costing responsiveness.
pub(crate) const RING_MS: u32 = 500;

/// Counters and controls the callback reads without locking.
#[derive(Debug)]
pub(crate) struct Shared {
    /// Frames the callback has taken from the ring, played or discarded.
    consumed: AtomicU64,
    /// Frames before this count are stale and are discarded unplayed.
    skip_to: AtomicU64,
    /// Whether output fades to silence and stops taking frames.
    paused: AtomicBool,
    /// Output amplitude, as `f32` bits.
    volume: AtomicU32,
    /// The frames played, for visualizers.
    pub(crate) scope: Scope,
}

impl Shared {
    /// Creates state for a paused stream at full volume.
    pub(crate) fn new() -> Self {
        Self {
            consumed: AtomicU64::new(0),
            skip_to: AtomicU64::new(0),
            paused: AtomicBool::new(true),
            volume: AtomicU32::new(1.0_f32.to_bits()),
            scope: Scope::default(),
        }
    }

    /// Frames the callback has taken from the ring so far.
    pub(crate) fn consumed(&self) -> u64 {
        self.consumed.load(Ordering::Acquire)
    }

    /// Publishes the callback's running frame count.
    pub(crate) fn set_consumed(&self, frames: u64) {
        self.consumed.store(frames, Ordering::Release);
    }

    /// Frame count before which ring contents are stale.
    pub(crate) fn skip_to(&self) -> u64 {
        self.skip_to.load(Ordering::Acquire)
    }

    /// Marks everything written before `frames` as stale.
    pub(crate) fn flush_to(&self, frames: u64) {
        self.skip_to.store(frames, Ordering::Release);
    }

    /// Whether playback is paused.
    pub(crate) fn paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Pauses or resumes the output.
    pub(crate) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Output amplitude from 0 to 1.
    pub(crate) fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    /// Sets the output amplitude, clamped to 0..=1.
    pub(crate) fn set_volume(&self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}
