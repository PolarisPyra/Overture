//! SSDP (Simple Service Discovery Protocol) search for UPnP devices.
//!
//! A control point multicasts an `M-SEARCH` request to `239.255.255.250:1900` and
//! devices answer by unicast with an HTTP-like response whose `LOCATION` header points to
//! their device description. Responses arrive within `MX` seconds.

// Rust guideline compliant 2026-10-09

use std::collections::HashSet;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::{Duration, Instant};

/// The SSDP IPv4 multicast group and port.
pub const MULTICAST_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

/// Search target of UPnP AV media renderers.
pub const ST_MEDIA_RENDERER: &str = "urn:schemas-upnp-org:device:MediaRenderer:1";

/// Search target of Sonos zone players.
pub const ST_ZONE_PLAYER: &str = "urn:schemas-upnp-org:device:ZonePlayer:1";

/// Multicast TTL recommended by UPnP Device Architecture 1.1; keeps searches on the LAN.
const MULTICAST_TTL: u32 = 2;

/// Builds an `M-SEARCH` request for `search_target` with an `MX` of `mx_secs`.
#[must_use]
pub fn search_request(search_target: &str, mx_secs: u32) -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: {mx_secs}\r\nST: {search_target}\r\nUSER-AGENT: Linux UPnP/1.1 Overture/{}\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    )
}

/// A parsed SSDP search response or `NOTIFY` announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsdpResponse {
    /// URL of the device description.
    pub location: String,
    /// Search target (`ST`) or notification type (`NT`).
    pub search_target: String,
    /// Unique service name, `uuid:<udn>::<type>`.
    pub usn: String,
    /// The `SERVER` header.
    pub server: Option<String>,
    /// How long the announcement stays valid (`CACHE-CONTROL: max-age`).
    pub max_age: Option<Duration>,
    /// `NTS` of a `NOTIFY` (`ssdp:alive` or `ssdp:byebye`).
    pub notification: Option<String>,
}

impl SsdpResponse {
    /// The device UUID from the USN, without the `uuid:` prefix.
    #[must_use]
    pub fn uuid(&self) -> Option<&str> {
        let rest = self.usn.strip_prefix("uuid:")?;
        Some(rest.split("::").next().unwrap_or(rest))
    }
}

/// Parses an SSDP datagram; returns `None` for requests, errors and incomplete messages.
#[must_use]
pub fn parse_response(datagram: &str) -> Option<SsdpResponse> {
    let mut lines = datagram.split("\r\n").flat_map(|l| l.split('\n'));
    let first = lines.next()?.trim();
    let is_response = first.starts_with("HTTP/") && first.split_whitespace().nth(1) == Some("200");
    let is_notify = first.starts_with("NOTIFY ");
    if !is_response && !is_notify {
        return None;
    }
    let mut location = None;
    let mut target = None;
    let mut usn = None;
    let mut server = None;
    let mut max_age = None;
    let mut nts = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().to_owned();
        match name.trim().to_ascii_uppercase().as_str() {
            "LOCATION" => location = Some(value),
            "ST" | "NT" => target = Some(value),
            "USN" => usn = Some(value),
            "SERVER" => server = Some(value),
            "NTS" => nts = Some(value),
            "CACHE-CONTROL" => {
                max_age = value.split(',').find_map(|d| {
                    let (k, v) = d.split_once('=')?;
                    (k.trim().eq_ignore_ascii_case("max-age"))
                        .then(|| v.trim().parse().ok().map(Duration::from_secs))?
                });
            }
            _ => {}
        }
    }
    let is_byebye = nts.as_deref() == Some("ssdp:byebye");
    Some(SsdpResponse {
        // A byebye carries no LOCATION.
        location: if is_byebye {
            location.unwrap_or_default()
        } else {
            location?
        },
        search_target: target?,
        usn: usn?,
        server,
        max_age,
        notification: nts,
    })
}

/// Multicasts `M-SEARCH` requests for each target and collects responses for `wait`.
///
/// Each request is sent twice, as UDP multicast is lossy. Responses are de-duplicated by
/// `(USN, LOCATION)`.
///
/// # Errors
///
/// Returns an error when the UDP socket cannot be created or no request can be sent.
pub fn search(targets: &[&str], wait: Duration) -> io::Result<Vec<SsdpResponse>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_multicast_ttl_v4(MULTICAST_TTL)?;
    let mx = u32::try_from(wait.as_secs().clamp(1, 5)).unwrap_or(1);
    let destination = SocketAddr::V4(MULTICAST_ADDR);
    let mut sent = 0;
    let mut last_error = None;
    for _ in 0..2 {
        for target in targets {
            match socket.send_to(search_request(target, mx).as_bytes(), destination) {
                Ok(_) => sent += 1,
                Err(e) => last_error = Some(e),
            }
        }
    }
    if sent == 0 {
        return Err(last_error.unwrap_or_else(|| io::Error::other("no search target given")));
    }
    let deadline = Instant::now() + wait;
    let mut seen = HashSet::new();
    let mut responses = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        socket.set_read_timeout(Some(deadline - now))?;
        match socket.recv_from(&mut buf) {
            Ok((n, _)) => {
                let text = String::from_utf8_lossy(&buf[..n]);
                if let Some(response) = parse_response(&text)
                    && seen.insert((response.usn.clone(), response.location.clone()))
                {
                    responses.push(response);
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(responses)
}
