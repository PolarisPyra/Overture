//! Thin blocking HTTP layer over `ureq` shared by every HTTP based provider.
//!
//! The layer maps HTTP status codes to [`ProviderError`] variants, keeps tokens out of error
//! messages, and implements cancellable file downloads.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use crate::credentials::HttpConfig;
use crate::error::{ProviderError, Result};
use crate::model::{StreamSource, Transfer};
use crate::provider::CancelToken;
use crate::util::redact_url;

/// Size of the buffer used while copying response bodies to disk.
const COPY_CHUNK: usize = 64 * 1024;

/// Largest JSON or XML document we accept. Full Subsonic `search3` pages and Plex section
/// listings of very large libraries stay well below this.
const MAX_DOCUMENT_BYTES: u64 = 512 * 1024 * 1024;

/// Length of the body excerpt kept in HTTP error messages.
const ERROR_EXCERPT: usize = 300;

/// A configured HTTP agent. Cheap to clone; clones share the connection pool.
#[derive(Clone)]
pub(crate) struct Http {
    agent: ureq::Agent,
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Http").finish_non_exhaustive()
    }
}

impl Http {
    pub(crate) fn new(config: &HttpConfig) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .disable_verification(config.accept_invalid_certs)
            .build();
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .allow_non_standard_methods(true)
            .timeout_connect(Some(config.connect_timeout))
            .timeout_recv_response(Some(config.response_timeout))
            .user_agent(config.user_agent.as_str())
            .tls_config(tls)
            .build()
            .new_agent();
        Self { agent }
    }

    pub(crate) fn request(&self, method: &str, url: &str) -> Request<'_> {
        Request {
            http: self,
            method: method.to_owned(),
            url: url.to_owned(),
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
        }
    }

    pub(crate) fn get(&self, url: &str) -> Request<'_> {
        self.request("GET", url)
    }

    pub(crate) fn post(&self, url: &str) -> Request<'_> {
        self.request("POST", url)
    }

    /// Fetches a [`StreamSource`] into memory.
    pub(crate) fn fetch(&self, source: &StreamSource) -> Result<Vec<u8>> {
        self.get(&source.url).headers(&source.headers).bytes()
    }

    /// Downloads a [`StreamSource`] to `dest`, atomically renaming a `.part` file at the end.
    pub(crate) fn download(
        &self,
        source: &StreamSource,
        dest: &Path,
        progress: &mut dyn FnMut(Transfer),
        cancel: &CancelToken,
    ) -> Result<u64> {
        let response = self.get(&source.url).headers(&source.headers).send()?;
        let total = response.content_length();
        let mut reader = response.into_reader();
        copy_to_file(&mut reader, dest, total, progress, cancel)
    }
}

/// Copies `reader` into `dest` through a temporary `.part` file.
pub(crate) fn copy_to_file(
    reader: &mut dyn Read,
    dest: &Path,
    total: Option<u64>,
    progress: &mut dyn FnMut(Transfer),
    cancel: &CancelToken,
) -> Result<u64> {
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let partial = partial_path(dest);
    let result = copy_inner(reader, &partial, total, progress, cancel);
    match result {
        Ok(bytes) => {
            fs::rename(&partial, dest)?;
            Ok(bytes)
        }
        Err(error) => {
            // The partial file is useless after a failure; a leftover would be mistaken for
            // a finished download only by name, so removing it is best effort.
            drop(fs::remove_file(&partial));
            Err(error)
        }
    }
}

fn copy_inner(
    reader: &mut dyn Read,
    partial: &Path,
    total: Option<u64>,
    progress: &mut dyn FnMut(Transfer),
    cancel: &CancelToken,
) -> Result<u64> {
    let mut file = File::create(partial)?;
    let mut buffer = vec![0_u8; COPY_CHUNK];
    let mut written = 0_u64;
    progress(Transfer { bytes: 0, total });
    loop {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| ProviderError::Network(error.to_string()))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        written += read as u64;
        progress(Transfer {
            bytes: written,
            total,
        });
    }
    file.sync_all()?;
    if let Some(expected) = total
        && expected != written
    {
        return Err(ProviderError::Network(format!(
            "download truncated: got {written} of {expected} bytes"
        )));
    }
    Ok(written)
}

fn partial_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// A request being built.
pub(crate) struct Request<'a> {
    http: &'a Http,
    method: String,
    url: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<(Vec<u8>, String)>,
}

impl Request<'_> {
    pub(crate) fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub(crate) fn headers(mut self, headers: &[(String, String)]) -> Self {
        self.headers.extend_from_slice(headers);
        self
    }

    pub(crate) fn query(mut self, name: impl Into<String>, value: impl ToString) -> Self {
        self.query.push((name.into(), value.to_string()));
        self
    }

    pub(crate) fn query_pairs(mut self, pairs: &[(String, String)]) -> Self {
        self.query.extend_from_slice(pairs);
        self
    }

    pub(crate) fn form(mut self, pairs: &[(&str, &str)]) -> Self {
        let mut serializer = url::form_urlencoded::Serializer::new(String::new());
        for (name, value) in pairs {
            serializer.append_pair(name, value);
        }
        self.body = Some((
            serializer.finish().into_bytes(),
            "application/x-www-form-urlencoded".into(),
        ));
        self
    }

    pub(crate) fn json_body(mut self, value: &serde_json::Value) -> Self {
        self.body = Some((value.to_string().into_bytes(), "application/json".into()));
        self
    }

    pub(crate) fn raw_body(mut self, body: Vec<u8>, content_type: &str) -> Self {
        self.body = Some((body, content_type.to_owned()));
        self
    }

    /// The final URL including query parameters.
    pub(crate) fn url(&self) -> Result<String> {
        build_url(&self.url, &self.query)
    }

    /// Sends the request without interpreting the status code.
    pub(crate) fn send_unchecked(self) -> Result<Response> {
        let url = self.url()?;
        let mut builder = ureq::http::Request::builder()
            .method(self.method.as_str())
            .uri(url.as_str());
        for (name, value) in &self.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }
        let result = match self.body {
            Some((body, content_type)) => {
                let request = builder
                    .header("Content-Type", content_type)
                    .body(body)
                    .map_err(|error| {
                        ProviderError::protocol(format!("invalid request: {error}"))
                    })?;
                self.http.agent.run(request)
            }
            None => {
                let request = builder.body(()).map_err(|error| {
                    ProviderError::protocol(format!("invalid request: {error}"))
                })?;
                self.http.agent.run(request)
            }
        };
        let response = result.map_err(|error| match error {
            ureq::Error::StatusCode(_) => ProviderError::from(error),
            other => ProviderError::Network(format!("{}: {other}", redact_url(&url))),
        })?;
        Ok(Response {
            url,
            inner: response,
        })
    }

    /// Sends the request and maps non-2xx statuses to errors.
    pub(crate) fn send(self) -> Result<Response> {
        self.send_unchecked()?.error_for_status()
    }

    pub(crate) fn json<T: DeserializeOwned>(self) -> Result<T> {
        self.send()?.json()
    }

    pub(crate) fn text(self) -> Result<String> {
        self.send()?.text()
    }

    pub(crate) fn bytes(self) -> Result<Vec<u8>> {
        self.send()?.bytes()
    }
}

/// Appends query pairs to `base`.
pub(crate) fn build_url(base: &str, query: &[(String, String)]) -> Result<String> {
    if query.is_empty() {
        return Ok(base.to_owned());
    }
    let mut url = url::Url::parse(base).map_err(|error| {
        ProviderError::protocol(format!("invalid URL {}: {error}", redact_url(base)))
    })?;
    {
        let mut pairs = url.query_pairs_mut();
        for (name, value) in query {
            pairs.append_pair(name, value);
        }
    }
    Ok(url.into())
}

/// A received response.
pub(crate) struct Response {
    url: String,
    inner: ureq::http::Response<ureq::Body>,
}

impl Response {
    pub(crate) fn status(&self) -> u16 {
        self.inner.status().as_u16()
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.inner
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    }

    pub(crate) fn header_all(&self, name: &str) -> Vec<String> {
        self.inner
            .headers()
            .get_all(name)
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_owned))
            .collect()
    }

    pub(crate) fn content_length(&self) -> Option<u64> {
        self.header("content-length")
            .and_then(|value| value.trim().parse().ok())
    }

    pub(crate) fn error_for_status(mut self) -> Result<Self> {
        let status = self.status();
        if (200..300).contains(&status) {
            return Ok(self);
        }
        let excerpt = self.excerpt();
        let where_ = redact_url(&self.url).to_owned();
        Err(match status {
            401 | 403 => ProviderError::Auth(format!("HTTP {status} from {where_}: {excerpt}")),
            404 => ProviderError::NotFound(where_),
            _ => ProviderError::Http {
                status,
                message: excerpt,
            },
        })
    }

    fn excerpt(&mut self) -> String {
        let mut buffer = Vec::new();
        drop(
            self.inner
                .body_mut()
                .as_reader()
                .take(ERROR_EXCERPT as u64)
                .read_to_end(&mut buffer),
        );
        let text = String::from_utf8_lossy(&buffer).trim().to_owned();
        if text.is_empty() {
            self.inner
                .status()
                .canonical_reason()
                .unwrap_or_default()
                .to_owned()
        } else {
            text
        }
    }

    pub(crate) fn bytes(mut self) -> Result<Vec<u8>> {
        self.inner
            .body_mut()
            .with_config()
            .limit(MAX_DOCUMENT_BYTES)
            .read_to_vec()
            .map_err(|error| ProviderError::Network(error.to_string()))
    }

    pub(crate) fn text(self) -> Result<String> {
        let bytes = self.bytes()?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub(crate) fn json<T: DeserializeOwned>(self) -> Result<T> {
        let url = redact_url(&self.url).to_owned();
        let bytes = self.bytes()?;
        serde_json::from_slice(&bytes)
            .map_err(|error| ProviderError::protocol(format!("invalid JSON from {url}: {error}")))
    }

    pub(crate) fn into_reader(self) -> ureq::BodyReader<'static> {
        self.inner.into_body().into_reader()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_urls_with_repeated_params() {
        let url = build_url(
            "https://h/rest/x.view",
            &[("id".into(), "1".into()), ("id".into(), "a b&c".into())],
        )
        .unwrap();
        assert_eq!(url, "https://h/rest/x.view?id=1&id=a+b%26c");
    }

    #[test]
    fn partial_path_appends_suffix() {
        assert_eq!(
            partial_path(Path::new("/tmp/a.flac")),
            PathBuf::from("/tmp/a.flac.part")
        );
    }

    #[test]
    fn copy_respects_cancel_and_cleans_up() {
        let dir = std::env::temp_dir().join(format!("overture-providers-{}", std::process::id()));
        let dest = dir.join("out.bin");
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut data: &[u8] = b"hello";
        let error = copy_to_file(&mut data, &dest, None, &mut |_| {}, &cancel).unwrap_err();
        assert!(matches!(error, ProviderError::Cancelled));
        assert!(!partial_path(&dest).exists());

        let cancel = CancelToken::new();
        let mut seen = Vec::new();
        let mut data: &[u8] = b"hello";
        let written = copy_to_file(
            &mut data,
            &dest,
            Some(5),
            &mut |t| seen.push(t.bytes),
            &cancel,
        )
        .unwrap();
        assert_eq!(written, 5);
        assert_eq!(fs::read(&dest).unwrap(), b"hello");
        assert_eq!(seen.last(), Some(&5));
        fs::remove_dir_all(&dir).unwrap();
    }
}
