//! Upload tokens: one per car, write-only, as many as there are cars. Only each token's SHA-256 is kept. A token's
//! first upload ties it to that car's CAN Bridge key; from then on it can upload, and ask about, only that key's files.
//!
//! ```text
//! <data>/tokens/<sha256>.json   a token (sealed): its id, the car's name, when it was made, whether it is revoked;
//!                               written by `token new` and `token revoke`
//! <data>/tokens/<sha256>.key    the CAN Bridge key it is tied to (sealed), written once, by its first upload
//! <data>/tokens/contacts.sealed every token's and car key's last contact (see [`crate::contacts`])
//! <data>/tokens.json            every token in one file (the format before): moved into the folder when opened
//! ```
//!
//! One small file per token, named by the token's SHA-256 (which can't be turned back into the token), so finding a
//! token is opening one file whatever the number of cars, and making, revoking or tying one writes only that token's
//! files. The owner's commands and the server write different files (the server only `.key`), so neither can undo the
//! other's change when both run at once.
//!
//! Tokens in use are kept in memory (a bounded cache). Each request still opens its token's file and reads its first
//! bytes: a sealed file starts with a random id that is new on every write, so a token revoked from the command line
//! while the server runs stops working at its next request, with nothing decrypted when nothing changed.
//!
//! Every token is also kept in an index ([`Tokens::list`]), the same way: a list opens each token's file and reads its
//! first bytes, and decrypts only the files written since it last read them (by this process or another), and each
//! tie once, when the folder first has it. The pages that ask which cars have a token in use (every car's row on the
//! Overview, every car's health) so cost a look at each file, not a decryption of every token for every car.

use crate::cache::{KeyLocks, Lru};
use crate::contacts::{self, Contacts};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use vault::Vault;

/// Tokens kept in memory (the others are read from their file at their next request).
pub const CACHED_TOKENS: usize = 4096;
const PREFIX: &str = "smt_";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Token {
    pub id: String,
    /// The car's name, as the owner typed it.
    pub car: String,
    /// SHA-256 (hex) of the token.
    pub hash: String,
    /// The CAN Bridge key it is tied to, after its first upload.
    pub vehicle_key: Option<String>,
    pub created_ms: u64,
    pub revoked: bool,
    /// The account of the admin who made it on the web (`None`: made by a command, or before this was kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
}

/// What `<sha256>.json` holds.
#[derive(serde::Serialize, serde::Deserialize)]
struct Stored {
    id: String,
    car: String,
    created_ms: u64,
    revoked: bool,
    /// Car keys this token may be tied to although they are already in use (another token's, or with logs here):
    /// the keys of the car it was made for, so a replacement token takes over its car's key. Any other key in use is
    /// refused at its first upload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    may_take: Vec<String>,
    /// [`Token::made_by`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    made_by: Option<String>,
}

/// What `<sha256>.key` holds.
#[derive(serde::Serialize, serde::Deserialize)]
struct Tie {
    vehicle_key: String,
    tied_ms: u64,
}

/// The token file of the format before.
#[derive(serde::Deserialize)]
struct Legacy {
    tokens: Vec<Token>,
}

/// A token as last read, and which write of its file that was.
struct Cached {
    stamp: Stamp,
    token: Token,
}

/// A sealed file's size and random id (new on every write).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    id: [u8; 16],
}

/// Token files opened (their first bytes read) and decrypted (a token's or a tie's) by the look-ups
/// ([`Tokens::find`]) and the lists ([`Tokens::list`], [`Tokens::has_any`]) since the folder was opened
/// ([`Tokens::reads`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reads {
    pub opened: u64,
    pub decrypted: u64,
}

pub struct Tokens {
    dir: PathBuf,
    /// The folder's name, the start of each file's label.
    label: String,
    vault: Arc<Vault>,
    cache: Mutex<Lru<Cached>>,
    /// One write at a time per token (in this process).
    locks: KeyLocks<tokio::sync::Mutex<()>>,
    /// One first-upload claim at a time ([`Tokens::claim`]), with the ties read so far (token hash → car key: a tie
    /// is written once and never changes, so each is read once).
    claims: tokio::sync::Mutex<std::collections::HashMap<String, String>>,
    /// The last contact of each token and car key (read from the folder's contacts file when opened).
    contacts: Arc<Contacts>,
    /// Every token as last read ([`Tokens::list`]): token hash → which write of its file that was, and the token (its
    /// tie once read: a tie is written once and never changes). Not bounded: a token is a few bytes.
    index: Mutex<HashMap<String, Cached>>,
    /// [`Reads`].
    opened: AtomicU64,
    decrypted: AtomicU64,
}

const LEGACY_LABEL: &str = "tokens.json";

fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.trim().as_bytes()))
}

fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn other(e: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

fn stamp_of(f: &mut std::fs::File) -> std::io::Result<Stamp> {
    let len = f.metadata()?.len();
    let mut head = [0u8; vault::stream::HEADER];
    f.read_exact(&mut head)?;
    let mut id = [0u8; 16];
    id.copy_from_slice(&head[vault::stream::MAGIC.len()..]);
    Ok(Stamp { len, id })
}

impl Tokens {
    /// The tokens next to `file` (`<data>/tokens.json` → `<data>/tokens/`); a token file of the format before at
    /// `file` is moved into the folder.
    pub async fn open(file: impl Into<PathBuf>, vault: Arc<Vault>) -> std::io::Result<Tokens> {
        let legacy = file.into();
        let dir = legacy.with_extension("");
        let label = dir.file_name().and_then(|n| n.to_str()).unwrap_or("tokens").to_string();
        std::fs::create_dir_all(&dir)?;
        let contacts =
            Arc::new(Contacts::open(dir.join(contacts::FILE), format!("{label}/{}", contacts::FILE), vault.clone()));
        let t = Tokens {
            dir,
            label,
            vault,
            contacts,
            cache: Mutex::new(Lru::new(CACHED_TOKENS)),
            locks: KeyLocks::new(),
            claims: tokio::sync::Mutex::new(std::collections::HashMap::new()),
            index: Mutex::new(HashMap::new()),
            opened: AtomicU64::new(0),
            decrypted: AtomicU64::new(0),
        };
        t.migrate(&legacy)?;
        Ok(t)
    }

    /// At most `n` tokens in memory.
    pub fn cache_size(self, n: usize) -> Tokens {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).set_cap(n);
        self
    }

    /// Shares `contacts` instead of the ones read when opened: the upload server's instance and the engine's see
    /// the same last contacts (the server records them, the pages show them).
    pub fn with_contacts(mut self, contacts: Arc<Contacts>) -> Tokens {
        self.contacts = contacts;
        self
    }

    /// The last contact of each token and car key ([`crate::contacts`]).
    pub fn contacts(&self) -> &Arc<Contacts> {
        &self.contacts
    }

    /// Tokens in memory now.
    pub fn cached(&self) -> usize {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Token files opened and decrypted so far (for the tests that hold a page to a look at each token, not a
    /// decryption of each for each car).
    pub fn reads(&self) -> Reads {
        Reads { opened: self.opened.load(Ordering::Relaxed), decrypted: self.decrypted.load(Ordering::Relaxed) }
    }

    fn open_file(&self, file: &std::path::Path) -> std::io::Result<std::fs::File> {
        let f = std::fs::File::open(file)?;
        self.opened.fetch_add(1, Ordering::Relaxed);
        Ok(f)
    }

    fn index(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file_of(&self, hash: &str, ext: &str) -> (PathBuf, String) {
        (self.dir.join(format!("{hash}.{ext}")), format!("{}/{hash}.{ext}", self.label))
    }

    /// Every token of the old single file gets its own files (none already there is replaced, so a move cut short by
    /// a crash is finished on the next start without undoing anything done since), then the old file goes.
    fn migrate(&self, legacy: &std::path::Path) -> std::io::Result<()> {
        let Some(bytes) = self.vault.read_file(legacy, LEGACY_LABEL).map_err(other)? else {
            return Ok(());
        };
        let old: Legacy = serde_json::from_slice(&bytes).map_err(other)?;
        for t in old.tokens.into_iter().filter(|t| valid_hash(&t.hash)) {
            let (file, label) = self.file_of(&t.hash, "json");
            if !file.exists() {
                let s = Stored {
                    id: t.id,
                    car: t.car,
                    created_ms: t.created_ms,
                    revoked: t.revoked,
                    may_take: Vec::new(),
                    made_by: t.made_by,
                };
                self.write(&file, &label, &s)?;
            }
            if let Some(k) = t.vehicle_key {
                let (file, label) = self.file_of(&t.hash, "key");
                if !file.exists() {
                    self.write(&file, &label, &Tie { vehicle_key: k, tied_ms: crate::store::now_ms() })?;
                }
            }
        }
        // the server and a command may both have moved it at the same moment: gone is as good as removed
        crate::ledger::remove_if_there(legacy)
    }

    /// Writes one of a token's files whole or not at all. Each write has a temporary file of its own: a token's two
    /// files are written by different processes (the owner's commands, the server), and a temporary name shared by
    /// `<hash>.json` and `<hash>.key` (as `vault::write_private` gave both before it named its temporary file by the
    /// file's whole name and the write) would let one write land in the other's file.
    fn write(&self, file: &std::path::Path, label: &str, what: &impl serde::Serialize) -> std::io::Result<()> {
        let bytes = serde_json::to_vec(what).map_err(other)?;
        crate::ledger::write_sealed(&self.vault, file, label, |w| w.write_all(&bytes))
    }

    fn read_tie(&self, hash: &str) -> std::io::Result<Option<String>> {
        let (file, label) = self.file_of(hash, "key");
        match self.vault.read_file(&file, &label).map_err(other)? {
            Some(b) => {
                self.decrypted.fetch_add(1, Ordering::Relaxed);
                Ok(Some(serde_json::from_slice::<Tie>(&b).map_err(other)?.vehicle_key))
            }
            None => Ok(None),
        }
    }

    /// The token stored under `hash`, read from its files.
    fn load(&self, hash: &str, f: &mut std::fs::File) -> std::io::Result<Token> {
        let mut t = self.load_untied(hash, f)?;
        t.vehicle_key = self.read_tie(hash)?;
        Ok(t)
    }

    /// The token stored under `hash`, read from its own file only (its tie, in a file of its own, not read).
    fn load_untied(&self, hash: &str, f: &mut std::fs::File) -> std::io::Result<Token> {
        let (_, label) = self.file_of(hash, "json");
        let mut bytes = Vec::new();
        f.rewind()?;
        f.read_to_end(&mut bytes)?;
        let s: Stored =
            serde_json::from_slice(&self.vault.open_sealed(&label, &bytes).map_err(other)?).map_err(other)?;
        self.decrypted.fetch_add(1, Ordering::Relaxed);
        Ok(Token {
            id: s.id,
            car: s.car,
            hash: hash.to_string(),
            vehicle_key: None,
            created_ms: s.created_ms,
            revoked: s.revoked,
            made_by: s.made_by,
        })
    }

    /// The token stored under `hash` (its file at `file`) as the index has it: its file opened and its first bytes
    /// read, decrypted only when it was written since the index read it (by this process or another), and its tie
    /// read once, when `tied` (the folder has its tie file) and none was read before.
    fn indexed(&self, hash: &str, file: &std::path::Path, tied: impl FnOnce() -> bool) -> std::io::Result<Token> {
        let mut f = self.open_file(file)?;
        let stamp = stamp_of(&mut f)?;
        let (same, tie) = match self.index().get(hash) {
            Some(c) => ((c.stamp == stamp).then(|| c.token.clone()), c.token.vehicle_key.clone()),
            None => (None, None),
        };
        let mut token = match same {
            Some(t) => t,
            None => {
                let mut t = self.load_untied(hash, &mut f)?;
                t.vehicle_key = tie;
                t
            }
        };
        if token.vehicle_key.is_none() && tied() {
            token.vehicle_key = self.read_tie(hash)?;
        }
        self.index().insert(hash.to_string(), Cached { stamp, token: token.clone() });
        Ok(token)
    }

    /// A new token for a car: returns it (shown once) and its record. There is no limit on how many. Its first upload
    /// may only take a car key no one uses yet ([`Tokens::claim`]); see [`Tokens::create_for`].
    pub async fn create(&self, car: &str) -> std::io::Result<(String, Token)> {
        self.create_for(car, &[]).await
    }

    /// [`Tokens::create`] for a car that has keys already: its first upload may also take one of `keys` (a
    /// replacement token for a car whose token was lost or revoked).
    pub async fn create_for(&self, car: &str, keys: &[String]) -> std::io::Result<(String, Token)> {
        self.create_by(car, keys, None).await
    }

    /// [`Tokens::create_for`], made by the account `made_by`: kept with the token, so that once the account is removed
    /// the other admins can be told which tokens it made.
    pub async fn create_by(
        &self,
        car: &str,
        keys: &[String],
        made_by: Option<&str>,
    ) -> std::io::Result<(String, Token)> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw).map_err(std::io::Error::other)?;
        let token = format!("{PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw));
        let mut id = [0u8; 6];
        getrandom::fill(&mut id).map_err(std::io::Error::other)?;
        let t = Token {
            id: hex::encode(id),
            car: trust::one_line(car, 80),
            hash: hash(&token),
            vehicle_key: None,
            created_ms: crate::store::now_ms(),
            revoked: false,
            made_by: made_by.map(str::to_string),
        };
        let (file, label) = self.file_of(&t.hash, "json");
        if let Some(k) = keys.iter().find(|k| !crate::ledger::valid_key(k)) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("not a car key: {k:?}")));
        }
        let mut may_take = keys.to_vec();
        may_take.sort();
        may_take.dedup();
        let s = Stored {
            id: t.id.clone(),
            car: t.car.clone(),
            created_ms: t.created_ms,
            revoked: false,
            may_take,
            made_by: t.made_by.clone(),
        };
        self.write(&file, &label, &s)?;
        // (not in the index yet: the next list reads its file, as it reads one another process made)
        Ok((token, t))
    }

    /// The token's record, if it is one in use. Opens one file (and decrypts it only if it changed since last read).
    pub async fn find(&self, token: &str) -> Option<Token> {
        let h = hash(token);
        let (file, _) = self.file_of(&h, "json");
        let Ok(mut f) = self.open_file(&file) else {
            self.cache.lock().unwrap_or_else(PoisonError::into_inner).remove(&h);
            return None;
        };
        let stamp = stamp_of(&mut f).ok()?;
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&h)
            .filter(|c| c.stamp == stamp)
            .map(|c| c.token.clone());
        if let Some(mut token) = cached {
            if token.revoked {
                return None;
            }
            // a tie is written to its own file, which the stamp doesn't cover: while the token isn't tied in memory,
            // look again (only until its first upload), so a tie made by another request or process is never missed
            // (an untied token may ask about any one car's files)
            if token.vehicle_key.is_none() {
                match self.read_tie(&h) {
                    Ok(Some(k)) => {
                        token.vehicle_key = Some(k.clone());
                        if let Some(c) = self.cache.lock().unwrap_or_else(PoisonError::into_inner).get(&h) {
                            c.token.vehicle_key = Some(k);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!("CAN upload: a token file can't be read: {e}");
                        return None;
                    }
                }
            }
            return Some(token);
        }
        let token = match self.load(&h, &mut f) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("CAN upload: a token file can't be read: {e}");
                return None;
            }
        };
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).put(h, Cached { stamp, token: token.clone() });
        (!token.revoked).then_some(token)
    }

    /// Ties a token to the car key of its first upload, unless that key is someone else's: one another token is tied
    /// to (revoked or not), or one with logs here already (`in_use`, which the caller knows from the store), and the
    /// token wasn't made for that key's car ([`Tokens::create_for`]). Otherwise a fresh token, handed out for another
    /// car, could take over a car's key (car keys aren't secret: they are in every log name) and upload into its
    /// history, ask about its logs, block its log names or pair its own signing key. Returns the key the token is
    /// tied to (an earlier tie wins), or `None` when the key is refused.
    pub async fn claim(&self, token: &Token, vehicle_key: &str, in_use: bool) -> std::io::Result<Option<String>> {
        if !valid_hash(&token.hash) {
            return Err(other("no such token"));
        }
        // one claim at a time in this process (only the server claims): two fresh tokens can't take one key at once
        let mut ties = self.claims.lock().await;
        if let Some(k) = self.read_tie(&token.hash)? {
            return Ok(Some(k));
        }
        if !self.may_claim_locked(&mut ties, token, vehicle_key, in_use)? {
            return Ok(None);
        }
        let k = self.tie(token, vehicle_key).await?;
        ties.insert(token.hash.clone(), k.clone());
        Ok(Some(k))
    }

    /// Whether [`Tokens::claim`] would tie `token` to `vehicle_key` (always so for the key it is tied to already).
    pub async fn may_claim(&self, token: &Token, vehicle_key: &str, in_use: bool) -> std::io::Result<bool> {
        if !valid_hash(&token.hash) {
            return Err(other("no such token"));
        }
        let mut ties = self.claims.lock().await;
        if let Some(k) = self.read_tie(&token.hash)? {
            return Ok(k == vehicle_key);
        }
        self.may_claim_locked(&mut ties, token, vehicle_key, in_use)
    }

    fn may_claim_locked(
        &self,
        ties: &mut std::collections::HashMap<String, String>,
        token: &Token,
        vehicle_key: &str,
        in_use: bool,
    ) -> std::io::Result<bool> {
        let (file, label) = self.file_of(&token.hash, "json");
        let Some(bytes) = self.vault.read_file(&file, &label).map_err(other)? else {
            return Err(other("no such token"));
        };
        let s: Stored = serde_json::from_slice(&bytes).map_err(other)?;
        if s.may_take.iter().any(|k| k == vehicle_key) {
            return Ok(true);
        }
        if in_use {
            return Ok(false);
        }
        Ok(!self.tied_elsewhere(ties, &token.hash, vehicle_key)?)
    }

    /// Whether a token other than `hash` is tied to `vehicle_key`. Lists the folder (ties made by another process
    /// count too) and reads only the ties not read before: only for a token's first upload.
    fn tied_elsewhere(
        &self,
        ties: &mut std::collections::HashMap<String, String>,
        hash: &str,
        vehicle_key: &str,
    ) -> std::io::Result<bool> {
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let name = e.file_name();
            let Some(h) = name.to_str().and_then(|n| n.strip_suffix(".key")).filter(|h| valid_hash(h)) else {
                continue;
            };
            if h == hash {
                continue;
            }
            if !ties.contains_key(h) {
                // a tie that can't be read might be this key's: refuse rather than share it
                if let Some(k) = self.read_tie(h)? {
                    ties.insert(h.to_string(), k);
                }
            }
            if ties.get(h).is_some_and(|k| k == vehicle_key) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Ties a token to a car key, whoever else uses it (the owner's tools and tests; an upload goes through
    /// [`Tokens::claim`]). Returns the key it is tied to (an earlier one wins).
    pub async fn tie(&self, token: &Token, vehicle_key: &str) -> std::io::Result<String> {
        if !valid_hash(&token.hash) {
            return Err(other("no such token"));
        }
        let lock = self.locks.get(&token.hash);
        let _one = lock.lock().await;
        let tied = match self.read_tie(&token.hash)? {
            Some(k) => k,
            None => {
                if !self.file_of(&token.hash, "json").0.exists() {
                    return Err(other("no such token"));
                }
                let (file, label) = self.file_of(&token.hash, "key");
                self.write(
                    &file,
                    &label,
                    &Tie { vehicle_key: vehicle_key.to_string(), tied_ms: crate::store::now_ms() },
                )?;
                vehicle_key.to_string()
            }
        };
        if let Some(c) = self.cache.lock().unwrap_or_else(PoisonError::into_inner).get(&token.hash) {
            c.token.vehicle_key = Some(tied.clone());
        }
        // (the tie has a file of its own, which the index's stamp doesn't cover: the token's own file is unchanged)
        if let Some(c) = self.index().get_mut(&token.hash) {
            c.token.vehicle_key = Some(tied.clone());
        }
        Ok(tied)
    }

    /// [`Tokens::tie`] by the token's id (for tools; reads every token when it isn't one in memory).
    pub async fn bind(&self, id: &str, vehicle_key: &str) -> std::io::Result<String> {
        let cached = self
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .find(|c| c.token.id == id)
            .map(|c| c.token.clone());
        let token = match cached {
            Some(t) => t,
            None => self.list().await.into_iter().find(|t| t.id == id).ok_or_else(|| other("no such token"))?,
        };
        self.tie(&token, vehicle_key).await
    }

    pub async fn revoke(&self, id: &str) -> std::io::Result<bool> {
        let Some(t) = self.list().await.into_iter().find(|t| t.id == id && !t.revoked) else {
            return Ok(false);
        };
        let lock = self.locks.get(&t.hash);
        let _one = lock.lock().await;
        let (file, label) = self.file_of(&t.hash, "json");
        let may_take = match self.vault.read_file(&file, &label).map_err(other)? {
            Some(b) => serde_json::from_slice::<Stored>(&b).map_err(other)?.may_take,
            None => Vec::new(),
        };
        let s = Stored { id: t.id, car: t.car, created_ms: t.created_ms, revoked: true, may_take, made_by: t.made_by };
        self.write(&file, &label, &s)?;
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).remove(&t.hash);
        // (the next list reads it again: its file's new stamp, read after this write, could be another process's
        // write since)
        self.index().remove(&t.hash);
        Ok(true)
    }

    /// Deletes a token's files (its car was removed), revoked or not: whether there was one with this id. Its own file
    /// goes first, so it stops working before its tie is gone; a tie left without its token (a delete cut off between
    /// the two) goes too, whoever's it was: it would keep its car key from every new token for good.
    pub async fn delete(&self, id: &str) -> std::io::Result<bool> {
        let found = self.list().await.into_iter().find(|t| t.id == id);
        // (no first upload is claiming a key meanwhile)
        let mut ties = self.claims.lock().await;
        if let Some(t) = &found {
            let lock = self.locks.get(&t.hash);
            let _one = lock.lock().await;
            vault::disk::remove_file(&self.file_of(&t.hash, "json").0)?;
            vault::disk::sync_dir(&self.dir)?;
            vault::disk::remove_file(&self.file_of(&t.hash, "key").0)?;
            self.cache.lock().unwrap_or_else(PoisonError::into_inner).remove(&t.hash);
            self.index().remove(&t.hash);
            ties.remove(&t.hash);
        }
        for e in std::fs::read_dir(&self.dir)? {
            let e = e?;
            let name = e.file_name();
            let Some(h) = name.to_str().and_then(|n| n.strip_suffix(".key")).filter(|h| valid_hash(h)) else {
                continue;
            };
            if !self.file_of(h, "json").0.try_exists()? {
                vault::disk::remove_file(&e.path())?;
                ties.remove(h);
            }
        }
        vault::disk::sync_dir(&self.dir)?;
        Ok(found.is_some())
    }

    /// Every token, oldest first. Opens each token's file and reads its first bytes; decrypts only those written
    /// since the last list (by this process or another), and each tie once ([`Tokens::indexed`]).
    pub async fn list(&self) -> Vec<Token> {
        let mut files = Vec::new();
        let mut tied = HashSet::new();
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let Some(n) = name.to_str() else { continue };
            if let Some(h) = n.strip_suffix(".json").filter(|h| valid_hash(h)) {
                files.push((h.to_string(), e.path()));
            } else if let Some(h) = n.strip_suffix(".key").filter(|h| valid_hash(h)) {
                tied.insert(h.to_string());
            }
        }
        let mut out = Vec::with_capacity(files.len());
        for (h, file) in &files {
            match self.indexed(h, file, || tied.contains(h)) {
                Ok(t) => out.push(t),
                Err(err) => tracing::warn!("a token file can't be read: {err}"),
            }
        }
        // a token whose file is gone is gone from the index too
        let here: HashSet<&str> = files.iter().map(|(h, _)| h.as_str()).collect();
        self.index().retain(|h, _| here.contains(h.as_str()));
        out.sort_by(|a, b| (a.created_ms, &a.id).cmp(&(b.created_ms, &b.id)));
        out
    }

    /// Whether any token is in use (made and not revoked), as the start-up hint "no upload token yet" needs. Stops
    /// at the first one in use: only revoked ones before it are read (through the index, so read once).
    pub async fn has_any(&self) -> bool {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = e.file_name();
            let Some(h) = name.to_str().and_then(|n| n.strip_suffix(".json")).filter(|h| valid_hash(h)) else {
                continue;
            };
            // (whether it is in use doesn't hang on its tie: a list reads that)
            if self.indexed(h, &e.path(), || false).is_ok_and(|t| !t.revoked) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::contacts::Call;

    async fn setup() -> (tempfile::TempDir, Arc<Vault>, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        (dir, Arc::new(v), data)
    }

    #[tokio::test]
    async fn any_number_of_tokens_and_a_change_from_another_process_counts_at_once() {
        let (_d, v, data) = setup().await;
        let server = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap().cache_size(8);
        let mut made = Vec::new();
        for i in 0..60 {
            made.push(server.create(&format!("car {i}")).await.unwrap());
        }
        for (tok, t) in &made {
            assert_eq!(server.find(tok).await.as_ref(), Some(t));
        }
        assert!(server.cached() <= 8);
        assert!(server.find("smt_nope").await.is_none());
        // the command line (another Tokens on the same folder) revokes one: the server sees it at its next request
        let cli = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let (tok, t) = &made[59];
        assert!(server.find(tok).await.is_some(), "in memory now");
        assert!(cli.revoke(&t.id).await.unwrap());
        assert!(server.find(tok).await.is_none(), "revoked elsewhere, refused at once");
        assert!(!cli.revoke(&t.id).await.unwrap());
        // ties are kept apart from the owner's writes
        let (tok, t) = &made[3];
        assert_eq!(server.tie(t, "abc").await.unwrap(), "abc");
        assert_eq!(server.tie(t, "zzz").await.unwrap(), "abc", "an earlier one wins");
        assert_eq!(server.find(tok).await.unwrap().vehicle_key.as_deref(), Some("abc"));
        assert_eq!(cli.bind(&made[4].1.id, "def").await.unwrap(), "def");
        let list = cli.list().await;
        assert_eq!(list.len(), 60);
        assert_eq!(list.iter().filter(|t| t.revoked).count(), 1);
        assert_eq!(list.iter().find(|t| t.id == made[4].1.id).unwrap().vehicle_key.as_deref(), Some("def"));
        assert!(cli.has_any().await);
    }

    #[tokio::test]
    async fn a_list_decrypts_only_what_changed_and_stays_right_across_every_change() {
        let (_d, v, data) = setup().await;
        let open = || Tokens::open(data.join("tokens.json"), v.clone());
        let server = open().await.unwrap();
        let mut made = Vec::new();
        for i in 0..20 {
            made.push(server.create(&format!("car {i}")).await.unwrap().1);
        }
        let r0 = server.reads();
        let first = server.list().await;
        let r1 = server.reads();
        assert_eq!(first.len(), 20);
        assert_eq!((r1.opened - r0.opened, r1.decrypted - r0.decrypted), (20, 20), "each token read once");
        assert_eq!(server.list().await, first);
        let r2 = server.reads();
        assert_eq!(r2.decrypted, r1.decrypted, "nothing changed: nothing decrypted");
        assert_eq!(r2.opened - r1.opened, 20, "each file's first bytes looked at");
        // made, revoked and claimed here
        let (_, new) = server.create("car new").await.unwrap();
        assert!(server.revoke(&made[0].id).await.unwrap());
        assert_eq!(server.claim(&made[1], "key-one", false).await.unwrap().as_deref(), Some("key-one"));
        // and in another process (the owner's commands): one revoked, one tied, one made
        let cli = open().await.unwrap();
        assert!(cli.revoke(&made[2].id).await.unwrap());
        assert_eq!(cli.tie(&made[3], "key-three").await.unwrap(), "key-three");
        let (_, elsewhere) = cli.create("car elsewhere").await.unwrap();
        let before = server.reads();
        let list = server.list().await;
        let after = server.reads();
        // the two revoked, the one made elsewhere, the tie made elsewhere (the one made here was read by the revoke's
        // list, and the claim here was kept as it was made)
        assert_eq!(after.decrypted - before.decrypted, 4);
        assert_eq!(list.len(), 22);
        let of = |id: &str| list.iter().find(|t| t.id == id).unwrap().clone();
        assert!(of(&made[0].id).revoked && of(&made[2].id).revoked && !of(&made[4].id).revoked);
        assert_eq!(of(&made[1].id).vehicle_key.as_deref(), Some("key-one"));
        assert_eq!(of(&made[3].id).vehicle_key.as_deref(), Some("key-three"));
        assert_eq!((of(&new.id), of(&elsewhere.id)), (new.clone(), elsewhere.clone()));
        // a restart (a fresh open) lists the same, reading each token and tie once
        let fresh = open().await.unwrap();
        assert_eq!(fresh.list().await, list);
        assert_eq!(fresh.reads().decrypted, 22 + 2);
        assert_eq!(server.list().await, list);
        assert_eq!(server.reads().decrypted, after.decrypted, "still nothing new");
        // a token file gone is gone from the list and the index
        std::fs::remove_file(server.file_of(&made[5].hash, "json").0).unwrap();
        assert_eq!(server.list().await.len(), 21);
        assert_eq!(server.index().len(), 21);
        // what is in use, through the same index
        assert!(server.has_any().await);
    }

    #[tokio::test]
    async fn only_tokens_in_use_count_as_having_one() {
        let (_d, v, data) = setup().await;
        let t = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        assert!(!t.has_any().await, "none made yet");
        let (_, a) = t.create("car a").await.unwrap();
        let (_, b) = t.create("car b").await.unwrap();
        assert!(t.has_any().await);
        assert!(t.revoke(&a.id).await.unwrap() && t.revoke(&b.id).await.unwrap());
        assert!(!t.has_any().await, "every token revoked: the owner still has to make one");
        t.create("car c").await.unwrap();
        assert!(t.has_any().await);
    }

    #[tokio::test]
    async fn a_tie_made_elsewhere_counts_even_for_a_token_in_memory() {
        let (_d, v, data) = setup().await;
        let server = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let (tok, t) = server.create("car").await.unwrap();
        assert_eq!(server.find(&tok).await.unwrap().vehicle_key, None, "in memory, not tied yet");
        // tied by another request or process: the token's own file is unchanged, only its tie file is new
        let other = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        assert_eq!(other.tie(&t, "abc").await.unwrap(), "abc");
        assert_eq!(server.find(&tok).await.unwrap().vehicle_key.as_deref(), Some("abc"), "the tie is seen at once");
        assert_eq!(server.find(&tok).await.unwrap().vehicle_key.as_deref(), Some("abc"));
    }

    #[tokio::test]
    async fn a_tokens_two_files_written_at_once_never_land_in_each_other() {
        let (_d, v, data) = setup().await;
        let cli = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let server = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let (tok, t) = cli.create("car").await.unwrap();
        let (json, json_label) = cli.file_of(&t.hash, "json");
        let (key, key_label) = server.file_of(&t.hash, "key");
        // the owner's command rewrites the token while the server writes its tie (two processes, so no shared lock)
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..100 {
                    let st = Stored {
                        id: t.id.clone(),
                        car: t.car.clone(),
                        created_ms: t.created_ms,
                        revoked: false,
                        may_take: Vec::new(),
                        made_by: None,
                    };
                    cli.write(&json, &json_label, &st).unwrap();
                }
            });
            s.spawn(|| {
                for _ in 0..100 {
                    server.write(&key, &key_label, &Tie { vehicle_key: "abc".into(), tied_ms: 1 }).unwrap();
                }
            });
        });
        let fresh = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        assert_eq!(fresh.find(&tok).await.unwrap().vehicle_key.as_deref(), Some("abc"), "both files whole");
    }

    #[tokio::test]
    async fn who_made_a_token_is_kept_with_it_and_one_stored_without_still_loads() {
        let (_d, v, data) = setup().await;
        let t = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let (tok, made) = t.create_by("car a", &[], Some("alice")).await.unwrap();
        assert_eq!(made.made_by.as_deref(), Some("alice"));
        // a file as the versions before wrote it
        let h = hash("smt_before");
        let old = serde_json::json!({ "id": "b1", "car": "car b", "created_ms": 5, "revoked": false });
        let file = data.join("tokens").join(format!("{h}.json"));
        v.write_file(&file, &format!("tokens/{h}.json"), &serde_json::to_vec(&old).unwrap()).unwrap();
        let fresh = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        assert_eq!(fresh.find(&tok).await.unwrap().made_by.as_deref(), Some("alice"));
        assert_eq!(fresh.find("smt_before").await.unwrap().made_by, None);
        // kept when it is revoked
        assert!(fresh.revoke(&made.id).await.unwrap());
        let gone = fresh.list().await.into_iter().find(|x| x.id == made.id).unwrap();
        assert_eq!((gone.revoked, gone.made_by.as_deref()), (true, Some("alice")));
    }

    #[tokio::test]
    async fn the_single_file_of_before_is_moved_into_the_folder() {
        let (_d, v, data) = setup().await;
        let old = |id: &str, h: String, key: Option<&str>, revoked: bool| Token {
            id: id.into(),
            car: format!("car {id}"),
            hash: h,
            vehicle_key: key.map(str::to_string),
            created_ms: 5,
            revoked,
            made_by: None,
        };
        let tokens = vec![
            old("a1", hash("smt_one"), Some("key-one"), false),
            old("a2", hash("smt_two"), None, false),
            old("a3", hash("smt_three"), None, true),
        ];
        let bytes = serde_json::to_vec_pretty(&serde_json::json!({ "tokens": tokens })).unwrap();
        v.write_file(&data.join("tokens.json"), LEGACY_LABEL, &bytes).unwrap();
        let t = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        assert!(!data.join("tokens.json").exists());
        assert_eq!(t.find("smt_one").await.unwrap().vehicle_key.as_deref(), Some("key-one"));
        assert_eq!(t.find("smt_two").await.unwrap().id, "a2");
        assert!(t.find("smt_three").await.is_none(), "still revoked");
        assert_eq!(t.list().await.len(), 3);
        for e in std::fs::read_dir(data.join("tokens")).unwrap() {
            assert!(vault::is_sealed(&std::fs::read(e.unwrap().path()).unwrap()));
        }
    }

    #[tokio::test]
    async fn a_deleted_token_is_gone_and_its_car_key_is_free_again() {
        let (_d, v, data) = setup().await;
        let t = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let (tok, one) = t.create("car a").await.unwrap();
        assert_eq!(t.claim(&one, "key-a", false).await.unwrap().as_deref(), Some("key-a"));
        let (other_tok, other) = t.create("car b").await.unwrap();
        assert_eq!(t.claim(&other, "key-b", false).await.unwrap().as_deref(), Some("key-b"));
        assert!(t.find(&tok).await.is_some());
        t.contacts().seen("none", Some("key-a"), Call::Ping);
        t.contacts().seen(&one.id, Some("key-a"), Call::Ping);
        t.contacts().seen(&other.id, Some("key-b"), Call::Ping);
        t.contacts().log_arrived("key-a");
        assert!(t.contacts().save().unwrap());

        assert!(t.delete(&one.id).await.unwrap());
        assert!(!t.delete(&one.id).await.unwrap(), "done before");
        t.contacts().forget(std::slice::from_ref(&one.id), &["key-a".to_string()]).unwrap();
        assert!(t.find(&tok).await.is_none());
        for ext in ["json", "key"] {
            assert!(!data.join("tokens").join(format!("{}.{ext}", one.hash)).exists());
        }
        // the other car's token and contacts are untouched, also for the next start
        let again = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        assert_eq!(again.list().await.iter().map(|t| t.id.clone()).collect::<Vec<_>>(), vec![other.id.clone()]);
        assert_eq!(again.find(&other_tok).await.unwrap().vehicle_key.as_deref(), Some("key-b"));
        assert!(again.contacts().token(&other.id).is_some() && again.contacts().key("key-b").is_some());
        assert!(again.contacts().token(&one.id).is_none() && again.contacts().key("key-a").is_none());
        assert_eq!(again.contacts().newest_log("key-a"), None);
        // a new token takes the key as if it had never been used
        let (_, new) = t.create("car c").await.unwrap();
        assert_eq!(t.claim(&new, "key-a", false).await.unwrap().as_deref(), Some("key-a"));
    }

    #[tokio::test]
    async fn a_tie_left_by_a_delete_cut_off_goes_with_the_next() {
        let (_d, v, data) = setup().await;
        let t = Tokens::open(data.join("tokens.json"), v.clone()).await.unwrap();
        let (_, one) = t.create("car a").await.unwrap();
        t.claim(&one, "key-a", false).await.unwrap();
        // (stopped after its own file went)
        std::fs::remove_file(data.join("tokens").join(format!("{}.json", one.hash))).unwrap();
        let t = Tokens::open(data.join("tokens.json"), v).await.unwrap();
        let (_, new) = t.create("car b").await.unwrap();
        assert_eq!(t.claim(&new, "key-a", false).await.unwrap(), None, "the tie left keeps the key");
        assert!(!t.delete(&one.id).await.unwrap());
        assert_eq!(t.claim(&new, "key-a", false).await.unwrap().as_deref(), Some("key-a"));
        assert!(t.delete(&new.id).await.unwrap());
        assert_eq!(std::fs::read_dir(data.join("tokens")).unwrap().count(), 0);
    }
}
