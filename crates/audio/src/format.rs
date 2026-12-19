//! Descriptions of decoded streams and of the output device.

// Rust guideline compliant 2026-10-09

/// What a decoded file holds, as reported by its container and codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamInfo {
    /// Frames per second of the source.
    pub sample_rate: u32,
    /// Interleaved channels of the source.
    pub channels: u16,
    /// Bits per sample, for lossless formats that declare it.
    pub bits_per_sample: Option<u32>,
    /// Short codec name, such as `flac` or `mp3`.
    pub codec: &'static str,
    /// Length of the track, when the container or server declares it.
    ///
    /// `None` for radio streams.
    pub duration: Option<std::time::Duration>,
    /// Whether DSD is passed to the device as DoP, untouched.
    pub dop: bool,
}

/// The sample layout the device callback consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DeviceFormat {
    /// Frames per second of the device.
    pub sample_rate: u32,
    /// Interleaved channels of the device.
    pub channels: u16,
}
