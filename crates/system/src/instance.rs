//! Single instance: a second launch hands its arguments to the running Overture.
//!
//! [`acquire`] either makes this process the primary instance, listening for
//! later launches, or forwards the launch to the running primary and tells
//! the caller to exit. On Unix the channel is a socket in
//! [`crate::runtime_dir`]; elsewhere it is a loopback TCP port written,
//! together with a random token, to a private file there.
//!
//! Command line understood by [`LaunchArgs::parse`]: `--play-pause`,
//! `--play`, `--pause`, `--next`, `--previous`, `--stop`, `--show`,
//! `--background`, `--quit`, and any number of files, folders or URLs to play.

// Rust guideline compliant 2026-10-09

use std::{
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::paths;

/// How long either side waits on the other before giving up.
const TIMEOUT: Duration = Duration::from_secs(3);
/// Longest launch message accepted, 1 MiB; enough for thousands of paths.
const MAX_MESSAGE: u64 = 1024 * 1024;

/// A transport action asked for on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchAction {
    /// `--play-pause`.
    PlayPause,
    /// `--play`.
    Play,
    /// `--pause`.
    Pause,
    /// `--next`.
    Next,
    /// `--previous`.
    Previous,
    /// `--stop`.
    Stop,
    /// `--quit`.
    Quit,
}

/// What a launch asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchArgs {
    /// Transport actions, in order.
    pub actions: Vec<LaunchAction>,
    /// Absolute paths or URLs to play, in order.
    pub open: Vec<String>,
    /// Whether to bring the window forward. Set by `--show`, and implied by a
    /// launch with no actions so double-clicking the app shows it.
    pub show: bool,
    /// Whether to start resident in the background without opening a window.
    pub background: bool,
    /// Arguments that were not understood, for the caller to report.
    pub unknown: Vec<String>,
}

impl LaunchArgs {
    /// Parses command-line arguments, without the program name.
    ///
    /// Relative paths are made absolute against `cwd`, since the primary
    /// instance may run in another folder. Arguments after `--` are
    /// always paths.
    #[must_use]
    pub fn parse(args: impl IntoIterator<Item = String>, cwd: &Path) -> Self {
        let mut parsed = Self::default();
        let mut only_paths = false;
        for arg in args {
            if !only_paths && arg.starts_with("--") {
                match arg.as_str() {
                    "--" => only_paths = true,
                    "--play-pause" | "--toggle" => parsed.actions.push(LaunchAction::PlayPause),
                    "--play" => parsed.actions.push(LaunchAction::Play),
                    "--pause" => parsed.actions.push(LaunchAction::Pause),
                    "--next" => parsed.actions.push(LaunchAction::Next),
                    "--previous" | "--prev" => parsed.actions.push(LaunchAction::Previous),
                    "--stop" => parsed.actions.push(LaunchAction::Stop),
                    "--quit" => parsed.actions.push(LaunchAction::Quit),
                    "--show" => parsed.show = true,
                    "--background" => parsed.background = true,
                    _ => parsed.unknown.push(arg),
                }
                continue;
            }
            if arg.is_empty() {
                continue;
            }
            if is_url(&arg) {
                parsed.open.push(arg);
            } else {
                let path = Path::new(&arg);
                let absolute = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    cwd.join(path)
                };
                parsed.open.push(absolute.to_string_lossy().into_owned());
            }
        }
        if parsed.actions.is_empty() && !parsed.background {
            parsed.show = true;
        }
        parsed
    }
}

/// Whether `text` looks like `scheme://...` rather than a path.
fn is_url(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() > 1
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    })
}

/// The result of [`acquire`].
#[derive(Debug)]
pub enum Instance {
    /// This process is the primary instance; later launches arrive on it.
    Primary(PrimaryInstance),
    /// Another instance is running and received the arguments; exit now.
    Secondary,
}

/// The listening side of the primary instance; dropping it stops listening.
#[derive(Debug)]
pub struct PrimaryInstance {
    /// Arguments of later launches, in arrival order.
    pub launches: async_channel::Receiver<LaunchArgs>,
    listener: Option<JoinHandle<()>>,
    stop: Box<dyn Stop>,
}

/// Ends a listener thread and removes its files.
trait Stop: std::fmt::Debug + Send {
    fn stop(&self);
}

impl Drop for PrimaryInstance {
    fn drop(&mut self) {
        self.stop.stop();
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}

/// Becomes the primary instance or forwards `args` to the running one.
///
/// `wake` is called each time a later launch arrives.
///
/// # Errors
///
/// Returns an error when neither listening nor forwarding works, for example
/// when the runtime folder is not writable.
pub fn acquire(args: &LaunchArgs, wake: impl Fn() + Send + 'static) -> io::Result<Instance> {
    #[cfg(unix)]
    {
        unix::acquire(&paths::runtime_dir().join("overture.sock"), args, wake)
    }
    #[cfg(not(unix))]
    {
        tcp::acquire(&paths::runtime_dir().join("overture.port"), args, wake)
    }
}

/// Reads one launch message from `stream` and acknowledges it.
fn receive<S: io::Read + Write>(stream: S, expected_token: Option<&str>) -> Option<LaunchArgs> {
    let mut reader = BufReader::new(io::Read::take(stream, MAX_MESSAGE));
    if let Some(expected) = expected_token {
        let mut token = String::new();
        reader.read_line(&mut token).ok()?;
        if !crate::random::constant_time_eq(token.trim_end().as_bytes(), expected.as_bytes()) {
            return None;
        }
    }
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let args = serde_json::from_str(line.trim_end()).ok()?;
    let mut stream = reader.into_inner().into_inner();
    let _ = stream.write_all(b"ok\n");
    let _ = stream.flush();
    Some(args)
}

/// Sends `args` over `stream` and waits for the acknowledgement.
fn send<S: io::Read + Write>(
    mut stream: S,
    token: Option<&str>,
    args: &LaunchArgs,
) -> io::Result<()> {
    let mut message = Vec::new();
    if let Some(token) = token {
        message.extend_from_slice(token.as_bytes());
        message.push(b'\n');
    }
    serde_json::to_writer(&mut message, args).map_err(io::Error::other)?;
    message.push(b'\n');
    stream.write_all(&message)?;
    stream.flush()?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    if reply.trim_end() == "ok" {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the running instance did not acknowledge",
        ))
    }
}

/// Forwards each received launch to `sender` and wakes the app.
fn deliver(sender: &async_channel::Sender<LaunchArgs>, wake: &dyn Fn(), args: LaunchArgs) {
    if sender.try_send(args).is_ok() {
        wake();
    }
}

#[cfg(unix)]
mod unix {
    use std::{
        fs, io,
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use super::{Instance, LaunchArgs, PrimaryInstance, Stop, TIMEOUT, deliver, receive, send};

    #[derive(Debug)]
    struct UnixStop {
        path: PathBuf,
        stopping: Arc<AtomicBool>,
    }

    impl Stop for UnixStop {
        fn stop(&self) {
            self.stopping.store(true, Ordering::SeqCst);
            // Wake the blocking accept with a throwaway connection.
            let _ = UnixStream::connect(&self.path);
            let _ = fs::remove_file(&self.path);
        }
    }

    pub(super) fn acquire(
        path: &Path,
        args: &LaunchArgs,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Instance> {
        // Two attempts cover a race where another launch binds between our
        // failed connect and our bind.
        for _ in 0..2 {
            if let Ok(stream) = UnixStream::connect(path) {
                stream.set_read_timeout(Some(TIMEOUT))?;
                stream.set_write_timeout(Some(TIMEOUT))?;
                send(stream, None, args)?;
                return Ok(Instance::Secondary);
            }
            // Nobody answers: any socket file left there is stale.
            let _ = fs::remove_file(path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            match UnixListener::bind(path) {
                Ok(listener) => {
                    return Ok(Instance::Primary(listen(
                        listener,
                        path.to_path_buf(),
                        wake,
                    )?));
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "another instance is starting",
        ))
    }

    fn listen(
        listener: UnixListener,
        path: PathBuf,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<PrimaryInstance> {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let (sender, launches) = async_channel::unbounded();
        let stopping = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("overture-instance".into())
            .spawn({
                let stopping = Arc::clone(&stopping);
                move || {
                    for stream in listener.incoming() {
                        if stopping.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(stream) = stream else { continue };
                        let _ = stream.set_read_timeout(Some(TIMEOUT));
                        let _ = stream.set_write_timeout(Some(TIMEOUT));
                        if let Some(args) = receive(stream, None) {
                            deliver(&sender, &wake, args);
                        }
                    }
                }
            })?;
        Ok(PrimaryInstance {
            launches,
            listener: Some(thread),
            stop: Box::new(UnixStop { path, stopping }),
        })
    }
}

/// The loopback TCP channel, used where Unix sockets are unavailable.
#[cfg_attr(
    unix,
    allow(dead_code, reason = "used on non-Unix targets and in tests")
)]
mod tcp {
    use std::{
        fs, io,
        net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use super::{Instance, LaunchArgs, PrimaryInstance, Stop, TIMEOUT, deliver, receive, send};
    use crate::fsutil;

    #[derive(Debug)]
    struct TcpStop {
        address: SocketAddr,
        file: PathBuf,
        stopping: Arc<AtomicBool>,
    }

    impl Stop for TcpStop {
        fn stop(&self) {
            self.stopping.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect_timeout(&self.address, TIMEOUT);
            let _ = fs::remove_file(&self.file);
        }
    }

    /// Reads the port and token the primary wrote.
    fn read_file(file: &Path) -> Option<(u16, String)> {
        let text = fs::read_to_string(file).ok()?;
        let (port, token) = text.trim().split_once(' ')?;
        Some((port.parse().ok()?, token.to_owned()))
    }

    pub(super) fn acquire(
        file: &Path,
        args: &LaunchArgs,
        wake: impl Fn() + Send + 'static,
    ) -> io::Result<Instance> {
        if let Some((port, token)) = read_file(file) {
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            if let Ok(stream) = TcpStream::connect_timeout(&address, TIMEOUT) {
                stream.set_read_timeout(Some(TIMEOUT))?;
                stream.set_write_timeout(Some(TIMEOUT))?;
                if send(stream, Some(&token), args).is_ok() {
                    return Ok(Instance::Secondary);
                }
            }
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        // The token keeps other local users' programs from injecting launches.
        let token = crate::random::token(16);
        fsutil::write_private(file, format!("{} {token}\n", address.port()).as_bytes())?;
        let (sender, launches) = async_channel::unbounded();
        let stopping = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("overture-instance".into())
            .spawn({
                let stopping = Arc::clone(&stopping);
                move || {
                    for stream in listener.incoming() {
                        if stopping.load(Ordering::SeqCst) {
                            break;
                        }
                        let Ok(stream) = stream else { continue };
                        let _ = stream.set_read_timeout(Some(TIMEOUT));
                        let _ = stream.set_write_timeout(Some(TIMEOUT));
                        if let Some(args) = receive(stream, Some(&token)) {
                            deliver(&sender, &wake, args);
                        }
                    }
                }
            })?;
        Ok(Instance::Primary(PrimaryInstance {
            launches,
            listener: Some(thread),
            stop: Box::new(TcpStop {
                address,
                file: file.to_path_buf(),
                stopping,
            }),
        }))
    }
}

/// The default runtime path of the instance channel, for diagnostics.
#[must_use]
pub fn channel_path() -> PathBuf {
    let name = if cfg!(unix) {
        "overture.sock"
    } else {
        "overture.port"
    };
    paths::runtime_dir().join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn parses_actions_and_paths() {
        let cwd = Path::new("/home/me");
        let args = LaunchArgs::parse(
            strings(&[
                "--next",
                "song.flac",
                "/abs/a.mp3",
                "https://x/y.ogg",
                "--bogus",
                "--",
                "--odd",
            ]),
            cwd,
        );
        assert_eq!(args.actions, vec![LaunchAction::Next]);
        assert_eq!(
            args.open,
            vec![
                "/home/me/song.flac".to_owned(),
                "/abs/a.mp3".to_owned(),
                "https://x/y.ogg".to_owned(),
                "/home/me/--odd".to_owned(),
            ]
        );
        assert_eq!(args.unknown, vec!["--bogus".to_owned()]);
        assert!(!args.show);
        assert!(LaunchArgs::parse(Vec::new(), cwd).show);
        assert!(LaunchArgs::parse(strings(&["--pause", "--show"]), cwd).show);
        let bg = LaunchArgs::parse(strings(&["--background"]), cwd);
        assert!(bg.background);
        assert!(!bg.show);
        let quit = LaunchArgs::parse(strings(&["--quit"]), cwd);
        assert_eq!(quit.actions, vec![LaunchAction::Quit]);
        assert!(!quit.show);
    }

    #[test]
    fn urls_are_told_from_paths() {
        assert!(is_url("http://a"));
        assert!(is_url("smb+x://a"));
        assert!(!is_url("C://x"));
        assert!(!is_url("/a://b"));
        assert!(!is_url("plain"));
    }

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ov-{}-{name}", crate::random::token(4)))
    }

    fn check_forwarding(acquire: impl Fn(&LaunchArgs) -> io::Result<Instance>) {
        let first = LaunchArgs::default();
        let Instance::Primary(primary) = acquire(&first).unwrap() else {
            panic!("the first launch must become primary");
        };
        let second = LaunchArgs {
            actions: vec![LaunchAction::PlayPause],
            open: vec!["/x.flac".to_owned()],
            ..LaunchArgs::default()
        };
        assert!(matches!(acquire(&second).unwrap(), Instance::Secondary));
        let received = primary.launches.recv_blocking().unwrap();
        assert_eq!(received, second);
        drop(primary);
        // After the primary exits, the next launch takes over.
        assert!(matches!(acquire(&first).unwrap(), Instance::Primary(_)));
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_forwards_launches() {
        let path = temp_path("sock");
        check_forwarding(|args| unix::acquire(&path, args, || {}));
        // A stale socket file from a crashed run does not block startup.
        let stale = temp_path("stale");
        drop(std::os::unix::net::UnixListener::bind(&stale).unwrap());
        assert!(matches!(
            unix::acquire(&stale, &LaunchArgs::default(), || {}).unwrap(),
            Instance::Primary(_)
        ));
    }

    #[test]
    fn tcp_forwards_launches_with_a_token() {
        let file = temp_path("port");
        check_forwarding(|args| tcp::acquire(&file, args, || {}));
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn tcp_rejects_wrong_tokens() {
        let file = temp_path("port-token");
        let Instance::Primary(primary) =
            tcp::acquire(&file, &LaunchArgs::default(), || {}).unwrap()
        else {
            panic!("must become primary");
        };
        let text = std::fs::read_to_string(&file).unwrap();
        let port: u16 = text.split(' ').next().unwrap().parse().unwrap();
        let stream = std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        assert!(send(stream, Some("wrong"), &LaunchArgs::default()).is_err());
        assert!(primary.launches.try_recv().is_err());
    }
}
