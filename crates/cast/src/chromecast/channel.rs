//! The TLS connection to a Cast device and its I/O thread.
//!
//! One worker thread owns the TLS stream. It writes queued outgoing messages, answers
//! `PING`s, sends its own heartbeat, and routes replies to waiting requests by
//! `requestId`. Unsolicited status broadcasts are cached for later inspection.

// Rust guideline compliant 2026-10-09

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};

use super::message::{CastMessage, take_frame};
use super::protocol::{NS_CONNECTION, NS_HEARTBEAT, RECEIVER_ID, SENDER_ID};
use crate::error::{Error, Result};

/// Interval between our heartbeat `PING`s; Cast devices drop silent senders after ~10 s.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// The connection is considered dead after this long without any incoming message.
const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(20);
/// Read timeout of the worker loop; bounds the latency of outgoing messages.
const POLL_INTERVAL: Duration = Duration::from_millis(30);

/// Accepts the device's self-signed certificate while still verifying handshake signatures.
///
/// Cast devices present certificates that are not chained to a web PKI root and carry no
/// usable host name, so certificate-path validation is impossible. Device authenticity
/// would require the optional Cast device-auth challenge, which senders such as this one
/// skip; the TLS session still encrypts the LAN traffic.
#[derive(Debug)]
struct CastCertVerifier {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for CastCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

fn tls_config() -> Result<Arc<ClientConfig>> {
    // Cast receivers do not offer post-quantum key exchange, so ring's classic groups suffice
    // and avoid aws-lc-rs's C toolchain requirement.
    #[expect(
        deprecated,
        reason = "post-quantum key exchange is irrelevant for Cast receivers"
    )]
    let provider = rustls::crypto::ring::default_provider();
    let algorithms = provider.signature_verification_algorithms;
    let config = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(CastCertVerifier { algorithms }))
        .with_no_client_auth();
    Ok(Arc::new(config))
}

#[derive(Debug, Default)]
struct Shared {
    pending: Mutex<HashMap<u64, Sender<Value>>>,
    closed_transports: Mutex<Vec<String>>,
    closed: AtomicBool,
    stop: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A panic in the worker leaves plain data behind; the cached values stay usable.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A CASTV2 connection with request/response correlation.
#[derive(Debug)]
pub(crate) struct Channel {
    outgoing: Sender<CastMessage>,
    shared: Arc<Shared>,
    next_id: AtomicU64,
    worker: Option<JoinHandle<()>>,
}

impl Channel {
    /// Connects to a Cast device, completes the TLS handshake and opens `receiver-0`.
    pub fn connect(addr: SocketAddr, timeout: Duration) -> Result<Self> {
        let tcp = TcpStream::connect_timeout(&addr, timeout)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(timeout))?;
        tcp.set_write_timeout(Some(timeout))?;
        let connection =
            ClientConnection::new(tls_config()?, ServerName::IpAddress(addr.ip().into()))?;
        let mut stream = StreamOwned::new(connection, tcp);
        while stream.conn.is_handshaking() {
            stream
                .conn
                .complete_io(&mut stream.sock)
                .map_err(|e| Error::tls(e.to_string()))?;
        }
        stream.sock.set_read_timeout(Some(POLL_INTERVAL))?;
        let shared = Arc::new(Shared::default());
        let (outgoing, incoming) = mpsc::channel();
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("cast-channel".to_owned())
            .spawn(move || run(stream, &incoming, &worker_shared))?;
        let channel = Self {
            outgoing,
            shared,
            next_id: AtomicU64::new(1),
            worker: Some(worker),
        };
        channel.send(NS_CONNECTION, RECEIVER_ID, &json!({ "type": "CONNECT" }))?;
        Ok(channel)
    }

    /// Sends a message without waiting for a reply.
    pub fn send(&self, namespace: &str, destination: &str, payload: &Value) -> Result<()> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(Error::closed());
        }
        let message = CastMessage::text(SENDER_ID, destination, namespace, payload.to_string());
        self.outgoing.send(message).map_err(|_| Error::closed())
    }

    /// Sends a request and waits up to `timeout` for the reply with the same `requestId`.
    pub fn request(
        &self,
        namespace: &str,
        destination: &str,
        mut payload: Value,
        timeout: Duration,
    ) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        payload["requestId"] = json!(id);
        let (reply_tx, reply_rx) = mpsc::channel();
        lock(&self.shared.pending).insert(id, reply_tx);
        if let Err(e) = self.send(namespace, destination, &payload) {
            lock(&self.shared.pending).remove(&id);
            return Err(e);
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(reply) => Ok(reply),
            Err(RecvTimeoutError::Timeout) => {
                lock(&self.shared.pending).remove(&id);
                Err(Error::timeout(format!("no reply to {}", payload["type"])))
            }
            Err(RecvTimeoutError::Disconnected) => Err(Error::closed()),
        }
    }

    /// Returns true once the connection is gone.
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
    }

    /// Returns true if the device closed the virtual connection to `transport_id`.
    pub fn transport_closed(&self, transport_id: &str) -> bool {
        lock(&self.shared.closed_transports)
            .iter()
            .any(|t| t == transport_id)
    }

    /// Forgets a closed transport, e.g. before reconnecting to a relaunched app.
    pub fn reset_transport(&self, transport_id: &str) {
        lock(&self.shared.closed_transports).retain(|t| t != transport_id);
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        let _ = self.send(NS_CONNECTION, RECEIVER_ID, &json!({ "type": "CLOSE" }));
        self.shared.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

type TlsStream = StreamOwned<ClientConnection, TcpStream>;

fn write_message(stream: &mut TlsStream, message: &CastMessage) -> io::Result<()> {
    stream.write_all(&message.to_frame())?;
    stream.flush()
}

fn run(mut stream: TlsStream, incoming: &mpsc::Receiver<CastMessage>, shared: &Shared) {
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 16 * 1024];
    let mut last_ping = Instant::now();
    let mut last_rx = Instant::now();
    let result: Result<()> = (|| loop {
        if shared.stop.load(Ordering::Acquire) {
            // Flush a final CLOSE queued by Drop before leaving.
            while let Ok(message) = incoming.try_recv() {
                write_message(&mut stream, &message)?;
            }
            return Ok(());
        }
        loop {
            match incoming.try_recv() {
                Ok(message) => write_message(&mut stream, &message)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        }
        if last_ping.elapsed() >= HEARTBEAT_INTERVAL {
            let ping =
                CastMessage::text(SENDER_ID, RECEIVER_ID, NS_HEARTBEAT, r#"{"type":"PING"}"#);
            write_message(&mut stream, &ping)?;
            last_ping = Instant::now();
        }
        if last_rx.elapsed() >= HEARTBEAT_TIMEOUT {
            return Err(Error::timeout("Cast device stopped answering heartbeats"));
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(Error::closed()),
            Ok(n) => {
                last_rx = Instant::now();
                buffer.extend_from_slice(&chunk[..n]);
                while let Some(message) = take_frame(&mut buffer)? {
                    dispatch(&mut stream, &message, shared)?;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.into()),
        }
    })();
    drop(result);
    shared.closed.store(true, Ordering::Release);
    // Dropping the senders wakes every waiting request with a "closed" error.
    lock(&shared.pending).clear();
}

fn dispatch(stream: &mut TlsStream, message: &CastMessage, shared: &Shared) -> Result<()> {
    let Some(text) = message.text_payload() else {
        return Ok(());
    };
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return Ok(());
    };
    let kind = payload["type"].as_str().unwrap_or_default();
    if message.namespace == NS_HEARTBEAT && kind == "PING" {
        let pong = CastMessage::text(
            SENDER_ID,
            &message.source,
            NS_HEARTBEAT,
            r#"{"type":"PONG"}"#,
        );
        write_message(stream, &pong)?;
        return Ok(());
    }
    if message.namespace == NS_CONNECTION && kind == "CLOSE" {
        if message.source == RECEIVER_ID {
            return Err(Error::closed());
        }
        lock(&shared.closed_transports).push(message.source.clone());
        return Ok(());
    }
    if let Some(id) = payload["requestId"].as_u64().filter(|id| *id != 0)
        && let Some(waiter) = lock(&shared.pending).remove(&id)
    {
        // The requester may have timed out already; a dropped receiver is fine.
        let _ = waiter.send(payload);
    }
    Ok(())
}

/// Checks that the rustls ring provider is usable (used by tests).
#[cfg(test)]
pub(crate) fn provider_available() -> bool {
    #[expect(deprecated, reason = "matches the provider used by tls_config")]
    let provider: rustls::crypto::CryptoProvider = rustls::crypto::ring::default_provider();
    !provider.cipher_suites.is_empty() && tls_config().is_ok()
}

#[cfg(test)]
mod tests {
    #[test]
    fn tls_config_builds() {
        assert!(super::provider_available());
    }
}
