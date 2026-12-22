#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The web side behind a reverse proxy, over a real TLS server (the test's browser, on this machine, is the proxy):
//! before the owner names it a header can only make a visitor less trusted; `trusted_proxies` of `/settings` makes its
//! `X-Forwarded-For` say who asks (its other headers can still only take trust away), ends the streams opened before,
//! and is refused when it would shut out the admin who saves it. One test for all of it: the list is one for the whole
//! process.

use engine::Engine;
use serde_json::{Value, json};
use std::sync::Arc;
use web::testkit::{ADMIN, ADMIN_PASSWORD, Client, Res, TestServer, read_until};

const HOME: &str = "fd00::5";
const STRANGER: &str = "203.0.113.9";

/// A server with an engine (the settings live in its database) and two cars by name only; its folder.
async fn server() -> (TestServer, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v, 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db, store, engine::Options { workers: 1, ..engine::Options::default() });
    let s = TestServer::start_with(move |b| {
        b.cars(Arc::new(web::FixedCars([1, 2].into_iter().collect()))).service(Arc::new(engine))
    })
    .await;
    (s, dir)
}

/// One request with these `X-Forwarded-For` lines.
async fn ask(c: &mut Client, method: &str, path: &str, body: Value, xff: &[&str]) -> Res {
    let mut headers = vec![("Content-Type", "application/json")];
    headers.extend(xff.iter().map(|v| ("X-Forwarded-For", *v)));
    let body = (method != "GET").then(|| body.to_string());
    c.request(method, path, body.as_deref().map(str::as_bytes), &headers).await
}

/// The owner's right password in a new browser: the answer's status.
async fn sign_in(s: &TestServer, xff: &[&str]) -> u16 {
    let body = json!({ "name": ADMIN, "password": ADMIN_PASSWORD });
    ask(&mut s.client(), "POST", "/api/v1/session", body, xff).await.status
}

/// A guess for a name nobody has: the answer's status.
async fn guess(s: &TestServer, name: &str, xff: &[&str]) -> u16 {
    let body = json!({ "name": name, "password": "a wrong guess" });
    ask(&mut s.client(), "POST", "/api/v1/session", body, xff).await.status
}

#[tokio::test]
async fn a_visitor_through_a_proxy_is_told_from_one_at_home() {
    let (s, _dir) = server().await;
    let mut admin = s.admin().await;
    let rule = json!({ "outside": true, "confirm_password": ADMIN_PASSWORD });
    assert_eq!(admin.put("/api/v1/two-step-policy", rule).await.status, 200);

    // nobody named the proxy: what it says can only take the home network away
    assert_eq!(sign_in(&s, &[]).await, 200);
    assert_eq!(sign_in(&s, &[STRANGER]).await, 401, "as a wrong password is answered");
    assert_eq!(sign_in(&s, &["fd00::5, 203.0.113.9"]).await, 401);
    assert_eq!(sign_in(&s, &[HOME, STRANGER]).await, 401);
    assert_eq!(sign_in(&s, &[HOME]).await, 200, "at home through the proxy");
    // a proxy that sets only X-Real-IP passes on the X-Forwarded-For a stranger made up: it hides nothing
    let forged = [("Content-Type", "application/json"), ("X-Forwarded-For", HOME), ("X-Real-IP", STRANGER)];
    let body = json!({ "name": ADMIN, "password": ADMIN_PASSWORD }).to_string();
    let r = s.client().request("POST", "/api/v1/session", Some(body.as_bytes()), &forged).await;
    assert_eq!(r.status, 401, "{}", r.text());
    // and a session made at home ends when it is used from outside
    let mut carried = s.sign_in_admin().await;
    let r = ask(&mut carried, "GET", "/api/v1/me", Value::Null, &[STRANGER]).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("two_step_required")), "{}", r.text());

    // the setting: empty, checked, kept the way it is read
    let path = "/api/v1/settings";
    let before = ask(&mut admin, "GET", path, Value::Null, &[HOME]).await.json();
    assert_eq!(before["trusted_proxies"], json!([]));
    let bad = json!({ "version": before["version"], "trusted_proxies": ["127.0.0.1", "0.0.0.0/0"] });
    let r = ask(&mut admin, "PATCH", path, bad, &[HOME]).await;
    assert_eq!(r.status, 422, "{}", r.text());
    assert!(r.json()["error"]["fields"]["trusted_proxies.1"].is_string(), "{}", r.text());
    // it counts for every account: not for an admin of some cars to change
    let mut some = s.admin_of(&mut admin, &[1]).await;
    let own = json!({ "version": before["version"], "trusted_proxies": ["127.0.0.1"] });
    let r = some.patch(path, own).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{}", r.text());
    // a list with the admin's own address in it would shut them out (no two-step sign-in, no header that says home):
    // refused with the reason, and nothing changed
    for list in ["127.0.0.1", "127.0.0.0/8"] {
        let r = admin.patch(path, json!({ "version": before["version"], "trusted_proxies": [list] })).await;
        assert_eq!((r.status, r.code().as_deref()), (409, Some("two_step_first")), "{list}: {}", r.text());
        assert!(r.text().contains("Turn on two-step sign-in"), "{}", r.text());
    }
    let now = admin.get(path).await;
    assert_eq!((now.status, now.json()), (200, before.clone()), "the admin is still signed in");

    // a live stream opened before the proxy is named goes on through a change of another setting
    let cookie = some.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    let mut live = some.open_stream("/api/v1/events", &[("Cookie", &cookie)]).await;
    let opened = read_until(&mut live, "event: nows", 10_000).await;
    assert!(opened.contains("event: nows"), "{opened}");
    let range = if before["range"] == "ideal" { "car" } else { "ideal" };
    let r = admin.patch(path, json!({ "version": before["version"], "range": range })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let version = r.json()["version"].clone();
    let told = read_until(&mut live, "event: prefs", 10_000).await;
    assert!(told.contains("event: prefs"), "{told}");
    let mut good = json!({ "version": version, "trusted_proxies": [" 127.0.0.1/32", "127.0.0.1"] });
    // it decides who is at home: the session alone does not change it, nor does a wrong password
    let r = ask(&mut admin, "PATCH", path, good.clone(), &[HOME]).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")), "{}", r.text());
    good["confirm_password"] = json!("a wrong guess");
    let r = ask(&mut admin, "PATCH", path, good.clone(), &[HOME]).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("wrong_password")), "{}", r.text());
    assert_eq!(ask(&mut admin, "GET", path, Value::Null, &[HOME]).await.json()["trusted_proxies"], json!([]));
    good["confirm_password"] = json!(ADMIN_PASSWORD);
    let r = ask(&mut admin, "PATCH", path, good, &[HOME]).await;
    assert_eq!((r.status, &r.json()["trusted_proxies"]), (200, &json!(["127.0.0.1"])), "{}", r.text());
    // it counted as at home by the old list, so it ends at once (the body's last chunk)
    let end = read_until(&mut live, "0\r\n\r\n", 10_000).await;
    assert!(end.ends_with("0\r\n\r\n"), "the stream goes on: {end}");
    // the next one is judged anew: at home it opens on the same session, from outside it doesn't
    let mut live = some.open_stream("/api/v1/events", &[("Cookie", &cookie), ("X-Forwarded-For", HOME)]).await;
    let opened = read_until(&mut live, "event: nows", 10_000).await;
    assert!(opened.contains("event: nows"), "{opened}");
    let r = ask(&mut some, "GET", "/api/v1/events", Value::Null, &[STRANGER]).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("two_step_required")), "{}", r.text());

    // now it says who asks: a stranger's wrong passwords are the stranger's alone, whatever they put in front
    for _ in 0..accounts::throttle::FREE_FAILURES {
        assert_eq!(guess(&s, "nobody-here", &["fd00::5, 203.0.113.9"]).await, 401);
    }
    assert_eq!(guess(&s, "nobody-here", &[STRANGER]).await, 429);
    assert_eq!(sign_in(&s, &[HOME]).await, 200, "home is not held back");
    assert_eq!(guess(&s, "nobody-else", &["203.0.113.10"]).await, 401, "nor is another visitor");
    assert_eq!(sign_in(&s, &[]).await, 401, "a proxy that names nobody is not at home");
    // named or not, a proxy whose X-Real-IP is a stranger's is not passing on somebody at home (after the wait that
    // the refused sign-ins above gave the next one from outside)
    s.advance(accounts::throttle::FIRST_WAIT_MS + 1_000);
    let r = s.client().request("POST", "/api/v1/session", Some(body.as_bytes()), &forged).await;
    assert_eq!(r.status, 401, "{}", r.text());
    let agreed = [("Content-Type", "application/json"), ("X-Forwarded-For", HOME), ("X-Real-IP", HOME)];
    let r = s.client().request("POST", "/api/v1/session", Some(body.as_bytes()), &agreed).await;
    assert_eq!(r.status, 200, "both name somebody at home: {}", r.text());
    let sessions = ask(&mut admin, "GET", "/api/v1/me/sessions", Value::Null, &[HOME]).await.json();
    let items = sessions["items"].as_array().unwrap();
    assert!(items.iter().any(|x| x["address"] == HOME), "the visitor's address, not the proxy's: {sessions}");
}
