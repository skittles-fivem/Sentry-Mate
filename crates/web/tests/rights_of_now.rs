#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! A change is made with the rights its admin has when it is made, not those they had when it was sent: a body may take
//! its time, and the role, the cars, the password or the account may go meanwhile. Made-up names and cars only.

use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const PASSWORD: &str = "a long enough password here";
const ACCOUNTS: &str = "/api/v1/accounts";
const MOVE: &str = "/api/v1/system/move";
const PACKS: &str = "/api/v1/ui-packs";

/// A change whose headers are with the server (it passed the guard and waits for the body), and the body sent only
/// after that.
struct Held(tokio_rustls::client::TlsStream<tokio::net::TcpStream>, Vec<u8>);

impl Held {
    async fn post(s: &TestServer, c: &Client, path: &str, body: Vec<u8>, headers: &str) -> Held {
        let tcp = tokio::net::TcpStream::connect(s.addr).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let mut tls = tokio_rustls::TlsConnector::from(s.tls.clone()).connect(name, tcp).await.unwrap();
        let cookies: Vec<String> = c.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nX-Sentry-Mate: 1\r\nCookie: {}\r\n\
             {headers}Content-Length: {}\r\nExpect: 100-continue\r\n\r\n",
            cookies.join("; "),
            body.len()
        );
        tls.write_all(head.as_bytes()).await.unwrap();
        // (asked for once the handler reads the body: what comes before that is done)
        let mut go = [0u8; 25];
        tokio::time::timeout(Duration::from_secs(10), tls.read_exact(&mut go)).await.unwrap().unwrap();
        assert_eq!(&go, b"HTTP/1.1 100 Continue\r\n\r\n");
        Held(tls, body)
    }

    async fn json(s: &TestServer, c: &Client, path: &str, body: &Value) -> Held {
        Held::post(s, c, path, serde_json::to_vec(body).unwrap(), "Content-Type: application/json\r\n").await
    }

    async fn pack(s: &TestServer, c: &Client, zip: Vec<u8>) -> Held {
        let headers = format!("Content-Type: application/zip\r\nX-Sentry-Mate-Password: {PASSWORD}\r\n");
        Held::post(s, c, PACKS, zip, &headers).await
    }

    /// Sends the body; the answer's status and text.
    async fn answer(mut self) -> (u16, String) {
        self.0.write_all(&self.1).await.unwrap();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(20), self.0.read_to_end(&mut out)).await.unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        (text.split(' ').nth(1).unwrap().parse().unwrap(), text)
    }
}

struct Kit {
    s: TestServer,
    recovery_key: String,
    _dir: tempfile::TempDir,
}

/// A server with the cars c1 and c2, and a move side on a made-up data folder with its recovery key's file.
async fn kit() -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (_, rk) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    moving::import::write_recovery_file(&keys, &rk).unwrap();
    let site = Arc::new(web::moving::MoveSite::new(data, keys, env!("CARGO_PKG_VERSION")));
    let cars = Arc::new(web::FixedCars([1, 2].into_iter().collect()));
    let s = TestServer::start_with(move |b| b.cars(cars).service(site)).await;
    Kit { s, recovery_key: rk.as_str().to_string(), _dir: dir }
}

/// Another admin who sees every car, signed in, and the path of their account.
async fn another(s: &TestServer, owner: &mut Client, name: &str) -> (Client, String) {
    let new = json!({ "name": name, "password": PASSWORD, "role": "admin", "cars": "all",
                      "confirm_password": ADMIN_PASSWORD });
    let r = owner.post(ACCOUNTS, new).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let at = format!("{ACCOUNTS}/{}", r.json()["id"].as_str().unwrap());
    let mut c = s.client();
    let r = c.post("/api/v1/session", json!({ "name": name, "password": PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    (c, at)
}

/// `what` of the account at `at` changed by the owner.
async fn change(owner: &mut Client, at: &str, mut what: Value) {
    what["version"] = owner.get(at).await.json()["version"].clone();
    what["confirm_password"] = json!(ADMIN_PASSWORD);
    let r = owner.patch(at, what).await;
    assert_eq!(r.status, 200, "{}", r.text());
}

fn pack(version: &str) -> Vec<u8> {
    let ui = json!({ "name": "Night Shift", "version": version, "api": 1 }).to_string();
    let page: &[u8] = b"<!doctype html><title>t</title>";
    web::packs::zip::write(&[("ui.json".to_string(), ui.as_bytes()), ("web/index.html".to_string(), page)])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_confirmed_with_the_password_goes_by_the_rights_of_now() {
    let k = kit().await;
    let mut owner = k.s.admin().await;
    let (second, at) = another(&k.s, &mut owner, "second").await;
    let mine = json!({ "password": PASSWORD });

    // no admin any more: no move code
    let held = Held::json(&k.s, &second, MOVE, &mine).await;
    change(&mut owner, &at, json!({ "role": "watch" })).await;
    let (status, text) = held.answer().await;
    assert!(status == 403 && text.contains("not_allowed"), "{text}");
    assert_eq!(owner.get(MOVE).await.json()["state"], "none");

    // an admin of one car: no recovery key
    change(&mut owner, &at, json!({ "role": "admin" })).await;
    let held = Held::json(&k.s, &second, "/api/v1/system/recovery-key/show", &mine).await;
    change(&mut owner, &at, json!({ "cars": ["c1"] })).await;
    let (status, text) = held.answer().await;
    assert!(status == 409 && text.contains("changed_meanwhile"), "{text}");
    assert!(!text.contains(&k.recovery_key), "{text}");

    // nor an account that sees more than they do
    change(&mut owner, &at, json!({ "cars": "all" })).await;
    let third = json!({ "name": "third", "password": PASSWORD, "role": "admin", "cars": "all",
                        "confirm_password": PASSWORD });
    let held = Held::json(&k.s, &second, ACCOUNTS, &third).await;
    change(&mut owner, &at, json!({ "cars": ["c1"] })).await;
    let (status, text) = held.answer().await;
    assert!(status == 409 && text.contains("changed_meanwhile"), "{text}");
    assert!(k.s.app.accounts.account_named("third").is_none());

    // with nothing changed meanwhile, both are made
    change(&mut owner, &at, json!({ "cars": "all" })).await;
    let (status, text) = Held::json(&k.s, &second, MOVE, &mine).await.answer().await;
    assert!(status == 201 && text.contains("move_code"), "{text}");
    let (status, text) = Held::json(&k.s, &second, ACCOUNTS, &third).await.answer().await;
    assert_eq!(status, 201, "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_design_is_kept_only_from_who_may_still_add_one_when_its_zip_is_there() {
    let s = TestServer::start(&[1, 2]).await;
    let mut owner = s.admin().await;
    let (first, _) = another(&s, &mut owner, "first").await;
    let (status, text) = Held::pack(&s, &first, pack("1")).await.answer().await;
    assert_eq!(status, 201, "{text}");
    let before = owner.get(PACKS).await.json();
    assert!(before.to_string().contains("night-shift"), "{before}");
    for (name, status, code) in
        [("demoted", 403, "not_allowed"), ("reset", 401, "not_signed_in"), ("removed", 401, "not_signed_in")]
    {
        let (c, at) = another(&s, &mut owner, name).await;
        let held = Held::pack(&s, &c, pack("2")).await;
        match name {
            "demoted" => change(&mut owner, &at, json!({ "role": "watch" })).await,
            "reset" => change(&mut owner, &at, json!({ "password": "a password set anew" })).await,
            _ => {
                let r = owner.delete(&at, json!({ "confirm_password": ADMIN_PASSWORD })).await;
                assert_eq!(r.status, 200, "{}", r.text());
            }
        }
        let (got, text) = held.answer().await;
        assert!(got == status && text.contains(code), "{name}: {text}");
        assert_eq!(owner.get(PACKS).await.json(), before, "{name}");
    }
}

/// The rights are looked at once for a request, not before each of its steps: an admin may give up their own in one.
#[tokio::test]
async fn an_admin_changes_their_own_cars_role_and_password_in_one_request() {
    let s = TestServer::start(&[1, 2]).await;
    let mut owner = s.admin().await;
    let (mut second, at) = another(&s, &mut owner, "second").await;
    let version = second.get(&at).await.json()["version"].clone();
    let all = json!({ "version": version, "cars": ["c1"], "role": "watch", "password": "a password of their own",
                      "confirm_password": PASSWORD });
    let r = second.patch(&at, all).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((&r.json()["cars"], &r.json()["role"]), (&json!(["c1"]), &json!("watch")));
    let mut c = s.client();
    let r = c.post("/api/v1/session", json!({ "name": "second", "password": "a password of their own" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
}
