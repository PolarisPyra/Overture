//! Finding, describing and opening output devices.
//!
//! Every cpal host is enumerated (PipeWire, PulseAudio, JACK and ALSA on
//! Linux). A device is chosen by its stable id, falling back to a name
//! match, or the system default is followed. Exclusive mode opens an ALSA
//! hardware device (`hw:CARD=..,DEV=..`) at the source's own rate and in
//! the sample format closest to its bit depth, which is what bit-perfect
//! playback and DoP need. Whatever cannot be honored falls back gracefully,
//! ending with the system default.

// Rust guideline compliant 2026-10-09

use std::{str::FromStr, sync::Arc};

use cpal::{
    BufferSize, Device, DeviceId, Host, SampleFormat, Stream, StreamConfig, SupportedBufferSize,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

use crate::{
    buffer::{RING_MS, Shared},
    engine::AudioError,
    format::DeviceFormat,
    output::{Callback, build},
};

/// Device period requested when the settings name none, in frames.
///
/// 512 frames is about 11 ms at 48 kHz: short enough that pause, volume and
/// seek land well inside the 100 ms budget, long enough that PipeWire and
/// PulseAudio do not underrun on a loaded desktop.
const PERIOD_FRAMES: u32 = 512;

/// Rates probed when listing what a device supports.
const STANDARD_RATES: [u32; 13] = [
    8_000, 11_025, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000,
    352_800, 384_000,
];

/// Lowest rate halving may reach when honoring a maximum rate.
const MIN_RATE: u32 = 8_000;

/// One output device as the system reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Stable id, such as `alsa:hw:CARD=DAC,DEV=0`; persist this to select it again.
    pub id: String,
    /// Human-readable name.
    pub name: String,
    /// The audio system it belongs to, such as `pipewire` or `alsa`.
    pub host: String,
    /// Whether it is the host's default output.
    pub is_default: bool,
    /// Whether it is a raw hardware device usable in exclusive mode.
    pub hardware: bool,
    /// Standard rates it accepts.
    pub sample_rates: Vec<u32>,
    /// Most channels it accepts.
    pub max_channels: u16,
}

/// How to use one output device; applications keep one per device id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceSettings {
    /// Rate to run at in shared mode; `None` keeps the device default.
    pub preferred_rate: Option<u32>,
    /// Highest rate to use; higher sources are halved within their 44.1/48 kHz family.
    pub max_rate: Option<u32>,
    /// Whether the device follows each track's rate, even in shared mode.
    pub match_source_rate: bool,
    /// Device period in frames; `None` uses a 512-frame period.
    pub buffer_frames: Option<u32>,
    /// Whether to open the hardware directly, bypassing the mixer, for bit-perfect output.
    pub exclusive: bool,
    /// Whether DSD is sent as DoP in exclusive mode (needs a DoP-capable DAC).
    pub dop: bool,
}

/// Which device to play on and how.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OutputConfig {
    /// Device id (or name) to use; `None` follows the system default.
    pub device: Option<String>,
    /// Settings for that device.
    pub settings: DeviceSettings,
}

/// What the open output stream runs at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputInfo {
    /// Frames per second.
    pub sample_rate: u32,
    /// Channels.
    pub channels: u16,
    /// Bits per sample of the device format.
    pub bits: u16,
    /// Whether samples are floating point.
    pub float: bool,
    /// Whether the hardware is held exclusively.
    pub exclusive: bool,
    /// Whether DoP is being sent.
    pub dop: bool,
}

/// Lists the output devices of every available audio system.
///
/// Hosts that cannot start (such as JACK without a running server) are
/// skipped. Probing hardware devices can take a moment, so call this off
/// the UI thread.
#[must_use]
pub fn output_devices() -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    for host_id in cpal::available_hosts() {
        let Ok(host) = cpal::host_from_id(host_id) else {
            continue;
        };
        let default_id = host
            .default_output_device()
            .and_then(|device| device.id().ok());
        let Ok(outputs) = host.output_devices() else {
            continue;
        };
        for device in outputs {
            let Ok(id) = device.id() else { continue };
            let name = device.description().map_or_else(
                |_| id.id().to_owned(),
                |description| description.name().to_owned(),
            );
            let capabilities = Capabilities::of(&device);
            devices.push(DeviceInfo {
                is_default: default_id.as_ref() == Some(&id),
                hardware: is_hardware(&id),
                sample_rates: STANDARD_RATES
                    .iter()
                    .copied()
                    .filter(|rate| {
                        capabilities
                            .ranges
                            .iter()
                            .any(|range| range.contains(*rate))
                    })
                    .collect(),
                max_channels: capabilities
                    .ranges
                    .iter()
                    .map(|range| range.channels)
                    .max()
                    .unwrap_or(0),
                host: host_id.to_string(),
                id: id.to_string(),
                name,
            });
        }
    }
    devices
}

/// Whether `id` names a raw ALSA hardware device.
fn is_hardware(id: &DeviceId) -> bool {
    id.host().to_string() == "alsa"
        && (id.id().starts_with("hw:") || id.id().starts_with("plughw:"))
}

/// The host whose default device follows the desktop's choice.
fn default_host() -> Host {
    // The ALSA `default` device is routed by PipeWire or PulseAudio to
    // whatever the desktop selected, and follows later changes.
    #[cfg(target_os = "linux")]
    if let Some(host) = cpal::available_hosts()
        .into_iter()
        .find(|id| id.to_string() == "alsa")
        .and_then(|id| cpal::host_from_id(id).ok())
    {
        return host;
    }
    cpal::default_host()
}

/// Finds a device by id, or by name when no id matches.
fn find_device(selector: &str) -> Option<Device> {
    if let Ok(id) = DeviceId::from_str(selector)
        && let Ok(host) = cpal::host_from_id(id.host())
        && let Some(device) = host.device_by_id(&id)
    {
        return Some(device);
    }
    let wanted = selector.to_lowercase();
    cpal::available_hosts().into_iter().find_map(|host_id| {
        let host = cpal::host_from_id(host_id).ok()?;
        host.output_devices().ok()?.find(|device| {
            device
                .description()
                .is_ok_and(|description| description.name().to_lowercase() == wanted)
        })
    })
}

/// One supported configuration range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RateRange {
    pub(crate) min: u32,
    pub(crate) max: u32,
    pub(crate) channels: u16,
    pub(crate) format: SampleFormat,
}

impl RateRange {
    fn contains(&self, rate: u32) -> bool {
        self.min <= rate && rate <= self.max
    }
}

/// What a device accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Capabilities {
    pub(crate) ranges: Vec<RateRange>,
    pub(crate) default_rate: u32,
    pub(crate) default_channels: u16,
    pub(crate) default_format: SampleFormat,
    buffer: Option<(u32, u32)>,
}

impl Capabilities {
    fn of(device: &Device) -> Self {
        let ranges: Vec<RateRange> = device
            .supported_output_configs()
            .map(|configs| {
                configs
                    .map(|range| RateRange {
                        min: range.min_sample_rate(),
                        max: range.max_sample_rate(),
                        channels: range.channels(),
                        format: range.sample_format(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let default = device.default_output_config().ok();
        let buffer = default
            .as_ref()
            .and_then(|config| match config.buffer_size() {
                SupportedBufferSize::Range { min, max } => Some((*min, *max)),
                SupportedBufferSize::Unknown => None,
            });
        Self {
            default_rate: default
                .as_ref()
                .map_or(48_000, |config| config.sample_rate()),
            default_channels: default.as_ref().map_or(2, |config| config.channels()),
            default_format: default
                .as_ref()
                .map_or(SampleFormat::F32, |config| config.sample_format()),
            ranges,
            buffer,
        }
    }

    fn supports(&self, rate: u32, channels: u16, format: SampleFormat) -> bool {
        self.ranges.iter().any(|range| {
            range.contains(rate) && range.channels == channels && range.format == format
        })
    }

    /// Whether the device can carry DoP for `channels` channels at `rate` frames per second.
    pub(crate) fn supports_dop(&self, rate: u32, channels: u16) -> bool {
        [SampleFormat::I24, SampleFormat::I32]
            .into_iter()
            .any(|format| self.supports(rate, channels, format))
    }
}

/// What the decoded audio would like from the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FormatRequest {
    pub(crate) rate: u32,
    pub(crate) channels: u16,
    pub(crate) bits: Option<u32>,
    pub(crate) dop: bool,
}

/// The configuration a stream is opened with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StreamPlan {
    pub(crate) rate: u32,
    pub(crate) channels: u16,
    pub(crate) format: SampleFormat,
    pub(crate) raw: bool,
}

/// Picks the device rate for a source of `source` Hz.
///
/// When following the source the rate is the source's own, halved while it
/// exceeds `max_rate`; otherwise the preferred or default rate. A rate the
/// device lacks is replaced by the nearest one of the same family (44.1 or
/// 48 kHz multiples), and finally by the device default.
pub(crate) fn choose_rate(
    source: u32,
    supported: &dyn Fn(u32) -> bool,
    default: u32,
    settings: &DeviceSettings,
    follow_source: bool,
) -> u32 {
    let mut target = if follow_source {
        source
    } else {
        settings.preferred_rate.unwrap_or(default)
    };
    if let Some(max) = settings.max_rate {
        while target > max && target.is_multiple_of(2) && target / 2 >= MIN_RATE {
            target /= 2;
        }
    }
    if supported(target) {
        return target;
    }
    let base = if target.is_multiple_of(11_025) {
        44_100
    } else {
        48_000
    };
    let family: Vec<u32> = [1, 2, 4, 8]
        .iter()
        .map(|factor| base * factor)
        .filter(|rate| settings.max_rate.is_none_or(|max| *rate <= max))
        .filter(|rate| supported(*rate))
        .collect();
    family
        .iter()
        .copied()
        .find(|rate| *rate >= target)
        .or_else(|| family.last().copied())
        .unwrap_or(default)
}

/// Sample formats to try for a source of `bits` bits, best first.
pub(crate) fn format_order(bits: Option<u32>, dop: bool) -> &'static [SampleFormat] {
    use SampleFormat::{F32, I16, I24, I32};
    if dop {
        return &[I24, I32];
    }
    match bits {
        Some(bits) if bits <= 16 => &[I16, I24, I32, F32],
        Some(bits) if bits <= 24 => &[I24, I32, F32, I16],
        Some(_) => &[I32, F32, I24, I16],
        None => &[F32, I32, I24, I16],
    }
}

/// Plans the stream for `request` on a device with `capabilities`.
///
/// Returns `None` when DoP is requested and the device cannot carry it.
pub(crate) fn plan(
    capabilities: &Capabilities,
    settings: &DeviceSettings,
    request: &FormatRequest,
    exclusive: bool,
) -> Option<StreamPlan> {
    if request.dop {
        if !exclusive || !capabilities.supports_dop(request.rate, request.channels) {
            return None;
        }
        let format = format_order(None, true)
            .iter()
            .copied()
            .find(|format| capabilities.supports(request.rate, request.channels, *format))?;
        return Some(StreamPlan {
            rate: request.rate,
            channels: request.channels,
            format,
            raw: true,
        });
    }
    if !exclusive {
        let channels = capabilities.default_channels;
        let format = capabilities.default_format;
        let supported = |rate: u32| {
            capabilities.ranges.is_empty() || capabilities.supports(rate, channels, format)
        };
        let rate = choose_rate(
            request.rate,
            &supported,
            capabilities.default_rate,
            settings,
            settings.match_source_rate,
        );
        return Some(StreamPlan {
            rate,
            channels,
            format,
            raw: false,
        });
    }
    let channels = if capabilities
        .ranges
        .iter()
        .any(|range| range.channels == request.channels)
    {
        request.channels
    } else if capabilities.ranges.iter().any(|range| range.channels == 2) {
        2
    } else {
        capabilities.default_channels
    };
    let any_format = |rate: u32| {
        capabilities
            .ranges
            .iter()
            .any(|range| range.channels == channels && range.contains(rate))
    };
    let rate = choose_rate(
        request.rate,
        &any_format,
        capabilities.default_rate,
        settings,
        true,
    );
    let format = format_order(request.bits, false)
        .iter()
        .copied()
        .find(|format| capabilities.supports(rate, channels, *format))
        .unwrap_or(capabilities.default_format);
    Some(StreamPlan {
        rate,
        channels,
        format,
        raw: false,
    })
}

/// An open output stream and the ring that feeds it.
pub(crate) struct Output {
    /// Kept alive for as long as audio should play.
    stream: Stream,
    /// Whether `stream` is paused by [`Output::halt`].
    halted: bool,
    pub(crate) format: DeviceFormat,
    pub(crate) producer: rtrb::Producer<f32>,
    pub(crate) plan: StreamPlan,
    pub(crate) info: OutputInfo,
    pub(crate) capabilities: Capabilities,
    pub(crate) exclusive: bool,
    /// Id of the device, for events.
    pub(crate) device: String,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Output")
            .field("device", &self.device)
            .field("plan", &self.plan)
            .finish_non_exhaustive()
    }
}

impl Output {
    /// The plan this output would use for `request`.
    pub(crate) fn plan_for(
        &self,
        settings: &DeviceSettings,
        request: &FormatRequest,
    ) -> Option<StreamPlan> {
        plan(&self.capabilities, settings, request, self.exclusive)
    }

    /// Stops the device pulling audio during a long pause; returns whether it stopped.
    ///
    /// A running stream wakes its own thread and the sound server every period
    /// to play silence, and keeps the sound card from suspending. Devices that
    /// cannot pause keep running and playing silence, as they did before.
    pub(crate) fn halt(&mut self) -> bool {
        if !self.halted {
            self.halted = self.stream.pause().is_ok();
        }
        self.halted
    }

    /// Whether the stream is stopped by [`Output::halt`].
    pub(crate) fn is_halted(&self) -> bool {
        self.halted
    }

    /// Starts a stream stopped by [`Output::halt`] again.
    ///
    /// # Errors
    ///
    /// Returns the backend's error when the device cannot restart, as when it is gone.
    pub(crate) fn resume(&mut self) -> Result<(), AudioError> {
        if !self.halted {
            return Ok(());
        }
        self.halted = false;
        self.stream
            .play()
            .map_err(|error| AudioError::Device(error.to_string()))
    }
}

/// An output that opened, and why it is not the one asked for, if it is not.
#[derive(Debug)]
pub(crate) struct Opened {
    pub(crate) output: Output,
    pub(crate) fallback: Option<String>,
}

/// Opens the configured device for `request` and starts its stream.
///
/// Falls back from exclusive to shared mode and from the chosen device to
/// the default one, reporting why in [`Opened::fallback`]. `on_error` runs
/// on the audio thread when the device fails or disappears.
///
/// # Errors
///
/// Returns [`AudioError::Device`] when no output device can be opened.
pub(crate) fn open(
    config: &OutputConfig,
    request: &FormatRequest,
    shared: &Arc<Shared>,
    on_error: impl Fn() + Send + Clone + 'static,
) -> Result<Opened, AudioError> {
    let mut reasons = Vec::new();
    if let Some(selector) = &config.device {
        match find_device(selector) {
            Some(device) => {
                let hardware = device.id().is_ok_and(|id| is_hardware(&id));
                let exclusive = config.settings.exclusive && hardware;
                if config.settings.exclusive && !hardware {
                    reasons.push(format!(
                        "{selector} is not a hardware device; using shared mode"
                    ));
                }
                if exclusive {
                    match open_device(
                        &device,
                        &config.settings,
                        request,
                        true,
                        shared,
                        on_error.clone(),
                    ) {
                        Ok(output) => return Ok(finish(output, reasons)),
                        Err(error) => reasons.push(format!("exclusive mode failed: {error}")),
                    }
                }
                let shared_request = FormatRequest {
                    dop: false,
                    ..*request
                };
                match open_device(
                    &device,
                    &config.settings,
                    &shared_request,
                    false,
                    shared,
                    on_error.clone(),
                ) {
                    Ok(output) => return Ok(finish(output, reasons)),
                    Err(error) => reasons.push(format!("{selector}: {error}")),
                }
            }
            None => reasons.push(format!("{selector} is not connected")),
        }
    }
    let device = default_host()
        .default_output_device()
        .ok_or_else(|| AudioError::Device("no output device".into()))?;
    let shared_request = FormatRequest {
        dop: false,
        ..*request
    };
    let defaults = DeviceSettings {
        exclusive: false,
        dop: false,
        ..config.settings
    };
    let output = open_device(&device, &defaults, &shared_request, false, shared, on_error)?;
    Ok(finish(output, reasons))
}

fn finish(output: Output, reasons: Vec<String>) -> Opened {
    Opened {
        output,
        fallback: (!reasons.is_empty()).then(|| reasons.join("; ")),
    }
}

fn open_device(
    device: &Device,
    settings: &DeviceSettings,
    request: &FormatRequest,
    exclusive: bool,
    shared: &Arc<Shared>,
    on_error: impl Fn() + Send + Clone + 'static,
) -> Result<Output, AudioError> {
    let capabilities = Capabilities::of(device);
    let plan = plan(&capabilities, settings, request, exclusive)
        .ok_or_else(|| AudioError::Device("the device cannot play DoP".into()))?;
    let format = DeviceFormat {
        sample_rate: plan.rate,
        channels: plan.channels,
    };
    let wanted = settings.buffer_frames.unwrap_or(PERIOD_FRAMES);
    let period = match capabilities.buffer {
        Some((min, max)) => BufferSize::Fixed(wanted.clamp(min, max)),
        None => BufferSize::Fixed(wanted),
    };
    let capacity = (format.sample_rate * RING_MS / 1000) as usize * usize::from(format.channels);
    let device_id = device.id().map(|id| id.to_string()).unwrap_or_default();
    let mut last_error = String::from("the device refused every configuration");
    // A fixed period is a request some backends refuse; the default always opens.
    for buffer_size in [period, BufferSize::Default] {
        let (producer, consumer) = rtrb::RingBuffer::new(capacity);
        let config = StreamConfig {
            channels: format.channels,
            sample_rate: format.sample_rate,
            buffer_size,
        };
        let callback = Callback::new(consumer, Arc::clone(shared), format, plan.raw);
        let stream = match plan.format {
            SampleFormat::I16 => build::<i16>(device, config, callback, on_error.clone()),
            SampleFormat::I24 => build::<cpal::I24>(device, config, callback, on_error.clone()),
            SampleFormat::I32 => build::<i32>(device, config, callback, on_error.clone()),
            SampleFormat::U16 => build::<u16>(device, config, callback, on_error.clone()),
            SampleFormat::F64 => build::<f64>(device, config, callback, on_error.clone()),
            _ => build::<f32>(device, config, callback, on_error.clone()),
        };
        let stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                last_error = error.to_string();
                continue;
            }
        };
        stream
            .play()
            .map_err(|error| AudioError::Device(error.to_string()))?;
        let bits = match plan.format {
            SampleFormat::I16 | SampleFormat::U16 => 16,
            SampleFormat::I24 => 24,
            SampleFormat::F64 => 64,
            _ => 32,
        };
        return Ok(Output {
            stream,
            halted: false,
            format,
            producer,
            plan,
            info: OutputInfo {
                sample_rate: plan.rate,
                channels: plan.channels,
                bits,
                float: plan.format.is_float(),
                exclusive,
                dop: plan.raw,
            },
            capabilities,
            exclusive,
            device: device_id,
        });
    }
    Err(AudioError::Device(last_error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(ranges: &[(u32, u32, u16, SampleFormat)]) -> Capabilities {
        Capabilities {
            ranges: ranges
                .iter()
                .map(|&(min, max, channels, format)| RateRange {
                    min,
                    max,
                    channels,
                    format,
                })
                .collect(),
            default_rate: 48_000,
            default_channels: 2,
            default_format: SampleFormat::F32,
            buffer: None,
        }
    }

    #[test]
    fn max_rate_halves_within_the_family() {
        let any = |_: u32| true;
        let settings = DeviceSettings {
            max_rate: Some(96_000),
            ..DeviceSettings::default()
        };
        assert_eq!(choose_rate(192_000, &any, 48_000, &settings, true), 96_000);
        assert_eq!(choose_rate(352_800, &any, 48_000, &settings, true), 88_200);
        assert_eq!(choose_rate(44_100, &any, 48_000, &settings, true), 44_100);
        assert_eq!(choose_rate(44_100, &any, 48_000, &settings, false), 48_000);
    }

    #[test]
    fn missing_rates_fall_back_within_the_family() {
        let settings = DeviceSettings::default();
        let only = |rates: &'static [u32]| move |rate: u32| rates.contains(&rate);
        assert_eq!(
            choose_rate(44_100, &only(&[88_200, 48_000]), 48_000, &settings, true),
            88_200
        );
        assert_eq!(
            choose_rate(176_400, &only(&[44_100, 96_000]), 48_000, &settings, true),
            44_100
        );
        assert_eq!(
            choose_rate(22_050, &only(&[48_000]), 48_000, &settings, true),
            48_000
        );
    }

    #[test]
    fn exclusive_plans_match_the_source() {
        use SampleFormat::{F32, I16, I32};
        let device = caps(&[
            (44_100, 192_000, 2, I16),
            (44_100, 192_000, 2, I32),
            (44_100, 192_000, 2, F32),
        ]);
        let settings = DeviceSettings {
            exclusive: true,
            ..DeviceSettings::default()
        };
        let request = FormatRequest {
            rate: 96_000,
            channels: 2,
            bits: Some(16),
            dop: false,
        };
        let planned = plan(&device, &settings, &request, true).unwrap();
        assert_eq!(
            (planned.rate, planned.format, planned.raw),
            (96_000, I16, false)
        );
        let request = FormatRequest {
            bits: Some(24),
            ..request
        };
        assert_eq!(
            plan(&device, &settings, &request, true).unwrap().format,
            I32
        );
        let shared = plan(&device, &settings, &request, false).unwrap();
        assert_eq!((shared.rate, shared.format), (48_000, F32));
    }

    #[test]
    fn dop_needs_an_integer_format_at_the_dop_rate() {
        use SampleFormat::{F32, I24};
        let settings = DeviceSettings {
            exclusive: true,
            dop: true,
            ..DeviceSettings::default()
        };
        let request = FormatRequest {
            rate: 176_400,
            channels: 2,
            bits: Some(1),
            dop: true,
        };
        let float_only = caps(&[(44_100, 192_000, 2, F32)]);
        assert!(plan(&float_only, &settings, &request, true).is_none());
        let capable = caps(&[(44_100, 192_000, 2, F32), (44_100, 192_000, 2, I24)]);
        let planned = plan(&capable, &settings, &request, true).unwrap();
        assert_eq!((planned.format, planned.raw), (I24, true));
        assert!(plan(&capable, &settings, &request, false).is_none());
    }
}
