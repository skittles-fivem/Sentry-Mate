//! A plain `http://` request on the web port. The port speaks only TLS, but a browser given a bare address
//! (`192.0.2.10:10101`) tries plain HTTP first, and a TLS alert in answer reads as a broken page ("cannot parse
//! response", `ERR_INVALID_RESPONSE`). [`crate::serve`] looks at the first byte of every new connection: a TLS
//! handshake record (`0x16`) goes to TLS as always; a capital letter (an HTTP method) comes here; anything else is
//! closed.
//!
//! Here the request's line and headers are read (at most [`MAX_HEAD`] bytes, all within [`PLAIN_TIMEOUT`], or the
//! connection is closed with nothing sent) and answered once, never by the app: a `GET` or `HEAD` of a page with a
//! valid `Host` gets `301` to the same address over `https://` (the host from `Host`, its port kept, the same path
//! and query); everything else that is HTTP gets a fixed `400` page that says to use `https://`. No request ever
//! reaches the router over plain HTTP, so no page, file or API answer is ever sent in the clear. `/api/...` gets the
//! `400` too, never a redirect: a script pointed at `http://` fails at once instead of sending its token in the clear
//! on every first try. Other methods (`POST`, `PUT`...) get the `400` too: their body may already have crossed the
//! network in the clear, and a `308` would only hide that mistake (a browser's address bar sends `GET`).
//!
//! The answer carries only fixed text, the status, and a `Location` built from what was checked here: the `Host`
//! parsed as a DNS name, IPv4 address or `[IPv6]` literal with an optional port, and the path kept only when every
//! byte of it is one a URL allows (otherwise `/`). No `Set-Cookie`, no HSTS (a browser ignores HSTS over plain
//! HTTP; it is the HTTPS answers' to give), `Cache-Control: no-store`, `Connection: close`.

use std::net::Ipv6Addr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The request line and headers of a plain request, at most.
pub const MAX_HEAD: usize = 8 * 1024;
/// A plain request's line and headers arrive and are answered within this, from its first byte on.
pub const PLAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// After the answer, what the client still sends is read (and dropped) for this long at most, so the close does not
/// reset the connection before the answer is read.
const LINGER: Duration = Duration::from_secs(1);
/// A path longer than this is not kept in the redirect (`/` instead).
const MAX_PATH: usize = 2048;

const BAD_TEXT: &str = "This port speaks HTTPS only. Open the same address with https:// in front.\n";
const MOVED_TEXT: &str = "This port speaks HTTPS only: moved to https://.\n";

/// Whether a connection whose first byte is `b` is a plain HTTP request (an HTTP method starts with a capital).
pub fn looks_like_http(b: u8) -> bool {
    b.is_ascii_uppercase()
}

/// Answers the plain HTTP request on `tcp` (see the module), then closes it.
pub async fn answer_plain(mut tcp: TcpStream) {
    let deadline = tokio::time::Instant::now() + PLAIN_TIMEOUT;
    let run = async {
        let head = read_head(&mut tcp).await?;
        let reply = answer(&head)?;
        tcp.write_all(&reply).await.ok()?;
        tcp.shutdown().await.ok()
    };
    if tokio::time::timeout_at(deadline, run).await.ok().flatten().is_none() {
        return;
    }
    let mut sink = [0u8; 1024];
    let mut left = MAX_HEAD;
    let _ = tokio::time::timeout(LINGER, async {
        while left > 0 {
            match tcp.read(&mut sink).await {
                Ok(0) | Err(_) => break,
                Ok(n) => left = left.saturating_sub(n),
            }
        }
    })
    .await;
}

/// The bytes up to the end of the headers (`\r\n\r\n`), or `None`: closed first, or more than [`MAX_HEAD`].
async fn read_head(tcp: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; MAX_HEAD];
    let mut len = 0;
    loop {
        let n = tcp.read(buf.get_mut(len..)?).await.ok()?;
        if n == 0 {
            return None;
        }
        let from = len.saturating_sub(3);
        len += n;
        if let Some(end) = find_end(buf.get(from..len)?) {
            buf.truncate(from + end);
            return Some(buf);
        }
        if len >= MAX_HEAD {
            return None;
        }
    }
}

/// Where `\r\n\r\n` ends in `b`.
fn find_end(b: &[u8]) -> Option<usize> {
    b.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

/// The answer to the request `head` (its line and headers, up to the empty line), or `None`: not HTTP, closed with
/// nothing sent.
pub fn answer(head: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(head).ok().filter(|t| t.is_ascii());
    let mut lines = head.split(|&b| b == b'\n');
    let line = lines.next()?.strip_suffix(b"\r")?;
    let mut parts = line.split(|&b| b == b' ');
    let (method, target, version) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || method.is_empty()
        || method.len() > 16
        || !method.iter().all(u8::is_ascii_uppercase)
        || !matches!(version, b"HTTP/1.1" | b"HTTP/1.0")
    {
        return None;
    }
    let head_only = method == b"HEAD";
    let bad = || Some(reply(400, "Bad Request", None, BAD_TEXT, head_only));
    // the headers: every line a valid one, exactly one Host
    let Some(text) = text else { return bad() };
    let mut host = None;
    let mut hosts = 0;
    for l in text.split("\r\n").skip(1) {
        if l.is_empty() {
            break;
        }
        let Some((name, value)) = l.split_once(':') else { return bad() };
        if name.is_empty() || !name.bytes().all(is_token) {
            return bad();
        }
        if value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return bad();
        }
        if name.eq_ignore_ascii_case("host") {
            hosts += 1;
            host = Some(value.trim_matches([' ', '\t']));
        }
    }
    if hosts != 1 || !matches!(method, b"GET" | b"HEAD") {
        return bad();
    }
    let Some(authority) = host.and_then(authority) else { return bad() };
    let target = std::str::from_utf8(target).ok()?;
    if target == "/api" || target.starts_with("/api/") || target.starts_with("/api?") {
        return bad();
    }
    let path = if safe_path(target) { target } else { "/" };
    let location = format!("https://{authority}{path}");
    Some(reply(301, "Moved Permanently", Some(&location), MOVED_TEXT, head_only))
}

fn reply(status: u16, reason: &str, location: Option<&str>, body: &str, head_only: bool) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Robots-Tag: noindex, nofollow\r\n\
         Connection: close\r\n",
        body.len()
    );
    if let Some(l) = location {
        out.push_str("Location: ");
        out.push_str(l);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    if !head_only {
        out.push_str(body);
    }
    out.into_bytes()
}

/// An HTTP header name's byte (RFC 9110 `tchar`).
fn is_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// The `Host` header's value checked and written again: a DNS name or IPv4 address (lowercase), or an IPv6 literal
/// in brackets, then `:port` when it had one (1 to 65535). `None` for anything else.
pub fn authority(host: &str) -> Option<String> {
    let (name, port) = if let Some(rest) = host.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        let ip: Ipv6Addr = inner.parse().ok()?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (format!("[{ip}]"), port)
    } else {
        let (name, port) = match host.split_once(':') {
            Some((n, p)) => (n, Some(p)),
            None => (host, None),
        };
        if name.is_empty()
            || name.len() > 253
            || !name.split('.').all(|l| {
                !l.is_empty()
                    && l.len() <= 63
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                    && !l.starts_with('-')
                    && !l.ends_with('-')
            })
        {
            return None;
        }
        (name.to_ascii_lowercase(), port)
    };
    match port {
        None => Some(name),
        Some(p) => {
            if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n: u16 = p.parse().ok().filter(|&n| n > 0)?;
            Some(format!("{name}:{n}"))
        }
    }
}

/// Whether the request target is an origin-form path (and query) that a `Location` can carry as it is: it starts
/// with `/` (not `//`), is not too long, and holds only URL characters, every `%` followed by two hex digits.
fn safe_path(t: &str) -> bool {
    let b = t.as_bytes();
    if b.first() != Some(&b'/') || b.get(1) == Some(&b'/') || b.len() > MAX_PATH {
        return false;
    }
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        if c == b'%' {
            let hex = |j: usize| b.get(j).is_some_and(u8::is_ascii_hexdigit);
            if !(hex(i + 1) && hex(i + 2)) {
                return false;
            }
            i += 3;
            continue;
        }
        if !(c.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/?".contains(&c)) {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn text(head: &str) -> Option<String> {
        answer(head.as_bytes()).map(|b| String::from_utf8(b).unwrap())
    }

    fn location(head: &str) -> Option<String> {
        let t = text(head)?;
        assert!(t.starts_with("HTTP/1.1 301 "), "{t}");
        t.lines().find_map(|l| l.strip_prefix("Location: ")).map(str::to_string)
    }

    #[test]
    fn a_page_moves_to_https_with_its_host_port_and_path() {
        let l = |h: &str, p: &str| location(&format!("GET {p} HTTP/1.1\r\nHost: {h}\r\nAccept: */*\r\n\r\n"));
        assert_eq!(l("192.0.2.10:10101", "/").as_deref(), Some("https://192.0.2.10:10101/"));
        assert_eq!(
            l("192.0.2.10:10101", "/drives?car=1&x=%2F").as_deref(),
            Some("https://192.0.2.10:10101/drives?car=1&x=%2F")
        );
        assert_eq!(l("[2001:DB8::0001]:10101", "/a").as_deref(), Some("https://[2001:db8::1]:10101/a"));
        assert_eq!(l("[2001:db8::1]", "/").as_deref(), Some("https://[2001:db8::1]/"));
        assert_eq!(l("Server.Example.org", "/").as_deref(), Some("https://server.example.org/"));
        // a path that a Location can't carry as it is: the start page
        assert_eq!(l("192.0.2.10:10101", "/a b").as_deref(), None, "three spaces: not HTTP, closed");
        assert_eq!(l("192.0.2.10:10101", "/a\"<x>").as_deref(), Some("https://192.0.2.10:10101/"));
        assert_eq!(l("192.0.2.10:10101", "//example.com/").as_deref(), Some("https://192.0.2.10:10101/"));
        assert_eq!(l("192.0.2.10:10101", "/%zz").as_deref(), Some("https://192.0.2.10:10101/"));
        assert_eq!(l("192.0.2.10:10101", "http://example.com/").as_deref(), Some("https://192.0.2.10:10101/"));
        // HEAD: the same, without the body; HTTP/1.0 too
        let t = text("HEAD / HTTP/1.0\r\nHost: 192.0.2.10:10101\r\n\r\n").unwrap();
        assert!(t.starts_with("HTTP/1.1 301 ") && t.ends_with("\r\n\r\n"), "{t}");
        let t = text("GET / HTTP/1.1\r\nhost:192.0.2.10:10101\r\n\r\n").unwrap();
        for h in [
            "Connection: close\r\n",
            "Cache-Control: no-store\r\n",
            "X-Robots-Tag: noindex, nofollow\r\n",
            "Content-Length: ",
        ] {
            assert!(t.contains(h), "{t}");
        }
        assert!(!t.to_ascii_lowercase().contains("set-cookie") && !t.to_ascii_lowercase().contains("strict-transport"));
    }

    #[test]
    fn anything_odd_gets_the_fixed_page_and_never_a_reflection() {
        let bad = |head: &str| {
            let t = text(head).unwrap();
            assert!(t.starts_with("HTTP/1.1 400 "), "{head:?}: {t}");
            assert!(!t.contains("Location"), "{t}");
            assert!(t.ends_with(BAD_TEXT), "{t}");
            assert!(!t.contains("evil"), "{t}");
        };
        for host in [
            "",
            "evil.example:",
            "evil.example:0",
            "evil.example:65536",
            "evil.example:1x",
            "evil.example:10101:1",
            "evil.example/x",
            "evil..example",
            "-evil.example",
            "evil_host",
            "evil.example.",
            "user@evil.example",
            "[2001:db8::1",
            "[2001:db8::1]x",
            "[fe80::1%25evil]",
            "[evil]",
            "evil.example\u{7f}",
        ] {
            bad(&format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        }
        bad("GET / HTTP/1.1\r\n\r\n");
        bad("GET / HTTP/1.1\r\nHost: a.example\r\nHost: evil.example\r\n\r\n");
        bad("GET / HTTP/1.1\r\nHost: a.example\r\n folded: evil\r\n\r\n");
        bad("GET / HTTP/1.1\r\nHost: a.example\r\nX-\u{e9}vil: 1\r\n\r\n");
        // the API and every other method: never a redirect
        for t in ["/api", "/api/v1/setup", "/api?x", "/api/v1/session"] {
            bad(&format!("GET {t} HTTP/1.1\r\nHost: 192.0.2.10:10101\r\n\r\n"));
        }
        for m in ["POST", "PUT", "DELETE", "OPTIONS", "PATCH", "CONNECT"] {
            bad(&format!("{m} / HTTP/1.1\r\nHost: 192.0.2.10:10101\r\n\r\n"));
        }
        let t = text("HEAD /api/v1/me HTTP/1.1\r\nHost: 192.0.2.10\r\n\r\n").unwrap();
        assert!(t.starts_with("HTTP/1.1 400 ") && t.ends_with("\r\n\r\n"), "no body for HEAD: {t}");
    }

    #[test]
    fn what_is_not_http_1_is_closed() {
        for head in [
            "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n",
            "GET / HTTP/1.2\r\nHost: a.example\r\n\r\n",
            "GET /\r\n\r\n",
            "get / HTTP/1.1\r\nHost: a.example\r\n\r\n",
            "GET  / HTTP/1.1\r\nHost: a.example\r\n\r\n",
            "GET / HTTP/1.1\nHost: a.example\r\n\r\n",
            "AVERYLONGMETHODNAME / HTTP/1.1\r\nHost: a.example\r\n\r\n",
        ] {
            assert_eq!(text(head), None, "{head:?}");
        }
        assert!(looks_like_http(b'G') && !looks_like_http(0x16) && !looks_like_http(b'g') && !looks_like_http(0));
    }

    #[test]
    fn the_end_of_the_headers_is_found() {
        assert_eq!(find_end(b"GET / HTTP/1.1\r\n\r\nrest"), Some(18));
        assert_eq!(find_end(b"GET / HTTP/1.1\r\n"), None);
    }
}
