//! The blocking HTTP client every service in this crate shares.
//!
//! Requests go through `ureq` with rustls and carry a generic, anonymous User-Agent: no user
//! information is ever put into requests besides what a service call needs (for example a
//! session key the user created). Error statuses are returned as [`Error`] values that keep
//! the status code so callers can tell retryable failures from rejections.

// Rust guideline compliant 2026-10-09

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

use crate::error::{Error, ErrorKind};

/// The User-Agent sent with every request.
///
/// MusicBrainz, Wikimedia and LRCLIB ask clients to identify themselves with an application
/// name and a contact URL; this one names the application only, never the user.
pub const USER_AGENT: &str = "Overture/0.1 ( https://github.com/overture-player )";

/// How long a single request may take end to end.
///
/// Long enough for slow mobile links and large cover downloads; short enough that a scrobble
/// worker or a metadata lookup gives up and retries instead of hanging on a dead connection.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest API response read into memory.
///
/// JSON and playlist answers are a few hundred kilobytes at most; anything bigger is a
/// misbehaving server and is cut off.
pub(crate) const API_LIMIT: u64 = 8 * 1024 * 1024;

/// The largest file [`Http::download`] writes.
///
/// Artist pictures and covers stay far below this; the limit guards the disk against a
/// misconfigured endpoint streaming forever.
const DOWNLOAD_LIMIT: u64 = 64 * 1024 * 1024;

/// A blocking HTTP client with the Overture User-Agent and sane timeouts.
///
/// Cloning is cheap and clones share the connection pool.
#[derive(Clone, Debug)]
pub struct Http {
    agent: ureq::Agent,
}

/// A successful (2xx) HTTP answer.
#[derive(Debug)]
pub(crate) struct Reply {
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(&self) -> Result<serde_json::Value, Error> {
        if self.body.iter().all(u8::is_ascii_whitespace) {
            return Ok(serde_json::Value::Null);
        }
        Ok(serde_json::from_slice(&self.body)?)
    }
}

impl Default for Http {
    fn default() -> Self {
        Self::new()
    }
}

impl Http {
    /// Creates a client with the default 30 second timeout.
    #[must_use]
    pub fn new() -> Self {
        Self::with_timeout(DEFAULT_TIMEOUT)
    }

    /// Creates a client whose requests give up after `timeout`.
    #[must_use]
    pub fn with_timeout(timeout: Duration) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self { agent }
    }

    pub(crate) fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// Sends a GET request with query parameters and extra headers.
    pub(crate) fn get(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<Reply, Error> {
        let mut request = self.agent.get(url);
        for (key, value) in query {
            request = request.query(*key, *value);
        }
        for (key, value) in headers {
            request = request.header(*key, *value);
        }
        finish(request.call()?, API_LIMIT)
    }

    /// Sends a GET request and parses the answer as JSON.
    pub(crate) fn get_json(
        &self,
        url: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<serde_json::Value, Error> {
        self.get(url, query, headers)?.json()
    }

    /// Sends an `application/x-www-form-urlencoded` POST request.
    pub(crate) fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<Reply, Error> {
        let response = self.agent.post(url).send_form(form.iter().copied())?;
        finish(response, API_LIMIT)
    }

    /// Sends a JSON POST request with extra headers.
    pub(crate) fn post_json(
        &self,
        url: &str,
        body: &serde_json::Value,
        headers: &[(&str, &str)],
    ) -> Result<Reply, Error> {
        let mut request = self.agent.post(url).content_type("application/json");
        for (key, value) in headers {
            request = request.header(*key, *value);
        }
        let text = serde_json::to_string(body)?;
        finish(request.send(text.as_bytes())?, API_LIMIT)
    }

    /// Downloads `url` into the file at `path` and returns the number of bytes written.
    ///
    /// The body is written to a temporary file next to `path` first and renamed into place,
    /// so a reader never sees a half-written image. Parent directories are created.
    ///
    /// # Errors
    ///
    /// Fails when the request fails, the server answers with a non-success status, the body
    /// exceeds 64 MiB, or the file cannot be written.
    pub fn download(&self, url: &str, path: &Path) -> Result<u64, Error> {
        let mut response = self.agent.get(url).call()?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response
                .body_mut()
                .with_config()
                .limit(64 * 1024)
                .read_to_string()
                .unwrap_or_default();
            return Err(Error::status(status, body));
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".part");
        let partial = path.with_file_name(name);
        let mut reader = response
            .body_mut()
            .with_config()
            .limit(DOWNLOAD_LIMIT)
            .reader();
        let written = (|| -> Result<u64, Error> {
            let mut file = fs::File::create(&partial)?;
            let mut buffer = vec![0_u8; 64 * 1024];
            let mut total = 0_u64;
            loop {
                let read = reader
                    .read(&mut buffer)
                    .map_err(|e| Error::new(ErrorKind::Transport(e.to_string())))?;
                if read == 0 {
                    break;
                }
                file.write_all(&buffer[..read])?;
                total += read as u64;
            }
            file.sync_all()?;
            Ok(total)
        })();
        match written {
            Ok(total) => {
                fs::rename(&partial, path)?;
                Ok(total)
            }
            Err(error) => {
                // The partial file is useless and would otherwise linger forever.
                let _ = fs::remove_file(&partial);
                Err(error)
            }
        }
    }

    /// Fetches `url` and returns its body, at most 64 MiB.
    ///
    /// # Errors
    ///
    /// Fails when the request fails or the server answers with a non-success status.
    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>, Error> {
        let response = self.agent.get(url).call()?;
        Ok(finish(response, DOWNLOAD_LIMIT)?.body)
    }
}

/// Reads a response, turning non-success statuses into errors.
pub(crate) fn finish(
    mut response: ureq::http::Response<ureq::Body>,
    limit: u64,
) -> Result<Reply, Error> {
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()?;
    if !(200..300).contains(&status) {
        return Err(Error::status(status, String::from_utf8_lossy(&body)));
    }
    Ok(Reply { body })
}

/// Percent-encodes `text` for use as one URL path segment or query value (RFC 3986).
pub(crate) fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Joins a base URL and a path without doubling or dropping the slash between them.
pub(crate) fn join(base: &str, path: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{MockServer, Reply as Mock};

    #[test]
    fn encode_reserved_characters() {
        assert_eq!(encode("AC/DC & Friends"), "AC%2FDC%20%26%20Friends");
        assert_eq!(encode("Björk"), "Bj%C3%B6rk");
        assert_eq!(encode("a-b.c_d~"), "a-b.c_d~");
    }

    #[test]
    fn join_handles_slashes() {
        assert_eq!(join("http://x/", "/a"), "http://x/a");
        assert_eq!(join("http://x", "a"), "http://x/a");
    }

    #[test]
    fn user_agent_is_sent_and_statuses_are_errors() {
        let server = MockServer::start(vec![Mock::text(200, "ok"), Mock::text(503, "down")]);
        let http = Http::new();
        let reply = http.get(&server.url("/a"), &[("q", "x y")], &[]).unwrap();
        assert_eq!(reply.body, b"ok");
        let error = http.get(&server.url("/b"), &[], &[]).unwrap_err();
        assert_eq!(error.http_status(), Some(503));
        assert!(error.is_retryable());
        let requests = server.requests();
        assert_eq!(requests[0].url, "/a?q=x%20y");
        assert_eq!(
            requests[0].header("user-agent").as_deref(),
            Some(USER_AGENT)
        );
    }

    #[test]
    fn download_writes_file_atomically() {
        let server = MockServer::start(vec![Mock::bytes(200, "image/jpeg", vec![1, 2, 3])]);
        let dir = crate::test_support::temp_dir("download");
        let path = dir.join("sub").join("artist.jpg");
        let written = Http::new().download(&server.url("/img"), &path).unwrap();
        assert_eq!(written, 3);
        assert_eq!(fs::read(&path).unwrap(), vec![1, 2, 3]);
        assert!(!dir.join("sub").join("artist.jpg.part").exists());
    }
}
