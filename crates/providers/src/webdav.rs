//! WebDAV shares (Nextcloud, ownCloud, Apache mod_dav, nginx, NAS appliances, ...).
//!
//! The share is crawled with `PROPFIND` (`Depth: 1`, one request per folder) starting at
//! the credentials URL. Audio files become tracks titled after their file name; tags are read
//! by the caller through [`Provider::open_stream`], which issues HTTP Range requests. Folder
//! images become covers, sidecar `.lrc` files lyrics and `.m3u`/`.m3u8` files playlists.
//!
//! Basic authentication is sent up front. When the server answers with a Digest challenge the
//! provider switches to Digest (MD5, `qop=auth`) for the following requests. Stream sources
//! carry a Digest header computed for one request; servers that refuse nonce reuse need a
//! fresh [`Provider::stream`] call per connection.

// Rust guideline compliant 2026-10-09

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::path::Path;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU32, Ordering};

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::credentials::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::files::{self, FileEntry};
use crate::http::Http;
use crate::model::{
    Capabilities, DownloadKind, Lyrics, ProviderKind, RemoteTrack, ServerInfo, StreamOptions,
    StreamSource, SyncEvent, SyncMode, SyncPhase, SyncSummary, Transfer,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::range::RangeReader;
use crate::util::{decode_percent, encode_path, md5_hex, parse_http_date, random_hex};

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/><d:getlastmodified/></d:prop></d:propfind>"#;

/// One `<response>` of a PROPFIND multistatus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DavEntry {
    /// The `href` exactly as sent by the server (percent encoded).
    pub href: String,
    /// Whether the resource is a collection (folder).
    pub is_dir: bool,
    /// `getcontentlength`.
    pub size: Option<u64>,
    /// `getlastmodified` as Unix seconds.
    pub modified: Option<i64>,
}

/// Parses a PROPFIND `multistatus` body.
pub(crate) fn parse_multistatus(xml: &str) -> Result<Vec<DavEntry>> {
    let mut reader = Reader::from_str(xml);
    let mut entries = Vec::new();
    let mut current: Option<DavEntry> = None;
    // Properties of a propstat block only count when its status is 2xx.
    let mut pending = DavEntry::default();
    let mut element = String::new();
    let mut text = String::new();
    loop {
        match reader.read_event()? {
            Event::Start(start) => {
                let name = String::from_utf8_lossy(start.local_name().as_ref()).into_owned();
                match name.as_str() {
                    "response" => current = Some(DavEntry::default()),
                    "propstat" => pending = DavEntry::default(),
                    "collection" => pending.is_dir = true,
                    _ => {}
                }
                element = name;
                text.clear();
            }
            Event::Empty(empty) => {
                if empty.local_name().as_ref() == b"collection" {
                    pending.is_dir = true;
                }
            }
            Event::Text(content) => {
                text.push_str(&content.decode().map_err(quick_xml::Error::from)?)
            }
            Event::CData(content) => {
                text.push_str(&content.decode().map_err(quick_xml::Error::from)?)
            }
            Event::GeneralRef(reference) => {
                let name = reference.decode().map_err(quick_xml::Error::from)?;
                let resolved = quick_xml::escape::unescape(&format!("&{name};")).map_or_else(
                    |_| Cow::Owned(String::new()),
                    |value| Cow::Owned(value.into_owned()),
                );
                text.push_str(&resolved);
            }
            Event::End(end) => {
                let local = end.local_name();
                let value = text.trim();
                match local.as_ref() {
                    b"href" => {
                        if let Some(entry) = current.as_mut()
                            && entry.href.is_empty()
                        {
                            value.clone_into(&mut entry.href);
                        }
                    }
                    b"getcontentlength" => pending.size = value.parse().ok(),
                    b"getlastmodified" => pending.modified = parse_http_date(value),
                    b"status" if element == "status" => {
                        let ok = value
                            .split_whitespace()
                            .nth(1)
                            .is_some_and(|code| code.starts_with('2'));
                        if !ok {
                            pending = DavEntry::default();
                        }
                    }
                    b"propstat" => {
                        if let Some(entry) = current.as_mut() {
                            entry.is_dir |= pending.is_dir;
                            entry.size = entry.size.or(pending.size);
                            entry.modified = entry.modified.or(pending.modified);
                        }
                    }
                    b"response" => {
                        if let Some(entry) = current.take()
                            && !entry.href.is_empty()
                        {
                            entries.push(entry);
                        }
                    }
                    _ => {}
                }
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(entries)
}

/// A parsed `WWW-Authenticate: Digest` challenge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DigestChallenge {
    pub realm: String,
    pub nonce: String,
    pub opaque: Option<String>,
    pub qop_auth: bool,
    pub algorithm: Option<String>,
}

/// Parses a Digest challenge; `None` for other schemes.
pub(crate) fn parse_digest_challenge(header: &str) -> Option<DigestChallenge> {
    let rest = header
        .trim()
        .strip_prefix("Digest")
        .or_else(|| header.trim().strip_prefix("digest"))?;
    let mut challenge = DigestChallenge::default();
    for (key, value) in split_auth_params(rest) {
        match key.to_ascii_lowercase().as_str() {
            "realm" => challenge.realm = value,
            "nonce" => challenge.nonce = value,
            "opaque" => challenge.opaque = Some(value),
            "qop" => challenge.qop_auth = value.split(',').any(|q| q.trim() == "auth"),
            "algorithm" => challenge.algorithm = Some(value),
            _ => {}
        }
    }
    (!challenge.nonce.is_empty()).then_some(challenge)
}

fn split_auth_params(text: &str) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace() || *c == ',') {
            chars.next();
        }
        let key: String = chars
            .by_ref()
            .take_while(|c| *c != '=')
            .collect::<String>()
            .trim()
            .to_owned();
        if key.is_empty() {
            break;
        }
        let mut value = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            let mut escaped = false;
            for c in chars.by_ref() {
                match (escaped, c) {
                    (false, '\\') => escaped = true,
                    (false, '"') => break,
                    _ => {
                        value.push(c);
                        escaped = false;
                    }
                }
            }
        } else {
            while let Some(c) = chars.peek().copied() {
                if c == ',' {
                    break;
                }
                value.push(c);
                chars.next();
            }
        }
        params.push((key, value.trim().to_owned()));
    }
    params
}

/// Computes the Digest `response` value (RFC 2617, MD5).
pub(crate) fn digest_response(
    challenge: &DigestChallenge,
    user: &str,
    password: &str,
    method: &str,
    uri: &str,
    nc: &str,
    cnonce: &str,
) -> String {
    let mut ha1 = md5_hex(format!("{user}:{}:{password}", challenge.realm).as_bytes());
    if challenge
        .algorithm
        .as_deref()
        .is_some_and(|alg| alg.eq_ignore_ascii_case("MD5-sess"))
    {
        ha1 = md5_hex(format!("{ha1}:{}:{cnonce}", challenge.nonce).as_bytes());
    }
    let ha2 = md5_hex(format!("{method}:{uri}").as_bytes());
    if challenge.qop_auth {
        md5_hex(format!("{ha1}:{}:{nc}:{cnonce}:auth:{ha2}", challenge.nonce).as_bytes())
    } else {
        md5_hex(format!("{ha1}:{}:{ha2}", challenge.nonce).as_bytes())
    }
}

/// A WebDAV share.
#[derive(Debug)]
pub struct WebDav {
    config: ProviderConfig,
    http: Http,
    root: url::Url,
    digest: RwLock<Option<DigestChallenge>>,
    nonce_count: AtomicU32,
}

impl WebDav {
    /// Creates a provider rooted at the credentials URL.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Protocol`] when the URL is invalid.
    pub fn new(config: ProviderConfig) -> Result<Self> {
        let mut base = config.credentials.base_url().to_owned();
        base.push('/');
        let root = url::Url::parse(&base)
            .map_err(|error| ProviderError::protocol(format!("invalid WebDAV URL: {error}")))?;
        Ok(Self {
            http: Http::new(&config.http),
            config,
            root,
            digest: RwLock::new(None),
            nonce_count: AtomicU32::new(0),
        })
    }

    /// URL of a path relative to the root (`/Artist/Album/01.flac`).
    fn url_for(&self, relative: &str) -> String {
        let base = self.root.as_str().trim_end_matches('/');
        format!("{base}{}", encode_path(relative))
    }

    fn auth_header(&self, method: &str, url: &str) -> Result<Option<String>> {
        let credentials = &self.config.credentials;
        if credentials.username.is_empty() {
            return Ok(None);
        }
        let digest = self.digest.read().expect("webdav lock poisoned").clone();
        let Some(challenge) = digest else {
            use base64::Engine as _;
            let raw = format!("{}:{}", credentials.username, credentials.password_str());
            return Ok(Some(format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(raw)
            )));
        };
        let uri = url::Url::parse(url).map_or_else(
            |_| url.to_owned(),
            |parsed| {
                let mut uri = parsed.path().to_owned();
                if let Some(query) = parsed.query() {
                    uri.push('?');
                    uri.push_str(query);
                }
                uri
            },
        );
        let nc = format!(
            "{:08x}",
            self.nonce_count.fetch_add(1, Ordering::Relaxed) + 1
        );
        let cnonce = random_hex(8)?;
        let response = digest_response(
            &challenge,
            &credentials.username,
            credentials.password_str(),
            method,
            &uri,
            &nc,
            &cnonce,
        );
        let mut header = format!(
            "Digest username=\"{}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\"",
            credentials.username, challenge.realm, challenge.nonce
        );
        if let Some(algorithm) = &challenge.algorithm {
            header.push_str(&format!(", algorithm={algorithm}"));
        }
        if challenge.qop_auth {
            header.push_str(&format!(", qop=auth, nc={nc}, cnonce=\"{cnonce}\""));
        }
        if let Some(opaque) = &challenge.opaque {
            header.push_str(&format!(", opaque=\"{opaque}\""));
        }
        Ok(Some(header))
    }

    fn headers(&self, method: &str, url: &str) -> Result<Vec<(String, String)>> {
        Ok(self
            .auth_header(method, url)?
            .map(|value| vec![("Authorization".to_owned(), value)])
            .unwrap_or_default())
    }

    /// Sends a request, switching to Digest auth when challenged.
    fn send(
        &self,
        method: &str,
        url: &str,
        depth: Option<&str>,
        body: Option<&str>,
    ) -> Result<crate::http::Response> {
        let mut retried = false;
        loop {
            let mut request = self
                .http
                .request(method, url)
                .headers(&self.headers(method, url)?);
            if let Some(depth) = depth {
                request = request.header("Depth", depth);
            }
            if let Some(body) = body {
                request =
                    request.raw_body(body.as_bytes().to_vec(), "application/xml; charset=utf-8");
            }
            let response = request.send_unchecked()?;
            if response.status() == 401 && !retried {
                let challenge = response
                    .header_all("www-authenticate")
                    .iter()
                    .find_map(|value| parse_digest_challenge(value));
                if let Some(challenge) = challenge {
                    *self.digest.write().expect("webdav lock poisoned") = Some(challenge);
                    self.nonce_count.store(0, Ordering::Relaxed);
                    retried = true;
                    continue;
                }
            }
            return response.error_for_status();
        }
    }

    fn propfind(&self, url: &str, depth: &str) -> Result<Vec<DavEntry>> {
        let text = self
            .send("PROPFIND", url, Some(depth), Some(PROPFIND_BODY))?
            .text()?;
        parse_multistatus(&text)
    }

    /// Converts a server href into a path relative to the root, or `None` outside it.
    fn relative(&self, href: &str) -> Option<String> {
        let absolute = self.root.join(href).ok()?;
        let root_path = decode_percent(self.root.path());
        let path = decode_percent(absolute.path());
        let rest = path.strip_prefix(root_path.trim_end_matches('/'))?;
        let rest = rest.trim_end_matches('/');
        Some(if rest.is_empty() {
            "/".to_owned()
        } else if rest.starts_with('/') {
            rest.to_owned()
        } else {
            format!("/{rest}")
        })
    }

    /// Crawls the whole share breadth first.
    fn crawl(&self, emitter: &mut Emitter<'_>, cancel: &CancelToken) -> Result<Vec<FileEntry>> {
        let mut queue = VecDeque::from(["/".to_owned()]);
        let mut seen = HashSet::new();
        let mut files = Vec::new();
        let mut folders = 0_u64;
        while let Some(dir) = queue.pop_front() {
            cancel.check()?;
            if !seen.insert(dir.clone()) {
                continue;
            }
            let url = if dir == "/" {
                self.root.to_string()
            } else {
                format!("{}/", self.url_for(&dir))
            };
            for entry in self.propfind(&url, "1")? {
                let Some(relative) = self.relative(&entry.href) else {
                    continue;
                };
                if relative == dir {
                    continue;
                }
                if entry.is_dir {
                    queue.push_back(relative);
                } else if files::is_relevant(&relative) {
                    files.push(FileEntry {
                        id: relative.clone(),
                        path: relative,
                        size: entry.size,
                        modified: entry.modified,
                    });
                }
            }
            folders += 1;
            emitter.progress(SyncPhase::Files, folders, None);
        }
        Ok(files)
    }

    fn read_text(&self, relative: &str) -> Result<String> {
        let bytes = self
            .send("GET", &self.url_for(relative), None, None)?
            .bytes()?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn source(&self, relative: &str) -> Result<StreamSource> {
        let url = self.url_for(relative);
        Ok(StreamSource {
            headers: self.headers("GET", &url)?,
            url,
            transcoded: false,
            format: crate::util::extension(relative),
        })
    }
}

impl Provider for WebDav {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::WebDav
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            incremental_sync: true,
            http_stream: true,
            playlists: true,
            lyrics: true,
            ..Capabilities::default()
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let entries = self.propfind(self.root.as_str(), "0")?;
        if !entries.iter().any(|entry| entry.is_dir) {
            return Err(ProviderError::protocol("the WebDAV URL is not a folder"));
        }
        Ok(ServerInfo {
            name: self.root.host_str().unwrap_or("WebDAV").to_owned(),
            ..ServerInfo::default()
        })
    }

    fn sync(
        &self,
        mode: SyncMode,
        sink: &mut dyn FnMut(SyncEvent),
        cancel: &CancelToken,
    ) -> Result<SyncSummary> {
        let mut emitter = Emitter::new(sink);
        let files = self.crawl(&mut emitter, cancel)?;
        let complete = files::emit_catalog(&files, mode, &mut emitter, cancel, &|entry| {
            self.read_text(&entry.id)
        })?;
        Ok(emitter.finish(complete))
    }

    fn stream(&self, track_id: &str, _options: &StreamOptions) -> Result<StreamSource> {
        self.source(track_id)
    }

    fn open_stream(
        &self,
        track_id: &str,
        _options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        Ok(Box::new(RangeReader::with_http(
            self.http.clone(),
            self.source(track_id)?,
        )?))
    }

    fn download(
        &self,
        track_id: &str,
        _kind: &DownloadKind,
        dest: &Path,
        progress: &mut dyn FnMut(Transfer),
        cancel: &CancelToken,
    ) -> Result<u64> {
        // Plain file storage cannot transcode: every download is the original file.
        self.http
            .download(&self.source(track_id)?, dest, progress, cancel)
    }

    fn cover_art(&self, cover_id: &str, _size: Option<u32>) -> Result<StreamSource> {
        self.source(cover_id)
    }

    fn cover_art_bytes(&self, cover_id: &str, _size: Option<u32>) -> Result<Vec<u8>> {
        self.send("GET", &self.url_for(cover_id), None, None)?
            .bytes()
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        files::sidecar_lyrics(track, &|path| self.read_text(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::Credentials;

    const MULTISTATUS: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:">
  <d:response><d:href>/dav/music/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  </d:response>
  <d:response><d:href>/dav/music/Rock%20%26%20Roll/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  </d:response>
  <d:response><d:href>/dav/music/a&amp;b.flac</d:href>
    <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>1234</d:getcontentlength>
      <d:getlastmodified>Wed, 21 Oct 2015 07:28:00 GMT</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
    <d:propstat><d:prop><d:quota/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>
  </d:response>
</d:multistatus>"#;

    #[test]
    fn parses_multistatus() {
        let entries = parse_multistatus(MULTISTATUS).unwrap();
        assert_eq!(entries.len(), 3);
        assert!(entries[0].is_dir);
        assert_eq!(entries[1].href, "/dav/music/Rock%20%26%20Roll/");
        assert_eq!(entries[2].href, "/dav/music/a&b.flac");
        assert!(!entries[2].is_dir);
        assert_eq!(entries[2].size, Some(1234));
        assert_eq!(entries[2].modified, Some(1_445_412_480));
    }

    #[test]
    fn maps_hrefs_relative_to_root() {
        let dav = WebDav::new(ProviderConfig::new(
            "w",
            "W",
            Credentials::new("https://h/dav/music", "u", "p"),
        ))
        .unwrap();
        assert_eq!(dav.relative("/dav/music/").as_deref(), Some("/"));
        assert_eq!(
            dav.relative("/dav/music/Rock%20%26%20Roll/").as_deref(),
            Some("/Rock & Roll")
        );
        assert_eq!(
            dav.relative("https://h/dav/music/x.mp3").as_deref(),
            Some("/x.mp3")
        );
        assert_eq!(dav.relative("/elsewhere/x.mp3"), None);
        assert_eq!(
            dav.url_for("/Rock & Roll/x.mp3"),
            "https://h/dav/music/Rock%20%26%20Roll/x.mp3"
        );
    }

    #[test]
    fn digest_matches_rfc2617_example() {
        let challenge = parse_digest_challenge(
            r#"Digest realm="testrealm@host.com", qop="auth,auth-int", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        )
        .unwrap();
        assert!(challenge.qop_auth);
        let response = digest_response(
            &challenge,
            "Mufasa",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            "00000001",
            "0a4f113b",
        );
        assert_eq!(response, "6629fae49393a05397450978507c4ef1");
        assert!(parse_digest_challenge("Basic realm=\"x\"").is_none());
    }
}
