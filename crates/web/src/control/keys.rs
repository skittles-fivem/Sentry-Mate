//! What car control signs with (docs/car-control.md, B.1, B.4, D.3), in `<data>/.carlink/`:
//!
//! ```text
//! command-key        the Ed25519 private key (its 32-byte seed), sealed by the vault
//! command-key.json   { kid, pub, created_ms }
//! actor-secret       32 random bytes, sealed: what the accounts' names in envelopes are hashed with
//! seq-c1             the last command number used for the car c1, as decimal text
//! ```
//!
//! - A dot folder at the top of the data folder is never carried by an export, a move or a plain export
//!   (`moving::tree`): a copy of the data can't send commands, and `seq` never goes back with a restored copy.
//! - Nothing is here before the first pairing ([`KeyStore::make_command_key`]). A pairing that starts while no car is
//!   paired gets a new command key ([`KeyStore::new_command_key`]).
//! - Every file is written whole or not at all and synced ([`vault::write_private`]), readable by its owner only. The
//!   private key and the secret are never logged or answered.

use crate::ApiError;
use carlink::envelope::{self, Kind};
use carlink::keys::{Side, fingerprint, key_text, kid};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use vault::Vault;
use zeroize::Zeroizing;

/// The folder, at the top of the data folder.
pub const DIR: &str = ".carlink";
const KEY: &str = "command-key";
const META: &str = "command-key.json";
const ACTOR: &str = "actor-secret";
const KEY_LABEL: &str = "carlink/command-key";
const ACTOR_LABEL: &str = "carlink/actor-secret";
/// The largest `seq` there is (D.2).
const SEQ_MAX: u64 = (1 << 53) - 1;

/// Why something of the store can't be used.
#[derive(Debug)]
pub enum KeyError {
    /// It is not there: never made, or the data folder was restored or moved without it.
    Missing,
    /// It is there, and is not what this server wrote (another vault's, cut short).
    Damaged,
    /// The disk.
    Io(std::io::Error),
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::Missing => f.write_str("missing"),
            KeyError::Damaged => f.write_str("damaged"),
            KeyError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<std::io::Error> for KeyError {
    fn from(e: std::io::Error) -> KeyError {
        if e.kind() == std::io::ErrorKind::NotFound { KeyError::Missing } else { KeyError::Io(e) }
    }
}

impl From<KeyError> for ApiError {
    fn from(e: KeyError) -> ApiError {
        ApiError::server(format!("car control's keys: {e}"))
    }
}

/// Sentry Mate's command key (no `Debug`: its private half is in it).
pub struct CommandKey {
    seed: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl CommandKey {
    fn new(seed: Zeroizing<[u8; 32]>) -> CommandKey {
        let public = envelope::signing_key(&seed).verifying_key().to_bytes();
        CommandKey { seed, public }
    }

    pub fn public(&self) -> &[u8; 32] {
        &self.public
    }

    pub fn kid(&self) -> String {
        kid(&self.public)
    }

    /// `smk1:...`, as it is pasted into the Pi.
    pub fn text(&self) -> String {
        key_text(Side::Sm, &self.public)
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public)
    }

    /// A payload signed by this key, in its envelope (D.1).
    pub fn seal(&self, kind: Kind, payload: &[u8]) -> Vec<u8> {
        envelope::seal(kind, &envelope::signing_key(&self.seed), payload)
    }
}

/// The folder of one data folder. Opening it reads and writes nothing.
pub struct KeyStore {
    dir: PathBuf,
    vault: Arc<Vault>,
    /// One sender at a time for each car.
    cars: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

fn random() -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let mut b = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *b).map_err(|e| KeyError::Io(std::io::Error::other(e)))?;
    Ok(b)
}

impl KeyStore {
    pub fn new(data: &Path, vault: Arc<Vault>) -> KeyStore {
        KeyStore { dir: data.join(DIR), vault, cars: Mutex::new(HashMap::new()) }
    }

    /// A sealed 32-byte file.
    fn read(&self, name: &str, label: &str) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        let sealed = std::fs::read(self.dir.join(name))?;
        let plain = self.vault.open_sealed(label, &sealed).map_err(|_| KeyError::Damaged)?;
        let mut out = Zeroizing::new([0u8; 32]);
        if plain.len() != out.len() {
            return Err(KeyError::Damaged);
        }
        out.copy_from_slice(&plain);
        Ok(out)
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), KeyError> {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&self.dir)?;
        Ok(vault::write_private(&self.dir.join(name), bytes)?)
    }

    fn write_sealed(&self, name: &str, label: &str, plain: &[u8; 32]) -> Result<(), KeyError> {
        let sealed = self.vault.seal(label, plain).map_err(|e| KeyError::Io(std::io::Error::other(e.to_string())))?;
        self.write(name, &sealed)
    }

    pub fn command_key(&self) -> Result<CommandKey, KeyError> {
        self.read(KEY, KEY_LABEL).map(CommandKey::new)
    }

    /// The actor secret, made when it is missing or doesn't open.
    fn make_actor_secret(&self) -> Result<(), KeyError> {
        if let Err(KeyError::Missing | KeyError::Damaged) = self.read(ACTOR, ACTOR_LABEL) {
            self.write_sealed(ACTOR, ACTOR_LABEL, &*random()?)?;
        }
        Ok(())
    }

    /// The command key and the actor secret, made when they are missing or don't open (a pairing starts). The caller
    /// holds the settings' lock.
    pub fn make_command_key(&self, now_ms: u64) -> Result<CommandKey, KeyError> {
        self.make_actor_secret()?;
        match self.command_key() {
            Err(KeyError::Missing | KeyError::Damaged) => self.new_command_key(now_ms),
            other => other,
        }
    }

    /// A new command key in the place of the one there is: only while no car is paired, as a car paired with the old
    /// one would need a repair. The actor secret stays, so the accounts keep their names in envelopes. The caller holds
    /// the settings' lock.
    pub fn new_command_key(&self, now_ms: u64) -> Result<CommandKey, KeyError> {
        self.make_actor_secret()?;
        let seed = random()?;
        self.write_sealed(KEY, KEY_LABEL, &seed)?;
        let key = CommandKey::new(seed);
        let meta = serde_json::json!({ "kid": key.kid(), "pub": key.text(), "created_ms": now_ms });
        self.write(META, meta.to_string().as_bytes())?;
        Ok(key)
    }

    /// An account as envelopes name it (`u-` and 12 hex digits, B.1a).
    pub fn actor(&self, account: u64) -> Result<String, KeyError> {
        Ok(carlink::keys::actor(&*self.read(ACTOR, ACTOR_LABEL)?, account))
    }

    fn seq_file(car: &str) -> Result<String, KeyError> {
        // (a slug is a file name: no separator in it)
        if carlink::enc::is_car_slug(car) { Ok(format!("seq-{car}")) } else { Err(KeyError::Missing) }
    }

    /// The last command number used for a car (0: none since it was paired).
    pub fn seq(&self, car: &str) -> Result<u64, KeyError> {
        let text = std::fs::read_to_string(self.dir.join(Self::seq_file(car)?)).map_err(|e| match e.kind() {
            std::io::ErrorKind::InvalidData => KeyError::Damaged,
            _ => e.into(),
        })?;
        text.parse().ok().filter(|n| *n <= SEQ_MAX).ok_or(KeyError::Damaged)
    }

    fn lock(&self, car: &str) -> Arc<Mutex<()>> {
        self.cars.lock().unwrap_or_else(|p| p.into_inner()).entry(car.to_string()).or_default().clone()
    }

    /// The car was paired: its numbers start again (the first command is 1).
    pub fn reset_seq(&self, car: &str) -> Result<(), KeyError> {
        let one = self.lock(car);
        let _one = one.lock().unwrap_or_else(|p| p.into_inner());
        self.write(&Self::seq_file(car)?, b"0")
    }

    /// The car was unpaired.
    pub fn forget_seq(&self, car: &str) -> Result<(), KeyError> {
        let one = self.lock(car);
        let _one = one.lock().unwrap_or_else(|p| p.into_inner());
        match std::fs::remove_file(self.dir.join(Self::seq_file(car)?)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Takes the car's next number, has it on disk, and only then hands it to `send` with the key, one at a time for
    /// each car (D.3): a number is never used twice, whatever becomes of `send`; a gap is harmless.
    pub fn with_next_seq<R>(&self, car: &str, send: impl FnOnce(&CommandKey, u64) -> R) -> Result<R, KeyError> {
        let one = self.lock(car);
        let _one = one.lock().unwrap_or_else(|p| p.into_inner());
        let key = self.command_key()?;
        let next = self.seq(car)? + 1;
        if next > SEQ_MAX {
            return Err(KeyError::Damaged);
        }
        self.write(&Self::seq_file(car)?, next.to_string().as_bytes())?;
        Ok(send(&key, next))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn store() -> (tempfile::TempDir, PathBuf, Arc<Vault>, KeyStore) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let k = KeyStore::new(&data, v.clone());
        (dir, data, v, k)
    }

    #[test]
    fn the_key_is_made_once_sealed_and_signs() {
        let (_dir, data, v, k) = store();
        assert!(matches!(k.command_key(), Err(KeyError::Missing)));
        assert!(matches!(k.actor(1), Err(KeyError::Missing)));
        assert!(!data.join(DIR).exists(), "looking makes nothing");
        let a = k.make_command_key(7).unwrap();
        let actor = k.actor(1).unwrap();
        assert!(carlink::keys::is_wire_actor(&actor));
        let b = KeyStore::new(&data, v).make_command_key(8).unwrap();
        assert_eq!((a.kid(), k.actor(1).unwrap()), (b.kid(), actor), "kept");
        let sealed = std::fs::read(data.join(DIR).join(KEY)).unwrap();
        assert!(vault::stream::is_sealed(&sealed) && !sealed.windows(32).any(|w| w == &a.seed[..]));
        let meta: serde_json::Value =
            serde_json::from_slice(&std::fs::read(data.join(DIR).join(META)).unwrap()).unwrap();
        assert_eq!(meta, serde_json::json!({ "kid": a.kid(), "pub": a.text(), "created_ms": 7 }));
        // what it seals opens with the public key the Pi was given
        let public = carlink::keys::parse_key_text(Side::Sm, &a.text()).unwrap();
        let vk = carlink::keys::check_public(&public).unwrap();
        let sealed = a.seal(Kind::Req, br#"{"v":1}"#);
        assert!(envelope::open(Kind::Req, &sealed, &a.kid(), &vk).is_ok());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!((mode(data.join(DIR)), mode(data.join(DIR).join(KEY))), (0o700, 0o600));
        }
    }

    #[test]
    fn a_key_that_does_not_open_is_damaged_and_made_again() {
        let (_dir, data, _, k) = store();
        let a = k.make_command_key(1).unwrap().kid();
        std::fs::write(data.join(DIR).join(KEY), b"made-up bytes").unwrap();
        assert!(matches!(k.command_key(), Err(KeyError::Damaged)));
        assert_ne!(k.make_command_key(2).unwrap().kid(), a);
    }

    #[test]
    fn a_number_is_on_disk_before_it_is_sent_and_never_used_twice() {
        let (_dir, data, v, k) = store();
        k.make_command_key(1).unwrap();
        assert!(matches!(k.with_next_seq("c1", |_, _| ()), Err(KeyError::Missing)), "not paired: no number");
        k.reset_seq("c1").unwrap();
        k.reset_seq("c2").unwrap();
        // a publisher that fails: the number was already on disk when it was called, and stays used
        let on_disk = || std::fs::read_to_string(data.join(DIR).join("seq-c1")).unwrap();
        let failed: Result<(), &str> = k
            .with_next_seq("c1", |_, n| {
                assert_eq!((n, on_disk().as_str()), (1, "1"));
                Err("made-up: the link went down")
            })
            .unwrap();
        assert!(failed.is_err());
        // a restart goes on after the last one kept
        let again = KeyStore::new(&data, v);
        assert_eq!(again.with_next_seq("c1", |_, n| n).unwrap(), 2);
        assert_eq!(again.with_next_seq("c2", |_, n| n).unwrap(), 1, "each car its own");
        // one that could not be written is not sent
        let f = data.join(DIR).join("seq-c1");
        std::fs::write(&f, "not a number").unwrap();
        assert!(matches!(again.with_next_seq("c1", |_, _| panic!("sent")), Err(KeyError::Damaged)));
        std::fs::write(&f, SEQ_MAX.to_string()).unwrap();
        assert!(again.with_next_seq("c1", |_, _| panic!("sent")).is_err());
        again.forget_seq("c1").unwrap();
        again.forget_seq("c1").unwrap();
        assert!(matches!(again.seq("c1"), Err(KeyError::Missing)));
        assert!(again.reset_seq("../c1").is_err());
    }

    #[test]
    fn senders_at_once_each_get_their_own_number() {
        let (_dir, _, _, k) = store();
        k.make_command_key(1).unwrap();
        k.reset_seq("c1").unwrap();
        let sent = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| k.with_next_seq("c1", |_, n| sent.lock().unwrap().push(n)).unwrap());
            }
        });
        assert_eq!(sent.into_inner().unwrap(), (1..=8).collect::<Vec<_>>(), "in order");
    }
}
