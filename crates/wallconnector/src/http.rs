//! The one way this crate talks to the network: plain HTTP/1.1 `GET` of one of the four [`Read`]s, to the address an
//! admin named, on the owner's own network.
//!
//! **Plain HTTP.** The Wall Connector serves its API on port 80 only, with no TLS and no sign-in. That is acceptable
//! here because nothing secret is sent: no password, token or cookie, only the path (a fixed one) and a fixed
//! User-Agent. What comes back can be read by anyone on that network (as it can from the connector itself), so it
//! carries nothing more than the connector shows to every device there.
//!
//! **Only the owner's network.** The name is looked up, and every address it gives must be private, link-local,
//! loopback or unique-local ([`local`]); a name that leads anywhere on the internet is refused
//! ([`HttpError::NotLocal`]), so the setting cannot be used to make this server fetch from the internet. The
//! connection goes to the addresses checked, not a second look-up: each in turn until one takes it (a name may give
//! an IPv6 address the device does not listen on before its IPv4 one, as `localhost` gives `::1` first on many
//! machines).
//!
//! **Caps.** A timeout to connect and one for the whole request, at most [`CAP`] bytes read, and no redirect followed
//! (hyper never follows one: a 3xx is [`HttpError::Redirect`]). No cookies, no keep-alive: a connection per read.
//!
//! Errors say what failed in a word and never carry a body.

use crate::api::Read;
use http_body_util::{BodyExt, Empty, LengthLimitError, Limited};
use hyper::body::Bytes;
use hyper::header::{ACCEPT, CONNECTION, HOST, HeaderValue, USER_AGENT as UA};
use hyper_util::rt::TokioIo;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Sent with every request: names the program, never the owner, the car or the server.
pub const USER_AGENT: &str = concat!("SentryMate/", env!("CARGO_PKG_VERSION"), " (self-hosted)");

/// The Wall Connector's port.
pub const PORT: u16 = 80;

/// Largest answer read, bytes (an answer is well under 2 KB).
pub const CAP: usize = 64 * 1024;

/// Longest host name taken.
pub const MAX_HOST: usize = 253;

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub connect: Duration,
    pub request: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts { connect: Duration::from_secs(4), request: Duration::from_secs(10) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HttpError {
    #[error("not an IP address or host name")]
    BadHost,
    #[error("the name was not found")]
    NoHost,
    #[error("the address is not on the local network")]
    NotLocal,
    #[error("could not connect")]
    Connect,
    #[error("timed out")]
    Timeout,
    #[error("the answer was too large")]
    TooLarge,
    #[error("the answer was a redirect, which is not followed")]
    Redirect,
    #[error("the connection broke")]
    Protocol,
}

impl HttpError {
    pub fn code(&self) -> &'static str {
        match self {
            HttpError::BadHost => "bad_host",
            HttpError::NoHost => "no_host",
            HttpError::NotLocal => "not_local",
            HttpError::Connect => "connect",
            HttpError::Timeout => "timeout",
            HttpError::TooLarge => "too_large",
            HttpError::Redirect => "redirect",
            HttpError::Protocol => "protocol",
        }
    }
}

/// One answer: its status and body.
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub body: Bytes,
}

/// A host as an admin may give it: an IPv4 or IPv6 address, or a host name (letters, digits, `-` and `.`), no
/// scheme, no port, no path. Trimmed and lower-cased.
pub fn host_ok(host: &str) -> Option<String> {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || h.len() > MAX_HOST {
        return None;
    }
    let bare = h.trim_start_matches('[').trim_end_matches(']');
    if bare.parse::<IpAddr>().is_ok() {
        return Some(bare.to_string());
    }
    let label_ok = |l: &str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    // a name that is all digits and dots is a broken address, not a name
    if h.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    h.split('.').all(label_ok).then_some(h)
}

/// Whether `ip` is on the owner's own network: private (10/8, 172.16/12, 192.168/16), shared (100.64/10),
/// link-local, loopback, or IPv6 unique-local (fc00::/7) or link-local (fe80::/10).
pub fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private() || v.is_loopback() || v.is_link_local() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return local(IpAddr::V4(v4));
            }
            let s = v.segments()[0];
            v.is_loopback() || (s & 0xfe00) == 0xfc00 || (s & 0xffc0) == 0xfe80
        }
    }
}

/// The client: where it connects and its timeouts.
#[derive(Debug, Clone)]
pub struct Http {
    port: u16,
    timeouts: Timeouts,
}

impl Default for Http {
    fn default() -> Self {
        Http { port: PORT, timeouts: Timeouts::default() }
    }
}

impl Http {
    /// A client to `port` (always [`PORT`] in a normal build; tests give their fake server's) with `timeouts`.
    pub fn new(port: u16, timeouts: Timeouts) -> Http {
        Http { port, timeouts }
    }

    /// The addresses to connect to, in the order the look-up gave them: `host` looked up, every address checked to be
    /// [`local`].
    async fn addresses(&self, host: &str) -> Result<Vec<SocketAddr>, HttpError> {
        let host = host_ok(host).ok_or(HttpError::BadHost)?;
        if let Ok(ip) = host.parse::<IpAddr>() {
            return if local(ip) { Ok(vec![SocketAddr::new(ip, self.port)]) } else { Err(HttpError::NotLocal) };
        }
        let addrs: Vec<SocketAddr> =
            timeout(self.timeouts.connect, tokio::net::lookup_host((host.as_str(), self.port)))
                .await
                .map_err(|_| HttpError::Timeout)?
                .map_err(|_| HttpError::NoHost)?
                .collect();
        if addrs.is_empty() {
            return Err(HttpError::NoHost);
        }
        if !addrs.iter().all(|a| local(a.ip())) {
            return Err(HttpError::NotLocal);
        }
        Ok(addrs)
    }

    /// A connection to the first of `addrs` that takes one (each within the connect timeout), and its address.
    async fn connect(&self, addrs: Vec<SocketAddr>) -> Result<(TcpStream, SocketAddr), HttpError> {
        let mut failed = HttpError::NoHost;
        for addr in addrs {
            match timeout(self.timeouts.connect, TcpStream::connect(addr)).await {
                Ok(Ok(tcp)) => return Ok((tcp, addr)),
                Ok(Err(_)) => failed = HttpError::Connect,
                Err(_) => failed = HttpError::Timeout,
            }
        }
        Err(failed)
    }

    /// `GET` of `read` from `host`, read up to [`CAP`] bytes, within the request timeout.
    pub async fn get(&self, host: &str, read: Read) -> Result<Answer, HttpError> {
        timeout(self.timeouts.request, self.send(host, read)).await.map_err(|_| HttpError::Timeout)?
    }

    async fn send(&self, host: &str, read: Read) -> Result<Answer, HttpError> {
        let (tcp, addr) = self.connect(self.addresses(host).await?).await?;
        let _ = tcp.set_nodelay(true);
        let (mut send, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(tcp)).await.map_err(|_| HttpError::Protocol)?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        let authority = match addr.ip() {
            IpAddr::V6(ip) if host.parse::<IpAddr>().is_ok() => format!("[{ip}]"),
            _ => host_ok(host).ok_or(HttpError::BadHost)?,
        };
        let authority = if self.port == PORT { authority } else { format!("{authority}:{}", self.port) };
        let req = hyper::Request::builder()
            .method("GET")
            .uri(read.path())
            .header(HOST, HeaderValue::from_str(&authority).map_err(|_| HttpError::BadHost)?)
            .header(UA, USER_AGENT)
            .header(ACCEPT, "application/json")
            .header(CONNECTION, "close")
            .body(Empty::<Bytes>::new())
            .map_err(|_| HttpError::Protocol)?;
        let resp = send.send_request(req).await.map_err(|_| HttpError::Protocol)?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            return Err(HttpError::Redirect);
        }
        let body = Limited::new(resp.into_body(), CAP).collect().await.map_err(|e| {
            if e.downcast_ref::<LengthLimitError>().is_some() { HttpError::TooLarge } else { HttpError::Protocol }
        })?;
        tracing::debug!(read = read.word(), status, "wall connector read");
        Ok(Answer { status, body: body.to_bytes() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_addresses_or_names_only() {
        assert_eq!(host_ok(" 192.0.2.10 ").as_deref(), Some("192.0.2.10"));
        assert_eq!(host_ok("Wall-Connector.local.").as_deref(), Some("wall-connector.local"));
        assert_eq!(host_ok("[fd00::5]").as_deref(), Some("fd00::5"));
        for bad in ["", "http://192.0.2.10", "192.0.2.10:80", "192.0.2.10/api", "a b", "-x.local", "999.1.1.1", "x..y"]
        {
            assert_eq!(host_ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_local_addresses() {
        for ok in [
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.20",
            "127.0.0.1",
            "169.254.1.1",
            "100.64.0.9",
            "fd00::1",
            "fe80::1",
            "::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(local(ok.parse().unwrap()), "{ok}");
        }
        for no in ["8.8.8.8", "192.0.2.10", "172.32.0.1", "2001:db8::1", "::ffff:8.8.8.8"] {
            assert!(!local(no.parse().unwrap()), "{no}");
        }
    }
}
