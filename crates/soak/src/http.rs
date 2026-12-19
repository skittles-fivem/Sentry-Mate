//! HTTPS to the server as its own clients talk to it: TLS 1.3, the server's self-signed certificate pinned on first
//! use (both ports have the same one, and it stays the same across restarts), one request per connection, and the
//! web port's live stream (`/api/v1/events`) read as the pages' `EventSource` reads it.

use crate::util::{Res, lk};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

pub type Tls = Arc<ClientConfig>;

/// Trusts the first certificate the server shows, and only that one afterwards.
#[derive(Debug)]
pub struct Pin {
    seen: Mutex<Option<String>>,
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
}

impl Pin {
    pub fn fingerprint(&self) -> Option<String> {
        lk(&self.seen).clone()
    }
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fp = hex::encode(Sha256::digest(end_entity.as_ref()));
        let mut seen = lk(&self.seen);
        match seen.as_deref() {
            Some(p) if p != fp => Err(rustls::Error::General(format!("the server's certificate changed to {fp}"))),
            Some(_) => Ok(ServerCertVerified::assertion()),
            None => {
                *seen = Some(fp);
                Ok(ServerCertVerified::assertion())
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

pub fn client() -> Res<(Tls, Arc<Pin>)> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let pin = Arc::new(Pin { seen: Mutex::new(None), algs: provider.signature_verification_algorithms });
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TLS: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(pin.clone())
        .with_no_client_auth();
    Ok((Arc::new(cfg), pin))
}

/// A plain TCP connection to the server on 127.0.0.1 from `src` (None: 127.0.0.1), as [`connect_from`] makes.
pub async fn tcp_from(src: Option<std::net::Ipv4Addr>, port: u16) -> Res<TcpStream> {
    let to = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let tcp = match src {
        None => TcpStream::connect(to).await,
        Some(ip) => {
            let sock = tokio::net::TcpSocket::new_v4().map_err(|e| format!("socket: {e}"))?;
            sock.bind(std::net::SocketAddr::from((ip, 0))).map_err(|e| format!("bind {ip}: {e}"))?;
            sock.connect(to).await
        }
    }
    .map_err(|e| format!("connect to {port}: {e}"))?;
    let _ = tcp.set_nodelay(true);
    Ok(tcp)
}

pub async fn connect(tls: &Tls, port: u16) -> Res<TlsStream<TcpStream>> {
    connect_from(tls, None, port).await
}

/// A connection to the server on 127.0.0.1 from `src` (another loopback address, `127.0.0.x`: the server counts
/// its limits per client address, and a fleet's bridges come from many) or from 127.0.0.1.
pub async fn connect_from(tls: &Tls, src: Option<std::net::Ipv4Addr>, port: u16) -> Res<TlsStream<TcpStream>> {
    let tcp = tcp_from(src, port).await?;
    let name = ServerName::try_from("localhost").map_err(|e| e.to_string())?;
    tokio_rustls::TlsConnector::from(tls.clone()).connect(name, tcp).await.map_err(|e| format!("TLS to {port}: {e}"))
}

#[derive(Debug, Clone)]
pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The error answer's `code` (`{ error: { code } }`, or the upload port's `{ code }`), else `http_<status>`.
    pub fn code(&self) -> String {
        let j = self.json();
        j["error"]["code"]
            .as_str()
            .or_else(|| j["code"].as_str())
            .map_or_else(|| format!("http_{}", self.status), str::to_string)
    }

    pub fn retry_after(&self) -> Option<Duration> {
        self.header("retry-after")?.trim().parse::<u64>().ok().map(Duration::from_secs)
    }

    /// The start of the body as text, for a report.
    pub fn short(&self) -> String {
        let t = String::from_utf8_lossy(&self.body);
        t.chars().take(400).collect()
    }
}

pub async fn request(
    tls: &Tls,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    timeout: Duration,
) -> Res<Resp> {
    request_from(tls, None, port, method, path, headers, body, timeout).await
}

/// [`request`] from another loopback address ([`connect_from`]).
#[allow(clippy::too_many_arguments)]
pub async fn request_from(
    tls: &Tls,
    src: Option<std::net::Ipv4Addr>,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
    timeout: Duration,
) -> Res<Resp> {
    match tokio::time::timeout(timeout, exchange(tls, src, port, method, path, headers, body)).await {
        Ok(r) => r,
        Err(_) => Err(format!("{method} {path}: no answer in {} s", timeout.as_secs())),
    }
}

async fn exchange(
    tls: &Tls,
    src: Option<std::net::Ipv4Addr>,
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Res<Resp> {
    let mut s = connect_from(tls, src, port).await?;
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let w = |e: std::io::Error| format!("{method} {path}: {e}");
    s.write_all(head.as_bytes()).await.map_err(w)?;
    if !body.is_empty() {
        s.write_all(body).await.map_err(w)?;
    }
    s.flush().await.map_err(w)?;
    let mut raw = Vec::new();
    // (a server that closes without TLS's close_notify still gave its whole answer)
    let _ = s.read_to_end(&mut raw).await;
    parse(&raw).ok_or_else(|| format!("{method} {path}: no HTTP answer"))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// An answer's status, headers and where its body starts.
type Head = (u16, Vec<(String, String)>, usize);

fn head_of(raw: &[u8]) -> Option<Head> {
    let split = find(raw, b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let status = lines.next().and_then(|l| l.split(' ').nth(1)).and_then(|s| s.parse().ok())?;
    let headers =
        lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect();
    Some((status, headers, split + 4))
}

fn chunked(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"))
}

fn parse(raw: &[u8]) -> Option<Resp> {
    let (status, headers, at) = head_of(raw)?;
    let rest = raw.get(at..).unwrap_or(&[]);
    let body = if chunked(&headers) {
        let mut d = Dechunk::default();
        d.raw.extend_from_slice(rest);
        d.decode();
        d.out
    } else {
        rest.to_vec()
    };
    Some(Resp { status, headers, body })
}

/// HTTP/1.1 chunked transfer, decoded as it comes.
#[derive(Default)]
struct Dechunk {
    raw: Vec<u8>,
    out: Vec<u8>,
    done: bool,
}

impl Dechunk {
    fn decode(&mut self) {
        while !self.done {
            let Some(nl) = find(&self.raw, b"\r\n") else { return };
            let line = String::from_utf8_lossy(&self.raw[..nl]).into_owned();
            let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16) else {
                self.done = true;
                return;
            };
            if size == 0 {
                self.done = true;
                self.raw.clear();
                return;
            }
            if self.raw.len() < nl + 2 + size + 2 {
                return;
            }
            self.out.extend_from_slice(&self.raw[nl + 2..nl + 2 + size]);
            self.raw.drain(..nl + 4 + size);
        }
    }
}

/// One thing the live stream sent: an event, or a comment (the keep-alive, the first `: connected`).
pub enum Item {
    Event { name: String, data: String },
    Comment,
}

/// The web port's live stream, read as it comes.
pub struct Sse {
    s: TlsStream<TcpStream>,
    chunks: Option<Dechunk>,
    text: Vec<u8>,
}

/// Opens `/api/v1/events` (or another stream): its status, and the stream when it is 200.
pub async fn sse(tls: &Tls, port: u16, path: &str, cookie: &str, timeout: Duration) -> Res<(u16, Option<Sse>)> {
    let open = async {
        let mut s = connect(tls, port).await?;
        let head = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nCookie: {cookie}\r\n\r\n"
        );
        s.write_all(head.as_bytes()).await.map_err(|e| e.to_string())?;
        s.flush().await.map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            if let Some((status, headers, at)) = head_of(&raw) {
                let rest = raw.get(at..).unwrap_or(&[]).to_vec();
                if status != 200 {
                    return Ok((status, None));
                }
                let mut sse = Sse { s, chunks: chunked(&headers).then(Dechunk::default), text: Vec::new() };
                sse.take(&rest);
                return Ok((status, Some(sse)));
            }
            let n = s.read(&mut buf).await.map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("the stream closed before its answer".to_string());
            }
            raw.extend_from_slice(&buf[..n]);
        }
    };
    match tokio::time::timeout(timeout, open).await {
        Ok(r) => r,
        Err(_) => Err("no answer to the stream's request".into()),
    }
}

impl Sse {
    fn take(&mut self, bytes: &[u8]) {
        match &mut self.chunks {
            Some(d) => {
                d.raw.extend_from_slice(bytes);
                d.decode();
                self.text.append(&mut d.out);
            }
            None => self.text.extend_from_slice(bytes),
        }
    }

    fn ended(&self) -> bool {
        self.chunks.as_ref().is_some_and(|d| d.done)
    }

    /// The next event or comment (`Err` once the stream ended).
    pub async fn next(&mut self) -> Res<Item> {
        let mut buf = [0u8; 16384];
        loop {
            if let Some(item) = self.block() {
                return Ok(item);
            }
            if self.ended() {
                return Err("the server ended the stream".into());
            }
            let n = self.s.read(&mut buf).await.map_err(|e| format!("the stream broke: {e}"))?;
            if n == 0 {
                return Err("the stream closed".into());
            }
            self.take(&buf[..n]);
        }
    }

    fn block(&mut self) -> Option<Item> {
        let p = find(&self.text, b"\n\n")?;
        let block: Vec<u8> = self.text.drain(..p + 2).collect();
        let block = String::from_utf8_lossy(&block);
        let mut name = None;
        let mut data: Vec<&str> = Vec::new();
        for line in block.lines() {
            if let Some(v) = line.strip_prefix("event:") {
                name = Some(v.trim().to_string());
            } else if let Some(v) = line.strip_prefix("data:") {
                data.push(v.strip_prefix(' ').unwrap_or(v));
            }
        }
        if data.is_empty() {
            return Some(Item::Comment);
        }
        Some(Item::Event { name: name.unwrap_or_else(|| "message".into()), data: data.join("\n") })
    }
}

/// The web API as a signed-in admin: the session cookie kept, the CSRF header on every change, a pace under the
/// server's request rate per address, signed in again when the session is gone (after a restart that lost it).
pub struct Web {
    tls: Tls,
    pub port: u16,
    name: String,
    password: String,
    cookies: Mutex<BTreeMap<String, String>>,
    next_slot: tokio::sync::Mutex<tokio::time::Instant>,
    gap: Duration,
    /// The loopback address its requests come from (None: 127.0.0.1).
    src: Option<std::net::Ipv4Addr>,
    pub requests: AtomicU64,
    pub throttled: AtomicU64,
    pub signed_in_again: AtomicU64,
}

impl Web {
    pub fn new(tls: Tls, port: u16, name: &str, password: &str, per_second: f64) -> Web {
        Web {
            tls,
            port,
            name: name.into(),
            password: password.into(),
            cookies: Mutex::new(BTreeMap::new()),
            next_slot: tokio::sync::Mutex::new(tokio::time::Instant::now()),
            gap: Duration::from_secs_f64(1.0 / per_second.max(0.5)),
            src: None,
            requests: AtomicU64::new(0),
            throttled: AtomicU64::new(0),
            signed_in_again: AtomicU64::new(0),
        }
    }

    /// Its requests from another loopback address (the server's request rate is per address).
    pub fn with_source(mut self, ip: std::net::Ipv4Addr) -> Web {
        self.src = Some(ip);
        self
    }

    pub fn tls(&self) -> &Tls {
        &self.tls
    }

    /// The session cookies as name and value (handed to the browser watcher).
    pub fn cookies(&self) -> Vec<(String, String)> {
        lk(&self.cookies).iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    pub fn password(&self) -> &str {
        &self.password
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn cookie(&self) -> String {
        lk(&self.cookies).iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
    }

    fn keep_cookies(&self, r: &Resp) {
        let mut c = lk(&self.cookies);
        for (k, v) in &r.headers {
            if !k.eq_ignore_ascii_case("set-cookie") {
                continue;
            }
            let Some((name, value)) = v.split(';').next().and_then(|p| p.split_once('=')) else { continue };
            if v.contains("Max-Age=0") || value.is_empty() {
                c.remove(name.trim());
            } else {
                c.insert(name.trim().to_string(), value.trim().to_string());
            }
        }
    }

    async fn pace(&self) {
        let mut next = self.next_slot.lock().await;
        let now = tokio::time::Instant::now();
        if *next > now {
            tokio::time::sleep_until(*next).await;
        }
        *next = (*next).max(now) + self.gap;
    }

    /// One request as it is (no retry), paced when `paced`.
    pub async fn raw(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        extra: &[(&str, String)],
        paced: bool,
        timeout: Duration,
    ) -> Res<Resp> {
        self.raw_from(self.src, method, path, body, extra, paced, timeout).await
    }

    /// [`Web::raw`] from the loopback address `src` (None: 127.0.0.1).
    #[allow(clippy::too_many_arguments)]
    async fn raw_from(
        &self,
        src: Option<std::net::Ipv4Addr>,
        method: &str,
        path: &str,
        body: &[u8],
        extra: &[(&str, String)],
        paced: bool,
        timeout: Duration,
    ) -> Res<Resp> {
        if paced {
            self.pace().await;
        }
        let mut h: Vec<(&str, String)> = vec![("Cookie", self.cookie())];
        if method != "GET" {
            h.push(("X-Sentry-Mate", "1".into()));
        }
        h.extend(extra.iter().cloned());
        self.requests.fetch_add(1, Ordering::Relaxed);
        let r = request_from(&self.tls, src, self.port, method, path, &h, body, timeout).await?;
        self.keep_cookies(&r);
        Ok(r)
    }

    /// A JSON request: waits out `429 throttled`, signs in again on `401`.
    pub async fn call(&self, method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> Res<Resp> {
        self.call_with(self.src, true, method, path, body, timeout).await
    }

    /// [`Web::call`] unpaced, from the loopback address `src` with this client's session (a stall capture slot's
    /// reads: the server counts its connections per client address). A sign-in again still comes from the client's
    /// own address.
    pub async fn call_from(
        &self,
        src: std::net::Ipv4Addr,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Res<Resp> {
        self.call_with(Some(src), false, method, path, body, timeout).await
    }

    async fn call_with(
        &self,
        src: Option<std::net::Ipv4Addr>,
        paced: bool,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Res<Resp> {
        let bytes = body.map(|b| serde_json::to_vec(b).unwrap_or_default()).unwrap_or_default();
        let ct: Vec<(&str, String)> =
            if body.is_some() { vec![("Content-Type", "application/json".into())] } else { Vec::new() };
        let mut last = None;
        for _ in 0..4 {
            let r = self.raw_from(src, method, path, &bytes, &ct, paced, timeout).await?;
            if r.status == 429 {
                self.throttled.fetch_add(1, Ordering::Relaxed);
                tokio::time::sleep(r.retry_after().unwrap_or(Duration::from_secs(2)).min(Duration::from_secs(30)))
                    .await;
                last = Some(r);
                continue;
            }
            if r.status == 401 && r.code() == "not_signed_in" && path != "/api/v1/session" {
                self.signed_in_again.fetch_add(1, Ordering::Relaxed);
                self.sign_in().await?;
                last = Some(r);
                continue;
            }
            return Ok(r);
        }
        last.ok_or_else(|| format!("{method} {path}: no answer"))
    }

    pub async fn get(&self, path: &str) -> Res<Resp> {
        self.call("GET", path, None, Duration::from_secs(60)).await
    }

    pub async fn send(&self, method: &str, path: &str, body: Value) -> Res<Resp> {
        self.call(method, path, Some(&body), Duration::from_secs(300)).await
    }

    pub async fn sign_in(&self) -> Res<()> {
        let body = serde_json::json!({ "name": self.name, "password": self.password });
        let bytes = serde_json::to_vec(&body).unwrap_or_default();
        for _ in 0..10 {
            let r = self
                .raw(
                    "POST",
                    "/api/v1/session",
                    &bytes,
                    &[("Content-Type", "application/json".into())],
                    true,
                    Duration::from_secs(60),
                )
                .await?;
            if r.ok() {
                return Ok(());
            }
            if r.status == 429 {
                tokio::time::sleep(r.retry_after().unwrap_or(Duration::from_secs(5)).min(Duration::from_secs(60)))
                    .await;
                continue;
            }
            return Err(format!("sign-in: {} {}", r.status, r.short()));
        }
        Err("sign-in: still throttled".into())
    }
}
