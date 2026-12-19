//! Blocking HTTP client shared by the UPnP, Sonos and Kodi backends.

// Rust guideline compliant 2026-10-09

use std::io::Read;
use std::time::Duration;

use crate::error::{Error, Result};

/// Upper bound for response bodies; UPnP descriptions and SOAP replies are a few KiB,
/// Sonos zone-group states of large households reach a few hundred KiB.
const MAX_BODY: u64 = 8 * 1024 * 1024;

/// A cheap-to-clone blocking HTTP client with a global per-request timeout.
#[derive(Debug, Clone)]
pub(crate) struct Http {
    agent: ureq::Agent,
}

impl Http {
    pub fn new(timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self { agent }
    }

    /// GETs `url` and returns the body as text; non-2xx statuses are errors.
    pub fn get_text(&self, url: &str) -> Result<String> {
        let response = self.agent.get(url).call()?;
        let status = response.status().as_u16();
        let body = read_body(response)?;
        if !(200..300).contains(&status) {
            return Err(Error::status(status));
        }
        Ok(body)
    }

    /// POSTs `body` and returns the status code and the response text.
    pub fn post(&self, url: &str, headers: &[(&str, &str)], body: &str) -> Result<(u16, String)> {
        let mut request = self.agent.post(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send(body)?;
        let status = response.status().as_u16();
        Ok((status, read_body(response)?))
    }
}

fn read_body(response: ureq::http::Response<ureq::Body>) -> Result<String> {
    let mut bytes = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_BODY)
        .read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
