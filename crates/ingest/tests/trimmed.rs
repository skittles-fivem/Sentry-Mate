#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Old logs trimmed in the store: they answer as the originals they were made from, in the car's folder and in a day
//! pack, whatever checks them afterwards; the swap leaves one whole copy wherever it stops; and nothing sent from
//! outside passes for a trimmed log. Made-up keys and logs only. (What a log is trimmed to is `timeline::trim`'s.)

use base64::Engine;
use ingest::judge::Status;
use ingest::store::{PACKS, PackError, State, Swap, TrimStop, UPLOADING};
use ingest::{Judge, Store, TrimNote};
use p256::ecdsa::{Signature, SigningKey, signature::Signer};
use p256::elliptic_curve::Generate;
use p256::pkcs8::EncodePublicKey;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const KEY: &str = "abcdef123456";
/// Long over (a log is only trimmed once it is 30 days old).
const DAY: &str = "2025-03-04";
/// 2025-03-05T00:00:00Z.
const AFTER: u64 = 1_741_132_800_000;

struct T {
    _dir: tempfile::TempDir,
    can: PathBuf,
    vault: Arc<vault::Vault>,
    store: Store,
    free: Arc<AtomicU64>,
}

fn open(can: &std::path::Path, vault: &Arc<vault::Vault>, free: &Arc<AtomicU64>) -> Store {
    let free = free.clone();
    Store::with_limits(can.to_path_buf(), vault.clone(), 1000, 200_000, move |_| free.load(Ordering::SeqCst))
}

fn setup() -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let (can, vault, free) = (data.join("can"), Arc::new(v), Arc::new(AtomicU64::new(u64::MAX)));
    let store = open(&can, &vault, &free);
    T { _dir: dir, can, vault, store, free }
}

impl T {
    /// The server started again: nothing in memory.
    fn again(&self) -> Store {
        open(&self.can, &self.vault, &self.free)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.can.join(KEY).join(name)
    }
}

fn name(i: u32) -> String {
    format!("{KEY}_20250304T10{i:02}00Z_{}.log.xz", i + 1)
}

fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// Made-up bytes for log `i`, and for what it is trimmed to.
fn whole(i: u32) -> Vec<u8> {
    (0..4000u32).flat_map(|k| Sha256::digest(format!("log {i} {k}")).to_vec()).take(9000 + i as usize).collect()
}

fn cut(i: u32) -> Vec<u8> {
    whole(i)[..4000].to_vec()
}

fn note(i: u32) -> TrimNote {
    TrimNote {
        sha256: sha(&whole(i)),
        length: whole(i).len() as u64,
        trimmed_sha256: sha(&cut(i)),
        trimmed_length: cut(i).len() as u64,
        trimmed_ms: AFTER + 40 * 86_400_000,
        profile: "tesla-3y".into(),
        set: "0011223344556677".into(),
        frames_before: 100,
        frames_after: 40,
    }
}

async fn put(store: &Store, name: &str, bytes: &[u8]) {
    let r = store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha(bytes)).await.unwrap();
    assert!(r.complete && !r.already, "{name}");
}

fn trim(store: &Store, i: u32) -> Result<Swap, PackError> {
    store.trim_loose(&name(i), store.version(&name(i)).unwrap(), &note(i), &cut(i))
}

/// Everything the store says of log `i`: the original's hash and length, and `held` as its bytes.
async fn answers(store: &Store, i: u32, held: &[u8], trimmed: bool) {
    let n = name(i);
    assert_eq!(store.hash(&n).await.unwrap(), (sha(&whole(i)), whole(i).len() as u64));
    let st = store.state_of(&n).await.unwrap();
    assert_eq!((st.state, st.length), (State::Complete, Some(whole(i).len() as u64)));
    assert!(store.exists(&n));
    assert_eq!(store.read(&n).await.unwrap().unwrap().as_slice(), held);
    assert_eq!(store.read_found_here(&n).unwrap().unwrap().as_slice(), held);
    assert_eq!(store.trimmed(&n).unwrap(), trimmed.then(|| note(i)));
    assert!(store.same_as_uploaded(&n, whole(i).len() as u64, &sha(&whole(i))).unwrap());
    assert!(!store.same_as_uploaded(&n, cut(i).len() as u64, &sha(&cut(i))).unwrap());
}

#[tokio::test]
async fn a_trimmed_log_answers_as_the_original_loose_and_packed() {
    let t = setup();
    for i in 0..4 {
        put(&t.store, &name(i), &whole(i)).await;
    }
    let Swap::Done { before, after } = trim(&t.store, 0).unwrap() else { panic!("not swapped") };
    assert!(after < before);
    assert_eq!(std::fs::metadata(t.file(&name(0))).unwrap().len(), after);
    for store in [&t.store, &t.again()] {
        answers(store, 0, &cut(0), true).await;
        answers(store, 1, &whole(1), false).await;
    }
    // the original again is here already; another file of the name is another file
    let r = t.store.receive(&name(0), whole(0).into(), 0, whole(0).len() as u64, &sha(&whole(0))).await.unwrap();
    assert!(r.already);
    for other in [cut(0), whole(9)] {
        let e = t.store.receive(&name(0), other.clone().into(), 0, other.len() as u64, &sha(&other)).await.unwrap_err();
        assert_eq!(e.code, "exists_different");
    }

    // packed, it stays trimmed; and logs are trimmed in their pack
    let r = t.store.pack_finished(AFTER, &|| false);
    assert_eq!((r.days, r.files, r.failed), (1, 4, 0), "{r:?}");
    let logs = t.store.day_logs(KEY, DAY).unwrap();
    assert_eq!((logs.loose.len(), logs.packed.len()), (0, 4));
    let was = t.store.pack_version(KEY, DAY).unwrap();
    let new = vec![(name(1), note(1), cut(1)), (name(2), note(2), cut(2))];
    assert!(matches!(t.store.trim_pack(KEY, DAY, was, new).unwrap(), Swap::Done { before, after } if after < before));
    for store in [&t.store, &t.again()] {
        for i in 0..3 {
            answers(store, i, &cut(i), true).await;
        }
        answers(store, 3, &whole(3), false).await;
    }
    let r = t.store.receive(&name(1), whole(1).into(), 0, whole(1).len() as u64, &sha(&whole(1))).await.unwrap();
    assert!(r.already);
    let days = t.store.days(KEY, AFTER);
    assert_eq!(days.len(), 1);
    assert_eq!((days[0].0.as_str(), days[0].1), (DAY, 0));
    assert!(t.store.days(KEY, AFTER - 1).is_empty(), "a day not over yet");
    // one that is trimmed already, or whose note is another log's, is not swapped again
    let was = t.store.pack_version(KEY, DAY).unwrap();
    assert_eq!(t.store.trim_pack(KEY, DAY, was, vec![(name(1), note(1), cut(1))]).unwrap(), Swap::Changed);
    assert_eq!(t.store.trim_pack(KEY, DAY, was, vec![(name(3), note(2), cut(2))]).unwrap(), Swap::Changed);
    assert_eq!(t.store.pack_version(KEY, DAY).unwrap(), was);
}

fn signed(key: &SigningKey, name: &str, log: &[u8], index: u64, prev: (&str, &str)) -> Vec<u8> {
    let b64 = base64::engine::general_purpose::STANDARD;
    let der = key.verifying_key().to_public_key_der().unwrap().as_bytes().to_vec();
    let msg = trust::signed_message(KEY, name, &sha(log), log.len() as u64, index, prev.0, prev.1);
    let sig: Signature = key.sign(msg.as_bytes());
    serde_json::to_vec(&json!({ "format": "canbridge-columns-xz/2", "integrity": {
        "signed": true, "version": trust::VERSION, "algorithm": trust::ALGORITHM, "public_key": b64.encode(&der),
        "key_fingerprint": trust::fingerprint(&der), "vehicle_key": KEY, "sha256": sha(log), "length": log.len(),
        "index": index, "prev_name": prev.0, "prev_sha256": prev.1, "signature": b64.encode(sig.to_der().as_bytes()) } }))
    .unwrap()
}

#[tokio::test]
async fn every_later_check_of_a_trimmed_log_goes_on_as_before() {
    let t = setup();
    let judge = Judge::new(t.store.clone());
    let (key, other) = (SigningKey::generate(), SigningKey::generate());
    let mut prev = ("-".to_string(), trust::GENESIS_SHA.to_string());
    for i in 0..5u32 {
        // (the last by another key, so the owner has one to trust; and one whose sidecar comes later)
        let k = if i == 4 { &other } else { &key };
        put(&t.store, &name(i), &whole(i)).await;
        judge.arrived(&name(i)).await.unwrap();
        let side = signed(k, &name(i), &whole(i), i.into(), (&prev.0, &prev.1));
        prev = (name(i), sha(&whole(i)));
        if i != 3 {
            put(&t.store, &format!("{}.json", name(i)), &side).await;
            judge.arrived(&format!("{}.json", name(i))).await.unwrap();
        }
    }
    trim(&t.store, 0).unwrap();
    trim(&t.store, 3).unwrap();
    t.store.pack_finished(AFTER, &|| false);
    let was = t.store.pack_version(KEY, DAY).unwrap();
    t.store.trim_pack(KEY, DAY, was, vec![(name(1), note(1), cut(1))]).unwrap();

    let judge = Judge::new(t.again());
    let verified = async |judge: &Judge, names: &[u32]| {
        for &i in names {
            let r = judge.record(KEY, &name(i)).await.unwrap();
            assert_eq!((r.status, r.reason), (Status::Verified, None), "log {i}");
        }
    };
    // the sidecar that comes late is checked against the original's hash
    let side = signed(&key, &name(3), &whole(3), 3, (&name(2), &sha(&whole(2))));
    put(&t.store, &format!("{}.json", name(3)), &side).await;
    assert_eq!(judge.arrived(&format!("{}.json", name(3))).await.unwrap().unwrap().status, Status::Verified);
    verified(&judge, &[0, 1, 2, 3]).await;
    assert_eq!(judge.rejudge_all(KEY).await.unwrap(), 5);
    verified(&judge, &[0, 1, 2, 3]).await;
    let fp = |k: &SigningKey| trust::fingerprint(k.verifying_key().to_public_key_der().unwrap().as_bytes());
    judge.trust_key(KEY, &fp(&other)).await.unwrap();
    judge.trust_key(KEY, &fp(&key)).await.unwrap();
    verified(&judge, &[0, 1, 2, 3]).await;
    for i in 0..4 {
        assert_eq!(judge.verify_stored(&name(i)).await.unwrap(), Some(true), "log {i}");
    }
    let scan = judge.scan_missing(KEY, Default::default()).await.unwrap();
    assert!(scan.new.is_empty() && scan.unjudged.is_empty(), "{scan:?}");
    assert!(judge.wanted(KEY).await.unwrap().is_empty());
    let chain = judge.chain(KEY).await;
    assert_eq!((chain.report.count, chain.report.issues.len()), (4, 0), "{chain:?}");
}

#[tokio::test]
async fn an_upload_cant_pass_itself_off_as_a_trimmed_log() {
    let t = setup();
    let mut b = b"SMTRIM1\n".to_vec();
    let json = serde_json::to_vec(&note(0)).unwrap();
    b.extend_from_slice(&(json.len() as u32).to_le_bytes());
    b.extend_from_slice(&json);
    b.extend_from_slice(&cut(0));
    let e = t.store.receive(&name(0), b.clone().into(), 0, b.len() as u64, &sha(&b)).await.unwrap_err();
    assert_eq!((e.status.as_u16(), e.code), (422, "bad_log"));
    // in small pieces neither
    let r = t.store.receive(&name(0), b[..5].to_vec().into(), 0, b.len() as u64, &sha(&b)).await.unwrap();
    assert!(!r.complete);
    let e = t.store.receive(&name(0), b[5..].to_vec().into(), 5, b.len() as u64, &sha(&b)).await.unwrap_err();
    assert_eq!(e.code, "bad_log");
    assert!(!t.store.exists(&name(0)));
    assert_eq!(std::fs::read_dir(t.can.join(KEY).join(UPLOADING)).unwrap().count(), 0, "nothing is left of it");
}

#[tokio::test]
async fn a_swap_stopped_anywhere_leaves_one_whole_copy() {
    let t = setup();
    for i in 0..8 {
        put(&t.store, &name(i), &whole(i)).await;
    }
    for (i, stop) in [TrimStop::Written, TrimStop::Checked, TrimStop::Renamed].into_iter().enumerate() {
        let i = i as u32;
        t.store.trim_stop_at(Some(stop));
        assert!(matches!(trim(&t.store, i), Err(PackError::TestStop)));
        t.store.trim_stop_at(None);
        let done = stop == TrimStop::Renamed;
        answers(&t.again(), i, &if done { cut(i) } else { whole(i) }, done).await;
        if !done {
            // the next try goes over what was left
            assert!(matches!(trim(&t.again(), i).unwrap(), Swap::Done { .. }));
            answers(&t.again(), i, &cut(i), true).await;
        }
    }
    // the disk fails at the rename, or after it
    let watch = vault::disk::watch(&t.can);
    watch.stop_at(|op| matches!(op, vault::disk::Op::Rename(..)).then(|| std::io::Error::other("made up")));
    assert!(matches!(trim(&t.store, 3), Err(PackError::Io(_))));
    answers(&t.again(), 3, &whole(3), false).await;
    let tmp = t.can.join(KEY).join(UPLOADING).join(format!("{}.trim.sealing", name(3)));
    assert!(!tmp.exists(), "nothing is left of it");
    watch.stop_at(|op| matches!(op, vault::disk::Op::SyncDir(_)).then(|| std::io::Error::other("made up")));
    assert!(matches!(trim(&t.store, 3), Err(PackError::Io(_))));
    answers(&t.again(), 3, &cut(3), true).await;
    watch.end();

    // the same in a pack
    t.store.pack_finished(AFTER, &|| false);
    for (i, stop) in [(4, TrimStop::Written), (5, TrimStop::Checked), (6, TrimStop::Renamed)] {
        let was = t.store.pack_version(KEY, DAY).unwrap();
        t.store.trim_stop_at(Some(stop));
        let r = t.store.trim_pack(KEY, DAY, was, vec![(name(i), note(i), cut(i))]);
        assert!(matches!(r, Err(PackError::TestStop)));
        t.store.trim_stop_at(None);
        let done = stop == TrimStop::Renamed;
        answers(&t.again(), i, &if done { cut(i) } else { whole(i) }, done).await;
        answers(&t.again(), 7, &whole(7), false).await;
        answers(&t.again(), 0, &cut(0), true).await;
    }
    let was = t.store.pack_version(KEY, DAY).unwrap();
    assert!(matches!(t.store.trim_pack(KEY, DAY, was, vec![(name(4), note(4), cut(4))]).unwrap(), Swap::Done { .. }));
    let left = || -> Vec<String> {
        let packs = std::fs::read_dir(t.can.join(KEY).join(PACKS)).unwrap();
        packs.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    };
    assert_eq!(left(), [format!("{DAY}.pack")]);
    // the disk fails at the pack's rename: nothing is left of the new one
    let was = t.store.pack_version(KEY, DAY).unwrap();
    let last = || t.store.trim_pack(KEY, DAY, was, vec![(name(7), note(7), cut(7))]);
    let watch = vault::disk::watch(&t.can);
    watch.stop_at(|op| matches!(op, vault::disk::Op::Rename(..)).then(|| std::io::Error::other("made up")));
    assert!(matches!(last(), Err(PackError::Io(_))));
    watch.end();
    assert_eq!(left(), [format!("{DAY}.pack")]);
    // what a crash left goes with the unfinished uploads once it is old, also when nothing is trimmed any more
    t.store.trim_stop_at(Some(TrimStop::Written));
    assert!(matches!(last(), Err(PackError::TestStop)));
    t.store.trim_stop_at(None);
    t.store.clean_stale(ingest::store::STALE_PARTIAL_MS).await;
    assert_eq!(left().len(), 2, "one being made now");
    std::thread::sleep(std::time::Duration::from_millis(20));
    t.store.clean_stale(0).await;
    assert_eq!(left(), [format!("{DAY}.pack")]);
    answers(&t.again(), 7, &whole(7), false).await;
}

/// The server's clock was put back to before a trimmed log's own start: its length is still the original's.
#[tokio::test]
async fn a_trimmed_log_from_the_future_has_the_length_it_came_with() {
    let t = setup();
    put(&t.store, &name(1), &whole(1)).await;
    let n = format!("{KEY}_20990101T000000Z_1.log.xz");
    let json = serde_json::to_vec(&note(0)).unwrap();
    let mut b = b"SMTRIM1\n".to_vec();
    b.extend_from_slice(&(json.len() as u32).to_le_bytes());
    b.extend_from_slice(&json);
    b.extend_from_slice(&cut(0));
    std::fs::write(t.file(&n), t.vault.seal(&format!("can/{KEY}/{n}"), &b).unwrap()).unwrap();
    let st = t.store.state_of(&n).await.unwrap();
    assert_eq!((st.state, st.length), (State::Complete, Some(whole(0).len() as u64)));
}

#[tokio::test]
async fn what_changed_meanwhile_is_too_young_or_has_no_room_is_left() {
    let t = setup();
    for i in 0..3 {
        put(&t.store, &name(i), &whole(i)).await;
    }
    // packed while it was being trimmed
    let was = t.store.version(&name(0)).unwrap();
    t.store.pack_finished(AFTER, &|| false);
    assert_eq!(t.store.trim_loose(&name(0), was, &note(0), &cut(0)).unwrap(), Swap::Changed);
    // the pack made anew meanwhile
    let was = t.store.pack_version(KEY, DAY).unwrap();
    put(&t.store, &name(3), &whole(3)).await;
    t.store.pack_day(KEY, DAY).unwrap();
    assert_eq!(t.store.trim_pack(KEY, DAY, was, vec![(name(0), note(0), cut(0))]).unwrap(), Swap::Changed);
    // a note that isn't of these bytes
    put(&t.store, &name(4), &whole(4)).await;
    let was = t.store.version(&name(4)).unwrap();
    assert!(matches!(t.store.trim_loose(&name(4), was, &note(4), &cut(3)), Err(PackError::Verify(_))));
    // no room for a copy beside it
    t.free.store(10_000, Ordering::SeqCst);
    assert!(matches!(trim(&t.store, 4), Err(PackError::Io(_))));
    t.free.store(u64::MAX, Ordering::SeqCst);
    for i in 0..5 {
        answers(&t.again(), i, &whole(i), false).await;
    }

    // under 30 days old: refused, whoever asks
    let days = (ingest::store::now_ms() / 86_400_000 - 29) as i64;
    let (y, m, d) = trust::name::civil_from_days(days);
    let young = format!("{KEY}_{y:04}{m:02}{d:02}T235900Z_9.log.xz");
    put(&t.store, &young, &whole(9)).await;
    let was = t.store.version(&young).unwrap();
    assert!(matches!(t.store.trim_loose(&young, was, &note(9), &cut(9)), Err(PackError::TooYoung)));
    assert_eq!(t.store.read(&young).await.unwrap().unwrap().as_slice(), whole(9));
    assert!(!t.store.receiving());
}
