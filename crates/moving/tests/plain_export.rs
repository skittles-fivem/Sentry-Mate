#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The plain export and its restore, with real sealed files of every kind the code writes today.

mod common;

use common::*;
use moving::plain::{Logical, LogicalOut, PlainSnapshot};
use moving::plain_import::{self, PlainFile};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use vault::Vault;

const SECRETS: [&str; 6] = [
    "made-up-refresh-token",
    "made-up-access-token",
    "made-up-teslafi-token",
    "made-up-mqtt-password",
    "made-up-db-password",
    "made-up-broker-password",
];

struct Db;

impl Logical for Db {
    fn write(&self, out: &mut LogicalOut) -> Result<(), moving::Error> {
        out.settings(serde_json::json!({
            "mqtt": { "settings": { "enabled": true, "password": "made-up-broker-password" }, "ha_url": null },
            "server": { "geocode": { "url": "https://geo.example/x?key=made-up-geo-key" } },
        }));
        out.kv("drives", "c1/purpose/7", b"work")?;
        out.kv("engine", "car/1/vin_tags", b"[]")?;
        Ok(())
    }
}

fn fill_more(s: &Server) {
    let v = &s.vault;
    let w = |p: &str, label: &str, b: &[u8]| {
        let full = s.data.join(p);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        v.write_file(&full, label, b).unwrap();
    };
    w(
        "tesla/accounts/ta1.json",
        "tesla/accounts/ta1.json",
        br#"{"account":{"id":"ta1","label":"Family"},"tokens":{"refresh":"made-up-refresh-token","access":"made-up-access-token","access_expires_ms":9}}"#,
    );
    w(
        "teslafi/accounts/fa1.json",
        "teslafi/accounts/fa1.json",
        br#"{"account":{"id":"fa1","label":"Old"},"token":{"token":"made-up-teslafi-token"}}"#,
    );
    w(
        "teslamate-local/config.json",
        "teslamate-local/config.json",
        br#"{"config":{"mqtt":{"password_set":true},"database":{"password_set":true}},"mqtt_password":"made-up-mqtt-password","db_password":"made-up-db-password"}"#,
    );
    w("accounts/account-1.sealed", "accounts/1", br#"{"password":"$argon2id$made-up"}"#);
    w("accounts/cars-1.sealed", "accounts/1/cars", b"[1]");
    w("something-new/x.sealed", "something-new/x.sealed", b"who knows");
    // a file of a kept folder in one of the server's packed formats, kept as it is (no sealing this export opens)
    let mut packed = b"SMKPK\x01".to_vec();
    packed.extend_from_slice(&v.seal("db/odd.kpack", b"made-up-packed-secret").unwrap());
    std::fs::write(s.data.join("db/odd.kpack"), packed).unwrap();
    std::fs::create_dir_all(s.data.join("audit")).unwrap();
    let mut r = v.records(&s.data.join("audit/2026-11.0001.log"), "audit/2026-11.0001").unwrap();
    r.append(b"{\"action\":\"sign-in\"}\n").unwrap();
    // the SMO app's own log, as ingest keeps it
    let line =
        br#"{"run":"9f2c4e10a7b3d852","seq":1,"t":1797530400123,"level":"info","tag":"app","msg":"a made-up start"}"#;
    let logs = ingest::AppLogs::new(&s.data, v.clone(), gate::Gate::memory());
    assert_eq!(logs.store(KEY, line, 1_797_530_401_000).unwrap().saved, 1);
}

fn make(s: &Server) -> PlainSnapshot {
    let gate = gate::Gate::open(&s.data).unwrap();
    let watch = moving::Watch::system();
    PlainSnapshot::make_watched(&s.data, &s.vault, &gate, APP, Duration::from_secs(5), &watch, &Db).unwrap()
}

fn bytes_of(snap: &PlainSnapshot, v: &Vault, from: u64, len: Option<u64>) -> Vec<u8> {
    let mut out = Vec::new();
    snap.write_from(v, from, len, &mut out).unwrap();
    out
}

fn find(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plain_export_holds_no_secret_reads_back_from_any_byte_and_restores() {
    let old = server();
    fill(&old).await;
    fill_more(&old);
    let snap = make(&old);
    let all = bytes_of(&snap, &old.vault, 0, None);
    assert_eq!(all.len() as u64, snap.size());
    assert_eq!(all, bytes_of(&snap, &old.vault, 0, None), "the same bytes every time");
    for at in [1u64, 511, 512, 4000, all.len() as u64 / 2, all.len() as u64 - 3] {
        assert_eq!(bytes_of(&snap, &old.vault, at, None), all[at as usize..], "from {at}");
        assert_eq!(bytes_of(&snap, &old.vault, at, Some(100)), all[at as usize..(at as usize + 100).min(all.len())]);
    }
    for s in SECRETS {
        assert!(!find(&all, s.as_bytes()), "{s} is in the file");
    }
    // car control's key and command numbers
    assert!(old.data.join(CARLINK).join("command-key.json").exists());
    assert!(!find(&all, CARLINK_MARK) && !find(&all, b"carlink") && !snap.manifest().contains("carlink"));
    assert!(!find(&all, b"made-up-geo-key") && !find(&all, b"$argon2id$"));
    let key_pem = old.vault.read_file(&old.data.join("tls/key.sealed"), "tls/key").unwrap().unwrap();
    assert!(!find(&all, &key_pem[30..80]), "the TLS key");
    // the CAN logs come opened
    let log: Vec<u8> = (0..20_000).map(|b| (b % 251) as u8).collect();
    assert!(find(&all, &log[..4000]));
    // so does the SMO app's own log
    assert!(find(&all, b"a made-up start"));
    let m: serde_json::Value = serde_json::from_str(snap.manifest()).unwrap();
    assert_eq!(m["kind"], "plain_no_secrets");
    assert_eq!(m["unknown"], serde_json::json!(["something-new/x.sealed"]));
    // never the old key's ciphertext, called opened: left out and named
    assert_eq!(m["not_opened"], serde_json::json!(["db/odd.kpack"]));
    assert!(!find(&all, b"data/db/odd.kpack"));
    // the VIN tags imports brought (keyed with this server's key) are left behind, and the manifest says so
    assert!(!find(&all, b"car/1/vin_tags"));
    assert!(m["stripped"].to_string().contains("VIN tags are re-made on the new server"), "{m}");
    assert!(m["add_again"].as_array().unwrap().len() >= 4, "{m}");
    // any tar opens it
    let t = old.dir.path().join("x.tar");
    std::fs::write(&t, &all).unwrap();
    let out = old.dir.path().join("x");
    std::fs::create_dir_all(&out).unwrap();
    let st = std::process::Command::new("tar").arg("-xf").arg(&t).arg("-C").arg(&out).status().unwrap();
    assert!(st.success());
    assert_eq!(std::fs::read(out.join("data/can").join(KEY).join(log_name(0))).unwrap(), log);
    assert!(std::fs::read_to_string(out.join("README.txt")).unwrap().contains("PRIVATE"));

    // restored on a new server with its own vault: every kept file opens there with the same plaintext
    let new = server();
    let head = &all[..all.len().min(65_536)];
    let pf = PlainFile::from_head(head, all.len() as u64, APP).unwrap().named("x.tar");
    let opts = opts();
    let mut imp = plain_import::begin(&new.data, &new.keys, new.vault.clone(), &pf, &opts).unwrap();
    // in pieces, with a restart part way
    let cut = all.len() / 2;
    for c in all[..cut].chunks(7000) {
        imp.feed(c).unwrap();
    }
    drop(imp);
    let mut imp = match plain_import::resume(&new.data, &new.keys, new.vault.clone(), &pf, &opts).unwrap() {
        plain_import::Resume::Same(i) => *i,
        _ => panic!("no resume"),
    };
    let from = imp.received() as usize;
    for c in all[from..].chunks(50_000) {
        imp.feed(c).unwrap();
    }
    assert!(imp.complete());
    let mut seen = Vec::new();
    let nv = new.vault.clone();
    imp.finish(|_, logical| {
        let s = plain_import::read_logical(&nv, logical, "settings.json").unwrap().unwrap();
        assert!(!find(&s, b"made-up"));
        plain_import::read_kv(&nv, logical, |ns, k, v| {
            seen.push((ns.to_string(), k.to_string(), v.to_vec()));
            Ok(())
        })
        .unwrap();
        Ok(())
    })
    .unwrap();
    assert_eq!(seen.len(), 1, "the VIN tags stay behind: {seen:?}");
    assert_eq!(seen[0], ("drives".into(), "c1/purpose/7".into(), b"work".to_vec()));
    drop(imp);
    let sw = moving::import::switch(&new.data, &new.keys).unwrap();
    assert!(!sw.replaced_first_start);
    let note = moving::import::imported_note(&new.data, &new.vault).unwrap();
    assert_eq!(note.kind, "plain_no_secrets");
    let v = Arc::new(Vault::open(&new.data, &new.keys).unwrap());
    assert_eq!(v.key_id(), new.vault.key_id(), "the new server's own vault");
    let a = store_of(&old);
    let b = ingest::Store::new(new.data.join("can"), v.clone());
    assert_eq!(*a.read(&log_name(3)).await.unwrap().unwrap(), *b.read(&log_name(3)).await.unwrap().unwrap());
    let open = |d: &Path, vault: &Vault, p: &str| vault.read_file(&d.join(p), &moving::plain::label_of(p)).unwrap();
    assert_eq!(open(&new.data, &v, "accounts/cars-1.sealed"), open(&old.data, &old.vault, "accounts/cars-1.sealed"));
    assert!(open(&new.data, &v, "accounts/account-1.sealed").is_none());
    assert!(!new.data.join(CARLINK).exists());
    assert!(!new.data.join("tokens").exists() && !new.data.join("tokens.json").exists());
    let t = String::from_utf8(open(&new.data, &v, "tesla/accounts/ta1.json").unwrap().to_vec()).unwrap();
    assert!(t.contains("Family") && !t.contains("made-up"), "{t}");
    let mut lines = Vec::new();
    v.records_read(&new.data.join("audit/2026-11.0001.log"), "audit/2026-11.0001")
        .unwrap()
        .read_all(|r| {
            lines.push(r.to_vec());
            Ok(())
        })
        .unwrap();
    assert_eq!(lines, [b"{\"action\":\"sign-in\"}\n".to_vec()]);
    // nothing in the clear left behind
    assert!(!new.data.join(moving::import::STAGING).exists());
    for (path, (bytes, _)) in carried(&new.data) {
        if bytes.len() > 40 && !path.ends_with(".pem") {
            assert!(!find(&bytes, &log[..4000]), "{path} holds a log in the clear");
        }
    }
}

#[test]
fn a_damaged_or_changed_file_is_refused() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let old = server();
    rt.block_on(fill(&old));
    let snap = make(&old);
    let mut all = bytes_of(&snap, &old.vault, 0, None);
    let n = all.len();
    all[n - 3000] ^= 0x20;
    let new = server();
    let pf = PlainFile::from_head(&all[..65_536.min(n)], n as u64, APP).unwrap();
    let o = opts();
    let mut imp = plain_import::begin(&new.data, &new.keys, new.vault.clone(), &pf, &o).unwrap();
    let r = all.chunks(10_000).try_for_each(|c| imp.feed(c));
    assert!(r.is_err(), "a changed byte is found");
    assert!(PlainFile::from_head(&all[..1000], n as u64, APP).is_err() || n < 1000);
    assert!(PlainFile::from_head(&all[..65_536.min(n)], n as u64 + 1, APP).is_err(), "the wrong size");
}
