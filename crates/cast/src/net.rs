//! Network helpers: picking the local address a renderer can reach.

// Rust guideline compliant 2026-10-09

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

/// Returns the local interface address the OS would use to reach `remote`.
///
/// A UDP socket is "connected" to the remote address, which makes the kernel run a
/// route lookup without sending any packet; the socket's local address is then the
/// address of the outgoing interface. Use it as the host part of media URLs handed to
/// a renderer, so the renderer fetches from an address on its own network.
///
/// # Errors
///
/// Returns an error when there is no route to `remote`.
pub fn local_addr_for(remote: IpAddr) -> io::Result<IpAddr> {
    let bind: SocketAddr = match remote {
        IpAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        IpAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(bind)?;
    // The discard port: nothing is ever sent, only the route lookup matters.
    socket.connect((remote, 9))?;
    Ok(socket.local_addr()?.ip())
}

/// Extracts the host IP address from an `http://host:port/...` URL.
#[must_use]
pub fn url_host(url: &str) -> Option<IpAddr> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next()?.parse().ok();
    }
    authority.split(':').next()?.parse().ok()
}

/// Extracts the port from an `http://host:port/...` URL, defaulting to 80.
#[must_use]
pub fn url_port(url: &str) -> u16 {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    let after_host = authority.rsplit_once(']').map_or(authority, |(_, p)| p);
    after_host
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse().ok())
        .unwrap_or(80)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_routes_through_loopback() {
        let ip = local_addr_for(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
        assert!(ip.is_loopback());
    }

    #[test]
    fn url_parts() {
        assert_eq!(
            url_host("http://192.168.1.5:1400/xml/device.xml"),
            "192.168.1.5".parse().ok()
        );
        assert_eq!(url_port("http://192.168.1.5:1400/xml/device.xml"), 1400);
        assert_eq!(url_port("http://192.168.1.5/x"), 80);
        assert_eq!(url_host("http://[fe80::1]:8080/"), "fe80::1".parse().ok());
        assert_eq!(url_port("http://[fe80::1]:8080/"), 8080);
    }
}
