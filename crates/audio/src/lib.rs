//! Audio decoding, processing and output for Overture.
//!
//! Tracks (local files, files still downloading, HTTP files and radio
//! streams) are decoded with Symphonia, libopus or an ffmpeg fallback on a
//! dedicated thread, joined gaplessly or with crossfades, run through the
//! DSP chain and handed to the device callback through a lock-free ring.
//! Pause, volume and seek flushes are applied inside the callback, so they
//! take effect within one device period (about 10 ms).
//!
//! Start with [`Engine`]; DSP settings live in a [`DspHandle`], output
//! devices are listed by [`output_devices`] and chosen with [`OutputConfig`].

// Rust guideline compliant 2026-10-09

mod biquad;
mod buffer;
mod chain;
mod crossfeed;
mod decoder;
mod device;
mod dop;
mod dsp;
mod engine;
pub mod eq;
mod ffmpeg;
mod format;
mod http;
mod limiter;
mod loudness;
mod output;
mod resampler;
mod scope;
mod silence;
mod stretch;
mod transition;
mod waveform;

#[doc(inline)]
pub use chain::{DspHandle, DspSettings, MAX_BOOST_DB, PITCH_RANGE, PREAMP_RANGE_DB, SPEED_RANGE};
#[doc(inline)]
pub use crossfeed::Crossfeed;
#[doc(inline)]
pub use decoder::{Input, probe};
#[doc(inline)]
pub use device::{DeviceInfo, DeviceSettings, OutputConfig, OutputInfo, output_devices};
#[doc(inline)]
pub use engine::{AudioError, Engine, EngineEvent, Event, Status, TrackRequest};
#[doc(inline)]
pub use ffmpeg::{DEFAULT_DSD_RATE, Ffmpeg, Probe};
#[doc(inline)]
pub use format::StreamInfo;
#[doc(inline)]
pub use http::{Headers, ResolvedStream, parse_m3u, parse_pls, resolve_stream};
#[doc(inline)]
pub use loudness::{Loudness, measure};
#[doc(inline)]
pub use scope::{SCOPE_FRAMES, Scope, Spectrum};
#[doc(inline)]
pub use silence::SilenceSkip;
#[doc(inline)]
pub use stretch::{MAX_PITCH_SEMITONES, MAX_SPEED, MIN_SPEED};
#[doc(inline)]
pub use transition::{MAX_CROSSFADE, MIN_CROSSFADE, Transition};
#[doc(inline)]
pub use waveform::waveform;
