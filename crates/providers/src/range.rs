//! A seekable reader over an HTTP resource using `Range` requests.
//!
//! [`RangeReader`] lets lofty read tags and symphonia decode remote files without downloading
//! them first. It issues one ranged `GET` and keeps reading from the same response while the
//! consumer reads sequentially; a seek far away (or backwards) drops the connection and opens a
//! new range at the target offset. Short forward seeks are served by skipping bytes on the open
//! connection, which is cheaper than a new request.
//!
//! Servers that ignore `Range` (HTTP 200 instead of 206) still work: the reader then reports
//! itself as not seekable and emulates seeks by re-reading from the start and skipping.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use crate::credentials::HttpConfig;
use crate::error::{ProviderError, Result};
use crate::http::Http;
use crate::model::StreamSource;
use crate::provider::RemoteReader;

/// Forward seeks up to this distance skip bytes instead of opening a new range. Tag readers
/// hop over small frames constantly; 256 KiB is a few round trips' worth of data on a LAN.
const SKIP_THRESHOLD: u64 = 256 * 1024;

/// Seekable reader over an HTTP URL.
pub struct RangeReader {
    http: Http,
    source: StreamSource,
    position: u64,
    len: Option<u64>,
    seekable: bool,
    body: Option<ureq::BodyReader<'static>>,
}

impl fmt::Debug for RangeReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RangeReader")
            .field("source", &self.source)
            .field("position", &self.position)
            .field("len", &self.len)
            .field("seekable", &self.seekable)
            .finish_non_exhaustive()
    }
}

impl RangeReader {
    /// Opens `source` and probes its length and range support.
    ///
    /// # Errors
    ///
    /// Returns network errors, or [`ProviderError::Auth`] / [`ProviderError::NotFound`]
    /// depending on the HTTP status.
    pub fn open(source: StreamSource, config: &HttpConfig) -> Result<Self> {
        Self::with_http(Http::new(config), source)
    }

    pub(crate) fn with_http(http: Http, source: StreamSource) -> Result<Self> {
        let mut reader = Self {
            http,
            source,
            position: 0,
            len: None,
            seekable: false,
            body: None,
        };
        reader.connect(0)?;
        Ok(reader)
    }

    /// Total length in bytes, when the server reported it.
    #[must_use]
    pub fn len(&self) -> Option<u64> {
        self.len
    }

    /// Returns `true` when the resource is known to be empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len == Some(0)
    }

    fn connect(&mut self, from: u64) -> Result<()> {
        self.body = None;
        if self.len.is_some_and(|len| from >= len) {
            return Ok(());
        }
        let response = self
            .http
            .get(&self.source.url)
            .headers(&self.source.headers)
            .header("Range", format!("bytes={from}-"))
            .send_unchecked()?;
        match response.status() {
            206 => {
                let range = response
                    .header("content-range")
                    .and_then(parse_content_range);
                if let Some((start, total)) = range {
                    if start != from {
                        return Err(ProviderError::protocol(format!(
                            "server returned range starting at {start}, asked for {from}"
                        )));
                    }
                    if total.is_some() {
                        self.len = total;
                    }
                }
                self.seekable = true;
                self.body = Some(response.into_reader());
            }
            416 => {
                // Requested range starts past the end; reading yields EOF.
                if self.len.is_none() {
                    self.len = Some(from);
                }
            }
            _ => {
                let response = response.error_for_status()?;
                self.seekable = false;
                if self.len.is_none() {
                    self.len = response.content_length();
                }
                let mut body = response.into_reader();
                if from > 0 {
                    let skipped = io::copy(&mut (&mut body).take(from), &mut io::sink())?;
                    if skipped < from {
                        return Ok(());
                    }
                }
                self.body = Some(body);
            }
        }
        Ok(())
    }
}

/// Parses `bytes START-END/TOTAL` into the start offset and the total (`*` means unknown).
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = total.trim().parse().ok();
    Some((start, total))
}

impl Read for RangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.len.is_some_and(|len| self.position >= len) {
            return Ok(0);
        }
        if self.body.is_none() {
            self.connect(self.position).map_err(io::Error::other)?;
        }
        let Some(body) = self.body.as_mut() else {
            return Ok(0);
        };
        let read = body.read(buf)?;
        self.position += read as u64;
        Ok(read)
    }
}

impl Seek for RangeReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => {
                let len = self.len.ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "remote length is unknown")
                })?;
                len.checked_add_signed(delta)
            }
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before start"))?;
        if target == self.position {
            return Ok(target);
        }
        let forward = target.checked_sub(self.position);
        match (self.body.as_mut(), forward) {
            (Some(body), Some(distance)) if distance <= SKIP_THRESHOLD || !self.seekable => {
                let skipped = io::copy(&mut body.take(distance), &mut io::sink())?;
                self.position += skipped;
                if skipped < distance {
                    self.body = None;
                    self.position = target;
                }
            }
            _ => {
                self.body = None;
                self.position = target;
            }
        }
        Ok(target)
    }
}

impl RemoteReader for RangeReader {
    fn byte_len(&self) -> Option<u64> {
        self.len
    }

    fn is_seekable(&self) -> bool {
        self.seekable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_range() {
        assert_eq!(
            parse_content_range("bytes 0-99/1234"),
            Some((0, Some(1234)))
        );
        assert_eq!(parse_content_range("bytes 100-199/*"), Some((100, None)));
        assert_eq!(parse_content_range("items 1-2/3"), None);
    }
}
