//! What an older version sealed still opens: `tests/older/` is a small made-up vault written by the version before the
//! cryptography crates were updated (argon2 0.5, chacha20poly1305 0.10, hkdf 0.12, hmac 0.12, sha2 0.10). Made once
//! with `SENTRY_MATE_OLDER=<folder> cargo test -p vault --test older_versions -- --ignored`, never made again.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::io::Read;
use std::path::Path;
use vault::{Kdf, Vault};

const LABEL: &str = "can/made-up/log.xz";
const KEK: [u8; 32] = [7; 32];

fn plain() -> Vec<u8> {
    (0..70_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn pieces() -> Vec<Vec<u8>> {
    (0..5u8).map(|i| vec![i; 10 + usize::from(i) * 300]).collect()
}

fn write(v: &Vault, at: &Path) {
    v.write_file(&at.join("file.sealed"), LABEL, &plain()).unwrap();
    let mut r = v.records(&at.join("journal"), LABEL).unwrap();
    for p in pieces() {
        r.append(&p).unwrap();
    }
    std::fs::write(at.join("chunk"), v.chunks(LABEL, &[9; 16]).seal(3, true, b"a made-up chunk").unwrap()).unwrap();
    std::fs::write(at.join("derived"), *v.derive_key(b"made-up purpose")).unwrap();
    std::fs::write(at.join("wrapped.json"), serde_json::to_vec(&v.wrap_key(&KEK, b"made-up").unwrap()).unwrap())
        .unwrap();
    std::fs::write(at.join("key_id"), v.key_id()).unwrap();
}

#[test]
#[ignore = "made once, by the older version"]
fn make() {
    let at = std::path::PathBuf::from(std::env::var("SENTRY_MATE_OLDER").unwrap());
    let (data, keys) = (at.join("data"), at.join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, recovery) = Vault::create(&data, &keys, Kdf::FAST_FOR_TESTS).unwrap();
    std::fs::write(at.join("recovery"), recovery.as_str()).unwrap();
    write(&v, &at);
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        if e.path().is_dir() {
            copy(&e.path(), &to.join(e.file_name()))
        } else {
            std::fs::copy(e.path(), to.join(e.file_name())).map(drop).unwrap()
        }
    }
}

#[test]
fn what_an_older_version_sealed_opens() {
    let t = tempfile::tempdir().unwrap();
    let at = t.path().join("older");
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/older"), &at);
    let read = |name: &str| std::fs::read(at.join(name)).unwrap();
    let recovery = String::from_utf8(read("recovery")).unwrap();
    // with the key file, and with the recovery key in an empty keys folder
    let by_file = Vault::open(&at.join("data"), &at.join("keys")).unwrap();
    let by_recovery = Vault::restore(&at.join("data"), &at.join("keys-again"), &recovery).unwrap();
    let wrapped = serde_json::from_slice(&read("wrapped.json")).unwrap();
    let key_id = String::from_utf8(read("key_id")).unwrap();
    let unwrapped = Vault::unwrap_key(&KEK, &wrapped, b"made-up", &key_id).unwrap();
    for (how, v) in [("key file", by_file), ("recovery key", by_recovery), ("wrapped key", unwrapped)] {
        assert_eq!(v.key_id(), key_id, "{how}");
        assert_eq!(v.read_file(&at.join("file.sealed"), LABEL).unwrap().unwrap().to_vec(), plain(), "{how}");
        let sealed = read("file.sealed");
        let mut back = Vec::new();
        v.open_reader(LABEL, &sealed[..], sealed.len() as u64).unwrap().read_to_end(&mut back).unwrap();
        assert_eq!(back, plain(), "{how}: streamed");
        let mut got = Vec::new();
        v.records(&at.join("journal"), LABEL)
            .unwrap()
            .read_all(|p| {
                got.extend_from_slice(p);
                Ok(())
            })
            .unwrap();
        assert_eq!(got, pieces().concat(), "{how}: the journal");
        let chunk = read("chunk");
        assert_eq!(v.chunks(LABEL, &[9; 16]).open(3, true, &chunk).unwrap().to_vec(), b"a made-up chunk", "{how}");
        // the same bytes again: what is found by its sealed bytes or a derived name stays found
        assert_eq!(v.chunks(LABEL, &[9; 16]).seal(3, true, b"a made-up chunk").unwrap(), chunk, "{how}");
        assert_eq!(v.derive_key(b"made-up purpose").to_vec(), read("derived"), "{how}");
    }
}
