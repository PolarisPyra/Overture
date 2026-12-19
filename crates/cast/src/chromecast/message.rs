//! CASTV2 `CastMessage` protobuf encoding and length-prefixed framing.
//!
//! The message schema (`cast_channel.proto`) is tiny, so it is encoded by hand:
//!
//! | field | name             | type                          |
//! |-------|------------------|-------------------------------|
//! | 1     | protocol_version | enum (always `CASTV2_1_0` = 0) |
//! | 2     | source_id        | string                        |
//! | 3     | destination_id   | string                        |
//! | 4     | namespace        | string                        |
//! | 5     | payload_type     | enum (`STRING` = 0, `BINARY` = 1) |
//! | 6     | payload_utf8     | string                        |
//! | 7     | payload_binary   | bytes                         |
//!
//! On the wire each message is prefixed by its length as a 32-bit big-endian integer.

// Rust guideline compliant 2026-10-09

use crate::error::{Error, Result};

/// Largest message the Cast protocol allows (64 KiB); longer frames are rejected.
pub const MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// The payload of a Cast message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// A UTF-8 (JSON) payload.
    Text(String),
    /// A binary payload (used by device authentication).
    Binary(Vec<u8>),
}

/// One CASTV2 message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastMessage {
    /// Sender id, e.g. `sender-0`.
    pub source: String,
    /// Receiver id, e.g. `receiver-0` or an application transport id.
    pub destination: String,
    /// Namespace URN, e.g. `urn:x-cast:com.google.cast.media`.
    pub namespace: String,
    /// Message body.
    pub payload: Payload,
}

impl CastMessage {
    /// Creates a message with a text payload.
    #[must_use]
    pub fn text(
        source: &str,
        destination: &str,
        namespace: &str,
        payload: impl Into<String>,
    ) -> Self {
        Self {
            source: source.to_owned(),
            destination: destination.to_owned(),
            namespace: namespace.to_owned(),
            payload: Payload::Text(payload.into()),
        }
    }

    /// The text payload, if this is a text message.
    #[must_use]
    pub fn text_payload(&self) -> Option<&str> {
        match &self.payload {
            Payload::Text(t) => Some(t),
            Payload::Binary(_) => None,
        }
    }

    /// Encodes the message as protobuf (without the length prefix).
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.namespace.len());
        // proto2 `required` fields are always written, even when zero.
        put_varint_field(&mut out, 1, 0);
        put_bytes_field(&mut out, 2, self.source.as_bytes());
        put_bytes_field(&mut out, 3, self.destination.as_bytes());
        put_bytes_field(&mut out, 4, self.namespace.as_bytes());
        match &self.payload {
            Payload::Text(text) => {
                put_varint_field(&mut out, 5, 0);
                put_bytes_field(&mut out, 6, text.as_bytes());
            }
            Payload::Binary(data) => {
                put_varint_field(&mut out, 5, 1);
                put_bytes_field(&mut out, 7, data);
            }
        }
        out
    }

    /// Decodes a protobuf-encoded message, skipping unknown fields.
    ///
    /// # Errors
    ///
    /// Returns a protocol error on truncated input, bad wire types or invalid UTF-8.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut source = None;
        let mut destination = None;
        let mut namespace = None;
        let mut payload_type = 0;
        let mut text = None;
        let mut binary = None;
        let mut pos = 0;
        while pos < bytes.len() {
            let key = get_varint(bytes, &mut pos)?;
            let field = key >> 3;
            match key & 7 {
                0 => {
                    let value = get_varint(bytes, &mut pos)?;
                    if field == 5 {
                        payload_type = value;
                    }
                }
                2 => {
                    let len = usize::try_from(get_varint(bytes, &mut pos)?)
                        .map_err(|_| Error::protocol("length overflow"))?;
                    let end = pos.checked_add(len).filter(|e| *e <= bytes.len());
                    let end = end.ok_or_else(|| Error::protocol("truncated field"))?;
                    let data = &bytes[pos..end];
                    pos = end;
                    let as_text = || {
                        String::from_utf8(data.to_vec())
                            .map_err(|_| Error::protocol("field is not UTF-8"))
                    };
                    match field {
                        2 => source = Some(as_text()?),
                        3 => destination = Some(as_text()?),
                        4 => namespace = Some(as_text()?),
                        6 => text = Some(as_text()?),
                        7 => binary = Some(data.to_vec()),
                        _ => {}
                    }
                }
                1 => pos = skip(bytes, pos, 8)?,
                5 => pos = skip(bytes, pos, 4)?,
                other => return Err(Error::protocol(format!("unsupported wire type {other}"))),
            }
        }
        let payload = if payload_type == 1 {
            Payload::Binary(binary.unwrap_or_default())
        } else {
            Payload::Text(text.unwrap_or_default())
        };
        Ok(Self {
            source: source.ok_or_else(|| Error::protocol("missing source_id"))?,
            destination: destination.ok_or_else(|| Error::protocol("missing destination_id"))?,
            namespace: namespace.ok_or_else(|| Error::protocol("missing namespace"))?,
            payload,
        })
    }

    /// Encodes the message with its 4-byte big-endian length prefix.
    #[must_use]
    pub fn to_frame(&self) -> Vec<u8> {
        let body = self.encode();
        let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
        let mut frame = Vec::with_capacity(4 + body.len());
        frame.extend_from_slice(&len.to_be_bytes());
        frame.extend_from_slice(&body);
        frame
    }
}

/// Removes and decodes the first complete frame from `buffer`, if one is available.
///
/// # Errors
///
/// Returns a protocol error when the frame exceeds [`MAX_MESSAGE_SIZE`] or is malformed.
pub fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<CastMessage>> {
    let Some(header) = buffer.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = u32::from_be_bytes(*header) as usize;
    if len > MAX_MESSAGE_SIZE {
        return Err(Error::protocol(format!(
            "frame of {len} bytes exceeds the limit"
        )));
    }
    if buffer.len() < 4 + len {
        return Ok(None);
    }
    let message = CastMessage::decode(&buffer[4..4 + len]);
    buffer.drain(..4 + len);
    message.map(Some)
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        // Truncation is intended: the low seven bits plus the continuation bit.
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn put_varint_field(out: &mut Vec<u8>, field: u64, value: u64) {
    put_varint(out, field << 3);
    put_varint(out, value);
}

fn put_bytes_field(out: &mut Vec<u8>, field: u64, data: &[u8]) {
    put_varint(out, (field << 3) | 2);
    put_varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn get_varint(bytes: &[u8], pos: &mut usize) -> Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes
            .get(*pos)
            .ok_or_else(|| Error::protocol("truncated varint"))?;
        *pos += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(Error::protocol("varint too long"))
}

fn skip(bytes: &[u8], pos: usize, n: usize) -> Result<usize> {
    let end = pos + n;
    if end > bytes.len() {
        return Err(Error::protocol("truncated fixed-width field"));
    }
    Ok(end)
}
