#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Logs the server lost and was sent again: the very same file is judged as the log it was (when it first came,
//! unsigned from before its car was paired, the owner's word on it), another file under its name as a new one. And
//! what a version before refused that way is put right by itself. All keys and logs here are made up for the test.

use base64::Engine;
use ingest::judge::{Book, Former, Pick, Pin, Record, Status, Trusted};
use ingest::missing::Scan;
use ingest::{Judge, Store};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use p256::pkcs8::EncodePublicKey;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const KEY: &str = "abcdef123456";
const NO_INTEGRITY: &[u8] = br#"{"format":"canbridge-columns-xz/2"}"#;

struct T {
    _dir: tempfile::TempDir,
    can: PathBuf,
    store: Store,
    /// The records told as judged.
    told: Arc<Mutex<Vec<Record>>>,
    /// Waits for a log's sidecar for ever, as the server does for its ten minutes.
    waits: Judge,
    /// For its sweep: to it, every waiting log has waited long enough.
    late: Judge,
}

fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let can = data.join("can");
    let store = Store::with_limits(can.clone(), Arc::new(v), 0, 200_000, |_| u64::MAX);
    let told = Arc::new(Mutex::new(Vec::new()));
    let judge = |wait_ms: u64| {
        let sink = told.clone();
        Judge::new(store.clone())
            .wait_ms(wait_ms)
            .on_judged(Arc::new(move |j: &ingest::Judged| sink.lock().unwrap().push(j.record.clone())))
    };
    let (waits, late) = (judge(u64::MAX), judge(0));
    T { _dir: dir, can, store, told, waits, late }
}

/// The log of minute `i`, and its sidecar's name.
fn name(i: u32) -> String {
    format!("{KEY}_20261108T10{i:02}00Z_{i:04}.log.xz")
}

fn side(i: u32) -> String {
    format!("{}.json", name(i))
}

fn log(i: u32) -> Vec<u8> {
    format!("made-up minute {i}").into_bytes()
}

fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

fn signing_key(which: &str) -> SigningKey {
    SigningKey::from_slice(&Sha256::digest(format!("made-up signing key {which}"))).unwrap()
}

fn fp(key: &SigningKey) -> String {
    trust::fingerprint(key.verifying_key().to_public_key_der().unwrap().as_bytes())
}

/// The sidecar of log `i` signed by `key`, after log `i - 1` (the first of its chain for log 0).
fn signed(key: &SigningKey, i: u32) -> Vec<u8> {
    let (n, bytes, index) = (name(i), log(i), u64::from(i));
    let prev = match i {
        0 => ("-".to_string(), trust::GENESIS_SHA.to_string()),
        _ => (name(i - 1), sha(&log(i - 1))),
    };
    let b64 = base64::engine::general_purpose::STANDARD;
    let der = key.verifying_key().to_public_key_der().unwrap().as_bytes().to_vec();
    let msg = trust::signed_message(KEY, &n, &sha(&bytes), bytes.len() as u64, index, &prev.0, &prev.1);
    let sig: Signature = key.sign(msg.as_bytes());
    serde_json::to_vec(&json!({ "format": "canbridge-columns-xz/2", "integrity": {
        "signed": true, "version": trust::VERSION, "algorithm": trust::ALGORITHM, "public_key": b64.encode(&der),
        "key_fingerprint": trust::fingerprint(&der), "vehicle_key": KEY, "sha256": sha(&bytes), "length": bytes.len(),
        "index": index, "prev_name": prev.0, "prev_sha256": prev.1, "signature": b64.encode(sig.to_der().as_bytes()) } }))
    .unwrap()
}

impl T {
    async fn store(&self, name: &str, bytes: &[u8]) {
        let r = self.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha(bytes)).await.unwrap();
        assert!(r.complete && !r.already, "{name}");
    }

    /// A file arrives, as an upload of it does.
    async fn put(&self, name: &str, bytes: &[u8]) -> Option<Record> {
        self.store(name, bytes).await;
        self.waits.arrived(name).await.unwrap()
    }

    /// Log `i`, then its sidecar.
    async fn send(&self, i: u32, sidecar: &[u8]) -> Record {
        assert_eq!(self.put(&name(i), &log(i)).await.unwrap().status, Status::Waiting);
        self.put(&side(i), sidecar).await.unwrap()
    }

    /// Stored files lost, as by a disk mishap.
    fn lose(&self, files: &[String]) {
        for f in files {
            std::fs::remove_file(self.can.join(KEY).join(f)).unwrap();
        }
    }

    async fn rec(&self, i: u32) -> Record {
        self.waits.record(KEY, &name(i)).await.unwrap()
    }

    async fn scan(&self) -> Scan {
        self.waits.scan_missing(KEY, Default::default()).await.unwrap()
    }

    /// The car key's records as a version before left them: `book`, then the changes since in the journal.
    async fn old_records(&self, book: &Book, changes: &[(u32, Record)]) {
        let vault = self.store.vault();
        let (file, label) = (self.can.join(KEY).join("trust.json"), format!("can/{KEY}/trust.json"));
        std::fs::create_dir_all(self.can.join(KEY)).unwrap();
        vault.write_file(&file, &label, &serde_json::to_vec(book).unwrap()).unwrap();
        // (read once: moved into this layout, as generation 1)
        assert_eq!(Judge::alone(self.store.clone()).book(KEY).await.logs.len(), book.logs.len());
        let changes: Vec<serde_json::Value> =
            changes.iter().map(|(i, record)| json!({ "t": "log", "name": name(*i), "record": record })).collect();
        let (file, label) = (self.can.join(KEY).join("trust-1.journal"), format!("can/{KEY}/trust-1.journal"));
        vault.records(&file, &label).unwrap().append(&serde_json::to_vec(&changes).unwrap()).unwrap();
    }

    async fn wanted(&self) -> Vec<String> {
        self.waits.wanted(KEY).await.unwrap()
    }
}

/// A record of log `i` as a version before wrote it, judged without a sidecar.
fn old_record(i: u32, status: Status, reason: Option<&str>, arrived_ms: u64) -> Record {
    Record {
        v: trust::RULES_VERSION,
        status,
        reason: reason.map(str::to_string),
        link: None,
        override_use: false,
        judged_ms: arrived_ms,
        arrived_ms,
        sha256: Some(sha(&log(i))),
        length: Some(log(i).len() as u64),
        sidecar_sha256: None,
        unsigned: None,
        before: None,
    }
}

/// `r` of log `i` judged with its sidecar signed by `key`.
fn with_sidecar(key: &SigningKey, i: u32, r: Record) -> Record {
    let s = signed(key, i);
    let json = serde_json::from_slice(&s).unwrap();
    let trust::Check::Signed(link) = trust::check(&name(i), &sha(&log(i)), log(i).len() as u64, &json) else {
        panic!("log {i} is not signed");
    };
    Record { link: Some(link), sidecar_sha256: Some(sha(&s)), ..r }
}

/// Unsigned logs of a car paired later stay used when their lost files, or only a sidecar, come back. The one with no
/// sidecar is off the list of those asked for once the sweep judged it, not at the next day's look.
#[tokio::test]
async fn an_unsigned_log_from_before_the_pairing_is_used_again_when_it_comes_back() {
    let t = setup();
    assert_eq!(t.put(&name(1), &log(1)).await.unwrap().status, Status::Waiting);
    assert_eq!(t.late.sweep().await.unwrap(), 1);
    t.send(2, NO_INTEGRITY).await;
    t.send(3, br#"{"integrity":{"signed":false,"error":"keystore was busy"}}"#).await;
    let before = [t.rec(1).await, t.rec(2).await, t.rec(3).await];
    assert!(before.iter().all(|r| r.status == Status::Unsigned), "{before:?}");
    assert_eq!(t.send(0, &signed(&signing_key("a"), 0)).await.status, Status::Verified);

    t.lose(&[name(1), name(2), side(2), side(3)]);
    t.scan().await;
    assert_eq!(t.wanted().await, [name(1), name(2), side(2), side(3)]);
    t.told.lock().unwrap().clear();
    let r = t.put(&name(1), &log(1)).await.unwrap();
    assert!(r.status == Status::Waiting && !r.usable());
    t.send(2, NO_INTEGRITY).await;
    t.put(&side(3), br#"{"integrity":{"signed":false,"error":"keystore was busy"}}"#).await;
    assert_eq!(t.wanted().await, [name(1)], "not judged yet");
    assert_eq!(t.late.sweep().await.unwrap(), 1);
    assert_eq!(t.wanted().await, Vec::<String>::new());
    assert_eq!(t.waits.missing(KEY).await.unwrap().counts().wanted, 0);
    for (i, b) in (1..).zip(&before) {
        let r = t.rec(i).await;
        assert_eq!((r.status, r.arrived_ms, r.unsigned), (Status::Unsigned, b.arrived_ms, b.unsigned), "log {i}");
    }
    let told = std::mem::take(&mut *t.told.lock().unwrap());
    assert!(told.len() == 3 && told.iter().all(Record::usable), "refused in between: {told:?}");

    // another file under the name of one is a new log, of a paired car now
    t.lose(&[name(1)]);
    t.put(&name(1), b"other made-up bytes").await;
    t.late.sweep().await.unwrap();
    let r = t.rec(1).await;
    assert_eq!((r.status, r.reason.as_deref()), (Status::Failed, Some(trust::NOT_SIGNED_BUT_PAIRED)));
}

/// The logs of the key trusted before stay verified when they come back, whichever file comes first; a log of that
/// key that comes for the first time now does not.
#[tokio::test]
async fn a_log_of_the_key_trusted_before_is_verified_again_when_it_comes_back() {
    let t = setup();
    let (first, second) = (signing_key("a"), signing_key("b"));
    for i in 0..2 {
        assert_eq!(t.send(i, &signed(&first, i)).await.status, Status::Verified);
    }
    assert_eq!(t.send(5, &signed(&second, 5)).await.status, Status::Failed);
    assert!(matches!(t.waits.trust_key(KEY, &fp(&second)).await.unwrap(), Trusted::Now { .. }));
    let came = [t.rec(0).await.arrived_ms, t.rec(1).await.arrived_ms];

    t.lose(&[name(0), side(0), name(1), side(1)]);
    t.scan().await;
    t.told.lock().unwrap().clear();
    t.send(0, &signed(&first, 0)).await;
    assert!(t.put(&side(1), &signed(&first, 1)).await.is_none(), "its log is not here yet");
    t.put(&name(1), &log(1)).await;
    for (i, ms) in (0..).zip(came) {
        let r = t.rec(i).await;
        assert_eq!((r.status, r.arrived_ms), (Status::Verified, ms), "log {i}: {:?}", r.reason);
    }
    assert!(t.told.lock().unwrap().iter().all(Record::usable), "refused in between");
    assert!(t.wanted().await.is_empty());

    let r = t.send(2, &signed(&first, 2)).await;
    assert_eq!((r.status, r.reason.as_deref()), (Status::Failed, Some(trust::SIGNED_BY_ANOTHER_KEY)));
}

/// The owner's word on an unsigned log is on that file: it is kept when the file comes back, with or without a
/// sidecar, can be taken back meanwhile, and is never on another file or on one that is signed after all.
#[tokio::test]
async fn the_owners_word_stays_with_a_log_that_comes_back() {
    let t = setup();
    let key = signing_key("a");
    t.send(0, &signed(&key, 0)).await;
    t.put(&name(1), &log(1)).await;
    t.late.sweep().await.unwrap();
    t.send(2, NO_INTEGRITY).await;
    let both = Pick::Names(vec![name(1), name(2)]);
    assert_eq!(t.waits.use_unsigned(KEY, &both, true, true).await.unwrap().changed.len(), 2);

    t.lose(&[name(1), name(2), side(2)]);
    let r = t.put(&name(1), &log(1)).await.unwrap();
    assert!(r.status == Status::Waiting && !r.usable(), "not used before it is judged");
    t.late.sweep().await.unwrap();
    assert!(t.rec(1).await.override_use);
    assert!(t.send(2, NO_INTEGRITY).await.override_use);

    // taken back while it waits
    let one = Pick::Names(vec![name(1)]);
    t.lose(&[name(1)]);
    t.put(&name(1), &log(1)).await;
    assert_eq!(t.waits.use_unsigned(KEY, &one, false, true).await.unwrap().changed.len(), 1);
    t.late.sweep().await.unwrap();
    let r = t.rec(1).await;
    assert!(r.unsigned_only() && !r.override_use, "{r:?}");

    // another file under its name
    t.waits.use_unsigned(KEY, &one, true, true).await.unwrap();
    t.lose(&[name(1)]);
    t.put(&name(1), b"other made-up bytes").await;
    t.late.sweep().await.unwrap();
    let r = t.rec(1).await;
    assert!(r.unsigned_only() && !r.override_use, "{r:?}");

    // signed after all
    t.lose(&[name(2), side(2)]);
    let r = t.send(2, &signed(&key, 2)).await;
    assert!(r.status == Status::Verified && !r.override_use, "{r:?}");
}

/// A signed log that comes back without its sidecar leaves the list once the sweep judged it; its sidecar stays asked
/// for, whatever scans run meanwhile, until the app says it no longer has it, and verifies the log when it comes.
#[tokio::test]
async fn the_sidecar_of_a_log_that_came_back_without_it_is_still_asked_for() {
    let t = setup();
    let key = signing_key("a");
    t.send(0, &signed(&key, 0)).await;
    t.lose(&[name(0), side(0)]);
    t.scan().await;
    t.put(&name(0), &log(0)).await;
    assert_eq!(t.wanted().await, [name(0), side(0)]);
    // a scan while the log still waits
    assert!(t.scan().await.new.is_empty());
    assert_eq!(t.wanted().await, [side(0)]);
    assert_eq!(t.late.sweep().await.unwrap(), 1);
    assert_eq!(t.wanted().await, [side(0)]);
    // and one after it was judged without its sidecar
    assert!(t.scan().await.new.is_empty());
    assert_eq!(t.wanted().await, [side(0)]);

    // the app no longer has it: lost for good, also to the next scan, until the app finds it after all
    t.waits.told_status(KEY, &[], &[side(0)]).await.unwrap();
    let s = t.scan().await;
    assert_eq!((s.wanted, s.gone), (0, 1));
    assert!(t.wanted().await.is_empty());
    t.waits.told_status(KEY, &[side(0)], &[]).await.unwrap();
    assert_eq!(t.wanted().await, [side(0)]);

    assert_eq!(t.put(&side(0), &signed(&key, 0)).await.unwrap().status, Status::Verified);
    assert!(t.wanted().await.is_empty());
    t.scan().await;
    assert!(t.waits.missing(KEY).await.unwrap().logs.is_empty());
}

/// One stored log that can't be read does not keep the car's other waiting logs from being judged.
#[tokio::test]
async fn a_waiting_log_that_cannot_be_read_does_not_hold_up_the_others() {
    let t = setup();
    for i in 0..3 {
        t.put(&name(i), &log(i)).await;
    }
    let file = t.can.join(KEY).join(name(1));
    let good = std::fs::read(&file).unwrap();
    let mut bad = good.clone();
    *bad.last_mut().unwrap() ^= 1;
    std::fs::write(&file, &bad).unwrap();
    assert_eq!(t.late.sweep().await.unwrap(), 2);
    assert_eq!(t.rec(0).await.status, Status::Unsigned);
    assert_eq!(t.rec(1).await.status, Status::Waiting);
    assert_eq!(t.rec(2).await.status, Status::Unsigned);
    assert_eq!(t.late.sweep().await.unwrap(), 0);
    // once it reads again it is judged too
    std::fs::write(&file, &good).unwrap();
    assert_eq!(t.late.sweep().await.unwrap(), 1);
    assert_eq!(t.rec(1).await.status, Status::Unsigned);
}

/// The records a version before left for logs it was sent again: those that show what the log was have it judged right
/// once after the update, the others stay refused.
#[tokio::test]
async fn logs_refused_by_a_version_before_for_being_sent_again_are_put_right_once() {
    let t = setup();
    let (first, second) = (signing_key("a"), signing_key("b"));
    let rec = old_record;
    let refused = |i: u32, ms: u64| rec(i, Status::Failed, Some(trust::NOT_SIGNED_BUT_PAIRED), ms);
    let word = |i: u32, ms: u64| Record { override_use: true, ..refused(i, ms) };
    let waiting = |i: u32| Record { sha256: None, length: None, ..rec(i, Status::Waiting, None, 5000) };
    // of the key trusted until 1000: logs 0 and 1 sent again after, log 2 still as it was; log 7 no good log names
    let mut book = Book {
        v: trust::RULES_VERSION,
        pin: Some(Pin { fingerprint: fp(&second), pinned_ms: 1000, how: "owner".into() }),
        new_key: Some(fp(&first)),
        former: vec![Former { fingerprint: fp(&first), until_ms: 1000 }],
        logs: Default::default(),
    };
    for i in [0, 1, 2, 7] {
        t.store(&name(i), &log(i)).await;
        t.store(&side(i), &signed(&first, i)).await;
        let r = match i {
            2 => rec(i, Status::Verified, None, 500),
            _ => rec(i, Status::Failed, Some(trust::SIGNED_BY_ANOTHER_KEY), 5000),
        };
        book.logs.insert(name(i), with_sidecar(&first, i, r));
    }
    // unsigned ones as they were: 10 and 14 from before the pairing, 11 too but another file, 12 and 13 with the
    // owner's word
    for i in 10..15 {
        t.store(&name(i), &log(i)).await;
        let r = match i {
            11 => Record { sha256: Some(sha(b"another file")), ..rec(i, Status::Unsigned, None, 10) },
            12 | 13 => word(i, 10),
            _ => rec(i, Status::Unsigned, None, 10),
        };
        book.logs.insert(name(i), r);
    }
    // and what was written as they were sent again: 12 judged twice (its sidecar came late), 13's word taken back by
    // the owner, 14 still waiting
    let changes = [
        (10, waiting(10)),
        (10, refused(10, 5000)),
        (11, waiting(11)),
        (11, refused(11, 5000)),
        (12, waiting(12)),
        (12, refused(12, 5000)),
        (12, refused(12, 5000)),
        (13, refused(13, 10)),
        (14, waiting(14)),
    ];
    t.old_records(&book, &changes).await;

    let done = t.waits.rejudge_old(KEY).await.unwrap().unwrap();
    assert_eq!((done.judged, done.verified), (4, 2));
    for i in [0, 1] {
        let r = t.rec(i).await;
        assert_eq!((r.status, r.arrived_ms), (Status::Verified, 500), "log {i}");
    }
    let r = t.rec(7).await;
    assert_eq!((r.status, r.reason.as_deref()), (Status::Failed, Some(trust::SIGNED_BY_ANOTHER_KEY)));
    assert_eq!(t.waits.summary(KEY).await.unwrap().new_key, Some(fp(&first)), "still offered, for log 7");
    let r = t.rec(10).await;
    assert_eq!((r.status, r.arrived_ms), (Status::Unsigned, 10));
    assert!(!t.rec(11).await.usable(), "another file than the one that was used");
    assert!(t.rec(12).await.override_use);
    assert!(!t.rec(13).await.usable(), "the owner took their word back");
    assert_eq!(t.rec(14).await.status, Status::Waiting);
    assert_eq!(t.late.sweep().await.unwrap(), 1);
    assert_eq!(t.rec(14).await.status, Status::Unsigned);
    // once
    assert_eq!(Judge::alone(t.store.clone()).rejudge_old(KEY).await.unwrap(), None);
}

/// What the key trusted until 1000 signed, and the one trusted since.
fn two_keys(v: u32, first: &SigningKey, second: &SigningKey) -> Book {
    Book {
        v,
        pin: Some(Pin { fingerprint: fp(second), pinned_ms: 1000, how: "owner".into() }),
        new_key: Some(fp(first)),
        former: vec![Former { fingerprint: fp(first), until_ms: 1000 }],
        logs: Default::default(),
    }
}

/// A wrongly refused log whose day pack can't be read at the update is not given up: what shows it stays in its
/// record, and the look for missing logs has it judged once the pack is put back. The repair itself is done once.
#[tokio::test]
async fn a_refused_log_in_a_pack_that_cannot_be_read_is_put_right_once_it_reads() {
    const DAY: &str = "2026-11-08";
    // (also when the key's records are from older rules, which are then all judged again)
    for v in [trust::RULES_VERSION, trust::RULES_VERSION - 1] {
        let t = setup();
        let (first, second) = (signing_key("a"), signing_key("b"));
        t.store(&name(0), &log(0)).await;
        t.store(&side(0), &signed(&first, 0)).await;
        let rec = |status: Status, reason: Option<&str>, ms: u64| {
            with_sidecar(&first, 0, Record { v, ..old_record(0, status, reason, ms) })
        };
        let mut book = two_keys(v, &first, &second);
        book.logs.insert(name(0), rec(Status::Verified, None, 500));
        t.old_records(&book, &[(0, rec(Status::Failed, Some(trust::SIGNED_BY_ANOTHER_KEY), 5000))]).await;
        t.store.pack_day(KEY, DAY).unwrap();
        let pack = t.can.join(KEY).join("packs").join(format!("{DAY}.pack"));
        let good = std::fs::read(&pack).unwrap();
        std::fs::write(&pack, &good[..good.len() - 1]).unwrap();

        let done = t.waits.rejudge_old(KEY).await.unwrap().unwrap_or_default();
        assert_eq!((done.judged, done.verified), (0, 0));
        assert_eq!(t.rec(0).await.status, Status::Failed);
        assert_eq!(t.waits.summary(KEY).await.unwrap().new_key, None, "nothing for the owner to trust");
        assert_eq!(t.waits.rejudge_old(KEY).await.unwrap(), None, "once");
        let s = t.scan().await;
        assert!(s.unjudged.is_empty(), "{s:?}");
        assert_eq!(s.unreadable, [DAY], "the owner is told");

        std::fs::write(&pack, &good).unwrap();
        assert_eq!(t.scan().await.unjudged, [name(0)]);
        let r = t.waits.judge_left(&name(0)).await.unwrap().unwrap();
        assert_eq!((r.status, r.arrived_ms), (Status::Verified, 500), "{:?}", r.reason);
        assert!(r.before.is_none() && t.scan().await.unjudged.is_empty(), "judged once");
    }
}

/// Logs a version before refused whose files are not here at the update are judged as what they were when they are
/// sent again; and the sidecars its scans stopped asking for are asked for again.
#[tokio::test]
async fn refused_logs_whose_files_are_gone_are_put_right_when_they_are_sent_again() {
    let t = setup();
    let (first, second) = (signing_key("a"), signing_key("b"));
    let (rec, no_sidecar) = (old_record, Some(trust::NOT_SIGNED_BUT_PAIRED));
    let waiting = |i: u32| Record { sha256: None, length: None, ..rec(i, Status::Waiting, None, 5000) };
    let refused = |i: u32| rec(i, Status::Failed, Some(trust::SIGNED_BY_ANOTHER_KEY), 5000);
    let mut book = two_keys(trust::RULES_VERSION, &first, &second);
    for (key, i) in [(&first, 0), (&first, 1), (&second, 3), (&first, 4)] {
        book.logs.insert(name(i), with_sidecar(key, i, rec(i, Status::Verified, None, 500)));
    }
    book.logs.insert(name(10), Record { override_use: true, ..rec(10, Status::Failed, no_sidecar, 10) });
    // 0 without its sidecar now, 1 and 10 gone altogether; 3 and 4 came back without their sidecars
    for i in [0, 3, 4] {
        t.store(&name(i), &log(i)).await;
    }
    let changes = [
        (0, with_sidecar(&first, 0, refused(0))),
        (1, with_sidecar(&first, 1, refused(1))),
        (3, waiting(3)),
        (3, rec(3, Status::Failed, no_sidecar, 5000)),
        (4, waiting(4)),
        (4, rec(4, Status::Failed, no_sidecar, 5000)),
        (10, waiting(10)),
        (10, rec(10, Status::Failed, no_sidecar, 5000)),
    ];
    t.old_records(&book, &changes).await;

    assert_eq!(t.waits.rejudge_old(KEY).await.unwrap(), None, "nothing can be judged yet");
    assert_eq!(t.wanted().await, [side(3), side(4)]);
    let s = t.scan().await;
    let all = [side(0), name(1), side(1), side(3), side(4), name(10)];
    assert_eq!(t.wanted().await, all);
    // the two that are here without a sidecar get the time they first came, once
    assert_eq!(s.unjudged, [name(3), name(4)]);
    for n in &s.unjudged {
        assert_eq!(t.waits.judge_left(n).await.unwrap().unwrap().status, Status::Waiting);
    }
    assert_eq!(t.late.sweep().await.unwrap(), 2);
    assert_eq!(t.rec(4).await.arrived_ms, 500);
    assert!(t.scan().await.unjudged.is_empty());
    assert_eq!(t.wanted().await, all);

    t.put(&side(0), &signed(&first, 0)).await;
    t.send(1, &signed(&first, 1)).await;
    t.put(&side(3), &signed(&second, 3)).await;
    t.put(&side(4), &signed(&first, 4)).await;
    for i in [0, 1, 3, 4] {
        let r = t.rec(i).await;
        assert_eq!((r.status, r.arrived_ms), (Status::Verified, 500), "log {i}: {:?}", r.reason);
    }
    t.put(&name(10), &log(10)).await;
    assert_eq!(t.late.sweep().await.unwrap(), 1);
    let r = t.rec(10).await;
    assert!(r.override_use && r.arrived_ms == 10, "{r:?}");
    assert!(t.wanted().await.is_empty());
}
