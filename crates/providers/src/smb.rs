//! SMB v2/v3 network shares through the system `libsmbclient` (Samba).
//!
//! Available with the `smb` cargo feature. The credentials URL has the form
//! `smb://server/share` with an optional sub folder (`smb://nas/media/Music`). A user name of
//! the form `DOMAIN\\user` sets the workgroup. Protocol dialects are restricted to SMB 2.0.2
//! through 3.1.1; SMB1 is never negotiated.
//!
//! SMB has no HTTP endpoint, so [`Provider::stream`] is not supported; players use
//! [`Provider::open_stream`], which returns a seekable reader backed by a worker thread that
//! owns the remote file handle.

// Rust guideline compliant 2026-10-09

use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use pavao::{SmbClient, SmbCredentials, SmbDialect, SmbDirentType, SmbOpenOptions, SmbOptions};

use crate::credentials::ProviderConfig;
use crate::error::{ProviderError, Result};
use crate::files::{self, FileEntry};
use crate::http::copy_to_file;
use crate::model::{
    Capabilities, DownloadKind, Lyrics, ProviderKind, RemoteTrack, ServerInfo, StreamOptions,
    StreamSource, SyncEvent, SyncMode, SyncPhase, SyncSummary, Transfer,
};
use crate::provider::{CancelToken, Emitter, Provider, RemoteReader};
use crate::util::system_time_unix;

/// Largest text file (playlist, lyrics) read into memory.
const MAX_TEXT_FILE: u64 = 4 * 1024 * 1024;

/// Parsed `smb://server/share/folder` location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SmbLocation {
    pub server: String,
    pub share: String,
    pub root: String,
}

/// Splits an `smb://` URL into server, share and root folder.
pub(crate) fn parse_location(url: &str) -> Result<SmbLocation> {
    let rest = url
        .trim()
        .strip_prefix("smb://")
        .or_else(|| url.trim().strip_prefix("SMB://"))
        .ok_or_else(|| ProviderError::protocol("SMB URL must start with smb://"))?;
    let mut parts = rest.trim_matches('/').splitn(3, '/');
    let server = parts.next().filter(|s| !s.is_empty());
    let share = parts.next().filter(|s| !s.is_empty());
    let (Some(server), Some(share)) = (server, share) else {
        return Err(ProviderError::protocol(
            "SMB URL must name a server and a share",
        ));
    };
    let root = parts
        .next()
        .map(|p| format!("/{}", p.trim_matches('/')))
        .unwrap_or_default();
    Ok(SmbLocation {
        server: server.to_owned(),
        share: share.to_owned(),
        root: if root == "/" { String::new() } else { root },
    })
}

/// Escapes a path for libsmbclient, which percent-decodes URLs.
fn smb_path(path: &str) -> String {
    path.replace('%', "%25")
}

fn smb_error(error: pavao::SmbError) -> ProviderError {
    match error {
        pavao::SmbError::Io(io) => match io.kind() {
            io::ErrorKind::PermissionDenied => ProviderError::Auth(io.to_string()),
            io::ErrorKind::NotFound => ProviderError::NotFound(io.to_string()),
            _ => ProviderError::Network(io.to_string()),
        },
        other => ProviderError::Network(other.to_string()),
    }
}

/// An SMB share.
pub struct Smb {
    config: ProviderConfig,
    location: SmbLocation,
    client: Arc<SmbClient>,
}

impl fmt::Debug for Smb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Smb")
            .field("id", &self.config.id)
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

impl Smb {
    /// Creates a provider and the underlying libsmbclient context.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Protocol`] for a malformed URL, [`ProviderError::Network`] when the
    /// library cannot be initialized.
    pub fn new(config: ProviderConfig) -> Result<Self> {
        let location = parse_location(&config.credentials.url)?;
        let (workgroup, user) = match config.credentials.username.split_once('\\') {
            Some((domain, user)) => (domain.to_owned(), user.to_owned()),
            None => (
                String::from("WORKGROUP"),
                config.credentials.username.clone(),
            ),
        };
        let mut credentials = SmbCredentials::default()
            .server(format!("smb://{}", location.server))
            .share(format!("/{}", location.share))
            .workgroup(workgroup);
        if !user.is_empty() {
            credentials = credentials
                .username(user)
                .password(config.credentials.password_str());
        }
        let options = SmbOptions::default()
            .min_protocol(SmbDialect::Smb202)
            .max_protocol(SmbDialect::Smb311)
            .one_share_per_server(true)
            .case_sensitive(false)
            .no_auto_anonymous_login(!config.credentials.username.is_empty());
        let client = SmbClient::new(credentials, options).map_err(smb_error)?;
        Ok(Self {
            config,
            location,
            client: Arc::new(client),
        })
    }

    fn full_path(&self, relative: &str) -> String {
        smb_path(&format!("{}{relative}", self.location.root))
    }

    fn crawl(&self, emitter: &mut Emitter<'_>, cancel: &CancelToken) -> Result<Vec<FileEntry>> {
        let mut queue = VecDeque::from([String::new()]);
        let mut seen = HashSet::new();
        let mut files = Vec::new();
        let mut folders = 0_u64;
        while let Some(dir) = queue.pop_front() {
            cancel.check()?;
            if !seen.insert(dir.clone()) {
                continue;
            }
            let listing = self
                .client
                .list_dirplus(self.full_path(&dir))
                .map_err(smb_error)?;
            for entry in listing {
                let name = entry.name();
                if name == "." || name == ".." || name.is_empty() {
                    continue;
                }
                let relative = format!("{dir}/{name}");
                match entry.get_type() {
                    SmbDirentType::Dir => queue.push_back(relative),
                    SmbDirentType::File if files::is_relevant(name) => files.push(FileEntry {
                        id: relative.clone(),
                        path: relative,
                        size: Some(entry.size),
                        modified: system_time_unix(entry.mtime),
                    }),
                    _ => {}
                }
            }
            folders += 1;
            emitter.progress(SyncPhase::Files, folders, None);
        }
        Ok(files)
    }

    fn read_small(&self, relative: &str) -> Result<Vec<u8>> {
        let reader = SmbReader::open(Arc::clone(&self.client), self.full_path(relative))?;
        if reader.len > MAX_TEXT_FILE {
            return Err(ProviderError::protocol(format!("{relative} is too large")));
        }
        let mut bytes = Vec::new();
        reader.take(MAX_TEXT_FILE + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_TEXT_FILE {
            return Err(ProviderError::protocol(format!("{relative} is too large")));
        }
        Ok(bytes)
    }

    fn read_text(&self, relative: &str) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.read_small(relative)?).into_owned())
    }
}

impl Provider for Smb {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Smb
    }

    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            incremental_sync: true,
            playlists: true,
            lyrics: true,
            ..Capabilities::default()
        }
    }

    fn test_connection(&self) -> Result<ServerInfo> {
        let root = if self.location.root.is_empty() {
            "/".to_owned()
        } else {
            self.full_path("")
        };
        let stat = self.client.stat(&root).map_err(smb_error)?;
        if !stat.mode.is_dir() {
            return Err(ProviderError::protocol("the SMB path is not a folder"));
        }
        Ok(ServerInfo {
            name: format!("{}/{}", self.location.server, self.location.share),
            version: self.client.get_version().ok(),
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

    fn stream(&self, _track_id: &str, _options: &StreamOptions) -> Result<StreamSource> {
        Err(ProviderError::unsupported(
            ProviderKind::Smb,
            "HTTP streaming",
        ))
    }

    fn open_stream(
        &self,
        track_id: &str,
        _options: &StreamOptions,
    ) -> Result<Box<dyn RemoteReader>> {
        Ok(Box::new(SmbReader::open(
            Arc::clone(&self.client),
            self.full_path(track_id),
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
        // File shares cannot transcode: every download is the original file.
        let mut reader = SmbReader::open(Arc::clone(&self.client), self.full_path(track_id))?;
        let total = Some(reader.len);
        copy_to_file(&mut reader, dest, total, progress, cancel)
    }

    fn cover_art(&self, _cover_id: &str, _size: Option<u32>) -> Result<StreamSource> {
        Err(ProviderError::unsupported(
            ProviderKind::Smb,
            "cover art URLs (use cover_art_bytes)",
        ))
    }

    fn cover_art_bytes(&self, cover_id: &str, _size: Option<u32>) -> Result<Vec<u8>> {
        self.read_small(cover_id)
    }

    fn lyrics(&self, track: &RemoteTrack) -> Result<Option<Lyrics>> {
        files::sidecar_lyrics(track, &|path| self.read_text(path))
    }
}

enum Command {
    Read(usize),
    Seek(SeekFrom),
}

enum Reply {
    Read(io::Result<Vec<u8>>),
    Seek(io::Result<u64>),
}

/// Seekable reader over a remote SMB file.
///
/// libsmbclient file handles borrow their client, so a worker thread owns the handle and serves
/// read and seek requests; the thread ends when the reader is dropped.
pub struct SmbReader {
    commands: Sender<Command>,
    replies: Receiver<Reply>,
    len: u64,
    path: String,
}

impl fmt::Debug for SmbReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SmbReader")
            .field("path", &self.path)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl SmbReader {
    fn open(client: Arc<SmbClient>, path: String) -> Result<Self> {
        let len = client.stat(&path).map_err(smb_error)?.size;
        let (command_tx, command_rx) = mpsc::channel::<Command>();
        let (reply_tx, reply_rx) = mpsc::channel::<Reply>();
        let (open_tx, open_rx) = mpsc::channel::<Result<()>>();
        let thread_path = path.clone();
        thread::Builder::new()
            .name("smb-reader".into())
            .spawn(move || serve(&client, &thread_path, &command_rx, &reply_tx, &open_tx))
            .map_err(ProviderError::Io)?;
        open_rx
            .recv()
            .map_err(|_| ProviderError::Network("SMB reader thread exited".into()))??;
        Ok(Self {
            commands: command_tx,
            replies: reply_rx,
            len,
            path,
        })
    }

    fn request(&self, command: Command) -> io::Result<Reply> {
        let gone = || io::Error::new(io::ErrorKind::BrokenPipe, "SMB reader thread exited");
        self.commands.send(command).map_err(|_| gone())?;
        self.replies.recv().map_err(|_| gone())
    }
}

fn serve(
    client: &SmbClient,
    path: &str,
    commands: &Receiver<Command>,
    replies: &Sender<Reply>,
    opened: &Sender<Result<()>>,
) {
    let mut file = match client.open_with(path, SmbOpenOptions::default().read(true)) {
        Ok(file) => {
            // The opener waits for this message; if it is gone there is nobody to serve.
            if opened.send(Ok(())).is_err() {
                return;
            }
            file
        }
        Err(error) => {
            drop(opened.send(Err(smb_error(error))));
            return;
        }
    };
    while let Ok(command) = commands.recv() {
        let reply = match command {
            Command::Read(len) => {
                let mut buffer = vec![0_u8; len];
                Reply::Read(file.read(&mut buffer).map(|read| {
                    buffer.truncate(read);
                    buffer
                }))
            }
            Command::Seek(position) => Reply::Seek(file.seek(position)),
        };
        if replies.send(reply).is_err() {
            return;
        }
    }
}

impl Read for SmbReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self.request(Command::Read(buf.len()))? {
            Reply::Read(result) => {
                let data = result?;
                buf[..data.len()].copy_from_slice(&data);
                Ok(data.len())
            }
            Reply::Seek(_) => Err(io::Error::other("SMB reader protocol mismatch")),
        }
    }
}

impl Seek for SmbReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self.request(Command::Seek(position))? {
            Reply::Seek(result) => result,
            Reply::Read(_) => Err(io::Error::other("SMB reader protocol mismatch")),
        }
    }
}

impl RemoteReader for SmbReader {
    fn byte_len(&self) -> Option<u64> {
        Some(self.len)
    }

    fn is_seekable(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_locations() {
        let location = parse_location("smb://nas/media/Music/").unwrap();
        assert_eq!(location.server, "nas");
        assert_eq!(location.share, "media");
        assert_eq!(location.root, "/Music");
        assert_eq!(parse_location("smb://nas/media").unwrap().root, "");
        assert!(parse_location("smb://nas").is_err());
        assert!(parse_location("http://nas/media").is_err());
    }

    #[test]
    fn escapes_percent() {
        assert_eq!(smb_path("/100% Hits/a.mp3"), "/100%25 Hits/a.mp3");
    }
}
