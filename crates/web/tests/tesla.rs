#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The Tesla API input's routes through the real router (web::testkit): admin only (reads too), the password asked
//! again, audit entries, the error codes, the poll setting, the notice for a sign-in that stopped working, and that
//! no answer ever holds a token. Nothing here reaches Tesla: the service's proxy is a listener on this machine that
//! writes down where the server wanted to go and closes, so a request that would go to Tesla fails as
//! `tesla_unreachable` after showing its host. Every name, token and VIN prefix is made up.

use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tesla::{Account, AccountCar, AccountState, Credentials, Location, Region, Secret};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::resources::tesla::TeslaService;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const TOKEN: &str = "made-up-refresh-token-0001";
const PREFIX: &str = "5YJ3E1EA0PF";

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct World {
    s: TestServer,
    svc: Arc<TeslaService>,
    car: CarId,
    /// The first line of every request the "proxy" got (`CONNECT host:port HTTP/1.1`).
    seen: Arc<Mutex<Vec<String>>>,
    engine: Engine,
    _dir: tempfile::TempDir,
}

/// A listener that plays the owner's proxy: it writes down the request line and closes.
async fn fake_proxy() -> (u16, Arc<Mutex<Vec<String>>>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut c, _)) = l.accept().await {
            let s3 = s2.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut b = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16_384 {
                    match c.read(&mut b).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&b[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&buf).lines().next().unwrap_or_default().to_string();
                s3.lock().unwrap().push(line);
                let _ = c.write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n").await;
            });
        }
    });
    (port, seen)
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
    let v = Arc::new(v);
    let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
    let store = ingest::Store::with_limits(data.join("can"), v.clone(), 0, 200_000, |_| u64::MAX);
    let engine = Engine::new(db.clone(), store, engine::Options { workers: 1, ..engine::Options::default() });
    let car = engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some(PREFIX.into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up three".into()),
        })
        .unwrap();
    let (port, seen) = fake_proxy().await;
    let mut opts = tesla::Options::default();
    opts.proxy = tesla::Proxy::parse(&format!("http://127.0.0.1:{port}"));
    let svc = Arc::new(tesla::Service::new(&data, v, Arc::new(engine::TeslaSink::new(engine.clone())), opts));
    let (e2, d2, s2) = (engine.clone(), db.clone(), svc.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(s2)).await;
    World { s, svc, car, seen, engine: engine.clone(), _dir: dir }
}

/// Settings the database can't read are never taken as the defaults: they are not shown nor saved over, and an input
/// made meanwhile (a start of the server) gets them once they can be read, with no save in between.
#[tokio::test(flavor = "multi_thread")]
async fn settings_that_cannot_be_read_are_read_again() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let (tesla_path, teslafi_key) = ("/api/v1/integrations/tesla", web::resources::teslafi::SETTING);
    let r = admin
        .patch(tesla_path, json!({ "version": 1, "poll": { "idle_ms": 120_000 }, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let db = w.engine.db().clone();
    db.set_setting(teslafi_key, json!({ "poll": "gentle", "version": 2 })).unwrap();

    // a disk that fails: a folder in the snapshot's place, so the next fold of the changes fails and every read then
    let dir = w._dir.path().join("data").join("db");
    let (snap, aside) = (dir.join("settings.snap"), dir.join("aside.snap"));
    let had = snap.exists();
    if had {
        std::fs::rename(&snap, &aside).unwrap();
    }
    std::fs::create_dir(&snap).unwrap();
    std::fs::write(snap.join("x"), b"x").unwrap();
    // (text that hardly packs, so it takes few of them)
    let mut seed = 1u64;
    let mut filler = || -> String {
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            format!("{:08x}", seed >> 32)
        };
        (0..3_000).map(|_| next()).collect()
    };
    assert!((0..50).any(|n| db.set_setting(&format!("filler{n}"), json!(filler())).is_err()));
    assert!(db.setting("tesla").is_err());

    assert_eq!(admin.get(tesla_path).await.status, 500, "not the defaults");
    let other = tempfile::tempdir().unwrap();
    let (data, keys) = (other.path().join("data"), other.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let v = Arc::new(vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap().0);
    let audit = w.s.app.accounts.audit().clone();
    let (events, writes) = (web::Events::new(), web::WebWrites::default());
    let (e, a, ev, wr) = (&w.engine, audit.clone(), events.clone(), writes.clone());
    let tesla = web::resources::tesla::service(&data, v.clone(), e, a, ev, wr);
    let teslafi = web::resources::teslafi::service(&data, v, e, audit, events, writes);
    assert_eq!(tesla.cadence(), tesla::Intervals::DEFAULT.cadence());

    std::fs::remove_dir_all(&snap).unwrap();
    if had {
        std::fs::rename(&aside, &snap).unwrap();
    }
    let want = tesla::Intervals { idle_ms: 120_000, ..tesla::Intervals::DEFAULT }.cadence();
    let gentle = teslafi::Pace::Gentle.cadence();
    let start = std::time::Instant::now();
    while tesla.cadence() != want || teslafi.cadence() != gentle {
        assert!(start.elapsed() < std::time::Duration::from_secs(30), "the saved settings never came");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let o = admin.get(tesla_path).await.json();
    assert_eq!((o["poll"]["idle_ms"].clone(), o["version"].clone()), (json!(120_000), json!(2)));
}

/// An account as if it had been added and checked: one vehicle, not matched yet.
fn seed(w: &World) -> Account {
    let account = Account {
        id: String::new(),
        label: "Made-up account".into(),
        region: Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: 1_800_000_000_000,
        version: 0,
        paused: false,
        location: Location::default(),
        state: AccountState::Ok,
        last_ok_ms: Some(1_800_000_000_000),
        last_error: None,
        cars: vec![AccountCar {
            vehicle: "tv1".into(),
            tesla_id: "1001".into(),
            tesla_vehicle_id: Some("501".into()),
            vin_prefix: Some(PREFIX.into()),
            vin_tag: Some("made-up-tag".into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up three".into()),
            matched: None,
        }],
    };
    let creds =
        Credentials { refresh: Secret::new(TOKEN), access: Some(Secret::new("made-up-access")), access_expires_ms: 0 };
    w.svc.store().add(account, &creds).unwrap()
}

/// No answer ever holds a token.
fn clean(r: &web::testkit::Res) {
    let t = r.text();
    assert!(!t.contains(TOKEN) && !t.contains("made-up-access"), "a token in an answer: {t}");
}

async fn audit_actions(admin: &mut Client) -> Vec<(String, Value)> {
    let r = admin.get("/api/v1/audit?limit=200").await;
    assert_eq!(r.status, 200, "{}", r.text());
    clean(&r);
    r.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap_or_default().to_string(), e.clone()))
        .collect()
}

#[tokio::test]
async fn off_until_an_account_and_admin_only() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let r = admin.get("/api/v1/integrations/tesla").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let o = r.json();
    assert_eq!(o["enabled"], false);
    assert_eq!(o["accounts"], 0);
    assert_eq!(o["hosts"], json!([]));
    assert_eq!(o["clients_built"], 0);
    assert_eq!(o["poll"], json!({ "driving_ms": 2500, "charging_ms": 5000, "idle_ms": 60000, "list_ms": 30000 }));
    assert_eq!(o["poll_limits"]["driving_ms"], json!({ "min": 2500, "default": 2500, "max": 600000 }));
    assert_eq!(o["poll_limits"]["list_ms"]["min"], 30000);
    // no cap and no gap of its own: Tesla does the limiting
    assert!(o["poll_limits"].get("daily_cap").is_none() && o["poll_limits"].get("min_gap_ms").is_none());
    assert_eq!(o["rate_limited_until_ms"], Value::Null);
    assert_eq!(admin.get("/api/v1/integrations/tesla/accounts").await.json()["items"], json!([]));
    assert_eq!(admin.get("/api/v1/integrations/tesla/status").await.json()["items"], json!([]));

    // a watch account reads nothing of it and changes nothing
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    for path in [
        "/api/v1/integrations/tesla",
        "/api/v1/integrations/tesla/accounts",
        "/api/v1/integrations/tesla/status",
        "/api/v1/integrations/tesla/accounts/ta1",
    ] {
        let r = watch.get(path).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{path}");
    }
    let r = watch.post("/api/v1/integrations/tesla/sign-in", json!({ "region": "global" })).await;
    assert_eq!(r.status, 403);
    let r = watch
        .post("/api/v1/integrations/tesla/accounts", json!({ "refresh_token": TOKEN, "confirm_password": "x" }))
        .await;
    assert_eq!(r.status, 403);
    clean(&r);

    // nothing was looked up or connected
    assert_eq!(w.svc.clients_built(), 0);
    assert!(w.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn sign_in_and_tokens_go_only_to_tesla() {
    let w = world().await;
    let mut admin = w.s.admin().await;

    // starting a sign-in only builds the address: nothing is sent anywhere, nothing is stored
    let r = admin.post("/api/v1/integrations/tesla/sign-in", json!({ "region": "global" })).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let si = r.json();
    let url = si["url"].as_str().unwrap();
    assert!(url.starts_with("https://auth.tesla.com/oauth2/v3/authorize?client_id=ownerapi&"), "{url}");
    assert!(url.contains("code_challenge_method=S256"));
    assert!(si["expires_ms"].as_u64().unwrap() > w.s.clock_ms.load(std::sync::atomic::Ordering::Relaxed));
    let id = si["sign_in"].as_str().unwrap().to_string();
    let state = url.split("state=").nth(1).unwrap().split('&').next().unwrap().to_string();
    assert_eq!(w.svc.clients_built(), 0);
    assert!(w.seen.lock().unwrap().is_empty());
    assert!(!audit_actions(&mut admin).await.iter().any(|(a, _)| a.starts_with("tesla")));
    let r = admin.post("/api/v1/integrations/tesla/sign-in", json!({ "region": "mars" })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));

    let finish = format!("/api/v1/integrations/tesla/sign-in/{id}");
    let good = format!("tesla://auth/callback?code=made-up-code&state={state}");
    // the password again
    let r = admin.post(&finish, json!({ "pasted_url": good })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.post(&finish, json!({ "pasted_url": good, "confirm_password": "not it" })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("wrong_password")));
    // not Tesla's callback, or another sign-in's: 422 on the field, and the sign-in stays open
    for bad in [
        "https://example.org/callback?code=x".to_string(),
        format!("tesla://auth/callback?code=x&state={state}x"),
        "no address at all".to_string(),
    ] {
        let r = admin.post(&finish, json!({ "pasted_url": bad, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{bad}: {}", r.text());
        assert!(r.json()["error"]["fields"]["pasted_url"].is_string());
    }
    let r = admin
        .post(
            "/api/v1/integrations/tesla/sign-in/si_000000",
            json!({ "pasted_url": good, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_sign_in")));
    // the right paste: the code goes to Tesla's sign-in host (here the "proxy" closes: 502), and only there
    let r = admin.post(&finish, json!({ "pasted_url": good, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (502, Some("tesla_unreachable")), "{}", r.text());
    assert!(!r.text().contains("made-up-code"));
    // used: gone
    let r = admin.post(&finish, json!({ "pasted_url": good, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_sign_in")));

    // a refresh token: checked with Tesla before anything is kept
    let r = admin.post("/api/v1/integrations/tesla/accounts", json!({ "refresh_token": TOKEN })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin
        .post(
            "/api/v1/integrations/tesla/accounts",
            json!({ "label": "Made-up", "refresh_token": TOKEN, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!((r.status, r.code().as_deref()), (502, Some("tesla_unreachable")), "{}", r.text());
    clean(&r);
    let r = admin
        .post(
            "/api/v1/integrations/tesla/accounts",
            json!({ "refresh_token": "two words", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    assert_eq!(admin.get("/api/v1/integrations/tesla/accounts").await.json()["items"], json!([]));
    assert!(w.svc.accounts().is_empty());

    // every connection the server tried went to Tesla's sign-in host, through the owner's proxy
    let seen = w.seen.lock().unwrap().clone();
    assert!(!seen.is_empty());
    for line in &seen {
        assert_eq!(line, "CONNECT auth.tesla.com:443 HTTP/1.1", "{seen:?}");
    }
    assert!(!audit_actions(&mut admin).await.iter().any(|(a, _)| a == "tesla-account-added"));
}

#[tokio::test]
async fn accounts_cars_pause_poll_notices_and_removal() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let a = seed(&w);
    let base = format!("/api/v1/integrations/tesla/accounts/{}", a.id);

    let r = admin.get("/api/v1/integrations/tesla/accounts").await;
    // the lists answer CSV as every list does, and no other format
    for list in ["accounts", "status"] {
        let csv = admin.get(&format!("/api/v1/integrations/tesla/{list}?format=csv")).await;
        assert!(csv.header("content-type").unwrap_or("").starts_with("text/csv"), "{list}: {}", csv.text());
        assert_eq!(admin.get(&format!("/api/v1/integrations/tesla/{list}?format=xml")).await.status, 400, "{list}");
    }
    assert_eq!(r.status, 200);
    clean(&r);
    let item = &r.json()["items"][0];
    assert_eq!(item["id"], a.id);
    assert_eq!(item["label"], "Made-up account");
    assert_eq!(item["status"], "ok");
    assert_eq!(item["region"], "global");
    assert_eq!(item["hosts"], json!(["auth.tesla.com", "owner-api.teslamotors.com", "streaming.vn.teslamotors.com"]));
    let car = &item["cars"][0];
    assert_eq!(car["vehicle"], "tv1");
    assert_eq!(car["vin_prefix"], PREFIX);
    assert_eq!(car["model"], "Model 3", "named as the car pages name it");
    assert_eq!(car["match"], Value::Null);
    // the one car with that VIN prefix is suggested, not taken
    assert_eq!(car["suggested"], format!("c{}", w.car));
    let o = admin.get("/api/v1/integrations/tesla").await.json();
    assert_eq!((o["enabled"].clone(), o["accounts"].clone(), o["cars"].clone()), (json!(true), json!(1), json!(0)));
    assert_eq!(
        admin.get("/api/v1/integrations/tesla/accounts/ta99").await.code().as_deref(),
        Some("no_such_tesla_account")
    );

    // which car the vehicle is
    let cars = format!("{base}/cars");
    let v0 = a.version;
    // the admin session alone, no password asked again; a watch account is refused
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    let r = watch
        .put(&cars, json!({ "version": v0, "items": [{ "vehicle": "tv1", "match": format!("c{}", w.car) }] }))
        .await;
    assert_eq!(r.status, 403);
    let r = admin.put(&cars, json!({ "version": v0, "items": [{ "vehicle": "tv1", "match": "c999" }] })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    assert!(r.json()["error"]["fields"]["items.0.match"].is_string());
    let r = admin.put(&cars, json!({ "version": v0, "items": [{ "vehicle": "tv9", "match": "new" }] })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    let r = admin.put(&cars, json!({ "version": v0 + 7, "items": [{ "vehicle": "tv1", "match": "leave_out" }] })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("stale_version")));
    let r = admin
        .put(&cars, json!({ "version": v0, "items": [{ "vehicle": "tv1", "match": format!("c{}", w.car) }] }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["items"][0]["match"], format!("c{}", w.car));
    let matched = audit_actions(&mut admin).await;
    let m = matched.iter().find(|(a, _)| a == "tesla-car-matched").expect("a tesla-car-matched entry");
    assert_eq!(m.1["car"], format!("c{}", w.car));

    // pause and resume
    let v1 = admin.get(&base).await.json()["version"].as_u64().unwrap();
    let r = admin.patch(&base, json!({ "version": v1, "paused": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["status"], "paused");
    let r = admin.patch(&base, json!({ "version": v1, "paused": false, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("stale_version")));
    let v2 = r.json()["error"]["version"].as_u64().unwrap();
    let r = admin
        .patch(
            &base,
            json!({ "version": v2, "paused": false, "label": "Made-up two", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["status"].clone(), r.json()["label"].clone()), (json!("ok"), json!("Made-up two")));
    let r =
        admin.patch(&base, json!({ "version": v2, "location": "sometimes", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    let actions: Vec<String> = audit_actions(&mut admin).await.into_iter().map(|(a, _)| a).collect();
    for want in ["tesla-account-paused", "tesla-account-resumed", "tesla-account-changed"] {
        assert!(actions.iter().any(|a| a == want), "{want} in {actions:?}");
    }

    // how often it asks: slower than the defaults, never faster than the floors
    let tbase = "/api/v1/integrations/tesla";
    let r = admin.patch(tbase, json!({ "version": 1, "poll": { "idle_ms": 120000 } })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    for (field, value) in
        [("driving_ms", 2499), ("charging_ms", 4999), ("idle_ms", 59_999), ("list_ms", 29_999), ("idle_ms", 3_600_001)]
    {
        let r = admin
            .patch(tbase, json!({ "version": 1, "poll": { field: value }, "confirm_password": ADMIN_PASSWORD }))
            .await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{field} {value}");
        let fields = r.json()["error"]["fields"].clone();
        assert!(fields.get(format!("poll.{field}")).is_some(), "{fields}");
    }
    for bad in [
        json!("often"),
        json!({ "driving_ms": "2.5" }),
        json!({ "fast": 1 }),
        json!({ "driving_ms": 2500.5 }),
        json!({ "daily_cap": 3000 }),
    ] {
        let r = admin.patch(tbase, json!({ "version": 1, "poll": bad, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!((r.status, r.code().as_deref()), (400, Some("bad_input")), "{bad}");
    }
    assert_eq!(w.svc.cadence(), tesla::Intervals::DEFAULT.cadence(), "nothing changed");
    let slower = json!({ "driving_ms": 5000, "charging_ms": 10000, "idle_ms": 120000, "list_ms": 60000 });
    let r = admin.patch(tbase, json!({ "version": 1, "poll": slower, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["poll"].clone(), r.json()["version"].clone()), (slower.clone(), json!(2)));
    let want = tesla::Intervals { driving_ms: 5000, charging_ms: 10_000, idle_ms: 120_000, list_ms: 60_000 };
    assert_eq!(w.svc.cadence(), want.cadence());
    // the floors themselves are taken, one field at a time
    let r = admin
        .patch(tbase, json!({ "version": 2, "poll": { "driving_ms": 2500 }, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        (r.json()["poll"]["driving_ms"].clone(), r.json()["poll"]["idle_ms"].clone()),
        (json!(2500), json!(120000))
    );
    let want = tesla::Intervals { driving_ms: 2500, ..want };
    // kept: what a server started again over the same data reads
    assert_eq!(web::resources::tesla::options(&w.engine).cadence, want.cadence());
    assert_eq!(web::resources::tesla::load_settings(&w.engine).intervals(), want);
    let r = admin
        .patch(tbase, json!({ "version": 1, "poll": { "idle_ms": 90000 }, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("stale_version")));
    let audit = audit_actions(&mut admin).await;
    let (_, d) = audit.iter().find(|(a, _)| a == "tesla-poll-changed").expect("audited");
    assert!(d.to_string().contains("driving every 2.5 s"), "{d}");

    // Tesla stops taking the sign-in: a notice for admins, not for a watch account
    w.svc
        .store()
        .update(&a.id, None, |acc, _| {
            acc.state = AccountState::SignInNeeded;
            acc.last_error =
                Some(tesla::ErrorInfo { code: "sign_in_needed".into(), message: "sign in again".into(), at_ms: 5 });
        })
        .unwrap();
    let n = admin.get("/api/v1/notices").await.json();
    let codes: Vec<&str> = n["items"].as_array().unwrap().iter().filter_map(|i| i["code"].as_str()).collect();
    assert!(codes.contains(&"tesla_sign_in_needed"), "{codes:?}");
    let n = watch.get("/api/v1/notices").await.json();
    assert!(!n["items"].as_array().unwrap().iter().any(|i| i["code"] == "tesla_sign_in_needed"));
    assert_eq!(admin.get(&base).await.json()["status"], "sign_in_needed");
    let h = admin.get("/api/v1/system/health").await;
    assert_eq!(h.status, 200, "{}", h.text());
    assert_eq!(h.json()["tesla"]["accounts"], 1);
    assert_eq!(h.json()["tesla"]["last_error"]["code"], "sign_in_needed");

    // removed: the tokens go, the account is gone
    let r = admin.delete(&base, json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.delete(&base, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json(), json!({ "deleted": true, "id": a.id }));
    assert_eq!(admin.get(&base).await.code().as_deref(), Some("no_such_tesla_account"));
    assert!(w.svc.store().credentials(&a.id).is_err());
    assert!(audit_actions(&mut admin).await.iter().any(|(a, _)| a == "tesla-account-removed"));
    // and still nothing went out
    assert_eq!(w.svc.clients_built(), 0);
    assert!(w.seen.lock().unwrap().is_empty());
}

/// A vehicle matched by its whole VIN (as the poller does it: [`tesla::Sink::car_for_vin`]) reads as any matched
/// vehicle, and its audit entry, in the server's name, is about its car alone: an admin of another car sees neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_vehicle_matched_by_its_vin_is_audited_in_the_servers_name_and_seen_only_by_its_cars_admins() {
    const VIN: &str = "5YJ3E1EA0PF000321";
    let w = world().await;
    let mut admin = w.s.admin().await;
    // the engine knows the car's whole VIN from an import (made up): the poller's sink names that car, and no other
    let tag = engine::rehome::vin_tag(w.engine.db(), &import::FullVin::new(VIN));
    engine::rehome::add_vin_tag(w.engine.db(), w.car, &tag).unwrap();
    let sink = engine::TeslaSink::new(w.engine.clone());
    assert_eq!(tesla::Sink::car_for_vin(&sink, &tesla::FullVin::new(VIN)), Some(w.car));
    assert_eq!(tesla::Sink::car_for_vin(&sink, &tesla::FullVin::new("5YJ3E1EA0PF000999")), None, "prefix alone");
    let other = w
        .engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("7SAYGDEE0PF".into()),
            model: Some('Y'),
            year: Some(2023),
            display_name: Some("Made-up why".into()),
        })
        .unwrap();

    // matched as the poller matches it, then told to the web side's hook
    let a = seed(&w);
    let car = w.car;
    let (a, ()) =
        w.svc.store().update(&a.id, None, |x, _| x.cars[0].matched = Some(tesla::Match::Car { car })).unwrap();
    let hook =
        web::resources::tesla::auto_match_hook(&w.engine, w.s.app.accounts.audit().clone(), w.s.app.web_writes.clone());
    hook(&a, &a.cars[0]);
    // (a vehicle not matched to a car leaves no entry)
    let mut left = a.cars[0].clone();
    left.matched = Some(tesla::Match::LeaveOut);
    hook(&a, &left);
    assert_eq!(w.s.app.web_writes.ended(std::time::Duration::from_secs(5)).await, 0);

    let entries = audit_actions(&mut admin).await;
    let m: Vec<&Value> = entries.iter().filter(|(x, _)| x == "tesla-car-matched").map(|(_, e)| e).collect();
    assert_eq!(m.len(), 1, "{entries:?}");
    assert_eq!(m[0]["car"], format!("c{}", w.car));
    assert!(m[0]["account"].is_null(), "in the server's name: {}", m[0]);
    assert!(m[0].to_string().contains("automatically by its VIN"), "{}", m[0]);
    let cars = admin.get(&format!("/api/v1/integrations/tesla/accounts/{}/cars", a.id)).await;
    assert_eq!(cars.json()["items"][0]["match"], format!("c{}", w.car));

    // the admin of that car sees the vehicle and the entry
    let mut mine = w.s.admin_of(&mut admin, &[w.car]).await;
    let r = mine.get("/api/v1/audit?limit=200").await;
    assert!(r.json()["items"].as_array().unwrap().iter().any(|e| e["action"] == "tesla-car-matched"), "{}", r.text());
    assert_eq!(mine.get(&format!("/api/v1/integrations/tesla/accounts/{}", a.id)).await.status, 200);
    // the admin of another car: the account is as one that does not exist, the entry is not theirs
    let mut theirs = w.s.admin_named(&mut admin, "fleet-other", &[other]).await;
    let r = theirs.get(&format!("/api/v1/integrations/tesla/accounts/{}", a.id)).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_tesla_account")));
    let r = theirs.get("/api/v1/audit?limit=200").await;
    assert!(!r.json()["items"].as_array().unwrap().iter().any(|e| e["action"] == "tesla-car-matched"), "{}", r.text());
    assert!(!r.text().contains(VIN) && !r.text().contains("000321"), "no whole VIN anywhere");
}

#[tokio::test]
async fn settings_saved_before_the_intervals_still_read() {
    let w = world().await;
    let e = &w.engine;
    // a pace word saved by an older server: gentle stays slower, invoices stay on
    e.db().set_setting("tesla", json!({ "poll": "gentle", "invoices": true, "version": 4 })).unwrap();
    let s = web::resources::tesla::load_settings(e);
    assert_eq!((s.invoices, s.version), (true, 4));
    let i = s.intervals();
    assert_eq!((i.driving_ms, i.charging_ms, i.idle_ms, i.list_ms), (60_000, 120_000, 300_000, 120_000));
    for word in ["often", "normal"] {
        e.db().set_setting("tesla", json!({ "poll": word, "version": 2 })).unwrap();
        assert_eq!(web::resources::tesla::load_settings(e).intervals(), tesla::Intervals::DEFAULT, "{word}");
    }
    // a value saved under a floor (by hand) is read at the floor
    e.db().set_setting("tesla", json!({ "intervals": { "driving_ms": 500, "list_ms": 1000 }, "version": 3 })).unwrap();
    let i = web::resources::tesla::load_settings(e).intervals();
    assert_eq!((i.driving_ms, i.list_ms, i.idle_ms), (2500, 30_000, 60_000));
    // what is saved now holds the intervals, not the word
    let mut admin = w.s.admin().await;
    let v = admin.get("/api/v1/integrations/tesla").await.json()["version"].clone();
    let r = admin
        .patch(
            "/api/v1/integrations/tesla",
            json!({ "version": v, "poll": { "idle_ms": 600000 }, "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let saved = e.db().setting("tesla").unwrap().unwrap();
    assert_eq!(saved["intervals"]["idle_ms"], 600_000);
    assert!(saved.get("poll").is_none(), "{saved}");
}

/// An account seeded with `cars` (vehicle id, VIN prefix, name, match), as if it had been added and checked.
fn seed_with(
    w: &World,
    label: &str,
    state: AccountState,
    cars: &[(&str, &str, &str, Option<tesla::Match>)],
) -> Account {
    let account = Account {
        id: String::new(),
        label: label.into(),
        region: Region::Global,
        redirect: tesla::Redirect::App,
        added_ms: 1_800_000_000_000,
        version: 0,
        paused: false,
        location: Location::default(),
        state,
        last_ok_ms: Some(1_800_000_000_000),
        last_error: None,
        cars: cars
            .iter()
            .enumerate()
            .map(|(i, (vehicle, prefix, name, matched))| AccountCar {
                vehicle: (*vehicle).into(),
                tesla_id: format!("{}", 2001 + i),
                tesla_vehicle_id: Some(format!("{}", 601 + i)),
                vin_prefix: Some((*prefix).into()),
                vin_tag: Some(format!("made-up-tag-{i}")),
                model: Some('Y'),
                year: Some(2024),
                display_name: Some((*name).into()),
                matched: *matched,
            })
            .collect(),
    };
    let creds = Credentials { refresh: Secret::new(TOKEN), access: None, access_expires_ms: 0 };
    w.svc.store().add(account, &creds).unwrap()
}

/// An admin limited to some cars sees only the Tesla accounts and vehicles of cars they see, and nothing of a hidden
/// car (its vehicle, VIN prefix, name, id, how many there are, the accounts' activity); an account of hidden cars only
/// answers as one that does not exist; account-wide changes are for an admin who sees every car; a match touches
/// only their own vehicles, with their own cars.
#[tokio::test]
async fn an_admin_of_some_cars_sees_only_their_cars_tesla_accounts_and_vehicles() {
    let w = world().await;
    let mine = w.car;
    let hidden = w
        .engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("7SAYGDEE1PF".into()),
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Hidden Y".into()),
        })
        .unwrap();
    let car = |c: CarId| tesla::Match::Car { car: c };
    // one account with a vehicle of each car and one not matched yet; one of the hidden car only (in trouble)
    let both = seed_with(
        &w,
        "Shared account",
        AccountState::Ok,
        &[
            ("tv1", PREFIX, "Mine three", Some(car(mine))),
            ("tv2", "7SAYGDEE1PF", "Hidden Y", Some(car(hidden))),
            ("tv3", "LRWYGCEK0PC", "Unmatched S", None),
        ],
    );
    let other = seed_with(
        &w,
        "Other family",
        AccountState::SignInNeeded,
        &[("tv1", "7SAYGDEE1PF", "Their Y", Some(car(hidden)))],
    );
    let mut admin = w.s.admin().await;
    let mut some = w.s.admin_of(&mut admin, &[mine]).await;
    let hid = format!("c{hidden}");
    let leaks = |r: &web::testkit::Res| {
        let t = r.text();
        for s in ["7SAYGDEE1PF", "LRWYGCEK0PC", "Hidden Y", "Unmatched S", "Their Y", "Other family", "tv2", "tv3"] {
            assert!(!t.contains(s), "{s} in {t}");
        }
        assert!(!t.contains(&format!("\"{hid}\"")), "the hidden car's id in {t}");
        assert!(!t.contains(&other.id), "the other account's id in {t}");
    };

    // the admin of every car: both accounts, every vehicle, the input's activity
    let o = admin.get("/api/v1/integrations/tesla").await.json();
    assert_eq!((o["accounts"].clone(), o["cars"].clone()), (json!(2), json!(3)));
    assert!(o["polls_today"].is_number() && o["clients_built"].is_number(), "{o}");
    let all = admin.get("/api/v1/integrations/tesla/accounts").await.json();
    assert_eq!(all["items"].as_array().unwrap().len(), 2);
    assert_eq!(all["items"][0]["cars"].as_array().unwrap().len(), 3);
    let n = admin.get("/api/v1/notices").await;
    assert!(n.text().contains("tesla_sign_in_needed"), "{}", n.text());

    // the admin of one car: the shared account with their vehicle alone, none of its activity
    let r = some.get("/api/v1/integrations/tesla").await;
    assert_eq!(r.status, 200, "{}", r.text());
    leaks(&r);
    let o = r.json();
    assert_eq!((o["enabled"].clone(), o["accounts"].clone(), o["cars"].clone()), (json!(true), json!(1), json!(1)));
    for k in ["polls_today", "rate_limited_until_ms", "last_error", "clients_built", "invoices"] {
        assert_eq!(o[k], Value::Null, "{k}");
    }
    let r = some.get("/api/v1/integrations/tesla/accounts").await;
    leaks(&r);
    let items = r.json()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["id"], both.id.as_str());
    assert_eq!(items[0]["cars"], json!([items[0]["cars"][0].clone()]));
    assert_eq!(
        (items[0]["cars"][0]["vehicle"].clone(), items[0]["cars"][0]["match"].clone()),
        (json!("tv1"), json!(format!("c{mine}")))
    );
    for k in ["last_ok_ms", "last_error", "polls_today", "rate_limited_until_ms"] {
        assert_eq!(items[0][k], Value::Null, "{k}");
    }
    let r = some.get(&format!("/api/v1/integrations/tesla/accounts/{}", both.id)).await;
    assert_eq!(r.status, 200);
    leaks(&r);
    let r = some.get(&format!("/api/v1/integrations/tesla/accounts/{}/cars", both.id)).await;
    leaks(&r);
    assert_eq!(r.json()["items"].as_array().unwrap().len(), 1);
    for path in
        ["/api/v1/integrations/tesla/status", "/api/v1/integrations/tesla/accounts?format=csv", "/api/v1/notices"]
    {
        let r = some.get(path).await;
        assert_eq!(r.status, 200, "{path}");
        leaks(&r);
        assert!(!r.text().contains("tesla_sign_in_needed"), "{path}");
    }
    // an account of hidden cars only: as one that does not exist, for every route
    let missing = some.get("/api/v1/integrations/tesla/accounts/ta99").await;
    assert_eq!((missing.status, missing.code().as_deref()), (404, Some("no_such_tesla_account")));
    for (m, path) in [
        ("GET", format!("/api/v1/integrations/tesla/accounts/{}", other.id)),
        ("GET", format!("/api/v1/integrations/tesla/accounts/{}/cars", other.id)),
        ("PATCH", format!("/api/v1/integrations/tesla/accounts/{}", other.id)),
        ("DELETE", format!("/api/v1/integrations/tesla/accounts/{}", other.id)),
        ("PUT", format!("/api/v1/integrations/tesla/accounts/{}/cars", other.id)),
    ] {
        let pw = "a long enough password here";
        let r = match m {
            "GET" => some.get(&path).await,
            "PATCH" => some.patch(&path, json!({ "version": 1, "paused": true, "confirm_password": pw })).await,
            "DELETE" => some.delete(&path, json!({ "confirm_password": pw })).await,
            _ => some.put(&path, json!({ "version": 1, "items": [] })).await,
        };
        assert_eq!((r.status, r.json()), (404, missing.json()), "{m} {path}");
    }
    // account-wide changes: for an admin who sees every car (the account reads cars they do not see)
    let pw = "a long enough password here";
    for (m, path, body) in [
        (
            "PATCH",
            format!("/api/v1/integrations/tesla/accounts/{}", both.id),
            json!({ "version": both.version, "paused": true, "confirm_password": pw }),
        ),
        ("DELETE", format!("/api/v1/integrations/tesla/accounts/{}", both.id), json!({ "confirm_password": pw })),
        (
            "POST",
            "/api/v1/integrations/tesla/accounts".to_string(),
            json!({ "refresh_token": "made-up-refresh-token-0002", "confirm_password": pw }),
        ),
        ("POST", "/api/v1/integrations/tesla/sign-in".to_string(), json!({ "region": "global" })),
        (
            "POST",
            "/api/v1/integrations/tesla/sign-in/si1".to_string(),
            json!({ "pasted_url": "https://auth.tesla.com/void/callback?code=x", "confirm_password": pw }),
        ),
        (
            "PATCH",
            "/api/v1/integrations/tesla".to_string(),
            json!({ "version": 1, "poll": { "idle_ms": 120000 }, "confirm_password": pw }),
        ),
    ] {
        let r = match m {
            "PATCH" => some.patch(&path, body).await,
            "DELETE" => some.delete(&path, body).await,
            _ => some.post(&path, body).await,
        };
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{m} {path}: {}", r.text());
    }
    assert!(w.svc.account(&both.id).is_ok_and(|a| !a.paused));
    // the matches: only their vehicle, only to their car or out; never a hidden one, a hidden car or a new car
    let cars = format!("/api/v1/integrations/tesla/accounts/{}/cars", both.id);
    for item in [
        json!({ "vehicle": "tv2", "match": null }),
        json!({ "vehicle": "tv3", "match": format!("c{mine}") }),
        json!({ "vehicle": "tv1", "match": hid }),
        json!({ "vehicle": "tv1", "match": "new" }),
    ] {
        let r = some.put(&cars, json!({ "version": both.version, "items": [item.clone()] })).await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{item}: {}", r.text());
        leaks(&r);
    }
    let r = some
        .put(&cars, json!({ "version": both.version, "items": [{ "vehicle": "tv1", "match": "leave_out" }] }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    leaks(&r);
    assert_eq!(r.json()["items"], json!([]), "their vehicle left out: none of the account's they may know of");
    let a = w.svc.account(&both.id).unwrap();
    assert_eq!(
        a.cars.iter().map(|c| c.matched).collect::<Vec<_>>(),
        [Some(tesla::Match::LeaveOut), Some(car(hidden)), None]
    );
    // and the account is no longer theirs to see
    let r = some.get(&format!("/api/v1/integrations/tesla/accounts/{}", both.id)).await;
    assert_eq!(r.status, 404);
    let o = some.get("/api/v1/integrations/tesla").await.json();
    assert_eq!((o["enabled"].clone(), o["accounts"].clone(), o["hosts"].clone()), (json!(false), json!(0), json!([])));
    // the admin of every car still sees it all
    assert_eq!(admin.get("/api/v1/integrations/tesla/accounts").await.json()["items"].as_array().unwrap().len(), 2);

    // the audit log: their own car's entries, never an entry about another car or about an account that reads cars
    // they may not see (the admin of every car reads them all)
    let r = admin
        .put(
            &format!("/api/v1/integrations/tesla/accounts/{}/cars", other.id),
            json!({ "version": w.svc.account(&other.id).unwrap().version, "items": [{ "vehicle": "tv1", "match": "leave_out" }] }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let every: Vec<String> = audit_actions(&mut admin).await.into_iter().map(|x| x.0).collect();
    assert!(every.iter().filter(|a| *a == "tesla-car-matched").count() >= 2, "{every:?}");
    let r = some.get("/api/v1/audit?limit=200").await;
    assert_eq!(r.status, 200, "{}", r.text());
    leaks(&r);
    let seen = r.json()["items"].as_array().unwrap().clone();
    assert!(
        seen.iter().any(|e| e["action"] == "tesla-car-matched" && e["car"] == json!(format!("c{mine}"))),
        "{seen:?}"
    );
    for e in &seen {
        assert!(e["car"].is_null() || e["car"] == json!(format!("c{mine}")), "{e}");
        if e["car"].is_null() {
            assert!(["sign-ins", "accounts", "settings"].contains(&e["group"].as_str().unwrap()), "{e}");
        }
        // an account's entry says only what it was (it could name and count the cars that account sees)
        if e["group"] == "accounts" {
            assert!(!e["summary"].as_str().unwrap().contains("car"), "{e}");
        }
    }

    // the connections overview, the server's health and its network: nothing of the Tesla accounts for them
    let o = admin.get("/api/v1/integrations/overview").await.json();
    assert!(o["connections"].as_array().unwrap().iter().any(|c| c["kind"] == "tesla"), "{o}");
    let r = some.get("/api/v1/integrations/overview").await;
    assert_eq!(r.status, 200, "{}", r.text());
    leaks(&r);
    let ov = r.json();
    let kinds: Vec<&str> = ov["connections"].as_array().unwrap().iter().map(|c| c["kind"].as_str().unwrap()).collect();
    assert!(kinds.iter().all(|k| ["smo", "tiles", "geocoding", "release_check"].contains(k)), "{kinds:?}");
    for c in r.json()["connections"].as_array().unwrap() {
        assert!(c["car"].is_null() || c["car"] == json!(format!("c{mine}")), "{c}");
    }
    let h = admin.get("/api/v1/system/health").await.json();
    assert_eq!(h["tesla"]["accounts"], 2, "{h}");
    let r = some.get("/api/v1/system/health").await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        (r.json()["tesla"].clone(), r.json()["teslafi"].clone(), r.json()["teslamate_local"].clone()),
        (Value::Null, Value::Null, Value::Null)
    );
    // nor the data's counts, the engine's work or the caches, which are of every car
    let hj = r.json();
    assert_eq!(
        (hj["db"].clone(), hj["timings_ms"].clone(), hj["ingest"]["cached_cars"].clone()),
        (Value::Null, Value::Null, Value::Null)
    );
    assert!(hj["engine"].as_object().unwrap().values().all(Value::is_null), "{hj}");
    assert!(!h["db"].is_null() && !h["engine"]["queued"].is_null(), "{h}");
    // (the fast path's merges, where their time went: for an account that sees every car, nulled with `live` above)
    for part in ["lock_wait", "now_times", "through_wait", "set_now", "off_can"] {
        let p = &h["engine"]["live"]["merge"][part];
        assert!(["n", "total_us", "max_us"].iter().all(|k| p[k].is_u64()), "{part}: {h}");
    }
    // (and its sends', and the forwarding of the engine's events: nulled with the rest of `engine` above)
    for part in ["store_wait", "store_held", "view", "emit"] {
        let p = &h["engine"]["live"]["send"][part];
        assert!(["n", "total_us", "max_us"].iter().all(|k| p[k].is_u64()), "{part}: {h}");
    }
    assert!(h["engine"]["live"]["send"]["store_held_by_read"].is_object(), "{h}");
    // (the build's work inside the sends, each step of a log to the live stream, the CPU and wall time of each piece
    // of the fast path's work, the readings let go unused: every car's, nulled with `live` above)
    let live = &h["engine"]["live"];
    assert!(live["send"]["build_decoded"].is_u64() && live["send"]["build_written"].is_u64(), "{h}");
    for step in [
        "told",
        "drained",
        "merge_started",
        "decode_started",
        "decoded",
        "merged",
        "send_started",
        "view",
        "emitted",
        "total",
    ] {
        let p = &live["log_stages"][step];
        assert!(["n", "total_us", "max_us"].iter().all(|k| p[k].is_u64()), "{step}: {h}");
        assert_eq!(p["hist"].as_array().map(Vec::len), Some(16), "{step}: {h}");
    }
    for turn in ["turn_cpu_us", "turn_wall_us"] {
        for piece in ["merge", "send"] {
            assert!(live[turn][piece]["n"].is_u64() && live[turn][piece]["total_us"].is_u64(), "{turn}: {h}");
        }
    }
    assert!(live["readings_evicted_unused"].is_u64() && live["logs_untimed"].is_u64(), "{h}");
    assert!(live["items_batched"].is_u64(), "{h}");
    // (and for the account that does not see every car, none of it: `engine.live` and `engine.lanes` null whole)
    assert_eq!((hj["engine"]["live"].clone(), hj["engine"]["lanes"].clone()), (Value::Null, Value::Null), "{hj}");
    assert!(h["engine"]["forward"]["lagged"].is_u64() && h["engine"]["forward"]["missed_events"].is_u64(), "{h}");
    // (the cars' lanes taking turns, every car's: nulled too)
    let lanes = &h["engine"]["lanes"];
    assert!(lanes["limit"].as_u64().is_some_and(|n| n >= 2), "{h}");
    assert!(["running", "waiting", "max_running"].iter().all(|k| lanes[k].is_u64()), "{h}");
    assert!(lanes["slot_wait"]["n"].is_u64() && lanes["live_first_wait"]["max_us"].is_u64(), "{h}");
    assert!(lanes["idle_limit"].as_u64().is_some_and(|n| n >= 2), "{h}");
    assert!(lanes["long_work_wait"]["n"].is_u64() && lanes["send_yield"]["max_us"].is_u64(), "{h}");
    // (the fast path's bursts and the places then, those given back, and background work's waits for them)
    assert!(lanes["burst"].is_boolean() && lanes["bursts"].is_u64() && lanes["given_back"].is_u64(), "{h}");
    assert!(lanes["burst_limit"].as_u64().is_some_and(|n| n >= 2) && lanes["burst_held_ms"].is_u64(), "{h}");
    // the full rebuild's status names their cars alone, idle with nothing counted
    let r = some.get("/api/v1/system/full-rebuild").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let fj = r.json();
    assert_eq!(
        (fj["state"].clone(), fj["cars"].clone(), fj["cars_done"].clone(), fj["cars_total"].clone()),
        (json!("idle"), json!([]), json!(0), json!(0)),
        "{fj}"
    );
    for c in fj["version"]["stale_cars"].as_array().unwrap() {
        assert_eq!(c, &json!(format!("c{mine}")), "{fj}");
    }
    assert!(!r.text().contains(&format!("\"{hid}\"")), "{fj}");
    // and they act on no run of every car
    for (m, body) in [
        ("POST", json!({ "confirm_password": "a long enough password here" })),
        ("PATCH", json!({ "when": "now" })),
        ("DELETE", json!({})),
    ] {
        let r = match m {
            "POST" => some.post("/api/v1/system/full-rebuild", body).await,
            "PATCH" => some.patch("/api/v1/system/full-rebuild", body).await,
            _ => some.delete("/api/v1/system/full-rebuild", body).await,
        };
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{m}: {}", r.text());
    }
    let n = admin.get("/api/v1/network").await.json();
    assert!(n["outbound"].as_array().unwrap().iter().any(|x| x["purpose"] == "tesla"), "{n}");
    let r = some.get("/api/v1/network").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mq = r.json()["outbound"].as_array().unwrap().iter().find(|x| x["purpose"] == "mqtt").cloned().unwrap();
    assert_eq!(mq["last_used_ms"], Value::Null, "when a car's values went out: {mq}");
    assert!(
        r.json()["outbound"].as_array().unwrap().iter().all(|x| ![
            "tesla",
            "teslafi",
            "teslamate_mqtt",
            "teslamate_db",
            "wall_connector"
        ]
        .contains(&x["purpose"].as_str().unwrap_or(""))),
        "{}",
        r.text()
    );
}

/// "Pull now" and "Wake and read": an admin of the car (some cars too), the car named when the account reads more
/// than one; a hidden car or an account of hidden cars as one that does not exist; `409 not_reading` while the
/// account is not read; a watch account never. Nothing is asked of Tesla here (the input is not started).
#[tokio::test]
async fn pull_now_is_for_an_admin_of_the_car_and_says_when_it_is_not_read() {
    let w = world().await;
    let mine = w.car;
    let hidden = w
        .engine
        .api_new_car(&tesla::NewCar {
            vin_prefix: Some("7SAYGDEE1PF".into()),
            model: Some('Y'),
            year: Some(2024),
            display_name: Some("Hidden Y".into()),
        })
        .unwrap();
    let car = |c: CarId| tesla::Match::Car { car: c };
    let both = seed_with(
        &w,
        "Shared account",
        AccountState::Ok,
        &[("tv1", PREFIX, "Mine three", Some(car(mine))), ("tv2", "7SAYGDEE1PF", "Hidden Y", Some(car(hidden)))],
    );
    let theirs = [("tv1", "7SAYGDEE1PF", "Their Y", Some(car(hidden)))];
    let other = seed_with(&w, "Other family", AccountState::Ok, &theirs);
    let mut admin = w.s.admin().await;
    let mut some = w.s.admin_of(&mut admin, &[mine]).await;
    let pull = |id: &str| format!("/api/v1/integrations/tesla/accounts/{id}/pull");
    let code = |r: &web::testkit::Res| (r.status, r.code());

    // the input is not started: the car is not read now
    let r = admin.post(&pull(&both.id), json!({ "car": format!("c{mine}") })).await;
    assert_eq!(code(&r), (409, Some("not_reading".into())), "{}", r.text());
    let r = admin.post(&pull(&both.id), json!({ "car": format!("c{mine}"), "wake": true })).await;
    assert_eq!(code(&r), (409, Some("not_reading".into())), "{}", r.text());
    // two cars: which one is asked for; an unknown field
    let r = admin.post(&pull(&both.id), json!({})).await;
    assert_eq!(code(&r), (422, Some("invalid".into())), "{}", r.text());
    let r = admin.post(&pull(&both.id), json!({ "car": format!("c{mine}"), "now": true })).await;
    assert_eq!(r.status, 400, "{}", r.text());
    let r = admin.post(&pull("ta99"), json!({})).await;
    assert_eq!(code(&r), (404, Some("no_such_tesla_account".into())));

    // an admin of one car: their car (the only one they see, so it need not be named)
    let r = some.post(&pull(&both.id), json!({})).await;
    assert_eq!(code(&r), (409, Some("not_reading".into())), "{}", r.text());
    // the hidden car as a car the account does not have; the account of hidden cars as one that does not exist
    let r = some.post(&pull(&both.id), json!({ "car": format!("c{hidden}"), "wake": true })).await;
    assert_eq!(code(&r), (422, Some("invalid".into())), "{}", r.text());
    assert!(!r.text().contains("Hidden Y"));
    let r = some.post(&pull(&other.id), json!({})).await;
    assert_eq!(code(&r), (404, Some("no_such_tesla_account".into())), "{}", r.text());

    // a watch account: never
    let mut watch = w.s.watch(&mut admin, &[mine]).await;
    let r = watch.post(&pull(&both.id), json!({})).await;
    assert_eq!(code(&r), (403, Some("not_allowed".into())));

    // nothing was asked of Tesla, and no wake was written down
    assert!(w.seen.lock().unwrap().is_empty());
    assert!(!audit_actions(&mut admin).await.iter().any(|(a, _)| a == "tesla-car-woken"));
}

/// The car's Live inputs (`/cars/{car}/now` `inputs`) list the Tesla API only while an account not paused has a
/// vehicle matched to the car: the account paused or removed, it drops out at once (the Tesla API's old data stays the
/// car's history); matched and not paused, it is listed with its day-old time, however long the car slept.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_inputs_list_the_tesla_api_only_while_its_account_reads_the_car() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    // the car's newest Tesla API data, a made-up day before
    let day_ago = w.s.app.now().saturating_sub(86_400_000);
    let m = engine::records::CarMeta { api_last_ms: Some(day_ago), ..Default::default() };
    engine::records::put_car_meta(w.engine.db(), w.car, &m).unwrap();
    w.engine.set_inputs_set_up(web::resources::fleet::inputs_set_up(&w.s.app));
    let now = format!("/api/v1/cars/c{}/now", w.car);
    let listed = |r: &web::testkit::Res| -> Vec<(String, Value)> {
        r.json()["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| (i["kind"].as_str().unwrap().to_string(), i["last_ms"].clone()))
            .collect()
    };
    // no account: not listed, though it sent the car's data once
    let r = admin.get(&now).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(listed(&r).is_empty(), "{:?}", listed(&r));
    // an account with the vehicle matched to the car: listed, with its old time
    let a = seed(&w);
    let base = format!("/api/v1/integrations/tesla/accounts/{}", a.id);
    let r = admin
        .put(
            &format!("{base}/cars"),
            json!({ "version": a.version, "items": [{ "vehicle": "tv1", "match": format!("c{}", w.car) }] }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(listed(&admin.get(&now).await), [("tesla_api".to_string(), json!(day_ago))]);
    // paused: gone at once
    let v = admin.get(&base).await.json()["version"].as_u64().unwrap();
    let r = admin.patch(&base, json!({ "version": v, "paused": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.get(&now).await;
    assert!(listed(&r).is_empty(), "{:?}", listed(&r));
    // resumed: back
    let v = admin.get(&base).await.json()["version"].as_u64().unwrap();
    let r = admin.patch(&base, json!({ "version": v, "paused": false, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(listed(&admin.get(&now).await), [("tesla_api".to_string(), json!(day_ago))]);
    // removed: gone at once, the history's time kept
    let r = admin.delete(&base, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let r = admin.get(&now).await;
    assert!(listed(&r).is_empty(), "{:?}", listed(&r));
    assert_eq!(engine::records::car_meta(w.engine.db(), w.car).unwrap().api_last_ms, Some(day_ago));
}
