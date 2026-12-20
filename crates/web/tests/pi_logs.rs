#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The logs of the Sentry USB (docs/sentry-usb-logs.md) through the real server: sent by a made-up Pi that was paired
//! (`carlink_kit`), each answer of the contract, what a stranger gets, and what the admins who see the car read,
//! download, ask for and delete. Made-up cars, keys and lines only.

mod carlink_kit;

use carlink::envelope;
use carlink::pilogs::{self, MAX_BODY, MAX_ENVELOPE, MAX_PART};
use carlink_kit::{Kit, is, ok, wait};
use ingest::pi_logs::{About, Failed, Limits, PiLogs, Piece};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use web::control::pairing;
use web::events::Event;
use web::testkit::{ADMIN_PASSWORD, Client, Res, read_until};

const URL: &str = "/api/v1/sentry-usb/logs";
const TYPE: (&str, &str) = ("content-type", "application/x-sentry-usb-logs");
const BOOT: &str = "0123456789abcdef0123456789abcdef";

fn gzip(b: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(b).unwrap();
    e.finish().unwrap()
}

type Part = (Value, Vec<u8>);

/// A part of a file: what the list says of it, and its gzip stream.
fn part(name: &str, kind: &str, gen_no: u64, from: usize, bytes: &[u8]) -> Part {
    let packed = gzip(bytes);
    let says = json!({
        "name": name, "kind": kind, "gen": gen_no, "boot": BOOT, "from": from, "to": from + bytes.len(),
        "sha256": hex::encode(Sha256::digest(bytes)), "packed": packed.len(),
    });
    (says, packed)
}

fn log(name: &str, from: usize, text: &str) -> Part {
    part(name, "log", 1, from, text.as_bytes())
}

/// An upload of the car's Pi.
struct Up {
    list: Value,
    seed: [u8; 32],
    packed: Vec<u8>,
}

impl Up {
    fn new(k: &Kit, n: u64, parts: &[Part]) -> Up {
        let w = k.world();
        let files: Vec<&Value> = parts.iter().map(|(v, _)| v).collect();
        let list = json!({
            "v": 1, "car": k.slug(), "sm_kid": w.sm_kid(), "n": n, "at_ms": w.now(), "synced": true, "boot": BOOT,
            "tz_min": 0, "more": false, "files": files,
        });
        Up { list, seed: w.seed, packed: parts.iter().flat_map(|(_, b)| b.iter().copied()).collect() }
    }

    fn with(mut self, key: &str, v: Value) -> Up {
        self.list[key] = v;
        self
    }

    fn body(&self) -> Vec<u8> {
        let mut b = pilogs::seal(&envelope::signing_key(&self.seed), self.list.to_string().as_bytes());
        b.push(b'\n');
        b.extend_from_slice(&self.packed);
        b
    }
}

async fn post(k: &Kit, body: &[u8]) -> Res {
    k.s.client().request("POST", URL, Some(body), &[TYPE]).await
}

async fn send(k: &Kit, n: u64, parts: &[Part]) -> Res {
    post(k, &Up::new(k, n, parts).body()).await
}

/// Sends an upload that must be taken: for each part its code and how far its file is confirmed.
async fn sent(k: &Kit, n: u64, parts: &[Part]) -> Vec<(String, u64)> {
    let v = ok(send(k, n, parts).await);
    assert_eq!((&v["ok"], &v["n"], &v["max_body"]), (&json!(true), &json!(n), &json!(MAX_BODY)), "{v}");
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), parts.len(), "{v}");
    for (got, (said, _)) in files.iter().zip(parts) {
        assert_eq!((&got["name"], &got["gen"]), (&said["name"], &said["gen"]), "in their order: {v}");
    }
    files.iter().map(|f| (f["code"].as_str().unwrap().into(), f["confirmed"].as_u64().unwrap())).collect()
}

fn came(code: &str, confirmed: usize) -> (String, u64) {
    (code.to_string(), confirmed as u64)
}

const ONE: &str = "2026-12-19T18:29:04Z the first made-up line\n";
const TWO: &str = "2026-12-19T18:30:04Z the second one\n";
const STATE: &str = "{\"made\":\"up\"}";

/// An archive log of two lines and a state file.
async fn some(k: &Kit, n: u64) {
    let report = part("diagnostics.txt", "state", 1, 0, STATE.as_bytes());
    let parts = [log("archiveloop.log", 0, &format!("{ONE}{TWO}")), report];
    assert_eq!(sent(k, n, &parts).await, [came("ok", ONE.len() + TWO.len()), came("ok", STATE.len())]);
}

/// A connection with an upload on it that is not written to its end.
async fn open(k: &Kit, head: &str, body: &[u8]) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let tcp = tokio::net::TcpStream::connect(k.s.addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut tls = tokio_rustls::TlsConnector::from(k.s.tls.clone()).connect(name, tcp).await.unwrap();
    let head = format!(
        "POST {URL} HTTP/1.1\r\nHost: localhost\r\nX-Sentry-Mate: 1\r\nContent-Type: {}\r\n{head}\r\n\r\n",
        TYPE.1
    );
    tls.write_all(head.as_bytes()).await.unwrap();
    tls.write_all(body).await.unwrap();
    tls.flush().await.unwrap();
    tls
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_is_kept_confirmed_and_read() {
    let (k, mut admin) = Kit::paired().await;
    let url = k.url("/pi-logs");
    // nothing yet
    let none = json!({
        "paired": true, "online": false, "can_ask": false, "last_received_ms": null, "last_pi_ms": null,
        "synced": null, "more": null, "bytes": 0, "keep_days": 90, "max_bytes": 524_288_000, "files": [],
    });
    assert_eq!(ok(admin.get(&url).await), none);
    is(&admin.get(&format!("{url}/lines?name=archiveloop.log")).await, 404, "no_such_log");

    let mut rx = k.s.app.events.subscribe();
    let mut told = || {
        let mut n = 0;
        while let Ok(e) = rx.try_recv() {
            n += usize::from(matches!(&*e, Event::Live { name: "pi_log", car: Some(_), admins_only: true, .. }));
        }
        n
    };
    some(&k, 1).await;
    assert_eq!(told(), 1);
    let end = ONE.len() + TWO.len();
    let three = "2026-12-19T18:31:04Z and a third\n";
    // all of it again, as after an answer that was lost; some again with more after it; a hole; a part with other bytes
    // than it says, which does not shift the one after it
    assert_eq!(sent(&k, 2, &[log("archiveloop.log", 0, ONE)]).await, [came("duplicate", end)]);
    assert_eq!(told(), 0, "nothing new");
    let mut wrong = log("kernel.log", 0, "made-up\n");
    wrong.0["sha256"] = json!("0".repeat(64));
    let parts = [
        log("archiveloop.log", end + three.len() + 1, "after a hole\n"),
        wrong,
        log("archiveloop.log", ONE.len(), &format!("{TWO}{three}")),
    ];
    let all = end + three.len();
    assert_eq!(sent(&k, 3, &parts).await, [came("gap", all), came("bad_part", 0), came("ok", all)]);
    // a generation from before ones that are here
    let boots = [part("journal.log", "log", 3, 0, b"new\n"), part("journal.log", "log", 5, 0, b"newer\n")];
    assert_eq!(sent(&k, 4, &boots).await, [came("ok", 4), came("ok", 6)]);
    let older = [
        part("journal.log", "log", 2, 0, b"old\n"),
        part("journal.log", "log", 4, 0, b"between\n"),
        part("journal.log", "log", 3, 4, b"its end\n"),
        // (a name is a log or a state file, for good)
        part("archiveloop.log", "state", 2, 0, b"{}"),
    ];
    let v = ok(send(&k, 5, &older).await);
    for i in [0, 1] {
        assert_eq!((&v["files"][i]["code"], &v["files"][i]["newest_gen"]), (&json!("old_gen"), &json!(5)), "{v}");
    }
    assert_eq!((&v["files"][2]["code"], &v["files"][2]["confirmed"]), (&json!("ok"), &json!(12)), "{v}");
    assert_eq!(v["files"][3]["code"], "bad_part", "{v}");

    // what there is
    let v = ok(admin.get(&url).await);
    let names: Vec<&str> = v["files"].as_array().unwrap().iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), 3, "{v}");
    assert!(["archiveloop.log", "diagnostics.txt", "journal.log"].iter().all(|n| names.contains(n)), "{v}");
    assert_eq!((&v["synced"], &v["more"], &v["last_received_ms"]), (&json!(true), &json!(false), &json!(k.now())));
    // its lines, newest first, a page at a time, and those with a word in them
    let lines = format!("{url}/lines?name=archiveloop.log");
    let v = ok(admin.get(&format!("{lines}&limit=2")).await);
    let texts = |v: &Value| -> Vec<String> {
        v["items"].as_array().unwrap().iter().map(|i| i["text"].as_str().unwrap().trim_end().to_string()).collect()
    };
    assert_eq!(texts(&v), [three.trim_end(), TWO.trim_end()]);
    assert_eq!((&v["items"][0]["at_from"], &v["items"][0]["boot"]), (&json!("line"), &json!(BOOT)), "{v}");
    let next = v["next"].as_str().unwrap();
    let older = ok(admin.get(&format!("{lines}&limit=2&after={next}")).await);
    assert_eq!((texts(&older), &older["next"]), (vec![ONE.trim_end().to_string()], &Value::Null));
    is(&admin.get(&format!("{lines}&q=other&after={next}")).await, 400, "bad_input");
    assert_eq!(texts(&ok(admin.get(&format!("{lines}&q=SECOND")).await)), [TWO.trim_end()]);
    let at = v["items"][1]["at_ms"].as_u64().unwrap();
    assert_eq!(texts(&ok(admin.get(&format!("{lines}&from_ms={at}&to_ms={}", at + 1)).await)), [TWO.trim_end()]);
    is(&admin.get(&format!("{url}/lines")).await, 400, "bad_input");
    is(&admin.get(&format!("{lines}&from_ms=2&to_ms=1")).await, 400, "bad_input");
    // a state file's versions
    let newer = part("diagnostics.txt", "state", 2, 0, b"a later report");
    assert_eq!(sent(&k, 6, &[newer]).await, [came("ok", 14)]);
    let state = format!("{url}/state?name=diagnostics.txt");
    let v = ok(admin.get(&state).await);
    assert_eq!((&v["text"], v["versions"].as_array().unwrap().len()), (&json!("a later report"), 2), "{v}");
    let first = v["versions"][1]["version"].as_str().unwrap();
    assert_eq!(ok(admin.get(&format!("{state}&version={first}")).await)["text"], STATE);
    is(&admin.get(&format!("{state}&version=none")).await, 404, "no_such_log");
    is(&admin.get(&format!("{url}/state?name=no-such.txt")).await, 404, "no_such_log");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_refusal_is_the_contracts_and_stores_nothing() {
    let (k, mut admin) = Kit::paired().await;
    let body = |n: u64| Up::new(&k, n, &[log("archiveloop.log", 0, ONE)]);
    let good = body(5).body();
    let mut c = k.s.client();
    // the headers
    let r = c.request("POST", URL, Some(&good), &[TYPE, ("x-sentry-mate", "0")]).await;
    is(&r, 403, "csrf");
    is(&c.request("POST", URL, Some(&good), &[("content-type", "application/json")]).await, 415, "bad_type");
    let mut tls = open(&k, "Transfer-Encoding: chunked", b"0\r\n\r\n").await;
    let got = read_until(&mut tls, "bad_input", 20_000).await;
    assert!(got.starts_with("HTTP/1.1 400") && got.contains("bad_input"), "{got}");

    // the sizes: of the whole, and from the list alone of a part and of all parts
    let mut big = body(5);
    big.list["files"][0]["to"] = json!(MAX_PART + 1);
    let mut many = body(5);
    let mut most = many.list["files"][0].clone();
    most["to"] = json!(MAX_PART);
    many.list["files"] = json!(vec![most; pilogs::MAX_UNPACKED / MAX_PART + 1]);
    for too_large in [vec![b'x'; MAX_BODY + 1], big.body(), many.body()] {
        let r = post(&k, &too_large).await;
        is(&r, 413, "too_large");
        assert_eq!(r.json()["max_body"], json!(MAX_BODY), "beside the error: {}", r.text());
    }
    // the list: no line, one too long, no envelope, a wrong field, a name that is a path, a state file that is not
    // whole or comes twice, parts that are not all of the body
    let mut path = body(5);
    path.list["files"][0]["name"] = json!("../up.log");
    let (mut more, mut fewer) = (good.clone(), good.clone());
    more.push(0);
    fewer.pop();
    let state = |from: usize| part("diagnostics.txt", "state", 1, from, STATE.as_bytes());
    let mut lost = state(0);
    lost.0["lost"] = json!(true);
    let bad = [
        b"no line feed".to_vec(),
        vec![b'x'; MAX_ENVELOPE + 1],
        b"{}\n".to_vec(),
        Vec::new(),
        body(5).with("boot", json!("no boot")).body(),
        body(0).body(),
        path.body(),
        Up::new(&k, 5, &[state(1)]).body(),
        Up::new(&k, 5, &[lost]).body(),
        Up::new(&k, 5, &[state(0), state(0)]).body(),
        more.clone(),
        fewer,
    ];
    for (i, b) in bad.iter().enumerate() {
        let r = post(&k, b).await;
        assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_upload")), "{i}: {}", r.text());
    }

    // none of it counted or was kept: the same number is still good
    assert_eq!(ok(admin.get(&k.url("/pi-logs")).await)["files"], json!([]));
    assert_eq!(ok(post(&k, &good).await)["files"][0]["code"], "ok");
    // a replay, a lower number, and one whose length is wrong too (the number answers first): beside the error are the
    // last one and the newest generation of each file
    for b in [good, body(4).body(), more] {
        let r = post(&k, &b).await;
        is(&r, 409, "old_upload");
        let v = r.json();
        assert_eq!((&v["last_n"], &v["gens"]), (&json!(5), &json!({ "archiveloop.log": 1 })), "{v}");
        assert!(v["error"].get("last_n").is_none() && v["error"].get("gens").is_none(), "{v}");
    }
    // a copy of the data is being taken
    let closed = gate::Closed { code: "moving", message: "A copy is being taken.".into(), retry_after_s: 60 };
    k.pi_logs.gate.close(closed);
    let r = post(&k, &body(6).body()).await;
    assert_eq!((r.status, r.header("retry-after")), (503, Some("60")), "{}", r.text());
    is(&admin.delete(&k.url("/pi-logs"), Value::Null).await, 503, "moving");
    k.pi_logs.gate.reopen();
    assert_eq!(ok(post(&k, &body(6).body()).await)["files"][0]["code"], "duplicate");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_is_not_the_paired_pi_gets_one_answer() {
    let (k, mut admin) = Kit::paired().await;
    let up = |n: u64| Up::new(&k, n, &[log("archiveloop.log", 0, ONE)]);
    some(&k, 1).await;
    let mut other = up(2);
    other.seed = [9; 32];
    // the paired key's kid over another key's signature
    let line = pilogs::seal(&envelope::signing_key(&[9; 32]), up(2).list.to_string().as_bytes());
    let (theirs, ours) = (kid_of(&[9; 32]), kid_of(&k.world().seed));
    let mut forged = String::from_utf8(line).unwrap().replace(&theirs, &ours).into_bytes();
    forged.push(b'\n');
    forged.extend_from_slice(&up(2).packed);
    let blue = format!("c{}", k.blue);
    let wrong = [
        ("another key", other.body()),
        ("another key with the Pi's kid", forged),
        ("another car", up(2).with("car", json!(blue)).body()),
        ("a car that is not here", up(2).with("car", json!("c99")).body()),
        ("another Sentry Mate", up(2).with("sm_kid", json!("0011223344556677")).body()),
    ];
    let mut answers = Vec::new();
    for (what, b) in &wrong {
        let r = post(&k, b).await;
        assert_eq!((r.status, r.code().as_deref()), (401, Some("not_paired")), "{what}: {}", r.text());
        answers.push(r.text());
    }
    assert!(answers.iter().all(|a| *a == answers[0]), "never said which: {answers:?}");
    // a session gives nothing more
    let r = admin.request("POST", URL, Some(&wrong[0].1), &[TYPE]).await;
    is(&r, 401, "not_paired");
    // none of them is in the audit log, nor took the Pi's number
    assert!(k.audit(&mut admin, "pi-log").await.is_empty() && k.audit(&mut admin, "change").await.is_empty());
    assert_eq!(sent(&k, 2, &[log("archiveloop.log", 0, ONE)]).await[0].0, "duplicate");

    // unpaired: no longer, and what came stays with the car
    let r = admin.delete(&k.url("/control/pairing"), json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert!(r.status < 300, "{}", r.text());
    let r = post(&k, &up(3).body()).await;
    assert_eq!((r.status, &r.text()), (401, &answers[0]));
    let v = ok(admin.get(&k.url("/pi-logs")).await);
    assert_eq!((&v["paired"], v["files"].as_array().unwrap().len()), (&json!(false), 2), "{v}");
    is(&admin.post(&k.url("/pi-logs/ask"), json!({})).await, 409, "not_paired");
}

fn kid_of(seed: &[u8; 32]) -> String {
    carlink::keys::kid(&envelope::signing_key(seed).verifying_key().to_bytes())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_is_taken_in_every_state_of_the_pairing() {
    let (mut k, mut admin) = Kit::paired().await;
    let url = k.url("/control/pairing");
    // what came first over the link was not signed by the pinned key
    let pinned = pairing::paired(&k.s.app, k.car).unwrap().unwrap();
    assert!(pairing::key_mismatch(&k.s.app, k.car, &pinned).await.unwrap());
    assert_eq!(ok(admin.get(&url).await)["state"], "pi_key_mismatch");
    some(&k, 1).await;
    let end = ONE.len() + TWO.len();
    // being paired again: the old pairing counts until the new key is pinned
    let again = json!({ "vin": carlink_kit::VIN, "confirm_password": ADMIN_PASSWORD });
    let r = admin.post(&url, again).await;
    assert_eq!(r.status, 201, "{}", r.text());
    assert_eq!(sent(&k, 2, &[log("archiveloop.log", end, "a\n")]).await, [came("ok", end + 2)]);
    // the data was restored without its command key
    std::fs::remove_dir_all(k.s.dir.path().join("data/.carlink")).unwrap();
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    assert_eq!(ok(admin.get(&url).await)["state"], "needs_repair");
    assert_eq!(sent(&k, 3, &[log("archiveloop.log", end + 2, "b\n")]).await, [came("ok", end + 4)]);
    // (it is still for the Sentry Mate of that pairing alone)
    let other = Up::new(&k, 4, &[log("archiveloop.log", 0, ONE)]).with("sm_kid", json!("0011223344556677"));
    is(&post(&k, &other.body()).await, 401, "not_paired");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_key_may_be_pinned_for_two_cars() {
    let (k, mut admin) = Kit::paired().await;
    Kit::pair_car(&mut admin, k.blue, &k.pi).await;
    some(&k, 5).await;
    // the list says which car it is, and each has numbers and marks of its own
    let blue = |n: u64| Up::new(&k, n, &[log("archiveloop.log", 0, ONE)]).with("car", json!(format!("c{}", k.blue)));
    let v = ok(post(&k, &blue(1).body()).await);
    assert_eq!((&v["files"][0]["code"], &v["files"][0]["confirmed"]), (&json!("ok"), &json!(ONE.len())), "{v}");
    let r = post(&k, &blue(1).body()).await;
    is(&r, 409, "old_upload");
    assert_eq!((&r.json()["last_n"], &r.json()["gens"]), (&json!(1), &json!({ "archiveloop.log": 1 })), "{}", r.text());
    let files = async |admin: &mut Client, car: model::CarId| {
        ok(admin.get(&format!("/api/v1/cars/c{car}/pi-logs")).await)["files"].as_array().unwrap().len()
    };
    assert_eq!((files(&mut admin, k.car).await, files(&mut admin, k.blue).await), (2, 1));
}

/// The cases both sides run (crates/carlink/vectors/README.md, `files_answers`), by the store itself; each once more
/// with everything deleted after every upload, which changes no answer.
#[test]
fn the_store_gives_the_answers_of_the_vectors() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/../carlink/vectors/pi-logs.json");
    let all: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let fill = all["fixtures"]["fill"].as_str().unwrap().as_bytes();
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let limits = Limits { free_space: |_| u64::MAX, ..Default::default() };
    let logs = PiLogs::with_limits(&data, Arc::new(v), gate::Gate::memory(), limits);
    let about = About { at_ms: 1_797_700_000_000, synced: true, boot: BOOT.into(), tz_min: 0, more: false };
    let piece = |p: &Value| {
        let (from, to) = (p["from"].as_u64().unwrap(), p["to"].as_u64().unwrap());
        let bytes = fill.iter().copied().cycle().skip(from as usize % fill.len()).take((to - from) as usize).collect();
        Piece {
            name: p["name"].as_str().unwrap().into(),
            kind: serde_json::from_value(p["kind"].clone()).unwrap(),
            gen_no: p["gen"].as_u64().unwrap(),
            boot: Some(BOOT.into()),
            from,
            to,
            lost: p["lost"] == true,
            bytes: (p["bad"] != true).then_some(bytes),
        }
    };
    let kid = kid_of(&[7; 32]);
    let cases: Vec<&Value> = all["cases"].as_array().unwrap().iter().filter(|c| c["op"] == "files_answers").collect();
    assert!(!cases.is_empty());
    for (i, c) in cases.into_iter().enumerate() {
        for deletes in [false, true] {
            let car = format!("c{}", 2 * i + 1 + usize::from(deletes));
            let mut answers = Vec::new();
            for up in c["in"]["uploads"].as_array().unwrap() {
                let n = up["n"].as_u64().unwrap();
                let pieces = up["files"].as_array().unwrap().iter().map(piece).collect();
                answers.push(match logs.store(&car, &kid, n, &about, pieces, about.at_ms) {
                    Ok(files) => json!({ "status": 200, "n": n, "files": files }),
                    Err(Failed::Old(last_n)) => {
                        let gens = logs.gens(&car, &kid).unwrap();
                        json!({ "status": 409, "code": "old_upload", "last_n": last_n, "gens": gens })
                    }
                    Err(e) => panic!("{}: {e:?}", c["name"]),
                });
                if deletes {
                    logs.remove(&car).unwrap();
                }
            }
            assert_eq!(json!({ "answers": answers }), c["out"], "{} (deletes: {deletes})", c["name"]);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_part_never_unpacks_to_more_than_it_says() {
    let (k, _admin) = Kit::paired().await;
    // a bomb that says it is 10 bytes, and one that says as much as a part may be
    let zeros = gzip(&vec![0; 32 << 20]);
    let bomb = |name: &str, says: usize| -> Part {
        let (mut v, _) = log(name, 0, "made-up");
        (v["to"], v["packed"]) = (json!(says), json!(zeros.len()));
        (v, zeros.clone())
    };
    // one stream with a byte after it, and with another stream
    let after = |name: &str, more: &[u8]| -> Part {
        let (mut v, mut packed) = log(name, 0, ONE);
        packed.extend_from_slice(more);
        v["packed"] = json!(packed.len());
        (v, packed)
    };
    let parts = [
        bomb("kernel.log", 10),
        bomb("journal.log", MAX_PART),
        after("shutdown.log", b"x"),
        after("keep-accessory.log", &gzip(b"more")),
        log("archiveloop.log", 0, ONE),
    ];
    let bad = || came("bad_part", 0);
    assert_eq!(sent(&k, 1, &parts).await, [bad(), bad(), bad(), bad(), came("ok", ONE.len())]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_upload_of_a_pi_at_a_time() {
    let (k, _admin) = Kit::paired().await;
    let first = Up::new(&k, 10, &[log("archiveloop.log", 0, ONE)]).body();
    let (begun, end) = first.split_at(first.len() - 4);
    let mut tls = open(&k, &format!("Content-Length: {}", first.len()), begun).await;
    // (only once the first has the Pi's place: before that the second would get it, and the first be refused)
    wait("the first one is being taken", async || k.s.app.pi_uploads.under_way() == 1).await;
    let r = send(&k, 11, &[log("kernel.log", 0, ONE)]).await;
    is(&r, 503, "busy");
    assert_eq!(r.header("retry-after"), Some("2"));
    // the first goes on to its end, and then there is room for the next
    tls.write_all(end).await.unwrap();
    let got = read_until(&mut tls, "confirmed", 20_000).await;
    assert!(got.contains("200 OK"), "{got}");
    ok(send(&k, 11, &[log("kernel.log", 0, ONE)]).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_of_its_own() {
    let (mut k, _admin) = Kit::paired().await;
    // a body that stops before the signed line came is given up, and answered while its sender still waits to send
    k.tune = Arc::new(|b: web::Builder| b.body_timeout(Duration::from_millis(500)).requests_per_minute(100));
    k.restart().await;
    let mut tls = open(&k, "Content-Length: 5000", b"{\"v\":1").await;
    let got = read_until(&mut tls, "bad_upload", 20_000).await;
    assert!(got.starts_with("HTTP/1.1 400") && got.contains("\"bad_upload\""), "{got}");
    // what it sends after that is still read, so the answer is not lost in a reset, and the connection is good for more
    tls.write_all(&[b'x'; 5000 - 6]).await.unwrap();
    let next = format!("POST {URL} HTTP/1.1\r\nHost: localhost\r\nX-Sentry-Mate: 1\r\nContent-Type: {}\r\n", TYPE.1);
    tls.write_all(format!("{next}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n").as_bytes()).await.unwrap();
    tls.flush().await.unwrap();
    let got = read_until(&mut tls, "bad_input", 20_000).await;
    assert!(got.contains("bad_input"), "{got}");
    // far more than an address may ask in a burst: each upload that was taken gives its request back
    for n in 1..=60 {
        let r = send(&k, n, &[log("archiveloop.log", 0, ONE)]).await;
        assert_eq!(r.status, 200, "{n}: {}", r.text());
    }
    // one that was not does not
    let old = Up::new(&k, 1, &[log("archiveloop.log", 0, ONE)]).body();
    let mut last = 0;
    for _ in 0..500 {
        let r = post(&k, &old).await;
        last = r.status;
        if last != 409 {
            assert!(r.header("retry-after").is_some(), "{}", r.text());
            break;
        }
    }
    assert_eq!(last, 429);

    // a disk with no room
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let limits = Limits { free_space: |_| 0, ..Default::default() };
    let gate = gate::Gate::memory();
    let full = PiLogs::with_limits(&data, Arc::new(v), gate, limits);
    k.tune = Arc::new(move |b: web::Builder| b.service(full.clone()));
    k.restart().await;
    let r = send(&k, 1, &[log("archiveloop.log", 0, ONE)]).await;
    is(&r, 503, "no_space");
    assert_eq!(r.header("retry-after"), Some("600"));

    // a server whose data moved away says so to the paired Pi alone
    let (data, keys) = (k.data(), k.data().join("../keys"));
    let site = Arc::new(web::moving::MoveSite::new(data.clone(), keys, env!("CARGO_PKG_VERSION")));
    k.tune = Arc::new(move |b: web::Builder| b.service(site.clone()));
    k.restart().await;
    moving::old::mark_moved_for_tests(&data, &k.s.app.vault, "192.0.2.5:10100", true).unwrap();
    let up = || Up::new(&k, 100, &[log("archiveloop.log", 0, ONE)]);
    is(&post(&k, &up().body()).await, 409, "moved");
    let mut stranger = up();
    stranger.seed = [9; 32];
    is(&post(&k, &stranger.body()).await, 401, "not_paired");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_and_a_delete_are_the_admins_and_audited() {
    let (k, mut admin) = Kit::paired().await;
    let url = k.url("/pi-logs");
    is(&admin.get(&format!("{url}/zip")).await, 404, "no_such_log");
    some(&k, 1).await;
    let file = format!("{url}/file?name=archiveloop.log");
    let r = admin.get(&file).await;
    assert_eq!((r.status, r.text()), (200, format!("{ONE}{TWO}")));
    assert_eq!(r.header("content-type"), Some("text/plain; charset=utf-8"));
    let name = r.header("content-disposition").unwrap().to_string();
    let start = format!("attachment; filename=\"sentry-usb-{}-20", k.slug());
    assert!(name.starts_with(&start) && name.ends_with("-archiveloop.log\""), "{name}");
    is(&admin.get(&format!("{url}/file?name=kernel.log")).await, 404, "no_such_log");
    let r = admin.get(&format!("{url}/zip")).await;
    assert_eq!((r.status, r.header("content-type")), (200, Some("application/zip")));
    let limits = web::packs::zip::Limits { max_entries: 10, max_entry_bytes: 1 << 20, max_total_bytes: 1 << 20 };
    let files = web::packs::zip::read(&r.body, limits).unwrap();
    let files: Vec<(&str, &[u8])> = files.iter().map(|e| (e.name.as_str(), e.data.as_slice())).collect();
    let both = format!("{ONE}{TWO}");
    assert_eq!(files, [("archiveloop.log", both.as_bytes()), ("diagnostics.txt", STATE.as_bytes())]);

    // an admin of the other car, a watch account, and nobody
    let mut other = k.s.admin_of(&mut admin, &[k.blue]).await;
    let mut watch = k.s.watch(&mut admin, &[k.car]).await;
    let mut nobody = k.s.client();
    let each: [(&mut Client, u16, &str); 3] =
        [(&mut other, 404, "no_such_car"), (&mut watch, 403, "not_allowed"), (&mut nobody, 401, "not_signed_in")];
    for (c, status, code) in each {
        let log = "name=archiveloop.log";
        for sub in ["", &format!("/lines?{log}"), "/state?name=diagnostics.txt", &format!("/file?{log}"), "/zip"] {
            is(&c.get(&format!("{url}{sub}")).await, status, code);
        }
        is(&c.post(&format!("{url}/ask"), json!({})).await, status, code);
        is(&c.delete(&url, Value::Null).await, status, code);
    }

    let bytes = ok(admin.get(&url).await)["bytes"].as_u64().unwrap();
    assert!(bytes > 0);
    assert_eq!(ok(admin.delete(&url, Value::Null).await), json!({ "deleted_bytes": bytes }));
    assert_eq!(ok(admin.get(&url).await)["files"], json!([]));
    // nothing there: nothing to audit
    assert_eq!(ok(admin.delete(&url, Value::Null).await), json!({ "deleted_bytes": 0 }));
    let said = k.audit(&mut admin, "pi-log").await;
    let codes: Vec<&str> = said.iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(codes, ["pi-log-downloaded", "pi-log-downloaded", "pi-log-deleted"], "{said:?}");
    assert_eq!(said[0].1, "Downloaded archiveloop.log of the Sentry USB of Red Car.");
    assert!(said.iter().all(|(_, s)| s.contains("Red Car") && !s.contains("made-up")), "{said:?}");
    assert!(k.audit(&mut admin, "change").await.is_empty(), "never the guard's own entry");

    // what was deleted is not asked for again, nor taken from a recorded upload; what is new is kept
    let end = ONE.len() + TWO.len();
    let r = send(&k, 1, &[log("archiveloop.log", 0, ONE)]).await;
    is(&r, 409, "old_upload");
    assert_eq!(r.json()["gens"], json!({ "archiveloop.log": 1, "diagnostics.txt": 1 }), "{}", r.text());
    let parts = [log("archiveloop.log", 0, ONE), log("archiveloop.log", end, "new\n")];
    assert_eq!(sent(&k, 2, &parts).await, [came("duplicate", end + 4), came("ok", end + 4)]);
    assert_eq!(admin.get(&file).await.text().trim_start(), "new\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_pi_is_asked_when_it_can_be() {
    let (k, mut admin) = Kit::paired().await;
    is(&admin.post(&format!("/api/v1/cars/c{}/pi-logs/ask", k.blue), json!({})).await, 409, "not_paired");
    is(&admin.post(&k.url("/pi-logs/ask"), json!({})).await, 409, "pi_offline");

    let (k, mut admin, link) = Kit::ready().await;
    let (url, ask) = (k.url("/pi-logs"), k.url("/pi-logs/ask"));
    // a Pi of before this contract
    k.world().more.insert("verbs".into(), json!(["ping", "lock"]));
    k.later(&mut admin, &link, 1000).await;
    let can = |v: Value| (v["paired"].clone(), v["online"].clone(), v["can_ask"].clone());
    assert_eq!(can(ok(admin.get(&url).await)), (json!(true), json!(true), json!(false)));
    is(&admin.post(&ask, json!({})).await, 409, "not_supported");
    assert!(k.audit(&mut admin, "pi-log").await.is_empty());

    k.world().more.remove("verbs");
    k.later(&mut admin, &link, 1000).await;
    assert_eq!(can(ok(admin.get(&url).await)), (json!(true), json!(true), json!(true)));
    is(&admin.post(&ask, json!({ "name": "kernel.log" })).await, 400, "bad_input");
    assert_eq!(ok(admin.post(&ask, json!({})).await), json!({ "asked": true }));
    wait("the Pi got it", async || k.world().got.iter().any(|r| r["verb"] == "log-push-now")).await;
    let got = k.world().got.iter().find(|r| r["verb"] == "log-push-now").cloned().unwrap();
    assert_eq!((&got["args"], &got["actor"]), (&json!({}), &json!("sys")), "{got}");
    let said = k.audited(&mut admin, "pi-log-asked", 1).await;
    assert_eq!(said, ["Asked the Sentry USB of Red Car for its logs."]);
    // it is no command of the car's history
    assert!(k.history(&mut admin).await.is_empty());
}
