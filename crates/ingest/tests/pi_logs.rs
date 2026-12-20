#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Sentry USB's logs as they are kept (`docs/sentry-usb-logs.md`, sections 3 to 5 and 8): each byte once, nothing
//! asked for again, whole again after a crash, and read back as lines, as versions and as a file. Made-up data.

use ingest::PiLogs;
use ingest::pi_logs::{About, Answer, AtFrom, Cursor, Failed, Filter, KEEP_DAYS, Kind, Limits, Page, Piece, Shown};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 2026-12-20 00:29:04 UTC.
const T0: u64 = 1_797_726_544_000;
const DAY: u64 = 24 * 60 * 60 * 1000;
const CAR: &str = "c1";
const KID: &str = "0123456789abcdef";
const KID2: &str = "00000000000000aa";
const LOG: &str = "archiveloop.log";
const BOOT: &str = "11111111111111111111111111111111";
const BOOT2: &str = "22222222222222222222222222222222";

fn roomy() -> Limits {
    Limits { free_space: |_| u64::MAX, ..Limits::default() }
}

/// Every upload in a part of its own.
fn small_parts() -> Limits {
    Limits { part_bytes: 1, ..roomy() }
}

fn open(dir: &Path, limits: Limits) -> Arc<PiLogs> {
    let (data, keys) = (dir.join("data"), dir.join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::open_or_create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    PiLogs::with_limits(&data, Arc::new(v), gate::Gate::memory(), limits)
}

fn folder(dir: &Path) -> PathBuf {
    dir.join("data/pi-logs").join(CAR).join(KID)
}

/// The parts' files, by number.
fn parts(dir: &Path) -> Vec<PathBuf> {
    let files = std::fs::read_dir(folder(dir)).unwrap().map(|f| f.unwrap().path());
    let mut files: Vec<PathBuf> = files.filter(|f| f.extension().is_some_and(|e| e == "part")).collect();
    files.sort_by_key(|f| f.file_name().unwrap().to_str().unwrap()["2026-12-20.".len()..].to_string());
    files
}

fn about() -> About {
    About { at_ms: T0, synced: true, boot: BOOT.into(), tz_min: 0, more: false }
}

fn bytes(name: &str, gen_no: u64, from: u64, b: &[u8]) -> Piece {
    Piece {
        name: name.into(),
        kind: Kind::Log,
        gen_no,
        boot: Some(BOOT.into()),
        from,
        to: from + b.len() as u64,
        lost: false,
        bytes: Some(b.to_vec()),
    }
}

fn log(gen_no: u64, from: u64, text: &str) -> Piece {
    bytes(LOG, gen_no, from, text.as_bytes())
}

fn lost(p: Piece) -> Piece {
    Piece { lost: true, ..p }
}

fn state(name: &str, gen_no: u64, text: &str) -> Piece {
    Piece { kind: Kind::State, ..bytes(name, gen_no, 0, text.as_bytes()) }
}

/// The newest generation of each file, as a Pi that lost its marks is told.
fn gens<const N: usize>(a: &PiLogs, want: [(&str, u64); N]) {
    let want: BTreeMap<String, u64> = want.into_iter().map(|(name, g)| (name.to_string(), g)).collect();
    assert_eq!(a.gens(CAR, KID).unwrap(), want);
}

/// Sends an upload; the codes and how far each part is confirmed.
fn send(a: &PiLogs, n: u64, pieces: Vec<Piece>) -> Vec<(&'static str, u64)> {
    send_at(a, n, pieces, T0 + n)
}

fn send_at(a: &PiLogs, n: u64, pieces: Vec<Piece>, now: u64) -> Vec<(&'static str, u64)> {
    a.store(CAR, KID, n, &about(), pieces, now).unwrap().iter().map(|x| (x.code, x.confirmed)).collect()
}

fn of(name: &str) -> Filter {
    Filter { name: name.into(), ..Filter::default() }
}

fn page(a: &PiLogs, f: &Filter, after: Option<&Cursor>, limit: usize) -> Page {
    a.lines(CAR, f, after, limit).unwrap()
}

fn texts(items: &[Shown]) -> Vec<&str> {
    items.iter().map(|s| s.text.as_str()).collect()
}

/// All lines of a log, newest first.
fn all(a: &PiLogs, name: &str) -> Vec<Shown> {
    let p = page(a, &of(name), None, 10_000);
    assert_eq!(p.next, None);
    p.items
}

fn raw(a: &PiLogs, name: &str) -> String {
    let mut out = Vec::new();
    a.each_raw(CAR, name, &mut |b| {
        out.extend_from_slice(b);
        true
    })
    .unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn each_byte_is_stored_once_and_the_answers_say_how_far() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    assert_eq!(send(&a, 1, vec![log(1, 0, "one\ntwo\n")]), [("ok", 8)]);
    assert_eq!(send(&a, 2, vec![log(1, 0, "one\ntwo\n")]), [("duplicate", 8)]);
    assert_eq!(send(&a, 3, vec![log(1, 4, "two\n")]), [("duplicate", 8)]);
    // half of it new: that half alone is stored
    assert_eq!(send(&a, 4, vec![log(1, 4, "two\nthree\n")]), [("ok", 14)]);
    assert_eq!(send(&a, 5, vec![log(1, 20, "far\n")]), [("gap", 14)]);
    // damaged, as the web side says it or by its length: the next part then has a hole before it
    let bad = Piece { bytes: None, ..log(1, 14, "four\n") };
    assert_eq!(send(&a, 6, vec![bad, log(1, 19, "five\n")]), [("bad_part", 14), ("gap", 14)]);
    let short = Piece { to: 99, ..log(1, 14, "four\n") };
    assert_eq!(send(&a, 7, vec![short]), [("bad_part", 14)]);
    // the same file twice in an upload: both count what the whole upload brought
    assert_eq!(send(&a, 8, vec![log(1, 14, "four\n"), log(1, 19, "five\n")]), [("ok", 24), ("ok", 24)]);
    // what the Pi no longer has
    assert_eq!(send(&a, 9, vec![lost(log(1, 30, "six\n"))]), [("ok", 34)]);
    assert_eq!(raw(&a, LOG), "one\ntwo\nthree\nfour\nfive\nsix\n");
    let lines = all(&a, LOG);
    assert_eq!(texts(&lines), ["six", "five", "four", "three", "two", "one"]);
    let marks: Vec<_> = lines.iter().map(|l| l.marks.clone()).collect();
    assert_eq!(marks, [vec!["lost"], vec![], vec![], vec![], vec![], vec![]]);
    let o = a.overview(CAR).unwrap();
    assert_eq!((o.files[0].bytes, o.files[0].parts_lost, o.files[0].versions), (28, true, 1));
    // the same after a restart
    let before = (all(&a, LOG), o);
    drop(a);
    let a = open(dir.path(), roomy());
    assert_eq!((all(&a, LOG), a.overview(CAR).unwrap()), before);
    assert_eq!(send(&a, 10, vec![log(1, 0, "one\n"), log(1, 34, "seven\n")]), [("duplicate", 40), ("ok", 40)]);
    // "lost" at or below what is held changes nothing
    assert_eq!(send(&a, 11, vec![lost(log(1, 0, "one\n"))]), [("duplicate", 40)]);
    assert_eq!(send(&a, 12, vec![lost(log(1, 34, "seven\neight\n"))]), [("ok", 46)]);
    assert_eq!(raw(&a, LOG), "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
    let lines = all(&a, LOG);
    assert!(lines[0].marks.is_empty() && lines[1].marks.is_empty(), "{lines:?}");
}

#[test]
fn an_upload_is_taken_once() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    assert_eq!(a.last_n(CAR, KID).unwrap(), 0);
    send(&a, 5, vec![log(1, 0, "one\n")]);
    // (one that stored nothing counts as well)
    send(&a, 7, vec![log(1, 99, "far\n")]);
    for n in [1, 5, 7] {
        let again = a.store(CAR, KID, n, &about(), vec![log(1, 4, "two\n")], T0);
        assert!(matches!(again, Err(Failed::Old(7))), "{n}");
    }
    drop(a);
    let a = open(dir.path(), roomy());
    assert_eq!(a.last_n(CAR, KID).unwrap(), 7);
    // another key counts for itself, and another car has none of it
    assert_eq!(a.last_n(CAR, KID2).unwrap(), 0);
    assert!(a.store(CAR, KID2, 1, &about(), vec![log(1, 0, "new\n")], T0 + 100).is_ok());
    assert_eq!(a.last_n("c2", KID).unwrap(), 0);
    assert!(a.gens("c2", KID).unwrap().is_empty());
    assert!(a.names("c2").unwrap().is_empty());
    assert_eq!(a.overview("c2").unwrap(), ingest::pi_logs::Overview::default());
    assert!(a.lines("c2", &of(LOG), None, 10).unwrap().items.is_empty());
    // the new key's file goes on after the old one's, though its name sorts first and its generations begin anew
    assert_eq!(texts(&all(&a, LOG)), ["new", "one"]);
    assert_eq!(all(&a, LOG)[0].marks, ["new_file"]);
    // nothing that is no car, key or name reaches the disk
    for (car, kid, name) in [("../x", KID, LOG), (CAR, "..", LOG), (CAR, KID, "../a"), (CAR, KID, "a/b")] {
        let r = a.store(car, kid, 99, &about(), vec![bytes(name, 1, 0, b"x\n")], T0);
        assert!(matches!(r, Err(Failed::Io(_))), "{car} {kid} {name}");
    }
}

#[test]
fn generations() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    send(&a, 1, vec![log(3, 0, "three\n")]);
    // a higher one while the one before still comes, and that one after it; one before both, never heard of
    assert_eq!(send(&a, 2, vec![log(4, 0, "four\n")]), [("ok", 5)]);
    assert_eq!(send(&a, 3, vec![log(3, 6, "more\n")]), [("ok", 11)]);
    let r = a.store(CAR, KID, 4, &about(), vec![log(2, 0, "two\n"), log(3, 0, "three\n")], T0).unwrap();
    let old = Answer { name: LOG.into(), gen_no: 2, confirmed: 0, code: "old_gen", newest_gen: Some(4) };
    assert_eq!(r[0], old);
    assert_eq!((r[1].code, r[1].newest_gen), ("duplicate", None));
    assert_eq!(
        serde_json::to_value(&r).unwrap(),
        serde_json::json!([
            { "name": LOG, "gen": 2, "confirmed": 0, "code": "old_gen", "newest_gen": 4 },
            { "name": LOG, "gen": 3, "confirmed": 11, "code": "duplicate" },
        ])
    );
    assert_eq!(send(&a, 5, vec![bytes("kernel.log", 9, 0, b"nine\n")]), [("ok", 5)]);
    assert_eq!(send(&a, 6, vec![bytes("kernel.log", 7, 0, b"seven\n")]), [("old_gen", 0)], "none between 7 and 9");
    // by generation, not by when they came
    assert_eq!(texts(&all(&a, LOG)), ["four", "more", "three"]);
    assert_eq!(all(&a, LOG)[0].marks, ["new_file"]);
    assert_eq!(a.overview(CAR).unwrap().files.iter().find(|f| f.name == LOG).unwrap().versions, 2);
    assert_eq!(a.names(CAR).unwrap(), [LOG, "kernel.log"]);
    // the rest of a generation and the start of the next are gone: the new one says so
    assert_eq!(send(&a, 7, vec![lost(log(5, 0, "five\n"))]), [("ok", 5)]);
    assert_eq!(all(&a, LOG)[0].marks, ["new_file", "lost"]);
    // whole generations that never came are missing too, though the Pi does not say so
    assert_eq!(send(&a, 8, vec![bytes("kernel.log", 12, 0, b"twelve\n")]), [("ok", 7)]);
    assert_eq!(all(&a, "kernel.log")[0].marks, ["new_file", "lost"]);
    assert_eq!(send(&a, 9, vec![bytes("kernel.log", 9, 5, b"on\n")]), [("ok", 8)], "a lower one that is known");
    assert_eq!(texts(&all(&a, "kernel.log")), ["twelve", "on", "nine"]);
    gens(&a, [(LOG, 5), ("kernel.log", 12)]);
    // a generation from long ago is old, its own mark long forgotten
    for g in 6..60 {
        send(&a, g + 10, vec![log(g, 0, "x\n")]);
    }
    assert_eq!(send(&a, 99, vec![log(5, 5, "late\n")]), [("old_gen", 0)]);
}

#[test]
fn a_pi_key_has_256_names_and_no_more() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    let names =
        |from: usize, to: usize| (from..to).map(|i| bytes(&format!("f{i}.log"), 1, 0, b"a\n")).collect::<Vec<_>>();
    for i in 0..8 {
        assert!(send(&a, i + 1, names(i as usize * 32, (i as usize + 1) * 32)).iter().all(|r| r.0 == "ok"));
    }
    assert_eq!(send(&a, 9, vec![bytes("one-more.log", 1, 0, b"a\n")])[0].0, "bad_part");
    assert_eq!(send(&a, 10, vec![bytes("f0.log", 1, 2, b"b\n")])[0].0, "ok", "the names it has go on");
}

#[test]
fn a_file_never_changes_its_kind() {
    const NAME: &str = "diagnostics.txt";
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    assert_eq!(send(&a, 1, vec![log(1, 0, "one\n"), state(NAME, 1, "report")]), [("ok", 4), ("ok", 6)]);
    // (the others of the upload are stored)
    let r = send(&a, 2, vec![state(LOG, 2, "x"), bytes(NAME, 2, 0, b"x\n"), log(1, 4, "two\n")]);
    assert_eq!(r, [("bad_part", 0), ("bad_part", 0), ("ok", 8)]);
    let wrong = |a: &PiLogs, n| {
        let r = send(a, n, vec![state(LOG, 2, "x"), bytes(NAME, 2, 0, b"x\n")]);
        assert_eq!(r, [("bad_part", 0), ("bad_part", 0)]);
        gens(a, [(LOG, 1), (NAME, 1)]);
    };
    drop(a);
    // known after a restart, from the records alone, and when all was deleted
    let a = open(dir.path(), roomy());
    wrong(&a, 3);
    drop(a);
    std::fs::remove_file(folder(dir.path()).join("state.sealed")).unwrap();
    let a = open(dir.path(), roomy());
    wrong(&a, 4);
    a.remove(CAR).unwrap();
    drop(a);
    wrong(&open(dir.path(), roomy()), 5);
}

#[test]
fn a_state_file_is_kept_in_versions() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    const NAME: &str = "wifi-health-latest.txt";
    // (the third is bigger than a sealed record)
    let big = "Strength: -61 dBm\n".repeat(12_000);
    assert_eq!(send(&a, 1, vec![state(NAME, 1, "one")]), [("ok", 3)]);
    assert_eq!(send(&a, 2, vec![state(NAME, 1, "one"), state(NAME, 2, "two!")]), [("duplicate", 3), ("ok", 4)]);
    assert_eq!(send(&a, 3, vec![state(NAME, 5, &big)]), [("ok", big.len() as u64)]);
    let half = Piece { from: 2, to: 4, ..state(NAME, 6, "no") };
    assert_eq!(send(&a, 4, vec![half]), [("bad_part", 0)]);
    let check = |a: &PiLogs| {
        let v = a.state(CAR, NAME, None).unwrap().unwrap();
        assert_eq!((v.text == big, v.received_ms, v.at_ms, v.boot.as_deref()), (true, T0 + 3, T0, Some(BOOT)));
        assert_eq!(v.versions.iter().map(|v| v.bytes).collect::<Vec<_>>(), [big.len() as u64, 4, 3]);
        assert_eq!(v.version, v.versions[0].version);
        let older = a.state(CAR, NAME, Some(&v.versions[1].version)).unwrap().unwrap();
        assert_eq!((older.text.as_str(), older.version == v.versions[1].version), ("two!", true));
        assert_eq!(a.state(CAR, NAME, Some("nope")).unwrap(), None);
        assert_eq!(a.state(CAR, "other.txt", None).unwrap(), None);
        assert_eq!(raw(a, NAME), big);
        let o = a.overview(CAR).unwrap();
        assert_eq!((o.files[0].kind, o.files[0].versions, o.files[0].parts_lost), (Kind::State, 3, false));
        // it has no lines, and a log no versions
        assert!(all(a, NAME).is_empty());
    };
    check(&a);
    drop(a);
    check(&open(dir.path(), roomy()));
}

#[test]
fn after_a_crash_the_records_say_how_far() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    let big = "x".repeat(150_000);
    send(&a, 1, vec![log(1, 0, "one\n")]);
    let marks = folder(dir.path()).join("state.sealed");
    let older = std::fs::read(&marks).unwrap();
    send(&a, 2, vec![log(1, 4, "two\n"), log(2, 0, "three\n"), state("diagnostics.txt", 4, &big)]);
    drop(a);
    // the marks were not written: the upload is known by its records
    std::fs::write(&marks, &older).unwrap();
    let a = open(dir.path(), roomy());
    assert_eq!(a.last_n(CAR, KID).unwrap(), 2);
    let o = a.overview(CAR).unwrap();
    assert_eq!((o.last_received_ms, o.last_pi_ms, o.synced, o.more), (Some(T0 + 2), Some(T0), Some(true), Some(false)));
    let again = vec![log(1, 0, "one\ntwo\n"), log(2, 0, "three\n"), state("diagnostics.txt", 4, &big)];
    let held = [("duplicate", 8), ("duplicate", 6), ("duplicate", 150_000)];
    assert_eq!(send(&a, 3, again.clone()), held);
    drop(a);
    // gone altogether, or damaged: the same
    std::fs::remove_file(&marks).unwrap();
    let a = open(dir.path(), roomy());
    assert_eq!(a.last_n(CAR, KID).unwrap(), 2, "the third stored nothing");
    assert_eq!(send(&a, 4, again.clone()), held);
    drop(a);
    std::fs::write(&marks, b"nothing of ours").unwrap();
    let a = open(dir.path(), roomy());
    // (no upload the records know of is taken again)
    for n in [1, 2] {
        assert!(matches!(a.store(CAR, KID, n, &about(), again.clone(), T0), Err(Failed::Old(2))), "{n}");
    }
    gens(&a, [(LOG, 2), ("diagnostics.txt", 4)]);
    assert_eq!(send(&a, 5, again.clone()), held);
    drop(a);
    // the records cut short as well: what is whole counts, and half a state file is no version
    std::fs::write(&marks, &older).unwrap();
    for f in parts(dir.path()) {
        let len = std::fs::metadata(&f).unwrap().len();
        std::fs::OpenOptions::new().write(true).open(&f).unwrap().set_len(len - 5).unwrap();
    }
    let a = open(dir.path(), roomy());
    assert_eq!(a.last_n(CAR, KID).unwrap(), 2);
    assert_eq!(a.state(CAR, "diagnostics.txt", None).unwrap(), None);
    assert_eq!(texts(&all(&a, LOG)), ["two", "one"]);
    assert_eq!(send(&a, 6, again), [("duplicate", 8), ("ok", 6), ("ok", 150_000)]);
    assert_eq!(texts(&all(&a, LOG)), ["three", "two", "one"]);
    assert_eq!(a.state(CAR, "diagnostics.txt", None).unwrap().unwrap().text, big);
    drop(a);
    let a = open(dir.path(), roomy());
    assert_eq!(a.state(CAR, "diagnostics.txt", None).unwrap().unwrap().versions.len(), 1);
}

#[test]
fn the_oldest_go_by_size_and_by_age_and_are_not_asked_for_again() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), Limits { max_bytes: 6000, ..small_parts() });
    let line = |i: u64| format!("{i:03} {}\n", "x".repeat(95));
    let mut at = 0;
    for i in 1..=40 {
        // (two files: the oldest of both go)
        let name = if i % 2 == 0 { LOG } else { "kernel.log" };
        let text = line(i);
        assert_eq!(send(&a, i, vec![bytes(name, 1, at, text.as_bytes())]), [("ok", at + 100)]);
        at += if i % 2 == 0 { 100 } else { 0 };
    }
    let kept = |a: &PiLogs| {
        let mut n: Vec<u64> =
            [LOG, "kernel.log"].iter().flat_map(|name| all(a, name)).map(|l| l.text[..3].parse().unwrap()).collect();
        n.sort_unstable();
        n
    };
    let got = kept(&a);
    assert!(got.len() > 5 && got.len() < 40, "{got:?}");
    assert_eq!(got, (41 - got.len() as u64..=40).collect::<Vec<_>>(), "the newest, with no hole");
    let o = a.overview(CAR).unwrap();
    assert!(o.bytes <= 6000 && !o.files[0].parts_lost, "{o:?}");
    // what is gone is confirmed still, after a restart too
    drop(a);
    let a = open(dir.path(), small_parts());
    assert_eq!(kept(&a), got);
    assert_eq!(send(&a, 41, vec![log(1, 0, &line(2))]), [("duplicate", 2000)]);
    // by age: whole days
    let later = T0 + 5 * DAY;
    assert_eq!(send_at(&a, 42, vec![log(1, 2000, "late\n")], later), [("ok", 2005)]);
    a.clean(T0 + KEEP_DAYS * DAY).unwrap();
    assert_eq!(all(&a, LOG).len() + all(&a, "kernel.log").len(), got.len() + 1);
    a.clean(T0 + (KEEP_DAYS + 1) * DAY).unwrap();
    assert_eq!(texts(&all(&a, LOG)), ["late"]);
    assert_eq!(a.names(CAR).unwrap(), [LOG]);
    drop(a);
    // (a cleaning that reads nothing first)
    let a = open(dir.path(), roomy());
    a.clean(later + (KEEP_DAYS + 1) * DAY).unwrap();
    assert!(a.names(CAR).unwrap().is_empty());
    assert_eq!(send(&a, 43, vec![log(1, 2000, "late\n"), log(1, 2005, "new\n")]), [("duplicate", 2009), ("ok", 2009)]);
}

#[test]
fn old_versions_of_state_files_go_before_any_log() {
    const NAME: &str = "storage_health.json";
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), small_parts());
    // about the same size each: three lines, then 210 versions, then a line
    let text = |i: u64| format!("{i:03} {}\n", "x".repeat(995));
    for n in 1..=214 {
        let p = match n {
            1..=3 => log(1, (n - 1) * 1000, &text(n)),
            214 => log(1, 3000, &text(n)),
            _ => state(NAME, n, &text(n)),
        };
        assert_eq!(send(&a, n, vec![p])[0].0, "ok", "{n}");
    }
    let total = a.overview(CAR).unwrap().bytes;
    drop(a);
    let left = |max_bytes: u64| {
        let a = open(dir.path(), Limits { max_bytes, ..small_parts() });
        a.clean(T0).unwrap();
        let o = a.overview(CAR).unwrap();
        assert!(o.bytes <= max_bytes, "{o:?}");
        let newest = a.state(CAR, NAME, None).unwrap().unwrap();
        assert_eq!(newest.text, text(213));
        let logs: Vec<u64> = all(&a, LOG).iter().map(|l| l.text[..3].parse().unwrap()).collect();
        (o.files.iter().find(|f| f.name == NAME).unwrap().versions, logs)
    };
    assert_eq!(left(total), (210, vec![214, 3, 2, 1]));
    assert_eq!(left(total - 1), (209, vec![214, 3, 2, 1]), "the oldest version, though the lines are older");
    // room for a little more than 202: the newest 200 versions stay, and the oldest lines go
    assert_eq!(left(total * 946 / 1000), (200, vec![214, 3]));
    // the versions alone are too many: the logs go, then the oldest versions. What came last stays
    let (versions, logs) = left(total / 2);
    assert!((100..110).contains(&versions), "{versions}");
    assert_eq!(logs, [214]);
    // what is gone is not asked for again
    let a = open(dir.path(), small_parts());
    assert_eq!(send(&a, 215, vec![log(1, 0, &text(1))]), [("duplicate", 4000)]);
}

#[test]
fn reading_holds_up_no_upload() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), small_parts());
    send(&a, 1, vec![log(1, 0, "one\n")]);
    send(&a, 2, vec![log(1, 4, "two\n")]);
    // (an upload of the same car while its log is being read: it would wait for ever if the reader held the lock)
    let (mut n, mut got) = (2, Vec::new());
    a.each_raw(CAR, LOG, &mut |b| {
        n += 1;
        assert_eq!(send(&a, n, vec![bytes("kernel.log", 1, (n - 3) * 2, b"k\n")])[0].0, "ok");
        got.extend_from_slice(b);
        true
    })
    .unwrap();
    assert_eq!((got.as_slice(), n), (b"one\ntwo\n".as_slice(), 4));
}

#[test]
fn a_server_clock_ahead_for_a_while_keeps_nothing_too_long() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    send_at(&a, 1, vec![log(1, 0, "one\n")], T0 + 300 * DAY);
    send_at(&a, 2, vec![log(1, 4, "two\n")], T0);
    send_at(&a, 3, vec![log(1, 8, "three\n")], T0 + 5 * DAY);
    assert_eq!(texts(&all(&a, LOG)), ["three", "two", "one"]);
    a.clean(T0 + (KEEP_DAYS + 1) * DAY).unwrap();
    assert_eq!(texts(&all(&a, LOG)), ["three"], "the part of the day ahead went with the one after it");
}

#[test]
fn a_server_clock_behind_for_a_while_deletes_nothing_early() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    // (years behind, also with the very first; then half a year behind)
    let long_ago = T0 - 2000 * DAY;
    let days = [long_ago, T0 + 200 * DAY, T0 + 201 * DAY, T0 + 202 * DAY, long_ago + DAY, T0 + 20 * DAY];
    let mut want = Vec::new();
    for (n, at) in (0..).zip(days) {
        assert_eq!(send_at(&a, n + 1, vec![log(1, n * 2, &format!("{n}\n"))], at), [("ok", n * 2 + 2)]);
        want.insert(0, n);
        // (nothing goes while the clock is wrong either)
        a.clean(at).unwrap();
        let held: Vec<u64> = all(&a, LOG).iter().map(|l| l.text.parse().unwrap()).collect();
        assert_eq!(held, want);
    }
    a.clean(T0 + 203 * DAY).unwrap();
    assert_eq!(texts(&all(&a, LOG)), ["5", "4", "3", "2", "1", "0"]);
    assert_eq!(send_at(&a, 7, vec![log(1, 12, "6\n")], T0 + 203 * DAY), [("ok", 14)]);
    assert_eq!(all(&a, LOG).len(), 7);
    // and they go in their turn, those of a wrong day with their neighbours
    a.clean(T0 + (202 + KEEP_DAYS) * DAY).unwrap();
    assert_eq!(texts(&all(&a, LOG)), ["6", "5", "4", "3"]);
    a.clean(T0 + (203 + KEEP_DAYS) * DAY).unwrap();
    assert_eq!(texts(&all(&a, LOG)), ["6"]);
}

#[test]
fn deleted_they_are_gone_and_not_asked_for_again() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    send(&a, 1, vec![log(1, 0, "one\n"), state("diagnostics.txt", 1, "report")]);
    a.store("c2", KID2, 1, &about(), vec![log(1, 0, "other\n")], T0).unwrap();
    let bytes = a.overview(CAR).unwrap().bytes;
    assert!(bytes > 0);
    assert_eq!(a.remove(CAR).unwrap(), bytes);
    assert_eq!(a.remove(CAR).unwrap(), 0);
    assert!(parts(dir.path()).is_empty());
    for again in [false, true] {
        let a = if again { open(dir.path(), roomy()) } else { a.clone() };
        assert_eq!(a.overview(CAR).unwrap(), ingest::pi_logs::Overview::default());
        assert!(a.names(CAR).unwrap().is_empty() && all(&a, LOG).is_empty() && raw(&a, LOG).is_empty());
        assert_eq!(a.state(CAR, "diagnostics.txt", None).unwrap(), None);
        // a recorded upload played again
        assert!(matches!(a.store(CAR, KID, 1, &about(), vec![log(1, 0, "one\n")], T0), Err(Failed::Old(1))));
    }
    assert_eq!(all(&a, LOG).len(), 0);
    assert_eq!(a.names("c2").unwrap(), [LOG], "another car keeps its own");
    drop(a);
    let a = open(dir.path(), roomy());
    let r = send(&a, 2, vec![log(1, 0, "one\n"), log(1, 4, "two\n"), state("diagnostics.txt", 1, "report")]);
    assert_eq!(r, [("duplicate", 8), ("ok", 8), ("duplicate", 6)]);
    assert_eq!(texts(&all(&a, LOG)), ["two"]);
    assert!(all(&a, LOG)[0].marks.is_empty() && !a.overview(CAR).unwrap().files[0].parts_lost);
    // a generation that never came is missing, also when what was before it is deleted
    a.remove(CAR).unwrap();
    gens(&a, [(LOG, 1), ("diagnostics.txt", 1)]);
    assert_eq!(send(&a, 3, vec![log(3, 0, "three\n")]), [("ok", 6)]);
    assert_eq!(all(&a, LOG)[0].marks, ["lost"]);
}

#[test]
fn lines_are_joined_over_parts_and_paged_whatever_arrives() {
    let gen1 = "2026-12-19T10:00:00Z one\r\n  more of one\nno time, \u{e4} and \u{1f697}\n\n2026-12-19T10:00:05Z cut\n";
    let gen2 = "2026-12-19T11:00:00Z two\nlast, not ended";
    for limits in [roomy(), small_parts()] {
        // cut anywhere, in characters too
        for size in [1, 7, 24, 1000] {
            let dir = tempfile::tempdir().unwrap();
            let a = open(dir.path(), limits);
            let mut n = 0;
            for (g, text) in [(1, gen1), (2, gen2)] {
                for (i, piece) in text.as_bytes().chunks(size).enumerate() {
                    n += 1;
                    assert_eq!(send(&a, n, vec![bytes(LOG, g, (i * size) as u64, piece)])[0].0, "ok");
                }
            }
            let want = [
                ("last, not ended", AtFrom::Before),
                ("2026-12-19T11:00:00Z two", AtFrom::Line),
                ("2026-12-19T10:00:05Z cut", AtFrom::Line),
                ("", AtFrom::Before),
                ("no time, \u{e4} and \u{1f697}", AtFrom::Before),
                ("  more of one", AtFrom::Before),
                ("2026-12-19T10:00:00Z one", AtFrom::Line),
            ];
            let lines = all(&a, LOG);
            assert_eq!(texts(&lines), want.map(|w| w.0), "by {size}");
            // (10:00 that day is 14 hours, 29 minutes and 4 seconds before T0)
            let ten = T0 - 52_144_000;
            let times: Vec<u64> = lines.iter().map(|l| (l.at_ms - ten) / 1000).collect();
            // (a time cut in two by the end of a part is not known to the part after it)
            if size >= 24 || limits.part_bytes > 1 {
                assert_eq!(lines.iter().map(|l| l.at_from).collect::<Vec<_>>(), want.map(|w| w.1), "by {size}");
                assert_eq!(times, [3600, 3600, 5, 0, 0, 0, 0], "by {size}");
            }
            let marked: Vec<usize> = (0..7).filter(|i| !lines[*i].marks.is_empty()).collect();
            assert_eq!((marked, lines[1].marks.as_slice()), (vec![1], ["new_file"].as_slice()), "by {size}");
            assert_eq!(raw(&a, LOG), format!("{gen1}{gen2}"));
            // page by page the same, with new lines coming on top between the pages
            let (mut got, mut after) = (Vec::new(), None);
            for i in 0..20 {
                let p = page(&a, &of(LOG), after.as_ref(), 2);
                got.extend(p.items);
                let Some(next) = p.next else { break };
                after = Some(Cursor::parse(&next.word()).unwrap());
                assert_eq!(
                    send(&a, n + 1 + i, vec![bytes("kernel.log", 1, i * 2, b"k\n"), log(3 + i, 0, "n\n")])[1].0,
                    "ok"
                );
            }
            assert_eq!(got, lines, "by {size}");
            assert!(all(&a, LOG).len() > 7);
        }
    }
}

#[test]
fn a_filter_hides_lines_and_not_what_lies_between() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    let booted = |p: Piece, boot: Option<&str>| Piece { boot: boot.map(str::to_string), ..p };
    let l1 = "Dec 19 10:00:00 pi Error one\n";
    let l2 = "Dec 19 10:00:10 pi fine\n";
    let l3 = "Dec 19 10:00:20 pi fine too\n";
    let l4 = "Dec 19 10:00:30 pi ERROR two\n";
    send(&a, 1, vec![booted(log(1, 0, l1), Some(BOOT))]);
    // (the boot can't be told of the line between)
    send(&a, 2, vec![booted(log(1, l1.len() as u64, l2), None)]);
    let unset = About { synced: false, ..about() };
    let third = lost(booted(log(1, 500, l3), Some(BOOT2)));
    a.store(CAR, KID, 3, &unset, vec![third], T0).unwrap();
    send(&a, 4, vec![booted(log(2, 0, l4), Some(BOOT2))]);
    let lines = all(&a, LOG);
    let marks: Vec<_> = lines.iter().map(|l| l.marks.clone()).collect();
    assert_eq!(marks, [vec!["new_file"], vec!["lost", "clock"], vec!["boot"], vec![]]);
    let errors = Filter { text: Some("eRRoR".into()), ..of(LOG) };
    let p = page(&a, &errors, None, 50);
    assert_eq!(texts(&p.items), [l4.trim_end(), l1.trim_end()]);
    let mut first = p.items[0].marks.clone();
    first.sort_unstable();
    assert_eq!((first, p.items[1].marks.is_empty()), (vec!["boot", "clock", "lost", "new_file"], true));
    // (a page that ends at its limit knows them too)
    let p = page(&a, &errors, None, 1);
    assert_eq!((p.items[0].marks.len(), p.next.is_some()), (4, true));
    assert_eq!(texts(&page(&a, &errors, p.next.as_ref(), 1).items), [l1.trim_end()]);
    let at = |i: usize| Some(lines[i].at_ms);
    let some = |from_ms, to_ms| page(&a, &Filter { from_ms, to_ms, ..of(LOG) }, None, 50).items.len();
    assert_eq!((some(at(2), None), some(None, at(2)), some(at(2), at(1)), some(at(0), at(0))), (3, 1, 1, 0));
    assert_eq!(page(&a, &Filter { text: Some(String::new()), ..of(LOG) }, None, 50).items.len(), 4);
    assert!(page(&a, &of("nope.log"), None, 50).items.is_empty());
    let gone = Cursor { kid: KID2.into(), gen_no: 1, at: 0 };
    assert_eq!(page(&a, &of(LOG), Some(&gone), 50), Page::default());
}

#[test]
fn a_log_with_no_times_has_those_it_was_received_at() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    send(&a, 1, vec![log(1, 0, "[    0.1] one\n")]);
    send(&a, 9, vec![log(1, 14, "[    0.2] two\n")]);
    let lines = all(&a, LOG);
    let at: Vec<_> = lines.iter().map(|l| (l.at_ms, l.at_from, l.received_ms)).collect();
    assert_eq!(at, [(T0 + 9, AtFrom::Received, T0 + 9), (T0 + 1, AtFrom::Received, T0 + 1)]);
    let f = &a.overview(CAR).unwrap().files[0];
    assert_eq!((f.first_ms, f.last_ms, f.last_received_ms), (Some(T0 + 1), Some(T0 + 9), T0 + 9));
    // a line much longer than is shown is cut, and whole in the file
    let long = "y".repeat(200_000);
    send(&a, 10, vec![log(1, 28, &format!("{long}\nend\n"))]);
    let lines = all(&a, LOG);
    assert_eq!((lines[0].text.as_str(), lines[1].text.len()), ("end", 8000));
    assert!(raw(&a, LOG).contains(&long));
}

#[test]
fn a_damaged_record_is_left_out_and_shown_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    for (i, l) in ["one\n", "two\n", "six\n"].iter().enumerate() {
        send(&a, i as u64 + 1, vec![log(1, i as u64 * 4, l)]);
    }
    drop(a);
    // the second record: after the header (22 bytes) and the first, past its length and nonce
    let file = parts(dir.path()).remove(0);
    let mut b = std::fs::read(&file).unwrap();
    let first = u32::from_be_bytes(b[22..26].try_into().unwrap()) as usize;
    b[26 + first + 4 + 24] ^= 1;
    std::fs::write(&file, &b).unwrap();
    let a = open(dir.path(), roomy());
    let lines = all(&a, LOG);
    assert_eq!(texts(&lines), ["six", "one"]);
    assert_eq!((lines[0].marks.as_slice(), lines[1].marks.is_empty()), (["lost"].as_slice(), true));
    assert!(a.overview(CAR).unwrap().files[0].parts_lost);
    assert_eq!(raw(&a, LOG), "one\nsix\n");
    assert_eq!(send(&a, 4, vec![log(1, 8, "six\nten\n")]), [("ok", 16)], "it goes on as before");
    assert_eq!(texts(&all(&a, LOG)), ["ten", "six", "one"]);
    drop(a);
    // no sealed file at all: the others are still shown, and what comes goes into a new part
    std::fs::write(&file, vec![7u8; 400]).unwrap();
    let a = open(dir.path(), roomy());
    assert!(a.names(CAR).unwrap().is_empty());
    assert_eq!(send(&a, 5, vec![log(1, 16, "new\n")]), [("ok", 20)]);
    assert_eq!(texts(&all(&a, LOG)), ["new"]);
}

#[test]
fn a_full_disk_stores_nothing_and_the_upload_can_come_again() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static FREE: AtomicU64 = AtomicU64::new(ingest::pi_logs::MIN_FREE - 1);
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), Limits { free_space: |_| FREE.load(Ordering::Relaxed), ..Limits::default() });
    let r = a.store(CAR, KID, 1, &about(), vec![log(1, 0, "one\n")], T0);
    assert!(matches!(r, Err(Failed::Full)));
    assert!(!dir.path().join("data/pi-logs").exists(), "nothing made");
    FREE.store(u64::MAX, Ordering::Relaxed);
    assert_eq!(send(&a, 1, vec![log(1, 0, "one\n")]), [("ok", 4)]);
}

#[test]
fn nothing_is_in_the_clear() {
    let dir = tempfile::tempdir().unwrap();
    let a = open(dir.path(), roomy());
    send(&a, 1, vec![log(1, 0, "Network: ExampleNet\n")]);
    for f in std::fs::read_dir(folder(dir.path())).unwrap() {
        let f = f.unwrap();
        let b = std::fs::read(f.path()).unwrap();
        for word in [&b"ExampleNet"[..], LOG.as_bytes()] {
            assert!(!b.windows(word.len()).any(|w| w == word));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
