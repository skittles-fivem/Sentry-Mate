//! Files an older version stored in the clear are sealed in place on start (logs, sidecars, trust records, the token
//! file). Uploads that were in progress in the clear are dropped: the bridge sends them again from the start.
//!
//! This goes through every file of every car, so it runs once: when it has been through everything it leaves a sealed
//! note (`migrated.json`) and later starts skip it. It reads only the first bytes of each file to tell whether it is
//! sealed; a file is read whole only when it has to be sealed.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use vault::Vault;

/// The note that the files are all sealed (and in the layout of this version).
pub const DONE: &str = "migrated.json";

/// Whether a file starts like a sealed one, from its first bytes only.
fn starts_sealed(file: &Path) -> std::io::Result<bool> {
    let mut head = [0u8; 6];
    let mut f = std::fs::File::open(file)?;
    let mut got = 0;
    while got < head.len() {
        let n = f.read(&mut head[got..])?;
        if n == 0 {
            break;
        }
        got += n;
    }
    Ok(vault::is_sealed(&head[..got]))
}

fn seal_in_place(v: &Vault, file: &Path, label: &str) -> std::io::Result<bool> {
    if starts_sealed(file)? {
        return Ok(false);
    }
    let bytes = zeroize::Zeroizing::new(std::fs::read(file)?);
    v.write_file(file, label, &bytes).map_err(std::io::Error::other)?;
    Ok(true)
}

fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= 64 && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

/// Returns how many files were sealed.
pub fn seal_plain_files(data: &Path, v: &Vault) -> std::io::Result<usize> {
    let done = data.join(DONE);
    if done.exists() {
        return Ok(0);
    }
    let mut n = 0;
    let tokens = data.join("tokens.json");
    if tokens.exists() && seal_in_place(v, &tokens, "tokens.json")? {
        n += 1;
    }
    let can = data.join("can");
    for car in std::fs::read_dir(&can).into_iter().flatten().flatten() {
        let Some(key) = car.file_name().to_str().filter(|k| valid_key(k)).map(str::to_string) else { continue };
        for e in std::fs::read_dir(car.path()).into_iter().flatten().flatten() {
            let p = e.path();
            let Some(name) = p.file_name().and_then(|f| f.to_str()).map(str::to_string) else { continue };
            let is_store_file = name.ends_with(".log.xz") || name.ends_with(".log.xz.json") || name == "trust.json";
            if is_store_file {
                if seal_in_place(v, &p, &format!("can/{key}/{name}"))? {
                    n += 1;
                }
            } else if name.ends_with(".part") || name.ends_with(".part.json") || name.ends_with(".sealing") {
                // an upload in progress where versions before kept them (now `uploading/`), or what a crash left
                // while one was sealed: it can't be resumed here, so it goes, sealed or not; the bridge sends it
                // again from the start
                std::fs::remove_file(&p)?;
            }
        }
    }
    v.write_file(&done, DONE, br#"{"v":2}"#).map_err(std::io::Error::other)?;
    Ok(n)
}

/// Where the engine's note of its last compaction pass is in the database's key/value store.
const PASS_NOTE: (&str, &str) = ("engine", "compaction");

/// Takes away what an older version left in the database of a server nobody set up: 10 minutes after the start its
/// first compaction pass, which found nothing, wrote down how it went, and with that record the server no longer
/// counted as a new one (an import or a move into it was refused). Only when that note is all the database holds and
/// no account was made: anything else there, or anything that does not open, is left as it is. Run by whoever holds
/// the data folder, before an import or a move is looked at. Whether there was one.
pub fn forget_empty_pass(data: &Path, keys: &Path) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let dir = data.join("db");
    let kv = dir.join("kv");
    if !kv.is_dir() || moving::old::is_moved(data) || !only_the_store(data, &dir)? {
        return Ok(false);
    }
    // the one namespace's folder, beside the key its records' names are hashed with
    let mut spaces = Vec::new();
    for e in std::fs::read_dir(&kv)? {
        let e = e?;
        if e.file_type()?.is_dir() {
            spaces.push(e.path());
        } else if e.file_name() != "names.key" {
            return Ok(false);
        }
    }
    let trash = dir.join("trash");
    let space = match spaces.as_slice() {
        // (a crash stopped this just before its end: what it had put out of the way goes as the database opens)
        [] if trash.exists() => None,
        [one] => Some(one),
        _ => return Ok(false),
    };
    // (a switch that began is finished first, whatever is there)
    if matches!(moving::import::pending(data, keys), moving::Pending::Switching)
        || matches!(
            moving::pull::pending(data, keys),
            moving::pull::Pending::Moving { phase: moving::pull::Phase::Switching, .. }
        )
    {
        return Ok(false);
    }
    let db = db::Db::open(data, Arc::new(Vault::open(data, keys)?), db::Options::default())?;
    let Some(space) = space else { return Ok(true) };
    let (ns, key) = PASS_NOTE;
    let used = db.kv().usage()?;
    let only = used.len() == 1 && used[0].namespace == ns && db.kv().keys(ns)? == [key];
    drop(db);
    if !only {
        return Ok(false);
    }
    // out of the way in one step, so a crash leaves all of it or none (what waits in the trash goes at a db's open)
    std::fs::create_dir_all(&trash)?;
    vault::disk::rename(space, &trash.join("pass"))?;
    vault::disk::sync_dir(&kv)?;
    vault::disk::remove_tree(&trash)?;
    Ok(true)
}

/// Whether the database folder `dir` holds nothing but its key/value store (no car, no setting, no place), on a
/// server with no account.
fn only_the_store(data: &Path, dir: &Path) -> std::io::Result<bool> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let fine = match e.file_name().to_str() {
            // (the trash: what a crash left of an earlier run of this)
            Some("kv" | "trash") => true,
            // (made at every start, empty)
            Some("cars") => std::fs::read_dir(e.path())?.next().is_none(),
            _ => false,
        };
        if !fine {
            return Ok(false);
        }
    }
    for e in std::fs::read_dir(data.join("accounts")).into_iter().flatten() {
        if e?.file_name().to_string_lossy().starts_with("account-") {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Puts right what an older version left that keeps a new server from taking an import or a move in, before either is
/// looked at: the note of an empty pass ([`forget_empty_pass`]), then a move it had stopped, which carries on.
/// The caller holds the data folder's server lock.
pub fn new_again(data: &Path, keys: &Path) {
    match forget_empty_pass(data, keys) {
        Ok(true) => tracing::info!("this server was never set up: what an older version noted in its database is gone"),
        Ok(false) => {}
        Err(e) => tracing::warn!("the database of a server that was never set up was left as it is: {e}"),
    }
    if moving::pull::carry_on_when_new(data, keys) {
        tracing::info!("move: the move that had stopped because this server did not count as a new one carries on");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A server that started once and was never set up, with the note an older version's first compaction pass left
    /// in its database (`packed`: a later pass took it into a bundle).
    fn with_the_note(dir: &Path, packed: bool) -> (std::path::PathBuf, std::path::PathBuf, Arc<Vault>) {
        let (data, keys) = (dir.join("data"), dir.join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        for _ in 0..=u8::from(packed) {
            db.kv().put("engine", "compaction", br#"{"started_ms":1,"finished_ms":2,"saved_bytes":0}"#).unwrap();
            if packed {
                db.kv().compact(&|| false).unwrap();
            }
        }
        (data, keys, v)
    }

    fn new_here(data: &Path, keys: &Path) -> bool {
        let also: Vec<String> = moving::import::WEB_FIRST_START.iter().map(|n| n.to_string()).collect();
        moving::import::unused_but(data, keys, &also).is_ok()
    }

    /// The note of an empty compaction pass is all an older version left in a new server's database, in a file of its
    /// own or packed: it goes at the start, and the server takes an import or a move in again.
    #[test]
    fn a_server_nobody_set_up_counts_as_new_again_after_an_older_versions_empty_pass() {
        for packed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (data, keys, v) = with_the_note(dir.path(), packed);
            assert!(!new_here(&data, &keys), "packed {packed}: the note counts as the owner's");
            let names = std::fs::read(data.join("db/kv/names.key")).unwrap();
            new_again(&data, &keys);
            assert!(new_here(&data, &keys), "packed {packed}: still not taken for a new server");
            assert_eq!(std::fs::read(data.join("db/kv/names.key")).unwrap(), names);
            assert!(!data.join("db/trash").exists());
            // the database opens as an empty one, and there is nothing more to do
            let db = db::Db::open(&data, v, db::Options::default()).unwrap();
            assert!(db.kv().get("engine", "compaction").unwrap().is_none());
            assert!(!forget_empty_pass(&data, &keys).unwrap());
            drop(db);
            // a crash between the note put out of the way and gone: the next start ends it
            std::fs::create_dir_all(data.join("db/trash/pass")).unwrap();
            std::fs::write(data.join("db/trash/pass/0a.kv"), b"x").unwrap();
            assert!(!new_here(&data, &keys));
            new_again(&data, &keys);
            assert!(new_here(&data, &keys));
        }
    }

    /// Anything else in the database, or an account, and nothing of it is touched.
    #[test]
    fn a_server_with_anything_of_its_own_keeps_its_whole_database() {
        let car = |db: &db::Db| {
            let car = serde_json::from_value(serde_json::json!({
                "id": 0, "name": "Made-up Car", "vehicle_keys": [], "time_zone": "UTC", "created_ms": 0
            }));
            db.create_car(car.unwrap()).unwrap();
        };
        let puts: [&dyn Fn(&db::Db); 4] = [
            &|db: &db::Db| db.kv().put("engine", "keys/waiting", b"[]").unwrap(),
            &|db: &db::Db| db.kv().put("notes", "one", b"a note").unwrap(),
            &|db: &db::Db| db.set_setting("made_up", serde_json::json!(true)).unwrap(),
            &car,
        ];
        for (i, put) in puts.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let (data, keys, v) = with_the_note(dir.path(), i % 2 == 0);
            let db = db::Db::open(&data, v, db::Options::default()).unwrap();
            put(&db);
            assert!(!forget_empty_pass(&data, &keys).unwrap(), "{i}");
            assert!(db.kv().get("engine", "compaction").unwrap().is_some(), "{i}");
        }
        let dir = tempfile::tempdir().unwrap();
        let (data, keys, _) = with_the_note(dir.path(), false);
        std::fs::create_dir_all(data.join("accounts")).unwrap();
        std::fs::write(data.join("accounts/account-1.sealed"), b"x").unwrap();
        assert!(!forget_empty_pass(&data, &keys).unwrap());
        assert!(!new_here(&data, &keys));
    }

    #[test]
    fn plain_files_are_sealed_once_and_old_uploads_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let car = data.join("can/abc123");
        std::fs::create_dir_all(&car).unwrap();
        let (v, _) = Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let log = "abc123_20261108T143000Z_1.log.xz";
        std::fs::write(car.join(log), b"plain log").unwrap();
        v.write_file(
            &car.join("abc123_20261108T143100Z_2.log.xz"),
            "can/abc123/abc123_20261108T143100Z_2.log.xz",
            b"x",
        )
        .unwrap();
        std::fs::write(car.join("abc123_20261108T143200Z_3.log.xz.part"), b"half").unwrap();
        std::fs::write(car.join("abc123_20261108T143200Z_3.log.xz.sealing"), b"cut").unwrap();
        std::fs::create_dir_all(data.join("can/.waiting")).unwrap();
        assert_eq!(seal_plain_files(&data, &v).unwrap(), 1);
        assert_eq!(&**v.read_file(&car.join(log), &format!("can/abc123/{log}")).unwrap().unwrap(), b"plain log");
        assert!(!car.join("abc123_20261108T143200Z_3.log.xz.part").exists());
        assert!(!car.join("abc123_20261108T143200Z_3.log.xz.sealing").exists());
        // done: a later start doesn't go through the files again
        std::fs::write(car.join("abc123_20261108T143300Z_4.log.xz"), b"left alone").unwrap();
        assert_eq!(seal_plain_files(&data, &v).unwrap(), 0);
        assert_eq!(std::fs::read(car.join("abc123_20261108T143300Z_4.log.xz")).unwrap(), b"left alone");
        assert!(starts_sealed(&data.join(DONE)).unwrap());
    }
}
