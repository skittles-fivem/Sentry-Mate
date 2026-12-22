//! UI packs: the interface the browser runs (docs/plans/rust-can-logger.md, "UI packs").
//!
//! - **Built in**: `instrument` alone, embedded in the binary ([`builtin`]): every folder of `ui/packs`. The other
//!   designs (Horizon, Manager, Console, Logbook, Pebble) are archived in `ui/archived`, not built in; a choice of
//!   one saved before (a person's `ui_pack`, the one for everyone) names no pack here, so the default is served.
//!   [`DEFAULT_PACK`] (`instrument`) is the one served until an admin chooses another (uploaded) one for everyone.
//! - **Uploaded** (admins who see every car, since a design runs in everyone's browser; their password and two-step
//!   code again): a `.zip` with `ui.json` and `web/` (one folder around them is fine), checked before anything is kept
//!   ([`check_zip`]): at most 50 MB and 2,000 files, no absolute paths, no `..`, no links, safe names only,
//!   web file types only, a `web/index.html`, and a `ui.json` with `name`, `version` and `api`. Kept sealed with
//!   the vault. Its files take the place of the default built-in pack's files with the same path, so a pack can change
//!   one stylesheet or the whole interface.
//! - **Which one a browser gets**: the person's own choice (`ui_pack` in their preferences), else the one chosen for
//!   everyone, else [`DEFAULT_PACK`]. `/original` shows the default built-in pack in that browser whatever was
//!   chosen (a broken pack can't lock anyone out), until `/original/off`. A pack made for another API version
//!   (`api` in its `ui.json`) can be installed and downloaded but not chosen; one chosen before is passed over for
//!   the default. A damaged list of packs or choice is put aside at start, and the server starts with the built-in
//!   packs.
//! - **Loaded** off the async threads, once for every request that waits for it, and kept among the last few used
//!   ([`CACHED_PACKS`], [`CACHED_BYTES`]). A download's zip is built once per loaded pack and shared.
//! - **Served** with a strict CSP (scripts and styles only from the pack's own files, no inline scripts, connections
//!   and images only to the server and the tile server, `wasm-unsafe-eval` for packs written in Rust,
//!   `frame-ancestors 'none'`), exact MIME types, `nosniff`, `ETag`s (`304` when unchanged), no directory
//!   listings. Text files in brotli or gzip when the browser accepts it ([`compress`]: the brotli copies of what
//!   the built-in packs serve made at build time). `index.html` (`Cache-Control: no-cache`) loads the pack's files under
//!   `/_v/<version>/`, cached for good ([`IMMUTABLE`]), and preloads the modules the first page needs ([`index`]);
//!   any other address of a file is `no-cache` (an old version's address too: it gives the current file, so a tab
//!   open across an update keeps working). Every answer says which build of the packs the server runs
//!   ([`BUILD_HEADER`]), and `index.html` says it too ([`index::BUILD_META`]): the build the page itself is. A path with no file extension that is no file gets `index.html` (the pages'
//!   own routes); `mock-api.js` and the like are never served.
//!
//! The API (all under `/api/v1`):
//!
//! | Route | Who | |
//! |---|---|---|
//! | `GET /ui-packs` | everyone | `{ items: [pack], chosen, default }` |
//! | `POST /ui-packs` | admin of every car | the zip as the body; password in `X-Sentry-Mate-Password` (UTF-8) or `X-Sentry-Mate-Password-Encoded` (percent-encoded), two-step code in `X-Sentry-Mate-Code` -> 201 pack |
//! | `PUT /ui-packs/chosen` | admin of every car | `{ pack, confirm_password, code }`: the pack for everyone |
//! | `DELETE /ui-packs/{pack}` | admin of every car | `{ confirm_password, code }`: an uploaded pack |
//! | `GET /ui-packs/{pack}/download` | everyone | the pack as a zip, to start one's own from |
//!
//! A pack is `{ id, name, description, author, version, api, api_supported, builtin, sha256, files, bytes,
//! installed_ms, chosen }`.

pub mod builtin;
pub mod compress;
pub mod index;
pub mod zip;

use crate::accounts_admin::{confirm_code, confirm_password};
use crate::ctx::{Admin, JsonBody, Viewer};
use crate::error::{ApiError, ApiResult, Fields};
use crate::resources::notices::Notice;
use crate::{AppState, Conn};
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, put};
use axum::{Json, Router};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use vault::Vault;

pub const DEFAULT_PACK: &str = "instrument";
pub const MAX_ZIP_BYTES: usize = 50 << 20;
pub const MAX_FILES: usize = 2000;
/// Unpacked, all files together (a zip bomb stops here).
pub const MAX_UNPACKED_BYTES: u64 = 200 << 20;
/// Uploaded packs kept in memory at once, at most.
pub const CACHED_PACKS: usize = 4;
/// Bytes of uploaded packs kept in memory at once, at most (their files, and their zip once one was downloaded);
/// the pack used last is kept whatever its size.
pub const CACHED_BYTES: u64 = 256 << 20;
/// A pack upload's body arrives within this.
pub const UPLOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// The cookie `/original` sets.
pub const ORIGINAL_COOKIE: &str = "__Host-sentry-mate-ui";
const LABEL: &str = "web/ui-pack";
const INDEX_LABEL: &str = "web/ui-packs";
const CHOSEN_LABEL: &str = "web/ui-pack-chosen";
/// Never served, whatever a pack holds: the packs' made-up stand-in for the API.
const NEVER_SERVED: &[&str] = &["mock-api.js", "mock-api.mjs"];

/// The file types a pack may hold, and the type each is served as.
pub fn mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        "md" => "text/markdown; charset=utf-8",
        _ => return None,
    })
}

/// `https://host[:port]`, nothing else (a CSP source the settings may add for the tile server).
pub fn valid_origin(o: &str) -> bool {
    let Some(rest) = o.strip_prefix("https://") else { return false };
    let (host, port) = rest.split_once(':').map_or((rest, None), |(h, p)| (h, Some(p)));
    !host.is_empty()
        && host.len() <= 253
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !host.starts_with(['.', '-'])
        && port.is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The Content-Security-Policy of every pack file (`tiles`: for a signed-in page only, [`serve_file`]).
pub fn csp(tiles: &[String]) -> String {
    let extra: String = tiles.iter().filter(|t| valid_origin(t)).map(|t| format!(" {t}")).collect();
    format!(
        "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; img-src 'self' data: blob:{extra}; \
         font-src 'self'; connect-src 'self'{extra}; worker-src 'self' blob:; manifest-src 'self'; object-src 'none'; \
         base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    )
}

/// What a pack says about itself (`ui.json`) and what the server knows of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Meta {
    pub id: String,
    pub name: String,
    pub description: String,
    pub author: String,
    pub version: String,
    pub api: u32,
    pub builtin: bool,
    /// SHA-256 of the uploaded zip (of the files, for a built-in pack).
    pub sha256: String,
    pub files: usize,
    pub bytes: u64,
    pub installed_ms: Option<u64>,
}

impl Meta {
    /// Whether this server speaks the API the pack was made for (else it can't be chosen).
    pub fn supported(&self) -> bool {
        self.api == crate::API_VERSION
    }

    fn json(&self, chosen: &str) -> Value {
        json!({
            "id": self.id, "name": self.name, "description": self.description, "author": self.author,
            "version": self.version, "api": self.api, "api_supported": self.api == crate::API_VERSION,
            "builtin": self.builtin, "sha256": self.sha256, "files": self.files, "bytes": self.bytes,
            "installed_ms": self.installed_ms, "chosen": self.id == chosen,
        })
    }
}

#[derive(Deserialize)]
struct UiJson {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author: String,
    version: String,
    api: u32,
}

/// The brotli quality of a copy made while a page waits for it, for dozens of files after each start when an uploaded
/// pack is laid over the built-in one's sources: quality 11 takes many times as long for a somewhat smaller file.
const WAITED_BROTLI: u32 = 5;
/// The same for the page itself (`index.html`): one small file, sent on every load.
const PAGE_BROTLI: u32 = 11;
/// The gzip level of a copy (always made while a page waits, for a browser without brotli).
const WAITED_GZIP: u32 = 6;

/// A file ready to serve, with its compressed copies: the brotli copies of what the built-in packs serve made at build
/// time, the others the first time someone asks for one ([`compress`]).
pub struct PackFile {
    pub bytes: Bytes,
    pub etag: String,
    pub mime: &'static str,
    /// The brotli quality of a copy made on a request.
    quality: u32,
    br: std::sync::OnceLock<Option<Bytes>>,
    gz: std::sync::OnceLock<Option<Bytes>>,
}

/// An encoding a file is sent in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Identity,
    Brotli,
    Gzip,
}

impl Encoding {
    /// The best one the request accepts (`Accept-Encoding`), brotli first.
    pub fn accepted(headers: &HeaderMap) -> (bool, bool) {
        let mut br = false;
        let mut gz = false;
        for v in headers.get_all(header::ACCEPT_ENCODING).iter().filter_map(|v| v.to_str().ok()) {
            for part in v.split(',') {
                let mut it = part.split(';');
                let name = it.next().unwrap_or("").trim().to_ascii_lowercase();
                let refused = it.any(|p| {
                    p.trim().strip_prefix("q=").and_then(|q| q.trim().parse::<f32>().ok()).is_some_and(|q| q <= 0.0)
                });
                if refused {
                    continue;
                }
                match name.as_str() {
                    "br" => br = true,
                    "gzip" | "x-gzip" => gz = true,
                    "*" => {
                        br = true;
                        gz = true;
                    }
                    _ => {}
                }
            }
        }
        (br, gz)
    }

    pub fn name(self) -> Option<&'static str> {
        match self {
            Encoding::Identity => None,
            Encoding::Brotli => Some("br"),
            Encoding::Gzip => Some("gzip"),
        }
    }
}

/// Brotli copies of files, by the SHA-256 of their bytes.
type Copies = HashMap<&'static str, &'static [u8]>;

/// The build-time copies of the built-in packs' files.
fn precompressed() -> &'static Copies {
    static TABLE: std::sync::LazyLock<Copies> =
        std::sync::LazyLock::new(|| builtin::PRECOMPRESSED.iter().copied().collect());
    &TABLE
}

impl PackFile {
    fn new(path: &str, bytes: Bytes, etag: String, mime: &'static str, sum: &[u8]) -> PackFile {
        let f = PackFile {
            bytes,
            etag,
            mime,
            quality: WAITED_BROTLI,
            br: std::sync::OnceLock::new(),
            gz: std::sync::OnceLock::new(),
        };
        if !compress::compressible(path) || f.bytes.len() < compress::MIN_BYTES {
            let _ = f.br.set(None);
            let _ = f.gz.set(None);
        } else if let Some(br) = precompressed().get(hex::encode(sum).as_str()) {
            let _ = f.br.set(Some(Bytes::from_static(br)));
        }
        f
    }

    /// The copy to send for a request that accepts `br` / `gzip`, made now if it wasn't yet (at a quicker level: the
    /// request waits for it).
    pub fn encoded(&self, (br, gz): (bool, bool)) -> (Encoding, Bytes) {
        let raw = &self.bytes;
        if br {
            let c = self.br.get_or_init(|| {
                let b = compress::brotli(raw, self.quality);
                compress::worth(raw.len(), b.len()).then(|| Bytes::from(b))
            });
            if let Some(c) = c {
                return (Encoding::Brotli, c.clone());
            }
        }
        if gz {
            let c = self.gz.get_or_init(|| {
                let g = compress::gzip(raw, WAITED_GZIP);
                compress::worth(raw.len(), g.len()).then(|| Bytes::from(g))
            });
            if let Some(c) = c {
                return (Encoding::Gzip, c.clone());
            }
        }
        (Encoding::Identity, raw.clone())
    }

    /// Whether the file is sent compressed to a request that accepts it (so its answers vary by `Accept-Encoding`).
    fn may_compress(&self) -> bool {
        !matches!(self.br.get(), Some(None)) || !matches!(self.gz.get(), Some(None))
    }

    fn size(&self) -> u64 {
        let copy =
            |c: &std::sync::OnceLock<Option<Bytes>>| c.get().and_then(|c| c.as_ref()).map_or(0, |b| b.len() as u64);
        self.bytes.len() as u64 + copy(&self.br) + copy(&self.gz)
    }
}

/// A pack in memory: its files by path under `web/`; files it doesn't have come from `base`.
pub struct Loaded {
    pub meta: Meta,
    pub ui_json: Bytes,
    pub files: HashMap<String, PackFile>,
    /// A built-in pack's bundled and minified files (a release build: `ui/tools/bundle`), served in place of the
    /// file of the same path in `files`. `files` stays the sources: the zip a download gives, and what an uploaded
    /// pack is laid over (its own `core/fmt.js` must be the one its pages import).
    pub bundle: HashMap<String, PackFile>,
    pub base: Option<Arc<Loaded>>,
    /// A hash of every file it serves (its own and its base's): the `/_v/<version>/` its pages load their files
    /// under, cached for good ([`index`]).
    pub version: String,
    /// The build of the server that serves it ([`Packs::build`]; empty until [`Loaded::set_build`]), named in
    /// `index`.
    pub build: String,
    /// The `index.html` it serves: its own (or its base's) with the files it loads under `/_v/<version>/`, the
    /// modules the first page needs preloaded and the build named ([`index::rewrite`]).
    pub index: Option<PackFile>,
    /// The pack as a zip (its own files), built the first time someone downloads it.
    zip: std::sync::OnceLock<Bytes>,
}

impl Loaded {
    fn new(meta: Meta, ui_json: Bytes, list: Vec<(String, Bytes)>, base: Option<Arc<Loaded>>) -> Loaded {
        Loaded::with_bundle(meta, ui_json, list, Vec::new(), base)
    }

    /// A built-in pack with its bundled files ([`Loaded::bundle`]; none: served as its sources).
    pub fn bundled(meta: Meta, ui_json: Bytes, list: Vec<(String, Bytes)>, bundle: Vec<(String, Bytes)>) -> Loaded {
        Loaded::with_bundle(meta, ui_json, list, bundle, None)
    }

    fn with_bundle(
        meta: Meta,
        ui_json: Bytes,
        list: Vec<(String, Bytes)>,
        bundle: Vec<(String, Bytes)>,
        base: Option<Arc<Loaded>>,
    ) -> Loaded {
        let id = meta.id.clone();
        let map = |list: Vec<(String, Bytes)>| -> HashMap<String, PackFile> {
            list.into_iter()
                .filter_map(|(path, bytes)| {
                    let mime = mime(&path)?;
                    let sum = Sha256::digest(&bytes);
                    let etag = format!("\"{id}-{}\"", hex::encode(&sum[..12]));
                    let f = PackFile::new(&path, bytes, etag, mime, &sum);
                    Some((path, f))
                })
                .collect()
        };
        let files = map(list);
        let bundle = map(bundle);
        let mut h = Sha256::new();
        for set in [&files, &bundle] {
            let mut names: Vec<&String> = set.keys().collect();
            names.sort();
            for n in names {
                h.update(n.as_bytes());
                h.update([0]);
                h.update(set[n].etag.as_bytes());
            }
            h.update([1]);
        }
        if let Some(b) = &base {
            h.update(b.version.as_bytes());
        }
        let version = hex::encode(&h.finalize()[..8]);
        // an uploaded pack is served by the server its base was: the same build
        let build = base.as_ref().map(|b| b.build.clone()).unwrap_or_default();
        let mut l = Loaded {
            meta,
            ui_json,
            files,
            bundle,
            base,
            version,
            build: String::new(),
            index: None,
            zip: std::sync::OnceLock::new(),
        };
        l.set_build(&build);
        l
    }

    /// Names `build` (the server's [`Packs::build`]) in the `index.html` it serves ([`index::BUILD_META`]): the
    /// page can tell a server that runs another build from the one it was loaded from.
    pub fn set_build(&mut self, build: &str) {
        self.build = build.to_string();
        let source =
            self.files.get("index.html").or_else(|| self.base.as_ref().and_then(|b| b.files.get("index.html")));
        self.index = source.map(|src| {
            let (files, bundle, base) = (&self.files, &self.bundle, &self.base);
            let has = |p: &str| {
                bundle.contains_key(p)
                    || files.contains_key(p)
                    || base.as_ref().is_some_and(|b| b.files.contains_key(p))
            };
            let read = |p: &str| {
                bundle
                    .get(p)
                    .or_else(|| files.get(p))
                    .or_else(|| base.as_ref().and_then(|b| b.files.get(p)))
                    .map(|f| f.bytes.clone())
            };
            let mut pages: Vec<&str> = bundle.keys().map(String::as_str).filter(|p| p.starts_with("pages/")).collect();
            pages.sort_unstable();
            let mut html = String::from_utf8_lossy(&src.bytes).into_owned();
            // an uploaded page over the built-in app.css: that sheet's fonts stand in first.css
            if base.is_some() && !files.contains_key("app.css") && has("first.css") {
                html = index::link_first_css(&html);
            }
            let html = index::rewrite(&html, &self.version, build, &pages, &has, &read);
            let bytes = Bytes::from(html);
            let sum = Sha256::digest(&bytes);
            let etag = format!("\"{}-{}\"", self.meta.id, hex::encode(&sum[..12]));
            PackFile {
                quality: if bytes.len() <= 128 << 10 { PAGE_BROTLI } else { WAITED_BROTLI },
                ..PackFile::new("index.html", bytes, etag, "text/html; charset=utf-8", &sum)
            }
        });
    }

    /// The pack as a zip (`ui.json` and `web/`), built once and shared by every download of it.
    pub fn zip(&self) -> Bytes {
        self.zip
            .get_or_init(|| {
                let mut files: Vec<(String, &[u8])> = vec![("ui.json".into(), &self.ui_json[..])];
                let mut names: Vec<&String> = self.files.keys().collect();
                names.sort();
                for n in names {
                    if let Some(f) = self.files.get(n) {
                        files.push((format!("web/{n}"), &f.bytes[..]));
                    }
                }
                Bytes::from(zip::write(&files))
            })
            .clone()
    }

    /// The bytes it holds in memory (its own files, and its zip once built).
    fn size(&self) -> u64 {
        let files: u64 =
            self.files.values().chain(self.bundle.values()).chain(self.index.as_ref()).map(PackFile::size).sum();
        files + self.ui_json.len() as u64 + self.zip.get().map_or(0, |z| z.len() as u64)
    }

    /// A file of the pack as it is served (its bundled copy first), or of the pack under it (its sources).
    pub fn file(&self, path: &str) -> Option<&PackFile> {
        self.bundle
            .get(path)
            .or_else(|| self.files.get(path))
            .or_else(|| self.base.as_ref().and_then(|b| b.files.get(path)))
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    packs: Vec<Meta>,
}

/// The packs of this server.
pub struct Packs {
    dir: PathBuf,
    vault: Arc<Vault>,
    builtin: Vec<Arc<Loaded>>,
    index: RwLock<Index>,
    chosen: RwLock<String>,
    cache: Mutex<Vec<Arc<Loaded>>>,
    /// A lock per pack being loaded: one load, shared by every request that waits for it.
    loading: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    loads: std::sync::atomic::AtomicU64,
    /// Who put the design for everyone there, as [`notices`] read it last.
    put_by: Mutex<Option<PutBy>>,
    /// Which build of the built-in packs this server runs ([`Packs::build`]).
    build: String,
}

/// The newest audit entry that added or chose an uploaded design.
#[derive(Clone)]
struct PutBy {
    /// The design it was asked for, and the SHA-256 of its zip.
    id: String,
    sha256: String,
    /// The account of the entry and when, when there is one.
    entry: Option<(String, u64)>,
}

/// The header every answer carries with [`Packs::build`].
pub const BUILD_HEADER: &str = "x-sentry-mate-build";

fn build_of(builtin: &[Loaded]) -> String {
    let mut h = Sha256::new();
    for b in builtin {
        h.update(b.meta.id.as_bytes());
        h.update(b"\0");
        h.update(b.version.as_bytes());
        h.update(b"\0");
    }
    hex::encode(&h.finalize()[..8])
}

/// Drops the packs used longest ago until at most [`CACHED_PACKS`] and [`CACHED_BYTES`] are left (the last one
/// stays).
fn trim(c: &mut Vec<Arc<Loaded>>) {
    while c.len() > 1 && (c.len() > CACHED_PACKS || c.iter().map(|l| l.size()).sum::<u64>() > CACHED_BYTES) {
        c.remove(0);
    }
}

/// Moves a damaged file aside (`<name>.damaged-<ms>`), so the server starts without it and it can still be looked at.
fn put_aside(file: &std::path::Path, what: &str, e: &dyn std::fmt::Display) {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let aside = file.with_file_name(format!("{name}.damaged-{ms}"));
    match std::fs::rename(file, &aside) {
        Ok(()) => tracing::error!(
            "web: {what} can't be read ({e}); it was put aside as {} and the server starts with the built-in packs",
            aside.display()
        ),
        Err(re) => tracing::error!(
            "web: {what} can't be read ({e}) nor put aside ({re}); the server starts with the built-in packs"
        ),
    }
}

fn other(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

impl Packs {
    pub fn open(dir: PathBuf, vault: Arc<Vault>) -> std::io::Result<Packs> {
        std::fs::create_dir_all(&dir)?;
        let mut builtin = Vec::new();
        for b in builtin::PACKS {
            let ui: UiJson = serde_json::from_slice(b.ui_json).map_err(other)?;
            let mut h = Sha256::new();
            let mut bytes = 0u64;
            for (p, d) in b.files {
                h.update(p.as_bytes());
                h.update(d);
                bytes += d.len() as u64;
            }
            let meta = Meta {
                id: b.id.to_string(),
                name: ui.name,
                description: ui.description,
                author: ui.author,
                version: ui.version,
                api: ui.api,
                builtin: true,
                sha256: hex::encode(h.finalize()),
                files: b.files.len(),
                bytes,
                installed_ms: None,
            };
            let list = b.files.iter().map(|(p, d)| (p.to_string(), Bytes::from_static(d))).collect();
            let bundle = b.bundle.iter().map(|(p, d)| (p.to_string(), Bytes::from_static(d))).collect();
            builtin.push(Loaded::bundled(meta, Bytes::from_static(b.ui_json), list, bundle));
        }
        if builtin.is_empty() {
            return Err(other("no built-in UI pack was embedded"));
        }
        // the build is worked out from the built-in packs' versions, then named in their pages
        let build = build_of(&builtin);
        let builtin: Vec<Arc<Loaded>> = builtin
            .into_iter()
            .map(|mut l| {
                l.set_build(&build);
                Arc::new(l)
            })
            .collect();
        // a damaged list or choice is put aside: a broken pack can't keep the server from starting
        let index_file = dir.join("index.sealed");
        let index = match vault.read_file(&index_file, INDEX_LABEL).map_err(other).and_then(|raw| match raw {
            Some(raw) => serde_json::from_slice::<Index>(&raw).map_err(other),
            None => Ok(Index::default()),
        }) {
            Ok(i) => i,
            Err(e) => {
                put_aside(&index_file, "the list of uploaded UI packs", &e);
                Index::default()
            }
        };
        let chosen_file = dir.join("chosen.sealed");
        let chosen = match vault.read_file(&chosen_file, CHOSEN_LABEL) {
            Ok(Some(raw)) => String::from_utf8_lossy(&raw).trim().to_string(),
            Ok(None) => DEFAULT_PACK.to_string(),
            Err(e) => {
                put_aside(&chosen_file, "the UI pack chosen for everyone", &e);
                DEFAULT_PACK.to_string()
            }
        };
        let packs = Packs {
            dir,
            vault,
            builtin,
            index: RwLock::new(index),
            chosen: RwLock::new(chosen),
            cache: Mutex::new(Vec::new()),
            loading: Mutex::new(HashMap::new()),
            loads: std::sync::atomic::AtomicU64::new(0),
            put_by: Mutex::new(None),
            build,
        };
        if !packs.usable(&packs.chosen()) {
            *packs.chosen.write().unwrap_or_else(|e| e.into_inner()) = packs.default_id();
        }
        Ok(packs)
    }

    /// Which build of the interface this server runs: a short hash of every built-in pack's version, so it changes
    /// with any of their files (a new image). Every answer carries it in [`BUILD_HEADER`] and every `index.html`
    /// names it ([`index::BUILD_META`]): a tab opened before an update sees it change and loads its next page in full
    /// instead of mixing its old modules with new files, and a page a cache kept from before an update (drawn from
    /// the service worker's kept copy) sees that it is not the build the server runs and loads itself again once.
    pub fn build(&self) -> &str {
        &self.build
    }

    fn default_id(&self) -> String {
        if self.builtin.iter().any(|b| b.meta.id == DEFAULT_PACK) {
            DEFAULT_PACK.to_string()
        } else {
            self.builtin.first().map(|b| b.meta.id.clone()).unwrap_or_default()
        }
    }

    /// The default built-in pack (what `/original` shows and what uploaded packs are laid over).
    pub fn default_pack(&self) -> Arc<Loaded> {
        let id = self.default_id();
        self.builtin.iter().find(|b| b.meta.id == id).or(self.builtin.first()).cloned().unwrap_or_else(|| {
            // open() refuses a build without built-in packs
            Arc::new(Loaded::new(
                Meta {
                    id: String::new(),
                    name: String::new(),
                    description: String::new(),
                    author: String::new(),
                    version: String::new(),
                    api: crate::API_VERSION,
                    builtin: true,
                    sha256: String::new(),
                    files: 0,
                    bytes: 0,
                    installed_ms: None,
                },
                Bytes::new(),
                Vec::new(),
                None,
            ))
        })
    }

    pub fn exists(&self, id: &str) -> bool {
        self.builtin.iter().any(|b| b.meta.id == id)
            || self.index.read().unwrap_or_else(|e| e.into_inner()).packs.iter().any(|m| m.id == id)
    }

    /// Whether the pack exists and was made for the API this server speaks: what can be chosen and served.
    pub fn usable(&self, id: &str) -> bool {
        self.meta(id).is_some_and(|m| m.supported())
    }

    /// The pack chosen for everyone.
    pub fn chosen(&self) -> String {
        self.chosen.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Every pack: the built-in ones first, then the uploaded ones by name.
    pub fn list(&self) -> Vec<Meta> {
        let mut out: Vec<Meta> = self.builtin.iter().map(|b| b.meta.clone()).collect();
        let mut up = self.index.read().unwrap_or_else(|e| e.into_inner()).packs.clone();
        up.sort_by_key(|a| a.name.to_lowercase());
        out.extend(up);
        out
    }

    pub fn meta(&self, id: &str) -> Option<Meta> {
        self.list().into_iter().find(|m| m.id == id)
    }

    fn file_of(&self, sha256: &str) -> PathBuf {
        self.dir.join(format!("{sha256}.pack"))
    }

    /// A pack already in memory (a built-in one, or an uploaded one in the cache), without reading anything.
    pub fn cached(&self, id: &str) -> Option<Arc<Loaded>> {
        if let Some(b) = self.builtin.iter().find(|b| b.meta.id == id) {
            return Some(b.clone());
        }
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let i = c.iter().position(|l| l.meta.id == id)?;
        let l = c.remove(i);
        c.push(l.clone());
        Some(l)
    }

    /// A pack ready to serve (an uploaded one is read and opened when first used, then kept among the last few).
    /// It may read and unpack a whole pack: call it off the async threads ([`AppState::blocking`]). Requests that
    /// want the same pack while it loads wait for that one load.
    pub fn get(&self, id: &str) -> ApiResult<Arc<Loaded>> {
        if let Some(l) = self.cached(id) {
            return Ok(l);
        }
        let gate = self.loading.lock().unwrap_or_else(|e| e.into_inner()).entry(id.to_string()).or_default().clone();
        let held = gate.lock().unwrap_or_else(|e| e.into_inner());
        // loaded by the request this one waited for
        let r = match self.cached(id) {
            Some(l) => Ok(l),
            None => self.load(id),
        };
        drop(held);
        let mut loading = self.loading.lock().unwrap_or_else(|e| e.into_inner());
        // the last one out (the map's and ours are the only references left) takes the lock away
        if loading.get(id).is_some_and(|g| Arc::strong_count(g) <= 2) {
            loading.remove(id);
        }
        r
    }

    /// Applies the cache's limits again (after a pack in it grew: its zip was built).
    pub fn retrim(&self) {
        trim(&mut self.cache.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// After an audit entry about a design: [`notices`] reads the log again.
    fn forget_put_by(&self) {
        *self.put_by.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Times an uploaded pack was read from disk (for tests).
    #[doc(hidden)]
    pub fn loads(&self) -> u64 {
        self.loads.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn load(&self, id: &str) -> ApiResult<Arc<Loaded>> {
        self.loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let meta = self
            .index
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .packs
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| ApiError::not_found("no_such_pack"))?;
        let raw = self
            .vault
            .read_file(&self.file_of(&meta.sha256), LABEL)?
            .ok_or_else(|| ApiError::server(format!("the files of UI pack {id} are missing")))?;
        let (ui_json, list) = unpack(&raw).ok_or_else(|| ApiError::server(format!("UI pack {id} can't be read")))?;
        let loaded = Arc::new(Loaded::new(meta, ui_json, list, Some(self.default_pack())));
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        c.retain(|l| l.meta.id != id);
        c.push(loaded.clone());
        trim(&mut c);
        Ok(loaded)
    }

    fn save_index(&self, index: &Index) -> ApiResult<()> {
        let plain = serde_json::to_vec(index)?;
        Ok(self.vault.write_file(&self.dir.join("index.sealed"), INDEX_LABEL, &plain)?)
    }

    /// Keeps a checked pack (sealed), replacing an uploaded pack with the same id.
    pub fn install(&self, checked: Checked, now_ms: u64) -> ApiResult<Meta> {
        if self.builtin.iter().any(|b| b.meta.id == checked.meta.id) {
            return Err(ApiError::invalid("name", "This is the name of a built-in pack: give the pack another name."));
        }
        let mut meta = checked.meta;
        meta.installed_ms = Some(now_ms);
        let path = self.file_of(&meta.sha256);
        self.vault.write_file(&path, LABEL, &pack_bytes(&checked.ui_json, &checked.files))?;
        let mut idx = self.index.write().unwrap_or_else(|e| e.into_inner());
        let old: Vec<Meta> = idx.packs.iter().filter(|m| m.id == meta.id).cloned().collect();
        let mut next = Index { packs: idx.packs.iter().filter(|m| m.id != meta.id).cloned().collect() };
        next.packs.push(meta.clone());
        self.save_index(&next)?;
        *idx = next;
        drop(idx);
        for o in old.iter().filter(|o| o.sha256 != meta.sha256) {
            let _ = std::fs::remove_file(self.file_of(&o.sha256));
        }
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| l.meta.id != meta.id);
        Ok(meta)
    }

    /// Removes an uploaded pack; if it was the one for everyone, the default built-in pack is again.
    pub fn remove(&self, id: &str) -> ApiResult<Meta> {
        if self.builtin.iter().any(|b| b.meta.id == id) {
            return Err(ApiError::conflict("builtin", "A built-in pack can't be removed."));
        }
        let mut idx = self.index.write().unwrap_or_else(|e| e.into_inner());
        let meta = idx.packs.iter().find(|m| m.id == id).cloned().ok_or_else(|| ApiError::not_found("no_such_pack"))?;
        let next = Index { packs: idx.packs.iter().filter(|m| m.id != id).cloned().collect() };
        self.save_index(&next)?;
        *idx = next;
        drop(idx);
        let _ = std::fs::remove_file(self.file_of(&meta.sha256));
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).retain(|l| l.meta.id != id);
        if self.chosen() == id {
            self.choose(&self.default_id())?;
        }
        Ok(meta)
    }

    /// Chooses the pack for everyone (`422` on `pack` for a pack made for another API version).
    pub fn choose(&self, id: &str) -> ApiResult<()> {
        let Some(meta) = self.meta(id) else {
            return Err(ApiError::invalid("pack", "No such UI pack on this server."));
        };
        if !meta.supported() {
            return Err(ApiError::invalid("pack", &unsupported(&meta)));
        }
        let mut c = self.chosen.write().unwrap_or_else(|e| e.into_inner());
        self.vault.write_file(&self.dir.join("chosen.sealed"), CHOSEN_LABEL, id.as_bytes())?;
        *c = id.to_string();
        Ok(())
    }
}

/// Why a pack can't be chosen.
pub fn unsupported(m: &Meta) -> String {
    format!(
        "This pack was made for API version {}; this server speaks version {}. It can be downloaded, not chosen.",
        m.api,
        crate::API_VERSION
    )
}

const MAGIC: &[u8] = b"SMPACK1\n";

/// The sealed form of a pack: `ui.json`, then each file (name, bytes).
fn pack_bytes(ui: &[u8], files: &[(String, Bytes)]) -> Vec<u8> {
    let mut out = Vec::from(MAGIC);
    let mut put = |name: &str, data: &[u8]| {
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    };
    put("ui.json", ui);
    for (n, d) in files {
        put(n, d);
    }
    out
}

fn unpack(raw: &[u8]) -> Option<(Bytes, Vec<(String, Bytes)>)> {
    let mut b = raw.strip_prefix(MAGIC)?;
    let mut ui = None;
    let mut files = Vec::new();
    while !b.is_empty() {
        let n = usize::from(u16::from_le_bytes([*b.first()?, *b.get(1)?]));
        let name = std::str::from_utf8(b.get(2..2 + n)?).ok()?.to_string();
        b = &b[2 + n..];
        let len = u32::from_le_bytes(b.get(..4)?.try_into().ok()?) as usize;
        let data = Bytes::copy_from_slice(b.get(4..4 + len)?);
        b = &b[4 + len..];
        if ui.is_none() && name == "ui.json" {
            ui = Some(data);
        } else {
            files.push((name, data));
        }
    }
    Some((ui?, files))
}

/// A pack that passed every check, ready to keep.
pub struct Checked {
    pub meta: Meta,
    pub ui_json: Bytes,
    /// Files under `web/`, by their path there.
    pub files: Vec<(String, Bytes)>,
}

fn safe_path(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 200
        && !p.starts_with('/')
        && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        && p.trim_end_matches('/').split('/').all(|seg| !seg.is_empty() && !seg.starts_with('.'))
}

/// The id no uploaded pack may have: `PUT /ui-packs/chosen` is the choice for everyone, not a pack.
pub const RESERVED_ID: &str = "chosen";

fn slug(name: &str) -> String {
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    s.trim_matches('-').chars().take(40).collect::<String>().trim_end_matches('-').to_string()
}

/// Checks an uploaded zip (see the module's notes). `Err` is `422` naming what is wrong.
pub fn check_zip(zip_bytes: &[u8]) -> ApiResult<Checked> {
    let refuse = |why: String| ApiError::invalid("zip", &why);
    if zip_bytes.len() > MAX_ZIP_BYTES {
        return Err(ApiError::too_large(MAX_ZIP_BYTES));
    }
    let limits = zip::Limits {
        max_entries: MAX_FILES * 2,
        max_entry_bytes: MAX_ZIP_BYTES as u64,
        max_total_bytes: MAX_UNPACKED_BYTES,
    };
    let entries = zip::read(zip_bytes, limits).map_err(|r| refuse(r.0))?;
    for e in &entries {
        if !safe_path(&e.name) {
            return Err(refuse(format!(
                "{}: names may hold only letters, digits, . _ - and /, with no absolute path, no .. and no hidden files.",
                e.name.chars().take(80).collect::<String>()
            )));
        }
    }
    // one folder around ui.json and web/ (as zipping a folder makes it) is fine: a first folder is that one only
    // when ui.json is in it (web/ alone is the pack's own folder, not a wrapping)
    let has_root_ui = entries.iter().any(|e| e.name == "ui.json");
    let prefix = if has_root_ui {
        String::new()
    } else {
        match entries.first().and_then(|e| e.name.split('/').next()) {
            Some(f)
                if entries.iter().all(|e| e.name.starts_with(&format!("{f}/")))
                    && entries.iter().any(|e| !e.is_dir && e.name == format!("{f}/ui.json")) =>
            {
                format!("{f}/")
            }
            _ => return Err(refuse("The pack has no ui.json.".into())),
        }
    };
    let mut ui = None;
    let mut files = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for e in entries {
        let Some(name) = e.name.strip_prefix(&prefix) else { continue };
        if e.is_dir || name.is_empty() {
            continue;
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(refuse(format!("{name} is in the zip twice.")));
        }
        if name == "ui.json" {
            ui = Some(e.data);
            continue;
        }
        let Some(rel) = name.strip_prefix("web/") else {
            return Err(refuse(format!("{name}: a pack holds only ui.json and the web/ folder.")));
        };
        if mime(rel).is_none() {
            return Err(refuse(format!(
                "{name}: only web files are taken (html, css, js, mjs, json, webmanifest, svg, png, jpg, webp, avif, \
                 gif, ico, woff, woff2, ttf, wasm, txt, md)."
            )));
        }
        files.push((rel.to_string(), Bytes::from(e.data)));
    }
    if files.len() > MAX_FILES {
        return Err(refuse(format!("The pack holds more than {MAX_FILES} files.")));
    }
    let ui_raw = ui.ok_or_else(|| refuse("The pack has no ui.json.".into()))?;
    if !files.iter().any(|(p, _)| p == "index.html") {
        return Err(refuse("The pack has no web/index.html.".into()));
    }
    let parsed: UiJson = serde_json::from_slice(&ui_raw).map_err(|e| refuse(format!("ui.json can't be read: {e}")))?;
    let mut f = Fields::new();
    if parsed.name.trim().is_empty() || parsed.name.chars().count() > 64 {
        f.add("name", "ui.json: name is 1 to 64 characters.");
    }
    if parsed.version.trim().is_empty() || parsed.version.chars().count() > 32 {
        f.add("version", "ui.json: version is 1 to 32 characters.");
    }
    if parsed.description.chars().count() > 2000 || parsed.author.chars().count() > 200 {
        f.add("description", "ui.json: description (2,000) or author (200 characters) too long.");
    }
    if parsed.api == 0 {
        f.add("api", "ui.json: api is the API version the pack was made for (1).");
    }
    let id = slug(&parsed.name);
    if id.is_empty() {
        f.add("name", "ui.json: the name needs letters or digits.");
    }
    if id == RESERVED_ID {
        f.add("name", "ui.json: this name is taken by the server (/ui-packs/chosen): give the pack another name.");
    }
    f.invalid()?;
    let bytes = files.iter().map(|(_, d)| d.len() as u64).sum();
    let meta = Meta {
        id,
        name: parsed.name.trim().to_string(),
        description: parsed.description,
        author: parsed.author,
        version: parsed.version.trim().to_string(),
        api: parsed.api,
        builtin: false,
        sha256: hex::encode(Sha256::digest(zip_bytes)),
        files: files.len(),
        bytes,
        installed_ms: None,
    };
    Ok(Checked { meta, ui_json: Bytes::from(ui_raw), files })
}

/// The id of the pack a browser gets: the person's own, else the one for everyone, else the default (each only
/// when it can be served: [`Packs::usable`]).
pub fn pick_id(app: &AppState, own: Option<&str>) -> String {
    own.filter(|p| app.packs.usable(p)).map(str::to_string).unwrap_or_else(|| {
        let chosen = app.packs.chosen();
        if app.packs.usable(&chosen) { chosen } else { app.packs.default_id() }
    })
}

/// The pack a browser gets: `/original`'s, else [`pick_id`]'s (the default when it can't be read). It may load a
/// pack: call it off the async threads.
pub fn pick(app: &AppState, original: bool, own: Option<&str>) -> Arc<Loaded> {
    if original {
        return app.packs.default_pack();
    }
    app.packs.get(&pick_id(app, own)).unwrap_or_else(|_| app.packs.default_pack())
}

/// `ui_pack` of `/about`: the pack this browser is served (from the list, nothing is loaded): the default one while
/// it has `/original`'s cookie (`"original": true`), else this account's [`pick_id`].
pub fn about_ui_pack(app: &AppState, v: Option<&Viewer>, original: bool) -> Value {
    let own = v.and_then(|v| app.accounts.account(v.id())).and_then(|a| a.ui_pack);
    let meta = if original { None } else { app.packs.meta(&pick_id(app, own.as_deref())) };
    let m = meta.unwrap_or_else(|| app.packs.default_pack().meta.clone());
    json!({ "id": m.id, "name": m.name, "version": m.version, "api": m.api, "original": original })
}

/// Lets a response end `/original` in this browser: a pack was just chosen, so it is the one to show (else the
/// cookie, set once and kept a year, would keep serving the default pack whatever the person picks).
pub fn end_original(res: &mut Response, headers: &HeaderMap) {
    if original(headers)
        && let Ok(v) = HeaderValue::from_str(&original_cookie(false))
    {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/ui-packs", get(list).post(upload).layer(DefaultBodyLimit::max(MAX_ZIP_BYTES + 1024)))
        // `chosen` is no pack's id ([`RESERVED_ID`]); one installed before that was checked can still be removed
        .route("/api/v1/ui-packs/chosen", put(choose).delete(remove_reserved))
        .route("/api/v1/ui-packs/{pack}", delete(remove))
        .route("/api/v1/ui-packs/{pack}/download", get(download))
}

async fn list(State(app): State<AppState>, _v: Viewer, q: crate::Params) -> ApiResult<Response> {
    let chosen = app.packs.chosen();
    let items: Vec<Value> = app.packs.list().iter().map(|m| m.json(&chosen)).collect();
    let answer = json!({ "items": items, "next": null, "chosen": chosen, "default": app.packs.default_id() });
    crate::csv::answer(&q, "ui-packs", answer)
}

/// The newest audit entry that added or chose the design `m` (read from the log once, then kept until the next one).
fn put_by(app: &AppState, m: &Meta) -> ApiResult<Option<(String, u64)>> {
    // (held while the log is read: an entry written meanwhile is forgotten after it, never before)
    let mut kept = app.packs.put_by.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = kept.as_ref().filter(|p| p.id == m.id && p.sha256 == m.sha256) {
        return Ok(p.entry.clone());
    }
    let want = format!("ui-pack:{}", m.id);
    let mut cursor: Option<String> = None;
    let entry = loop {
        let page = app.accounts.audit().list(accounts::audit::MAX_PAGE, cursor.as_deref())?;
        let found = page.entries.into_iter().find(|e| {
            matches!(e.action.as_str(), "ui-pack-installed" | "ui-pack-chosen")
                && crate::ctx::split_details(&e.details).0.as_deref() == Some(want.as_str())
        });
        if let Some(e) = found {
            break e.account.map(|a| (a, e.t_ms));
        }
        match page.next {
            Some(c) => cursor = Some(c),
            None => break None,
        }
    };
    *kept = Some(PutBy { id: m.id.clone(), sha256: m.sha256.clone(), entry: entry.clone() });
    Ok(entry)
}

/// The notice for admins who see every car (`ui_pack_by_some_cars_admin`): the design everyone gets is an uploaded one
/// that an admin of only some cars added or chose last. They no longer can ([`EVERY_CAR`]), but one from before stays
/// chosen, since the owner may have wanted it: an admin who sees every car chooses it again, or removes it, and the
/// notice goes. It may read the audit log: call it off the async threads.
pub fn notices(app: &AppState) -> Vec<Notice> {
    let Some(m) = app.packs.meta(&app.packs.chosen()).filter(|m| !m.builtin) else { return Vec::new() };
    let (who, at_ms) = match put_by(app, &m) {
        Ok(Some(p)) => p,
        Ok(None) => return Vec::new(),
        Err(e) => {
            tracing::warn!("web: who chose the design {} can't be read from the audit log: {}", m.id, e.message);
            return Vec::new();
        }
    };
    // (an account that was removed or renamed since says nothing of what it saw)
    let some_cars = app
        .accounts
        .account_named(&who)
        .and_then(|a| app.accounts.car_access(a.id).ok())
        .is_some_and(|cars| !matches!(cars, accounts::CarAccess::All));
    if !some_cars {
        return Vec::new();
    }
    vec![Notice {
        code: "ui_pack_by_some_cars_admin",
        level: "warning",
        message: format!(
            "The design everyone gets, {}, was put there by {who}, who sees only some cars. A design runs in \
             everyone's browser: if you did not want it, remove it; if you did, choose it again. Its zip's \
             SHA-256 is {}.",
            m.name, m.sha256
        ),
        since_ms: Some(at_ms),
        fix_link: None,
        detail: Some(json!({ "pack": m.id, "name": m.name, "sha256": m.sha256, "account": who })),
    }]
}

/// Asks the admin's password (and two-step code) again, off the async threads.
async fn reconfirm(app: &AppState, v: &Viewer, body: Option<&JsonBody>, headers: &HeaderMap) -> ApiResult<()> {
    let password = confirm_password(body, headers)?;
    let code = confirm_code(body, headers)?;
    let v2 = v.clone();
    app.blocking_writes(move |app| Ok(app.accounts.confirm(v2.signed_in(), &password, code.as_deref())?)).await
}

/// Said to an admin of some cars who adds, chooses or removes a design.
const EVERY_CAR: &str =
    "A design runs in everyone's browser: only an admin who sees every car can add, choose or remove one.";

async fn upload(State(app): State<AppState>, Admin(v): Admin, req: Request) -> ApiResult<Response> {
    v.every_car(EVERY_CAR)?;
    let headers = req.headers().clone();
    reconfirm(&app, &v, None, &headers).await?;
    let zip_bytes = crate::ctx::read_body_within(req, MAX_ZIP_BYTES, UPLOAD_TIMEOUT).await?;
    let now = app.now();
    let v2 = v.clone();
    let meta = app
        .blocking_writes(move |app| {
            let checked = check_zip(&zip_bytes)?;
            // (the password was asked for before the zip came, which may take minutes)
            crate::control::settings::unchanged(app, &v2)?;
            app.packs.install(checked, now)
        })
        .await?;
    let summary = format!("Added the {} design, version {} (zip SHA-256 {}).", meta.name, meta.version, meta.sha256);
    v.audit(&app, "ui-pack-installed", Some(&format!("ui-pack:{}", meta.id)), &summary).await?;
    app.packs.forget_put_by();
    Ok((StatusCode::CREATED, Json(meta.json(&app.packs.chosen()))).into_response())
}

async fn choose(
    State(app): State<AppState>,
    Admin(v): Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Response> {
    v.every_car(EVERY_CAR)?;
    body.only(&["pack", "confirm_password", "code"])?;
    let id = body.req_str("pack")?.to_string();
    match app.packs.meta(&id) {
        None => return Err(ApiError::invalid("pack", "No such UI pack on this server.")),
        Some(m) if !m.supported() => return Err(ApiError::invalid("pack", &unsupported(&m))),
        Some(_) => {}
    }
    reconfirm(&app, &v, Some(&body), &headers).await?;
    let id2 = id.clone();
    app.blocking_writes(move |app| app.packs.choose(&id2)).await?;
    let (name, sha) = app.packs.meta(&id).map(|m| (m.name, m.sha256)).unwrap_or_else(|| (id.clone(), String::new()));
    let summary = format!("Chose the {name} design for everyone (SHA-256 {sha}).");
    v.audit(&app, "ui-pack-chosen", Some(&format!("ui-pack:{id}")), &summary).await?;
    app.packs.forget_put_by();
    let chosen = app.packs.chosen();
    let items: Vec<Value> = app.packs.list().iter().map(|m| m.json(&chosen)).collect();
    let mut res = Json(json!({ "items": items, "next": null, "chosen": chosen, "default": app.packs.default_id() }))
        .into_response();
    end_original(&mut res, &headers);
    Ok(res)
}

async fn remove(
    State(app): State<AppState>,
    Admin(v): Admin,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    v.every_car(EVERY_CAR)?;
    body.only(&["confirm_password", "code"])?;
    if !app.packs.exists(&id) {
        return Err(ApiError::not_found("no_such_pack"));
    }
    reconfirm(&app, &v, Some(&body), &headers).await?;
    let id2 = id.clone();
    let meta = app.blocking_writes(move |app| app.packs.remove(&id2)).await?;
    let summary = format!("Removed the {} design, version {} (zip SHA-256 {}).", meta.name, meta.version, meta.sha256);
    v.audit(&app, "ui-pack-removed", Some(&format!("ui-pack:{id}")), &summary).await?;
    Ok(Json(json!({ "deleted": true, "id": id })))
}

/// `DELETE /ui-packs/chosen`: the fixed route beside `/ui-packs/{pack}` answers for a pack with that id.
async fn remove_reserved(
    app: State<AppState>,
    admin: Admin,
    headers: HeaderMap,
    body: JsonBody,
) -> ApiResult<Json<Value>> {
    remove(app, admin, Path(RESERVED_ID.to_string()), headers, body).await
}

async fn download(State(app): State<AppState>, _v: Viewer, Path(id): Path<String>) -> ApiResult<Response> {
    // one zip per loaded pack, built once and shared by every download of it
    let (id, body) = app
        .blocking_writes(move |app| {
            let pack = app.packs.get(&id)?;
            let zip = pack.zip();
            // a pack whose zip was just built now holds more: the cache counts it
            app.packs.retrim();
            Ok((pack.meta.id.clone(), zip))
        })
        .await?;
    let mut res = body.into_response();
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"sentry-mate-ui-{id}.zip\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

fn original_cookie(on: bool) -> String {
    if on {
        format!("{ORIGINAL_COOKIE}=original; Path=/; Max-Age=31536000; Secure; HttpOnly; SameSite=Strict")
    } else {
        format!("{ORIGINAL_COOKIE}=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict")
    }
}

fn redirect_home(cookie: &str) -> Response {
    let mut res = StatusCode::SEE_OTHER.into_response();
    let h = res.headers_mut();
    h.insert(header::LOCATION, HeaderValue::from_static("/"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(v) = HeaderValue::from_str(cookie) {
        h.insert(header::SET_COOKIE, v);
    }
    res
}

/// `/original`: this browser gets the built-in interface, whatever pack was chosen.
pub async fn original_on() -> Response {
    redirect_home(&original_cookie(true))
}

/// `/original/off`: this browser gets the chosen interface again.
pub async fn original_off() -> Response {
    redirect_home(&original_cookie(false))
}

/// Whether this browser has `/original`'s cookie.
pub fn original(headers: &HeaderMap) -> bool {
    headers.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).any(|c| {
        c.split(';').filter_map(|p| p.trim().split_once('=')).any(|(k, v)| k == ORIGINAL_COOKIE && v == "original")
    })
}

fn plain(status: StatusCode, text: &'static str) -> Response {
    let mut res = (status, text).into_response();
    res.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"));
    res
}

/// Every path that is no route: `/api/...` gets `404 not_found`; anything else is a file of the pack.
pub async fn fallback(State(app): State<AppState>, req: Request) -> Response {
    let path = req.uri().path().to_string();
    if path == "/api" || path.starts_with("/api/") {
        return ApiError::new(404, "not_found", "No such API route.").into_response();
    }
    if req.method() != Method::GET && req.method() != Method::HEAD {
        let mut res = plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed");
        res.headers_mut().insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return res;
    }
    // a browser asks for a service worker's script with this header: only /sw.js (its own route) is one. A pack's
    // script registered as a worker would take over the whole site and outlive the pack and /original.
    if req.headers().contains_key("service-worker") {
        return plain(StatusCode::NOT_FOUND, "Not found");
    }
    let headers = req.headers().clone();
    let conn = req.extensions().get::<Conn>().copied();
    let token = conn.filter(|c| c.tls).and(crate::policy::session_token(&headers));
    let original = original(&headers);
    if token.is_none() {
        let ready = if original { Some(app.packs.default_pack()) } else { app.packs.cached(&pick_id(&app, None)) };
        if let Some(pack) = ready {
            return serve_file(&app, &pack, &path, &headers, false);
        }
    }
    let slot = req.extensions().get::<crate::server::ConnSlot>().cloned();
    let client = conn.map(|c| c.client(&crate::policy::device(&headers)));
    // signing in and loading an uploaded pack both read files: off the async threads
    let (pack, signed) = app
        .blocking_writes(move |app| {
            let signed = match (token, client) {
                (Some(token), Some(client)) => app.accounts.authenticate(&token, &client).ok(),
                _ => None,
            };
            if let (Some(_), Some(slot)) = (&signed, &slot) {
                slot.signed_in();
            }
            let in_session = signed.is_some();
            let own = signed.and_then(|s| s.account.ui_pack);
            Ok((pick(app, original, own.as_deref()), in_session))
        })
        .await
        .unwrap_or_else(|_| (app.packs.default_pack(), false));
    serve_file(&app, &pack, &path, &headers, signed)
}

/// Said beside the page of a request with a valid session (`Server-Timing`, the one header a page can read of its own
/// load), and nothing more: boot.js then sends the session's first reads at once in a browser that lost its storage.
pub const SIGNED_IN_TIMING: &str = "signed-in";

/// How long a file under `/_v/<version>/` is kept: its address changes whenever any file of the pack does.
pub const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// A pack file for a request path (see the module's notes). Under `/_v/<version>/` of the pack's current version a
/// file is cached for good ([`IMMUTABLE`]); everything else (`index.html` above all, and a version that is no longer
/// the pack's) is checked again every time (`no-cache`, `ETag`, `304`). An unknown or old version gives the current
/// file of that path, never `404`: a tab open across an update keeps loading (and its next page loads in full once
/// it sees [`BUILD_HEADER`] change). A file is sent in brotli or gzip when the
/// request accepts it and a compressed copy is smaller.
///
/// Only the page (`index.html`) of a request with a valid session (`signed`) names the online tile servers in its CSP:
/// one may be the owner's own, which is not for a stranger to read. The page's policy is the one its maps load tiles
/// under, so no other file needs them (and those under `/_v/` are kept by shared caches, the same for everyone).
pub fn serve_file(app: &AppState, pack: &Loaded, path: &str, headers: &HeaderMap, signed: bool) -> Response {
    let decoded = match percent_encoding::percent_decode_str(path).decode_utf8() {
        Ok(p) => p.into_owned(),
        Err(_) => return plain(StatusCode::NOT_FOUND, "Not found"),
    };
    let rel = decoded.trim_start_matches('/');
    let (rel, versioned) = match rel.strip_prefix(index::PREFIX.trim_start_matches('/')) {
        Some(rest) => match rest.split_once('/') {
            Some((v, rest)) => (rest, v == pack.version),
            None => return plain(StatusCode::NOT_FOUND, "Not found"),
        },
        None => (rel, false),
    };
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if rel.contains("..") || rel.contains('\\') || rel.contains("//") || rel.contains('\0') {
        return plain(StatusCode::NOT_FOUND, "Not found");
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if NEVER_SERVED.contains(&name) {
        return plain(StatusCode::NOT_FOUND, "Not found");
    }
    let page = rel == "index.html" || (!name.contains('.') && !rel.ends_with('/') && pack.file(rel).is_none());
    let file = if page {
        match &pack.index {
            Some(f) => f,
            None => return plain(StatusCode::NOT_FOUND, "Not found"),
        }
    } else {
        match pack.file(rel) {
            Some(f) => f,
            None => return plain(StatusCode::NOT_FOUND, "Not found"),
        }
    };
    let etag = if page || pack.files.contains_key(rel) || pack.bundle.contains_key(rel) || pack.base.is_none() {
        file.etag.clone()
    } else {
        format!("\"{}-{}", pack.meta.id, file.etag.trim_start_matches('"'))
    };
    let tiles = if signed && page { app.tiles() } else { Vec::new() };
    let policy = csp(&tiles);
    // a page with other tile servers in its policy is another page: a browser that holds the one from before the
    // sign-in is sent this one, never a `304`
    let etag = if tiles.is_empty() {
        etag
    } else {
        format!("{}-{}\"", etag.trim_end_matches('"'), hex::encode(&Sha256::digest(policy.as_bytes())[..6]))
    };
    // the page of a signed-in request says so (below): a `304` never hands that over to a signed-out one
    let told = signed && page;
    let etag = if told { format!("{}-in\"", etag.trim_end_matches('"')) } else { etag };
    let (encoding, body) = file.encoded(Encoding::accepted(headers));
    // each encoding is its own representation, with its own tag
    let etag = match encoding.name() {
        Some(e) => format!("{}.{e}\"", etag.trim_end_matches('"')),
        None => etag,
    };
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|t| t.trim().trim_start_matches("W/") == etag || t.trim() == "*"));
    let mut res = if fresh { StatusCode::NOT_MODIFIED.into_response() } else { body.into_response() };
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(file.mime));
    if let Some(e) = encoding.name() {
        h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(e));
    }
    let immutable = versioned && !page;
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(if immutable { IMMUTABLE } else { "no-cache" }));
    // which pack a path gives depends on who asks, except under the pack's own version
    let vary = match (immutable, file.may_compress()) {
        (true, true) => Some("Accept-Encoding"),
        (true, false) => None,
        (false, true) => Some("Cookie, Accept-Encoding"),
        (false, false) => Some("Cookie"),
    };
    if let Some(v) = vary {
        h.insert(header::VARY, HeaderValue::from_static(v));
    }
    if let Ok(v) = HeaderValue::from_str(&policy) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static(referrer_policy(&tiles)));
    if told {
        h.insert("server-timing", HeaderValue::from_static(SIGNED_IN_TIMING));
    }
    res
}

/// The Referrer-Policy of every pack file. `no-referrer` while no outside tile server is on. With online tiles, a
/// signed-in person's pages send their origin (`https://sentry.example:8443`, never a path, a car or a query) and
/// nothing more: OpenStreetMap's tile usage policy expects browsers to send a valid Referer and blocks tile
/// requests without one ("403 Access blocked"). The CSP allows no other outside origin, and links to other sites carry
/// `noreferrer`.
pub fn referrer_policy(tiles: &[String]) -> &'static str {
    if tiles.iter().any(|t| valid_origin(t)) { "strict-origin" } else { "no-referrer" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn referrer_only_the_origin_and_only_with_online_tiles() {
        assert_eq!(referrer_policy(&[]), "no-referrer");
        assert_eq!(referrer_policy(&["https://tile.openstreetmap.org".into()]), "strict-origin");
        assert_eq!(referrer_policy(&["javascript:x".into()]), "no-referrer");
    }

    #[test]
    fn names_and_types() {
        for ok in ["web/index.html", "web/core/app.js", "ui.json", "web/fonts/a-b_c.woff2", "pack/web/"] {
            assert!(safe_path(ok), "{ok}");
        }
        for bad in ["/etc/x", "web/../x", "web/.hidden", "web//x", "web/a b.js", "web\\x.js", "", "web/é.js"] {
            assert!(!safe_path(bad), "{bad}");
        }
        assert_eq!(mime("a.webmanifest"), Some("application/manifest+json"));
        assert_eq!(mime("a.exe"), None);
        assert_eq!(mime("noext"), None);
        assert_eq!(slug("My Pack!! v2"), "my-pack-v2");
        assert!(valid_origin("https://tile.openstreetmap.org"));
        assert!(valid_origin("https://tiles.example.org:8443"));
        for bad in ["http://x.org", "https://", "https://x.org/path", "https://x.org; script-src *", "https://a b"] {
            assert!(!valid_origin(bad), "{bad}");
        }
    }

    #[test]
    fn sealed_form_round_trips() {
        let files =
            vec![("index.html".to_string(), Bytes::from_static(b"<!doctype html>")), ("a.css".into(), Bytes::new())];
        let (ui, back) = unpack(&pack_bytes(b"{}", &files)).unwrap();
        assert_eq!((&ui[..], back), (&b"{}"[..], files));
        assert!(unpack(b"SMPACK1\n\x05\x00ab").is_none());
    }

    #[test]
    fn a_damaged_list_or_choice_is_put_aside_and_the_built_in_packs_serve() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let packs_dir = data.join("packs");
        std::fs::create_dir_all(&packs_dir).unwrap();
        std::fs::write(packs_dir.join("index.sealed"), b"not a sealed file").unwrap();
        // sealed, but with another label (as after a mix-up of files)
        v.write_file(&packs_dir.join("chosen.sealed"), "web/something-else", b"night-shift").unwrap();
        let packs = Packs::open(packs_dir.clone(), v.clone()).unwrap();
        assert_eq!(packs.chosen(), DEFAULT_PACK);
        assert!(packs.list().iter().all(|m| m.builtin));
        assert!(packs.default_pack().file("index.html").is_some());
        let names: Vec<String> =
            std::fs::read_dir(&packs_dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into()).collect();
        assert!(names.iter().any(|n| n.starts_with("index.sealed.damaged-")), "{names:?}");
        assert!(names.iter().any(|n| n.starts_with("chosen.sealed.damaged-")), "{names:?}");
        // and it opens again after that, as new
        assert!(Packs::open(packs_dir, v).is_ok());
    }

    /// The pack for everyone saved before it was archived (`ui/archived`): the default is served, with nothing
    /// put aside, and choosing again works.
    #[test]
    fn a_choice_for_everyone_of_a_pack_not_built_in_falls_back_to_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let packs_dir = data.join("packs");
        std::fs::create_dir_all(&packs_dir).unwrap();
        for archived in ["horizon", "manager", "console", "logbook", "pebble"] {
            v.write_file(&packs_dir.join("chosen.sealed"), CHOSEN_LABEL, archived.as_bytes()).unwrap();
            let packs = Packs::open(packs_dir.clone(), v.clone()).unwrap();
            assert!(!packs.exists(archived), "{archived} is not built in");
            assert_eq!(packs.chosen(), DEFAULT_PACK, "{archived}");
            assert_eq!(packs.default_pack().meta.id, DEFAULT_PACK);
            assert!(packs.default_pack().file("index.html").is_some());
            let names: Vec<String> = std::fs::read_dir(&packs_dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into())
                .collect();
            assert!(!names.iter().any(|n| n.contains("damaged")), "nothing put aside: {names:?}");
            packs.choose(DEFAULT_PACK).unwrap();
        }
    }

    #[test]
    fn the_cache_is_bounded_by_bytes() {
        let meta = |id: &str| Meta {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            author: String::new(),
            version: "1".into(),
            api: 1,
            builtin: false,
            sha256: String::new(),
            files: 1,
            bytes: 0,
            installed_ms: None,
        };
        let big = |id: &str| {
            let files = vec![("big.png".to_string(), Bytes::from(vec![0u8; (CACHED_BYTES / 3 + 1) as usize]))];
            Arc::new(Loaded::new(meta(id), Bytes::new(), files, None))
        };
        let mut c = vec![big("a"), big("b"), big("c")];
        trim(&mut c);
        let ids: Vec<&str> = c.iter().map(|l| l.meta.id.as_str()).collect();
        assert_eq!(ids, ["b", "c"], "the oldest goes first");
        let mut one = vec![big("x")];
        trim(&mut one);
        assert_eq!(one.len(), 1, "the last one stays");
    }

    #[test]
    fn builtin_packs_are_embedded_without_dev_files() {
        let ids: Vec<&str> = builtin::PACKS.iter().map(|p| p.id).collect();
        assert_eq!(ids, ["instrument"], "every built-in pack (the others are archived in ui/archived)");
        assert!(ids.contains(&DEFAULT_PACK));
        for p in builtin::PACKS {
            assert!(p.files.iter().any(|(n, _)| *n == "index.html"));
            assert!(p.files.iter().all(|(n, _)| !n.ends_with("README.md") && !n.contains("mock")), "{}", p.id);
            assert!(p.files.iter().all(|(n, _)| mime(n).is_some()), "every file has a type: {}", p.id);
        }
    }

    #[test]
    fn a_bundle_is_served_in_place_of_the_sources_but_not_downloaded_or_laid_under() {
        let meta = |id: &str| Meta {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            author: String::new(),
            version: "1".into(),
            api: 1,
            builtin: true,
            sha256: String::new(),
            files: 3,
            bytes: 0,
            installed_ms: None,
        };
        let b = |s: &'static str| Bytes::from_static(s.as_bytes());
        let src = vec![
            ("index.html".to_string(), b(r#"<head><script src="/core/app.js" type="module"></script></head>"#)),
            ("core/app.js".to_string(), b("import { f } from './fmt.js'; f();")),
            ("core/fmt.js".to_string(), b("export const f = () => 1;")),
        ];
        let bundle = vec![
            ("core/app.js".to_string(), b("import{a}from\"./c-ABC.js\";a();")),
            ("core/c-ABC.js".to_string(), b("export const a=()=>1;")),
            ("core/c-DEF.js".to_string(), b("import{a}from\"./c-ABC.js\";export const d=a;")),
            ("pages/car.js".to_string(), b("import{d}from\"../core/c-DEF.js\";d();")),
        ];
        let plain = Loaded::bundled(meta("p"), Bytes::new(), src.clone(), Vec::new());
        let packed = Arc::new(Loaded::bundled(meta("p"), Bytes::new(), src.clone(), bundle));
        assert_ne!(plain.version, packed.version, "a bundle is another version");
        assert_eq!(&packed.file("core/app.js").unwrap().bytes[..], b"import{a}from\"./c-ABC.js\";a();");
        assert!(packed.file("core/c-ABC.js").is_some());
        assert!(packed.file("core/fmt.js").is_some(), "the sources stay servable");
        let index = String::from_utf8_lossy(&packed.index.as_ref().unwrap().bytes).into_owned();
        assert!(index.contains(&format!("modulepreload\" href=\"/_v/{}/core/c-ABC.js\"", packed.version)), "{index}");
        assert!(!index.contains("core/fmt.js"), "the bundle's graph is preloaded, not the sources': {index}");
        assert!(index.contains("<meta name=\"sentry-mate-page-files\" content=\"DEF;car 0\">"), "{index}");
        let sources = String::from_utf8_lossy(&plain.index.as_ref().unwrap().bytes).into_owned();
        assert!(!sources.contains(index::PAGE_FILES_META), "a page's files are its bundle's: {sources}");
        let limits = zip::Limits { max_entries: 10, max_entry_bytes: 1 << 20, max_total_bytes: 1 << 20 };
        let zip = zip::read(&packed.zip(), limits).unwrap();
        let app = zip.iter().find(|e| e.name == "web/core/app.js").map(|e| e.data.clone()).unwrap();
        assert_eq!(&app[..], b"import { f } from './fmt.js'; f();", "a download is the sources");
        assert!(!zip.iter().any(|e| e.name.contains("c-ABC")));
        // an uploaded pack over it imports the sources, so its own core/fmt.js is the one that runs
        let own = vec![("core/fmt.js".to_string(), b("export const f = () => 2;"))];
        let up = Loaded::new(Meta { builtin: false, ..meta("u") }, Bytes::new(), own, Some(packed.clone()));
        assert_eq!(&up.file("core/app.js").unwrap().bytes[..], b"import { f } from './fmt.js'; f();");
        assert_eq!(&up.file("core/fmt.js").unwrap().bytes[..], b"export const f = () => 2;");
    }

    /// What the binary carries: one brotli copy of each file the built-in packs serve that is worth one, none of a
    /// source the bundle replaces, and no gzip copy. (The tests' build has no bundle: its sources all have theirs.)
    #[test]
    fn the_built_in_copies_are_of_what_is_served() {
        for p in builtin::PACKS {
            let sources = p.files.iter().filter(|(n, _)| p.bundle.is_empty() || !compress::bundled(n));
            for (name, bytes) in sources.chain(p.bundle) {
                let sum = Sha256::digest(bytes);
                let kept = precompressed().get(hex::encode(&sum[..]).as_str()).copied();
                let f = PackFile::new(name, Bytes::from_static(bytes), String::new(), "", &sum);
                assert!(f.gz.get().is_none_or(|g| g.is_none()), "{name}: a gzip copy at the start");
                match kept {
                    Some(br) => {
                        assert!(compress::worth(bytes.len(), br.len()), "{name}: a copy that saves nothing");
                        assert_eq!(f.encoded((true, true)), (Encoding::Brotli, Bytes::from_static(br)), "{name}");
                    }
                    None => assert!(
                        !compress::compressible(name)
                            || bytes.len() < compress::MIN_BYTES
                            || !compress::worth(bytes.len(), compress::brotli(bytes, 11).len()),
                        "{name}: no copy made at build time"
                    ),
                }
            }
        }
        for own in ["core/app.js", "pages/car.js", "pages/car.css", "app.css", "boot.js", "shared/api.js"] {
            assert!(compress::bundled(own), "{own}");
        }
        for kept in ["vendor/uplot/uPlot.min.css", "vendor/maplibre-gl/maplibre-gl.mjs", "index.html", "favicon.svg"] {
            assert!(!compress::bundled(kept), "{kept}");
        }
    }

    /// A file with no copy from the build (a source under an uploaded pack, any file for a browser without brotli) is
    /// compressed once, on the first request, and unpacks to the same bytes.
    #[test]
    fn a_missing_copy_is_made_on_the_first_request() {
        use std::io::Read as _;
        let text: String = (0..4000).map(|i| format!("export const made_up_{i} = {};\n", i * 7919 % 1013)).collect();
        let raw = Bytes::from(text);
        let f = PackFile::new("core/x.js", raw.clone(), String::new(), "", &Sha256::digest(&raw));
        assert!(f.br.get().is_none() && f.gz.get().is_none() && f.may_compress());
        let (encoding, br) = f.encoded((true, true));
        assert_eq!(encoding, Encoding::Brotli);
        assert!(f.gz.get().is_none(), "only the copy asked for");
        let mut back = Vec::new();
        brotli::Decompressor::new(&br[..], 4096).read_to_end(&mut back).unwrap();
        assert!(back == raw, "brotli");
        assert_eq!(f.encoded((true, true)).1.as_ptr(), br.as_ptr(), "made once");
        let (encoding, gz) = f.encoded((false, true));
        assert_eq!(encoding, Encoding::Gzip);
        let mut back = Vec::new();
        flate2::read::GzDecoder::new(&gz[..]).read_to_end(&mut back).unwrap();
        assert!(back == raw, "gzip");
        assert_eq!(f.encoded((false, false)), (Encoding::Identity, raw));
    }

    #[test]
    fn an_uploaded_page_over_the_built_in_app_css_links_the_sheet_its_fonts_are_in() {
        let b = |s: &str| Bytes::from(s.to_string());
        let meta = |id: &str| Meta {
            id: id.into(),
            name: id.into(),
            description: String::new(),
            author: String::new(),
            version: "1".into(),
            api: 1,
            builtin: false,
            sha256: String::new(),
            files: 0,
            bytes: 0,
            installed_ms: None,
        };
        let page = "<head><link rel=\"stylesheet\" href=\"/app.css\"></head>";
        let sheets = vec![("first.css".to_string(), b("a{}")), ("app.css".to_string(), b("b{}"))];
        let base = Arc::new(Loaded::bundled(meta("p"), Bytes::new(), sheets, Vec::new()));
        let served = |own: Vec<(String, Bytes)>| {
            let l = Loaded::new(meta("u"), Bytes::new(), own, Some(base.clone()));
            String::from_utf8_lossy(&l.index.as_ref().unwrap().bytes).into_owned()
        };
        let old = served(vec![("index.html".to_string(), b(page))]);
        let (first, app) = (old.find("/first.css\"").expect("linked"), old.find("/app.css\"").unwrap());
        assert!(first < app && old.contains("href=\"/_v/"), "{old}");
        // a pack with an app.css of its own has its fonts there
        let own = served(vec![("index.html".to_string(), b(page)), ("app.css".to_string(), b("c{}"))]);
        assert!(!own.contains("first.css"), "{own}");
    }

    #[test]
    fn each_built_in_index_is_small_and_inlines_no_script() {
        // nothing to wait for before the first paint but the files it names (HTTP/2 push is gone from browsers, and
        // hyper sends no 103 Early Hints: the modules are named with modulepreload instead)
        for b in builtin::PACKS {
            let list = b.files.iter().map(|(p, d)| (p.to_string(), Bytes::from_static(d))).collect();
            let bundle = b.bundle.iter().map(|(p, d)| (p.to_string(), Bytes::from_static(d))).collect();
            let meta = Meta {
                id: b.id.into(),
                name: b.id.into(),
                description: String::new(),
                author: String::new(),
                version: "1".into(),
                api: 1,
                builtin: true,
                sha256: String::new(),
                files: 0,
                bytes: 0,
                installed_ms: None,
            };
            let pack = Loaded::bundled(meta, Bytes::new(), list, bundle);
            let index = pack.index.as_ref().unwrap();
            let html = String::from_utf8_lossy(&index.bytes);
            for (i, _) in html.match_indices("<script") {
                let tag = &html[i..i + html[i..].find('>').unwrap()];
                assert!(tag.contains(" src="), "{}: an inline script ({tag})", b.id);
            }
            assert!(!html.contains(" onload=") && !html.contains(" onclick="), "{}: an inline handler", b.id);
            assert!(html.contains("rel=\"modulepreload\""), "{}: its first modules are preloaded", b.id);
            let (_, br) = index.encoded((true, true));
            assert!(br.len() <= 8 << 10, "{}: index.html is {} bytes compressed", b.id, br.len());
        }
    }
}
