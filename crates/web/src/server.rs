//! Serving the web side: TLS 1.3 only (the rustls settings come from the server's certificate, the same one the
//! upload port uses: `ingest::server::Identity::tls_config`), HTTP/2 when the browser offers it (ALPN `h2`, one
//! connection for every request of a tab) and HTTP/1.1 with keep-alive otherwise, with connection guards: a TLS
//! handshake within 15 s, headers within 20 s (HTTP/1.1; an HTTP/2 connection that stops answering its pings is
//! closed), a JSON body within [`BODY_TIMEOUT`] (`408` and the connection closed: see
//! [`crate::ctx::read_body`]), a request answered within 10 minutes (a stream, once started, runs on), idle
//! connections closed after the keep-alive.
//!
//! A plain `http://` request on the port (a browser given a bare address) is told apart by its first byte and
//! answered by [`crate::plain`]: a redirect to `https://` or a fixed page, within 5 s and 8 KiB, never the app.
//! It takes a connection slot like any other (and counts as anonymous).
//!
//! Connections are counted per address, an IPv4 address or an IPv6 /64 ([`crate::policy::address_key`]): at most
//! [`MAX_PER_ADDRESS`] each and [`MAX_CONNECTIONS`] in all. A connection counts as anonymous until a request on it
//! carries a valid session; at most [`MAX_ANONYMOUS`] are, and a new one beyond closes the oldest anonymous one, so
//! connections nobody signed in on can't fill the port and keep signed-in people out.
//!
//! Who asks ([`Conn`]) is worked out for each request: the connection's address, or, when that is one of the owner's
//! reverse proxies ([`set_trusted_proxies`]), the address the proxy names in `X-Forwarded-For`. Nobody else's header is
//! believed, but for one thing: it may say that a caller from the home network is not at home.

use crate::error::ApiError;
use accounts::net::Net;
use accounts::{is_local, parse_address};
use axum::Router;
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, HeaderValue, header};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;

/// A browser opens about six connections per site, plus the live stream, per tab.
pub const MAX_PER_ADDRESS: usize = 32;
pub const MAX_CONNECTIONS: usize = 1024;
/// Connections no request has signed in on yet, at most (the rest of [`MAX_CONNECTIONS`] stays for signed-in
/// people).
pub const MAX_ANONYMOUS: usize = MAX_CONNECTIONS * 3 / 4;
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
pub const HEADER_TIMEOUT: Duration = Duration::from_secs(20);
/// A JSON request body arrives within this ([`crate::Builder::body_timeout`] changes it).
pub const BODY_TIMEOUT: Duration = Duration::from_secs(30);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// Requests at once on one HTTP/2 connection.
pub const MAX_STREAMS: u32 = 128;
/// An HTTP/2 connection is pinged this often when quiet, and closed when a ping isn't answered within
/// [`HEADER_TIMEOUT`].
pub const PING_INTERVAL: Duration = Duration::from_secs(30);
/// A TLS handshake record (the ClientHello) starts with this byte.
const TLS_HANDSHAKE: u8 = 0x16;
/// The ALPN protocol MQTT over TLS names (IANA), offered only with a broker ([`serve_with`]).
pub const MQTT_ALPN: &[u8] = b"mqtt";
/// An MQTT CONNECT packet starts with this byte (no HTTP method does).
const MQTT_CONNECT: u8 = 0x10;

/// A stream whose first bytes were read already (to tell MQTT from HTTP): they are read again first, then the
/// stream's own; writes go straight to it.
pub struct Prefixed<S> {
    first: bytes::Bytes,
    inner: S,
}

impl<S> Prefixed<S> {
    pub fn new(inner: S, first: bytes::Bytes) -> Prefixed<S> {
        Prefixed { first, inner }
    }
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if !self.first.is_empty() {
            let n = self.first.len().min(buf.remaining());
            let chunk = self.first.split_to(n);
            buf.put_slice(&chunk);
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// Where a request came from, set on every request by [`serve`]. A request without it (not from [`serve`]) is
/// refused by the guard: the API answers over TLS only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conn {
    /// Who asks: the connection's address, or the one a proxy of the owner's list names.
    pub ip: IpAddr,
    /// The connection's own address, whoever it passes the request on for.
    pub peer: IpAddr,
    pub tls: bool,
    /// Whether the request comes from the home network, for the rules that ask (two-step sign-in from outside).
    pub local: bool,
    /// The number of the list of proxies `ip` and `local` were worked out by ([`Conn::judged_as_now`]).
    pub proxies: u64,
}

impl Conn {
    /// Who the accounts are told asks. Always made here, so every part goes by the same answer to "at home?".
    pub fn client(&self, device: &str) -> accounts::Client {
        accounts::Client { local: self.local, ..accounts::Client::new(self.ip, device) }
    }

    /// Whether the owner's list of proxies is still the one this request was judged by: what outlives its request (a
    /// live stream) can't go on by an answer to "at home?" that a new request might not get.
    pub fn judged_as_now(&self) -> bool {
        self.proxies == TRUSTED_PROXIES.read().unwrap_or_else(|e| e.into_inner()).number
    }

    /// Whether this request, with its `headers`, would count as coming from the home network were `proxies` the list.
    pub fn at_home_with(&self, headers: &HeaderMap, proxies: &[Net]) -> bool {
        who_asks(self.peer, headers, proxies).1
    }
}

struct TrustedProxies {
    list: Vec<Net>,
    /// Goes up with each change of the list.
    number: u64,
}

/// The reverse proxies the owner named (`trusted_proxies` of `/settings`): one list for the program, which serves one
/// server.
static TRUSTED_PROXIES: RwLock<TrustedProxies> = RwLock::new(TrustedProxies { list: Vec::new(), number: 0 });

/// The proxies whose `X-Forwarded-For` is believed from now on (open connections' next requests too). Whether that
/// changed the list: the open streams then have to hear of it ([`Conn::judged_as_now`]).
pub fn set_trusted_proxies(list: Vec<Net>) -> bool {
    let mut now = TRUSTED_PROXIES.write().unwrap_or_else(|e| e.into_inner());
    if now.list == list {
        return false;
    }
    *now = TrustedProxies { list, number: now.number + 1 };
    true
}

fn listed(proxies: &[Net], ip: IpAddr) -> bool {
    proxies.iter().any(|p| p.contains(ip))
}

fn is_trusted_proxy(ip: IpAddr) -> bool {
    listed(&TRUSTED_PROXIES.read().unwrap_or_else(|e| e.into_inner()).list, ip)
}

/// The entries of a header that is a list, the last first: each proxy adds its own at the end, so only the last is
/// the nearest proxy's word. A header sent several times is one list. A value that is no text is an entry that says
/// nothing.
fn entries_from_last<'a>(headers: &'a HeaderMap, name: &'static str) -> impl Iterator<Item = &'a str> {
    let values = headers.get_all(name).iter().rev();
    values.flat_map(|v| v.to_str().unwrap_or("?").rsplit(',')).map(str::trim).filter(|e| !e.is_empty())
}

/// The address one of the owner's proxies passes a request on for: the last one in `X-Forwarded-For` that is not
/// itself a listed proxy (what stands before it is whatever the caller sent), or the first when all are. `None`: the
/// header is missing or can't be read.
fn passed_on_for(headers: &HeaderMap, proxies: &[Net]) -> Option<IpAddr> {
    let mut found = None;
    for entry in entries_from_last(headers, "x-forwarded-for") {
        let ip = parse_address(entry)?;
        found = Some(ip);
        if !listed(proxies, ip) {
            break;
        }
    }
    found
}

/// Whether a header says that the request is passed on for somebody who is neither on the home network nor one of
/// `proxies`, the owner's list (or says it in a way that can't be read). Any of `X-Forwarded-For`, `X-Real-IP` and
/// `Forwarded` is enough: a proxy that sets one of them may pass the others on as the visitor wrote them, so none may
/// hide what another says.
fn from_outside_by_header(headers: &HeaderMap, proxies: &[Net]) -> bool {
    let forwarded = || {
        entries_from_last(headers, "forwarded").next()?.split(';').find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim().eq_ignore_ascii_case("for").then(|| v.trim().trim_matches('"'))
        })
    };
    let last = |name: &'static str| entries_from_last(headers, name).next();
    let said = [last("x-forwarded-for"), last("x-real-ip"), forwarded()];
    let known = |ip: IpAddr| is_local(ip) || listed(proxies, ip);
    said.into_iter().flatten().any(|said| !parse_address(said).is_some_and(known))
}

/// Who asks, and whether from home, for a request on a connection from `peer`. One of the owner's proxies names who
/// asks in `X-Forwarded-For` alone; one that names nobody is not at home: there is no telling who it passes on. Nor is
/// one whose other headers say another thing ([`from_outside_by_header`]): they never name who asks, they only take
/// trust away. From any other address all the headers are only ever used against the caller, so making one up gains
/// nothing.
fn who_asks(peer: IpAddr, headers: &HeaderMap, proxies: &[Net]) -> (IpAddr, bool) {
    if listed(proxies, peer) {
        return match passed_on_for(headers, proxies) {
            Some(ip) => (ip, is_local(peer) && is_local(ip) && !from_outside_by_header(headers, proxies)),
            None => (peer, false),
        };
    }
    (peer, is_local(peer) && !from_outside_by_header(headers, &[]))
}

/// An answer that takes this browser's session away (signed out, ended from afar, expired) also clears what the
/// browser kept of earlier answers: they are stored to be asked for again, and the next person at that computer could
/// read them back. Only the cache: the person's own settings in the browser stay.
fn clear_cache_with_session(mut res: Response) -> Response {
    let over = accounts::clear_cookie();
    if res.headers().get_all(header::SET_COOKIE).iter().any(|v| v.as_bytes() == over.as_bytes()) {
        res.headers_mut().insert("clear-site-data", HeaderValue::from_static("\"cache\""));
    }
    res
}

#[derive(Default)]
struct Slots {
    per: HashMap<IpAddr, usize>,
    total: usize,
    /// Anonymous connections, oldest first, with what closes each.
    anonymous: BTreeMap<u64, Arc<Notify>>,
    next: u64,
}

struct Slot {
    slots: Arc<Mutex<Slots>>,
    key: IpAddr,
    seq: u64,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut s = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        s.total = s.total.saturating_sub(1);
        s.anonymous.remove(&self.seq);
        if let Some(n) = s.per.get_mut(&self.key) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                s.per.remove(&self.key);
            }
        }
    }
}

/// The connection a request came on (a request extension, set by [`serve`]).
#[derive(Clone)]
pub struct ConnSlot(Arc<Slot>);

impl ConnSlot {
    /// A request on this connection carried a valid session: it no longer counts as anonymous (and is never closed
    /// to make room for another).
    pub fn signed_in(&self) {
        let mut s = self.0.slots.lock().unwrap_or_else(|e| e.into_inner());
        s.anonymous.remove(&self.0.seq);
    }
}

/// A slot for a new connection from `ip`, and what tells it to close (to make room), or `None`: refused. `proxy`: it
/// is one of the owner's reverse proxies, whose connections are many people's, so it may have more than
/// [`MAX_PER_ADDRESS`].
fn take_slot(slots: &Arc<Mutex<Slots>>, ip: IpAddr, proxy: bool) -> Option<(ConnSlot, Arc<Notify>)> {
    let key = crate::policy::address_key(ip);
    let mut s = slots.lock().unwrap_or_else(|e| e.into_inner());
    if !proxy && s.per.get(&key).copied().unwrap_or(0) >= MAX_PER_ADDRESS {
        return None;
    }
    if s.anonymous.len() >= MAX_ANONYMOUS
        && let Some((_, oldest)) = s.anonymous.pop_first()
    {
        oldest.notify_one();
    }
    if s.total >= MAX_CONNECTIONS {
        return None;
    }
    s.total += 1;
    *s.per.entry(key).or_default() += 1;
    let seq = s.next;
    s.next += 1;
    let close = Arc::new(Notify::new());
    s.anonymous.insert(seq, close.clone());
    Some((ConnSlot(Arc::new(Slot { slots: slots.clone(), key, seq })), close))
}

/// Serves `app` ([`crate::router`]) on `listener` over TLS until this future is dropped, which also ends every
/// connection it opened. `tls` must allow TLS 1.3 only; the web port offers `h2` and `http/1.1` with it, whatever
/// it offered.
pub async fn serve(listener: TcpListener, tls: Arc<rustls::ServerConfig>, app: Router) -> std::io::Result<()> {
    serve_with(listener, tls, app, None).await
}

/// [`serve`], with the built-in MQTT broker on the same port when `mqtt` is given ([`crate::broker`]) and turned on
/// (looked at for each connection: while it is off a connection is served exactly as by [`serve`], with no `mqtt`
/// ALPN offered and nothing read ahead). On: after the TLS handshake, a connection whose ALPN is `mqtt`, or (with no
/// ALPN or `http/1.1`) whose first bytes are an MQTT CONNECT (`0x10`, never the first byte of an HTTP request), is
/// the broker's; every other one is served as without it, its bytes replayed to HTTP exactly as they came
/// ([`Prefixed`]), and the time that first read took comes off its header wait ([`HEADER_TIMEOUT`] in all, as
/// without it). HTTP/2 (ALPN `h2`) is never looked at. `mqtt` goes last in the ALPN list, so browsers choose as
/// before. Plain MQTT (no TLS) is never served: its first byte is neither TLS nor HTTP, and the connection is closed
/// as before.
pub async fn serve_with(
    listener: TcpListener,
    tls: Arc<rustls::ServerConfig>,
    app: Router,
    mqtt: Option<Arc<crate::broker::Broker>>,
) -> std::io::Result<()> {
    let mut tls = (*tls).clone();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let mut with_mqtt = tls.clone();
    with_mqtt.alpn_protocols.push(MQTT_ALPN.to_vec());
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let acceptor_mqtt = tokio_rustls::TlsAcceptor::from(Arc::new(with_mqtt));
    let slots = Arc::new(Mutex::new(Slots::default()));
    let mut conns = tokio::task::JoinSet::new();
    loop {
        while conns.try_join_next().is_some() {}
        let (tcp, peer): (_, SocketAddr) = match listener.accept().await {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("web port: accept failed: {e}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let ip = accounts::net::canonical(peer.ip());
        let Some((slot, close)) = take_slot(&slots, ip, is_trusted_proxy(ip)) else {
            drop(tcp);
            continue;
        };
        // (the broker only while it is on, as it is when the connection comes)
        let mqtt = mqtt.as_ref().filter(|b| b.enabled()).cloned();
        let acceptor = if mqtt.is_some() { acceptor_mqtt.clone() } else { acceptor.clone() };
        let app = app.clone();
        conns.spawn(async move {
            let run = async move {
                let _ = tcp.set_nodelay(true);
                // the first byte tells TLS (a handshake record) from a plain `http://` request (a method's capital):
                // the plain one gets a redirect or a fixed page, never the app ([`crate::plain`]); the rest is closed
                let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
                let mut first = [0u8; 1];
                let Ok(Ok(1)) = tokio::time::timeout_at(deadline, tcp.peek(&mut first)).await else {
                    return;
                };
                if crate::plain::looks_like_http(first[0]) {
                    crate::plain::answer_plain(tcp).await;
                    return;
                }
                if first[0] != TLS_HANDSHAKE {
                    return;
                }
                let Ok(Ok(stream)) = tokio::time::timeout_at(deadline, acceptor.accept(tcp)).await else {
                    return;
                };
                let alpn = stream.get_ref().1.alpn_protocol().map(<[u8]>::to_vec);
                if alpn.as_deref() == Some(MQTT_ALPN) {
                    if let Some(b) = &mqtt {
                        let s2 = slot.clone();
                        b.serve(stream, ip, move || s2.signed_in()).await;
                    }
                    return;
                }
                // (HTTP/1.1 or no ALPN: the first bytes tell an MQTT CONNECT from a request; TLS has no peek, so they
                // are read and replayed)
                let h2 = alpn.as_deref() == Some(b"h2".as_slice());
                let mut first = bytes::BytesMut::new();
                let mut stream = stream;
                let sniff_start = tokio::time::Instant::now();
                if !h2 && mqtt.is_some() {
                    use tokio::io::AsyncReadExt;
                    match tokio::time::timeout(HEADER_TIMEOUT, stream.read_buf(&mut first)).await {
                        Ok(Ok(n)) if n > 0 => {}
                        _ => return,
                    }
                    if first[0] == MQTT_CONNECT
                        && let Some(b) = &mqtt
                    {
                        let s2 = slot.clone();
                        b.serve(Prefixed::new(stream, first.freeze()), ip, move || s2.signed_in()).await;
                        return;
                    }
                }
                let stream = Prefixed::new(stream, first.freeze());
                let service = hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
                    // (for each request: one connection of a proxy carries many people's)
                    let conn = {
                        let proxies = TRUSTED_PROXIES.read().unwrap_or_else(|e| e.into_inner());
                        let (from, local) = who_asks(ip, req.headers(), &proxies.list);
                        Conn { ip: from, peer: ip, tls: true, local, proxies: proxies.number }
                    };
                    req.extensions_mut().insert(conn);
                    req.extensions_mut().insert(slot.clone());
                    let app = app.clone();
                    async move {
                        let req = req.map(axum::body::Body::new);
                        let res = match tokio::time::timeout(REQUEST_TIMEOUT, app.oneshot(req)).await {
                            Ok(r) => r,
                            Err(_) => Ok(ApiError::new(408, "timeout", "The request took too long.")
                                .header(header::CONNECTION, "close")
                                .header(header::HeaderName::from_static("x-robots-tag"), "noindex, nofollow")
                                .into_response()),
                        };
                        res.map(clear_cache_with_session)
                    }
                });
                if h2 {
                    let mut http = hyper::server::conn::http2::Builder::new(TokioExecutor::new());
                    http.timer(TokioTimer::new())
                        .max_concurrent_streams(MAX_STREAMS)
                        .max_header_list_size(64 * 1024)
                        .keep_alive_interval(Some(PING_INTERVAL))
                        .keep_alive_timeout(HEADER_TIMEOUT);
                    let _ = http.serve_connection(TokioIo::new(stream), service).await;
                } else {
                    let mut http = hyper::server::conn::http1::Builder::new();
                    // (the first read, to tell MQTT apart, counts in the header wait: no longer in all than without it)
                    let header_wait = HEADER_TIMEOUT.saturating_sub(sniff_start.elapsed()).max(Duration::from_secs(1));
                    http.timer(TokioTimer::new())
                        .header_read_timeout(header_wait)
                        .keep_alive(true)
                        .max_buf_size(64 * 1024);
                    let _ = http.serve_connection(TokioIo::new(stream), service).await;
                }
            };
            // closed to make room for a newer anonymous connection: dropping `run` ends it
            tokio::select! {
                () = run => {}
                () = close.notified() => {}
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// A request's headers, in order (a name may come more than once).
    fn headers(list: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in list {
            h.append(*k, HeaderValue::from_bytes(v.as_bytes()).unwrap());
        }
        h
    }

    #[test]
    fn a_header_from_an_unlisted_proxy_only_ever_makes_a_caller_less_trusted() {
        let xff = "x-forwarded-for";
        let peer = ip("127.0.0.1");
        let home = |list: &[(&'static str, &str)]| {
            let (from, local) = who_asks(peer, &headers(list), &[]);
            assert_eq!(from, peer, "{list:?}: the address is never taken from it");
            local
        };
        assert!(home(&[]));
        // the nearest proxy's word is the last one, in however many lines
        for (list, want) in [
            (vec![(xff, "203.0.113.9")], false),
            (vec![(xff, "fd00::5")], true),
            (vec![(xff, "fd00::5, 203.0.113.9")], false),
            (vec![(xff, "203.0.113.9, fd00::5")], true),
            (vec![(xff, "fd00::5"), (xff, "203.0.113.9")], false),
            (vec![(xff, "203.0.113.9"), (xff, "fd00::5")], true),
            (vec![(xff, "203.0.113.9, ")], false),
            // with a port, IPv6, and IPv4 inside IPv6
            (vec![(xff, "203.0.113.9:51234")], false),
            (vec![(xff, "[2001:db8::9]:443")], false),
            (vec![(xff, "2001:db8::9")], false),
            (vec![(xff, "[fd00::5]:443")], true),
            (vec![(xff, "::ffff:203.0.113.9")], false),
            // what can't be read is not home; nothing at all says nothing
            (vec![(xff, "unknown")], false),
            (vec![(xff, "caf\u{e9}")], false),
            (vec![(xff, " , ")], true),
            // the other headers, and none hides what another says (a visitor can send the ones the proxy doesn't set)
            (vec![("x-real-ip", "203.0.113.9")], false),
            (vec![("x-real-ip", "fd00::5")], true),
            (vec![("x-real-ip", "203.0.113.9"), (xff, "fd00::5")], false),
            (vec![("x-real-ip", "fd00::5"), (xff, "203.0.113.9")], false),
            (vec![("forwarded", "for=203.0.113.9"), (xff, "fd00::5")], false),
            (vec![("forwarded", "for=203.0.113.9"), ("x-real-ip", "fd00::5")], false),
            (vec![("forwarded", "for=\"[fd00::5]\""), ("x-real-ip", "fd00::5"), (xff, "fd00::5")], true),
            (vec![("forwarded", "for=\"[2001:db8::9]:443\";proto=https")], false),
            (vec![("forwarded", "for=203.0.113.9, proto=https;For=\"[fd00::5]\"")], true),
            (vec![("forwarded", "proto=https")], true),
            (vec![("via", "1.1 proxy")], true),
        ] {
            assert_eq!(home(&list), want, "{list:?}");
        }
        // a stranger connected straight can't make themselves at home
        let stranger = ip("203.0.113.50");
        assert_eq!(who_asks(stranger, &headers(&[(xff, "127.0.0.1")]), &[]), (stranger, false));
    }

    #[test]
    fn a_listed_proxy_names_who_asks() {
        let proxies: Vec<Net> =
            ["127.0.0.1", "192.0.2.0/28", "fd00:1::/64"].iter().filter_map(|p| Net::parse(p)).collect();
        let ask = |peer: &str, xff: &[&str]| {
            let list: Vec<(&'static str, &str)> = xff.iter().map(|v| ("x-forwarded-for", *v)).collect();
            who_asks(ip(peer), &headers(&list), &proxies)
        };
        assert_eq!(ask("127.0.0.1", &["203.0.113.9"]), (ip("203.0.113.9"), false));
        assert_eq!(ask("127.0.0.1", &["fd00:2::5"]), (ip("fd00:2::5"), true));
        // what the caller sent itself stands further left
        assert_eq!(ask("127.0.0.1", &["fd00:2::5, 203.0.113.9:1234"]), (ip("203.0.113.9"), false));
        assert_eq!(ask("127.0.0.1", &["fd00:2::5", "203.0.113.9"]), (ip("203.0.113.9"), false));
        // through two listed proxies, and from one of them itself
        assert_eq!(ask("127.0.0.1", &["fd00:2::5, 203.0.113.9, 192.0.2.3"]), (ip("203.0.113.9"), false));
        assert_eq!(ask("127.0.0.1", &["fd00:1::2"]), (ip("fd00:1::2"), true));
        // it names nobody, or nobody that can be read: not home
        assert_eq!(ask("127.0.0.1", &[]), (ip("127.0.0.1"), false));
        assert_eq!(ask("127.0.0.1", &["203.0.113.9, unknown"]), (ip("127.0.0.1"), false));
        assert_eq!(ask("127.0.0.1", &["garbage, 192.0.2.3"]), (ip("127.0.0.1"), false));
        // its other headers never name who asks, but each can say that it is not somebody at home
        let home = "fd00:2::5";
        for (xff, name, value, want) in [
            (home, "x-real-ip", "203.0.113.9", false),
            (home, "forwarded", "for=203.0.113.9", false),
            (home, "x-real-ip", "unknown", false),
            (home, "x-real-ip", home, true),
            (home, "forwarded", "for=\"[fd00:2::5]:443\"", true),
            // (another listed proxy, with a public address, stands between)
            ("fd00:2::5, 192.0.2.3", "x-real-ip", "192.0.2.3", true),
            ("fd00:2::5, 192.0.2.3", "forwarded", "for=192.0.2.3", true),
            ("fd00:2::5, 192.0.2.3", "x-real-ip", "192.0.2.77", false),
        ] {
            let said = headers(&[("x-forwarded-for", xff), (name, value)]);
            assert_eq!(who_asks(ip("127.0.0.1"), &said, &proxies), (ip(home), want), "{xff}; {name}: {value}");
        }
        // they make nobody at home whom X-Forwarded-For names as a stranger, or not at all
        let said = headers(&[("x-forwarded-for", "203.0.113.9"), ("x-real-ip", home)]);
        assert_eq!(who_asks(ip("127.0.0.1"), &said, &proxies), (ip("203.0.113.9"), false));
        let said = headers(&[("x-real-ip", home)]);
        assert_eq!(who_asks(ip("127.0.0.1"), &said, &proxies), (ip("127.0.0.1"), false));
        // a private address behind a proxy that is not on the home network is not this home's
        assert_eq!(ask("192.0.2.3", &["fd00:2::5"]), (ip("fd00:2::5"), false));
        // another address is not believed
        assert_eq!(ask("192.0.2.77", &["127.0.0.1"]), (ip("192.0.2.77"), false));
    }

    #[test]
    fn a_proxy_of_the_owner_may_have_more_connections() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let held: Vec<_> = (0..MAX_PER_ADDRESS).map(|_| take_slot(&slots, ip("192.0.2.3"), true).unwrap()).collect();
        assert!(take_slot(&slots, ip("192.0.2.3"), true).is_some(), "many people's connections");
        assert!(take_slot(&slots, ip("192.0.2.3"), false).is_none(), "not listed (any more)");
        drop(held);
    }

    #[test]
    fn one_ipv6_64_is_one_address() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let mut held = Vec::new();
        for i in 0..MAX_PER_ADDRESS {
            held.push(take_slot(&slots, ip(&format!("2001:db8:1:2::{:x}", i + 1)), false).unwrap());
        }
        assert!(take_slot(&slots, ip("2001:db8:1:2:ffff::9"), false).is_none(), "the same /64");
        assert!(take_slot(&slots, ip("2001:db8:1:3::1"), false).is_some(), "another /64");
        held.pop();
        assert!(take_slot(&slots, ip("2001:db8:1:2::abcd"), false).is_some(), "a slot freed is free again");
    }

    #[tokio::test]
    async fn anonymous_connections_make_room_and_signed_ones_stay() {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let signed = take_slot(&slots, ip("192.0.2.1"), false).unwrap();
        signed.0.signed_in();
        let mut anon = Vec::new();
        for i in 0..MAX_ANONYMOUS {
            anon.push(take_slot(&slots, ip(&format!("10.{}.{}.1", i / 200, i % 200)), false).unwrap());
        }
        assert_eq!(slots.lock().unwrap().anonymous.len(), MAX_ANONYMOUS);
        // one more closes the oldest anonymous connection, never the signed-in one
        let newest = take_slot(&slots, ip("198.51.100.7"), false).unwrap();
        {
            let s = slots.lock().unwrap();
            assert_eq!(s.anonymous.len(), MAX_ANONYMOUS);
            assert!(!s.anonymous.contains_key(&anon[0].0.0.seq), "the oldest was told to close");
            assert!(!s.anonymous.contains_key(&signed.0.0.seq));
            assert!(s.anonymous.contains_key(&newest.0.0.seq));
            assert_eq!(s.total, MAX_ANONYMOUS + 2, "until it has closed it still counts");
        }
        // the oldest's notification is waiting for it
        let told = tokio::time::timeout(Duration::from_secs(1), anon[0].1.notified()).await;
        assert!(told.is_ok());
    }
}
