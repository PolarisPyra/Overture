//! DSD files and DSD over PCM (DoP) packing.
//!
//! DSF and DSDIFF files are read directly. For bit-perfect output the 1-bit
//! stream is packed into 24-bit PCM frames as defined by the DoP standard
//! 1.1: each frame carries 16 DSD bits per channel below an 8-bit marker
//! that alternates between `0x05` and `0xFA`, so a DoP-aware DAC recognizes
//! and unpacks it. The PCM rate is the DSD rate divided by 16.
//!
//! Frames are handed on as `f32` holding `word / 2^23`, which represents
//! every 24-bit word exactly and converts back to the same integer.

// Rust guideline compliant 2026-10-09

use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
    time::Duration,
};

/// DoP marker of even frames.
pub(crate) const MARKER_A: u8 = 0x05;
/// DoP marker of odd frames.
pub(crate) const MARKER_B: u8 = 0xFA;
/// DSD idle pattern: equal ones and zeros, heard as silence.
pub(crate) const DSD_SILENCE: u8 = 0x69;
/// Scale between 24-bit words and `f32` samples.
const WORD_SCALE: f32 = 8_388_608.0;
/// DSD bits carried per channel in one DoP frame.
pub(crate) const BITS_PER_FRAME: u32 = 16;
/// Bytes per channel read at a time.
const READ_BYTES: usize = 4_096;
/// Upper bound on channel count accepted from untrusted DSD headers.
const MAX_CHANNELS: usize = 64;
/// Upper bound on a DSF block size per channel (16 MiB).
const MAX_DSF_BLOCK: usize = 16 * 1024 * 1024;

/// Converts a 24-bit DoP word into the `f32` the ring carries.
pub(crate) fn word_to_sample(marker: u8, first: u8, second: u8) -> f32 {
    let word = (u32::from(marker) << 16) | (u32::from(first) << 8) | u32::from(second);
    // Sign-extend the 24-bit word.
    let signed = ((word << 8) as i32) >> 8;
    signed as f32 / WORD_SCALE
}

/// Converts a ring sample back into the 24-bit word it carries.
pub(crate) fn sample_to_word(sample: f32) -> u32 {
    ((sample * WORD_SCALE) as i32 as u32) & 0x00FF_FFFF
}

/// Rate the DSD monitor aims for, in hertz: enough for every band a visualizer draws.
const MONITOR_RATE: u32 = 44_100;

/// The level of one DoP frame, averaged over its channels, from -1 to 1.
///
/// Each 1 bit of the DSD stream pushes the signal up and each 0 pulls it
/// down, so the share of ones in the 16 bits a frame carries is the level
/// the analog filter of a DAC would see over that stretch.
pub(crate) fn dop_level(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    let ones: u32 = frame
        .iter()
        .map(|&sample| (sample_to_word(sample) & 0xFFFF).count_ones())
        .sum();
    let bits = BITS_PER_FRAME * frame.len() as u32;
    (2.0 * ones as f32 - bits as f32) / bits as f32
}

/// Turns DoP frame levels into PCM at about [`MONITOR_RATE`], for visualizers.
///
/// Averaging whole frames is a box filter over the 1-bit stream; it keeps the
/// audible band and removes most of the noise DSD shapes above it. It does
/// not allocate, so the device callback can run it.
#[derive(Debug, Clone)]
pub(crate) struct DopMonitor {
    /// DoP frames averaged into one PCM sample.
    factor: u32,
    sum: f32,
    count: u32,
}

impl DopMonitor {
    /// Creates a monitor for DoP frames arriving at `dop_rate` hertz.
    pub(crate) fn new(dop_rate: u32) -> Self {
        Self {
            factor: (dop_rate / MONITOR_RATE).max(1),
            sum: 0.0,
            count: 0,
        }
    }

    /// The rate of the PCM samples produced from frames at `dop_rate` hertz.
    pub(crate) fn rate(&self, dop_rate: u32) -> u32 {
        dop_rate / self.factor
    }

    /// Adds the level of one frame; returns a PCM sample once enough frames gathered.
    pub(crate) fn push(&mut self, level: f32) -> Option<f32> {
        self.sum += level;
        self.count += 1;
        (self.count == self.factor).then(|| {
            let sample = self.sum / self.factor as f32;
            self.sum = 0.0;
            self.count = 0;
            sample
        })
    }
}

/// Packs DSD bytes into DoP frames with alternating markers.
#[derive(Debug, Clone, Default)]
pub(crate) struct DopPacker {
    odd: bool,
}

impl DopPacker {
    /// Packs `channels` planes of MSB-first DSD bytes, appending interleaved frames to `out`.
    ///
    /// Each plane must hold the same, even number of bytes.
    pub(crate) fn pack(&mut self, planes: &[&[u8]], out: &mut Vec<f32>) {
        let length = planes.iter().map(|plane| plane.len()).min().unwrap_or(0) / 2;
        out.reserve(length * planes.len());
        for index in 0..length {
            let marker = self.next_marker();
            for plane in planes {
                out.push(word_to_sample(
                    marker,
                    plane[index * 2],
                    plane[index * 2 + 1],
                ));
            }
        }
    }

    fn next_marker(&mut self) -> u8 {
        let marker = if self.odd { MARKER_B } else { MARKER_A };
        self.odd = !self.odd;
        marker
    }
}

/// The two DSD container layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// DSF: blocks of `block` bytes per channel, possibly LSB-first.
    Dsf { block: usize, lsb_first: bool },
    /// DSDIFF: bytes interleaved by channel, MSB-first.
    Dff,
}

/// An open DSF or DSDIFF file producing DoP frames.
#[derive(Debug)]
pub(crate) struct DsdReader {
    file: BufReader<File>,
    layout: Layout,
    channels: usize,
    dsd_rate: u32,
    data_start: u64,
    /// Audio bytes per channel.
    bytes_per_channel: u64,
    /// Bytes per channel already returned.
    position: u64,
    packer: DopPacker,
    planes: Vec<Vec<u8>>,
    raw: Vec<u8>,
    /// Frames already packed but not yet returned, after a seek.
    leftover: Vec<f32>,
}

impl DsdReader {
    /// Opens a `.dsf` or `.dff` file.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read, is not DSD, or holds
    /// DST-compressed audio, which only the ffmpeg path can decode.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let mut file = BufReader::new(File::open(path)?);
        let mut magic = [0; 4];
        file.read_exact(&mut magic)?;
        file.seek(SeekFrom::Start(0))?;
        let header = match &magic {
            b"DSD " => read_dsf_header(&mut file)?,
            b"FRM8" => read_dff_header(&mut file)?,
            _ => return Err(invalid("not a DSF or DSDIFF file")),
        };
        if header.channels == 0
            || header.channels > MAX_CHANNELS
            || header.dsd_rate < BITS_PER_FRAME
        {
            return Err(invalid("DSD file has unsupported channels or rate"));
        }
        file.seek(SeekFrom::Start(header.data_start))?;
        Ok(Self {
            file,
            layout: header.layout,
            channels: header.channels,
            dsd_rate: header.dsd_rate,
            data_start: header.data_start,
            bytes_per_channel: header.bytes_per_channel,
            position: 0,
            packer: DopPacker::default(),
            planes: vec![Vec::new(); header.channels],
            raw: Vec::new(),
            leftover: Vec::new(),
        })
    }

    /// Channels in the file.
    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// DSD bit rate per channel, such as 2 822 400 for DSD64.
    pub(crate) fn dsd_rate(&self) -> u32 {
        self.dsd_rate
    }

    /// PCM frame rate of the DoP stream.
    pub(crate) fn dop_rate(&self) -> u32 {
        self.dsd_rate / BITS_PER_FRAME
    }

    /// Length of the audio.
    pub(crate) fn duration(&self) -> Duration {
        Duration::try_from_secs_f64(
            self.bytes_per_channel as f64 * 8.0 / f64::from(self.dsd_rate),
        )
        .unwrap_or(Duration::ZERO)
    }

    /// Moves to `position`, to the nearest DoP frame.
    ///
    /// # Errors
    ///
    /// Returns the I/O error of the underlying seek.
    pub(crate) fn seek(&mut self, position: Duration) -> io::Result<()> {
        let bytes = (position.as_secs_f64() * f64::from(self.dsd_rate) / 8.0) as u64;
        let bytes = (bytes / 2 * 2).min(self.bytes_per_channel);
        let offset = match self.layout {
            Layout::Dsf { block, .. } => {
                let block = block as u64;
                let start = bytes / block * block;
                let pos = start
                    .checked_mul(self.channels as u64)
                    .and_then(|off| self.data_start.checked_add(off))
                    .ok_or_else(|| invalid("DSF seek offset overflow"))?;
                self.file.seek(SeekFrom::Start(pos))?;
                self.position = start;
                bytes - start
            }
            Layout::Dff => {
                let pos = bytes
                    .checked_mul(self.channels as u64)
                    .and_then(|off| self.data_start.checked_add(off))
                    .ok_or_else(|| invalid("DSDIFF seek offset overflow"))?;
                self.file.seek(SeekFrom::Start(pos))?;
                self.position = bytes;
                0
            }
        };
        if offset > 0 {
            // Inside a DSF block: read it and drop what comes before the target.
            let mut skipped = Vec::new();
            self.next(&mut skipped)?;
            let frames = (offset / 2) as usize;
            skipped.drain(..(frames * self.channels).min(skipped.len()));
            self.leftover = skipped;
        }
        Ok(())
    }

    /// Appends the next DoP frames to `out`; returns `false` at the end.
    ///
    /// # Errors
    ///
    /// Returns the I/O error of the underlying read.
    pub(crate) fn next(&mut self, out: &mut Vec<f32>) -> io::Result<bool> {
        if !self.leftover.is_empty() {
            out.append(&mut self.leftover);
            return Ok(true);
        }
        let left = self.bytes_per_channel.saturating_sub(self.position);
        if left < 2 {
            return Ok(false);
        }
        let channels = self.channels;
        match self.layout {
            Layout::Dsf { block, lsb_first } => {
                let total = block
                    .checked_mul(channels)
                    .ok_or_else(|| invalid("DSF block size overflow"))?;
                self.raw.resize(total, 0);
                if !read_full(&mut self.file, &mut self.raw)? {
                    return Ok(false);
                }
                let useful = (left as usize).min(block) / 2 * 2;
                for (channel, plane) in self.planes.iter_mut().enumerate() {
                    plane.clear();
                    let bytes = &self.raw[channel * block..channel * block + useful];
                    if lsb_first {
                        plane.extend(bytes.iter().map(|byte| byte.reverse_bits()));
                    } else {
                        plane.extend_from_slice(bytes);
                    }
                }
                self.position = self.position.saturating_add(block as u64);
            }
            Layout::Dff => {
                let useful = (left as usize).min(READ_BYTES) / 2 * 2;
                let total = useful
                    .checked_mul(channels)
                    .ok_or_else(|| invalid("DSDIFF read size overflow"))?;
                self.raw.resize(total, 0);
                if !read_full(&mut self.file, &mut self.raw)? {
                    return Ok(false);
                }
                for (channel, plane) in self.planes.iter_mut().enumerate() {
                    plane.clear();
                    plane.extend(self.raw.iter().skip(channel).step_by(channels));
                }
                self.position += useful as u64;
            }
        }
        let planes: Vec<&[u8]> = self.planes.iter().map(Vec::as_slice).collect();
        self.packer.pack(&planes, out);
        Ok(true)
    }
}

/// Reads exactly `buffer.len()` bytes; `false` when the file ends first.
fn read_full(file: &mut impl Read, buffer: &mut [u8]) -> io::Result<bool> {
    match file.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

/// What the container header says about the audio.
#[derive(Debug)]
struct Header {
    layout: Layout,
    channels: usize,
    dsd_rate: u32,
    data_start: u64,
    bytes_per_channel: u64,
}

fn read_u32_le(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64_le(reader: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_u64_be(reader: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_be_bytes(bytes))
}

fn read_id(reader: &mut impl Read) -> io::Result<[u8; 4]> {
    let mut id = [0; 4];
    reader.read_exact(&mut id)?;
    Ok(id)
}

/// Reads a DSF header, leaving the reader anywhere.
fn read_dsf_header(file: &mut (impl Read + Seek)) -> io::Result<Header> {
    let _ = read_id(file)?;
    let header_size = read_u64_le(file)?;
    file.seek(SeekFrom::Start(header_size))?;
    if &read_id(file)? != b"fmt " {
        return Err(invalid("DSF without a fmt chunk"));
    }
    let fmt_size = read_u64_le(file)?;
    let _version = read_u32_le(file)?;
    let _format_id = read_u32_le(file)?;
    let _channel_type = read_u32_le(file)?;
    let channels = read_u32_le(file)? as usize;
    let dsd_rate = read_u32_le(file)?;
    let bits = read_u32_le(file)?;
    let samples = read_u64_le(file)?;
    let block = read_u32_le(file)? as usize;
    if block == 0
        || block > MAX_DSF_BLOCK
        || channels == 0
        || channels > MAX_CHANNELS
        || block.checked_mul(channels).is_none()
    {
        return Err(invalid("DSF with invalid block or channel count"));
    }
    let data_chunk = header_size
        .checked_add(fmt_size)
        .ok_or_else(|| invalid("DSF chunk offset overflow"))?;
    let data_start = data_chunk
        .checked_add(12)
        .ok_or_else(|| invalid("DSF data offset overflow"))?;
    file.seek(SeekFrom::Start(data_chunk))?;
    if &read_id(file)? != b"data" {
        return Err(invalid("DSF without a data chunk"));
    }
    let _data_size = read_u64_le(file)?;
    Ok(Header {
        layout: Layout::Dsf {
            block,
            lsb_first: bits == 1,
        },
        channels,
        dsd_rate,
        data_start,
        bytes_per_channel: samples / 8,
    })
}

/// Reads a DSDIFF header, leaving the reader anywhere.
fn read_dff_header(file: &mut (impl Read + Seek)) -> io::Result<Header> {
    let _ = read_id(file)?;
    let form_size = read_u64_be(file)?;
    if &read_id(file)? != b"DSD " {
        return Err(invalid("DSDIFF of an unknown form"));
    }
    let end = 12u64
        .checked_add(form_size)
        .ok_or_else(|| invalid("DSDIFF form size overflow"))?;
    let mut channels = 0;
    let mut dsd_rate = 0;
    let mut position = 16u64;
    while let Some(header_end) = position.checked_add(12)
        && header_end <= end
    {
        file.seek(SeekFrom::Start(position))?;
        let id = read_id(file)?;
        let size = read_u64_be(file)?;
        let body = header_end;
        let chunk_end = body
            .checked_add(size)
            .ok_or_else(|| invalid("DSDIFF chunk size overflow"))?;
        match &id {
            b"PROP" => {
                if size < 4 {
                    return Err(invalid("DSDIFF PROP chunk too small"));
                }
                let _sound = read_id(file)?;
                let mut inner = body
                    .checked_add(4)
                    .ok_or_else(|| invalid("DSDIFF PROP offset overflow"))?;
                while let Some(inner_body) = inner.checked_add(12)
                    && inner_body <= chunk_end
                {
                    file.seek(SeekFrom::Start(inner))?;
                    let id = read_id(file)?;
                    let inner_size = read_u64_be(file)?;
                    match &id {
                        b"FS  " => {
                            let mut bytes = [0; 4];
                            file.read_exact(&mut bytes)?;
                            dsd_rate = u32::from_be_bytes(bytes);
                        }
                        b"CHNL" => {
                            let mut bytes = [0; 2];
                            file.read_exact(&mut bytes)?;
                            channels = usize::from(u16::from_be_bytes(bytes));
                        }
                        b"CMPR" if &read_id(file)? != b"DSD " => {
                            return Err(invalid("compressed (DST) DSDIFF"));
                        }
                        _ => {}
                    }
                    let next_inner = inner_body
                        .checked_add(inner_size)
                        .and_then(|pos| pos.checked_add(inner_size % 2))
                        .ok_or_else(|| invalid("DSDIFF PROP subchunk overflow"))?;
                    if next_inner <= inner {
                        return Err(invalid("DSDIFF PROP subchunk did not advance"));
                    }
                    inner = next_inner;
                }
            }
            b"DSD " => {
                return Ok(Header {
                    layout: Layout::Dff,
                    channels,
                    dsd_rate,
                    data_start: body,
                    bytes_per_channel: if channels == 0 {
                        0
                    } else {
                        size / channels as u64
                    },
                });
            }
            b"DST " => return Err(invalid("compressed (DST) DSDIFF")),
            _ => {}
        }
        let next_pos = chunk_end
            .checked_add(size % 2)
            .ok_or_else(|| invalid("DSDIFF chunk offset overflow"))?;
        if next_pos <= position {
            return Err(invalid("DSDIFF chunk did not advance"));
        }
        position = next_pos;
    }
    Err(invalid("DSDIFF without audio"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn markers_alternate_and_carry_the_bits() {
        let mut packer = DopPacker::default();
        let left = [0x12, 0x34, 0x56, 0x78];
        let right = [0x9A, 0xBC, 0xDE, 0xF0];
        let mut out = Vec::new();
        packer.pack(&[&left, &right], &mut out);
        let words: Vec<u32> = out.iter().map(|&sample| sample_to_word(sample)).collect();
        assert_eq!(words, [0x05_1234, 0x05_9ABC, 0xFA_5678, 0xFA_DEF0]);
        // The phase continues across calls.
        out.clear();
        packer.pack(
            &[&[DSD_SILENCE, DSD_SILENCE, DSD_SILENCE, DSD_SILENCE]],
            &mut out,
        );
        let words: Vec<u32> = out.iter().map(|&sample| sample_to_word(sample)).collect();
        assert_eq!(words, [0x05_6969, 0xFA_6969]);
    }

    #[test]
    fn monitor_hears_the_dsd_signal() {
        // Silence, all ones and all zeros read as the middle and the two rails.
        let silence = word_to_sample(MARKER_A, DSD_SILENCE, DSD_SILENCE);
        assert_eq!(dop_level(&[silence, silence]), 0.0);
        assert_eq!(dop_level(&[word_to_sample(MARKER_B, 0xFF, 0xFF)]), 1.0);
        assert_eq!(dop_level(&[word_to_sample(MARKER_A, 0x00, 0x00)]), -1.0);
        // The marker byte is not audio.
        assert_eq!(dop_level(&[word_to_sample(MARKER_B, 0x0F, 0x0F)]), 0.0);

        // DSD64 over DoP arrives at 176.4 kHz and is averaged down to 44.1 kHz.
        let mut monitor = DopMonitor::new(176_400);
        assert_eq!(monitor.rate(176_400), 44_100);
        let out: Vec<f32> = [1.0, 0.5, 0.0, -0.5, -1.0, -1.0, -1.0, -1.0]
            .into_iter()
            .filter_map(|level| monitor.push(level))
            .collect();
        assert_eq!(out, [0.25, -1.0]);
        // A rate below the target passes every frame through.
        let mut slow = DopMonitor::new(22_050);
        assert_eq!(slow.rate(22_050), 22_050);
        assert_eq!(slow.push(0.5), Some(0.5));
    }

    #[test]
    fn samples_round_trip_every_word() {
        for word in [0x00_0000, 0x7F_FFFF, 0x80_0000, 0xFA_FFFF, 0x05_0001] {
            let sample = word_to_sample((word >> 16) as u8, (word >> 8) as u8, word as u8);
            assert_eq!(sample_to_word(sample), word);
            assert!((-1.0..1.0).contains(&sample));
        }
        // What cpal does for 24-bit output: scale and truncate.
        let sample = word_to_sample(MARKER_B, 0x12, 0x34);
        assert_eq!((sample * WORD_SCALE) as i32 & 0xFF_FFFF, 0xFA_1234);
    }

    fn write_dsf(path: &Path, lsb_first: bool, planes: [&[u8]; 2]) {
        let block = 8_u32;
        let bytes = planes[0].len() as u64;
        let mut data = Vec::new();
        for start in (0..planes[0].len()).step_by(block as usize) {
            for plane in planes {
                let mut chunk = plane[start..(start + block as usize).min(plane.len())].to_vec();
                if lsb_first {
                    chunk
                        .iter_mut()
                        .for_each(|byte| *byte = byte.reverse_bits());
                }
                chunk.resize(block as usize, 0);
                data.extend(chunk);
            }
        }
        let mut file = File::create(path).unwrap();
        file.write_all(b"DSD ").unwrap();
        file.write_all(&28_u64.to_le_bytes()).unwrap();
        file.write_all(&0_u64.to_le_bytes()).unwrap();
        file.write_all(&0_u64.to_le_bytes()).unwrap();
        file.write_all(b"fmt ").unwrap();
        file.write_all(&52_u64.to_le_bytes()).unwrap();
        for value in [1_u32, 0, 2, 2, 2_822_400, if lsb_first { 1 } else { 8 }] {
            file.write_all(&value.to_le_bytes()).unwrap();
        }
        file.write_all(&(bytes * 8).to_le_bytes()).unwrap();
        file.write_all(&block.to_le_bytes()).unwrap();
        file.write_all(&0_u32.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&(12 + data.len() as u64).to_le_bytes())
            .unwrap();
        file.write_all(&data).unwrap();
    }

    fn temp_path(name: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("overture-dop-{unique}-{name}"))
    }

    fn read_all(reader: &mut DsdReader) -> Vec<u32> {
        let mut out = Vec::new();
        while reader.next(&mut out).unwrap() {}
        out.iter().map(|&sample| sample_to_word(sample)).collect()
    }

    #[test]
    fn dsf_blocks_are_deinterleaved_and_bit_reversed() {
        let left: Vec<u8> = (0..12).collect();
        let right: Vec<u8> = (100..112).collect();
        let path = temp_path("a.dsf");
        write_dsf(&path, true, [&left, &right]);
        let mut reader = DsdReader::open(&path).unwrap();
        assert_eq!((reader.channels(), reader.dop_rate()), (2, 176_400));
        let words = read_all(&mut reader);
        assert_eq!(words.len(), 12);
        assert_eq!(&words[..4], [0x05_0001, 0x05_6465, 0xFA_0203, 0xFA_6667]);
        assert_eq!(words[10..], [0xFA_0A0B, 0xFA_6E6F]);
        // Seeking lands inside the second block at the right frame.
        let frame_time = Duration::from_secs_f64(16.0 / 2_822_400.0);
        reader.seek(frame_time * 5).unwrap();
        let words = read_all(&mut reader);
        assert_eq!(words[0] & 0xFFFF, 0x0A0B);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn dff_bytes_are_split_by_channel() {
        let path = temp_path("a.dff");
        let audio: Vec<u8> = vec![0xA0, 0xB0, 0xA1, 0xB1, 0xA2, 0xB2, 0xA3, 0xB3];
        let mut prop = Vec::new();
        prop.extend(b"SND ");
        prop.extend(b"FS  ");
        prop.extend(4_u64.to_be_bytes());
        prop.extend(5_644_800_u32.to_be_bytes());
        prop.extend(b"CHNL");
        prop.extend(10_u64.to_be_bytes());
        prop.extend(2_u16.to_be_bytes());
        prop.extend(b"SLFTSRGT");
        prop.extend(b"CMPR");
        prop.extend(4_u64.to_be_bytes());
        prop.extend(b"DSD ");
        let mut body = Vec::new();
        body.extend(b"DSD ");
        body.extend(b"PROP");
        body.extend((prop.len() as u64).to_be_bytes());
        body.extend(&prop);
        body.extend(b"DSD ");
        body.extend((audio.len() as u64).to_be_bytes());
        body.extend(&audio);
        let mut file = File::create(&path).unwrap();
        file.write_all(b"FRM8").unwrap();
        file.write_all(&(body.len() as u64).to_be_bytes()).unwrap();
        file.write_all(&body).unwrap();
        drop(file);
        let mut reader = DsdReader::open(&path).unwrap();
        assert_eq!((reader.dsd_rate(), reader.dop_rate()), (5_644_800, 352_800));
        assert_eq!(
            read_all(&mut reader),
            [0x05_A0A1, 0x05_B0B1, 0xFA_A2A3, 0xFA_B2B3]
        );
        std::fs::remove_file(path).unwrap();
    }
}
