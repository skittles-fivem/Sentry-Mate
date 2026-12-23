#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The TeslaFi input's routes through the real router (web::testkit): admin only (reads too), the password asked
//! again, audit entries, the error codes, the notice for a refused token, the `/network` and `/system/health` parts,
//! and that no answer or audit entry ever holds the token. Nothing here reaches TeslaFi: the service's proxy is a
//! listener on this machine that writes down where the server wanted to go and closes, so adding a token fails as
//! `teslafi_unreachable` after showing its host. Every name, token and VIN prefix is made up.

use engine::Engine;
use model::CarId;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use teslafi::{Account, AccountCar, AccountState, Secret};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use web::resources::teslafi::TeslafiService;
use web::testkit::{ADMIN_PASSWORD, Client, TestServer};

const TOKEN: &str = "0000madeup0000aaaabbbbccccdddd";
const PREFIX: &str = "5YJ3E1EA0PF";

struct EngineCars(db::Db);

impl web::CarDirectory for EngineCars {
    fn exists(&self, car: CarId) -> bool {
        self.0.car(car).ok().flatten().is_some()
    }
}

struct World {
    s: TestServer,
    svc: Arc<TeslafiService>,
    car: CarId,
    seen: Arc<Mutex<Vec<String>>>,
    _engine: Engine,
    _dir: tempfile::TempDir,
}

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
                let text = String::from_utf8_lossy(&buf).to_string();
                s3.lock().unwrap().push(text);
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
        .api_new_car_for(
            &tesla::NewCar {
                vin_prefix: Some(PREFIX.into()),
                model: Some('3'),
                year: Some(2023),
                display_name: Some("Made-up car".into()),
            },
            model::Input::TeslafiApi,
        )
        .unwrap();
    let (port, seen) = fake_proxy().await;
    let mut opts = web::resources::teslafi::options(&engine);
    opts.proxy = tesla::Proxy::parse(&format!("http://127.0.0.1:{port}"));
    let svc = Arc::new(teslafi::Service::new(&data, v, Arc::new(engine::TeslafiSink::new(engine.clone())), opts));
    let (e2, d2, s2) = (engine.clone(), db.clone(), svc.clone());
    let s = TestServer::start_with(move |b| b.cars(Arc::new(EngineCars(d2))).service(Arc::new(e2)).service(s2)).await;
    World { s, svc, car, seen, _engine: engine, _dir: dir }
}

/// An account as if it had been added and checked: one car, not matched yet.
fn seed(w: &World) -> Account {
    let account = Account {
        id: String::new(),
        label: "Made-up TeslaFi".into(),
        added_ms: 1_800_000_000_000,
        version: 0,
        paused: false,
        time_zone: Some("America/Chicago".into()),
        state: AccountState::Ok,
        last_ok_ms: Some(1_800_000_000_000),
        last_error: None,
        cars: vec![AccountCar {
            vehicle: "fv1".into(),
            vin_prefix: Some(PREFIX.into()),
            vin_tag: Some("made-up-tag".into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up car".into()),
            matched: None,
        }],
    };
    w.svc.store().add(account, &Secret::new(TOKEN)).unwrap()
}

fn clean(r: &web::testkit::Res) {
    let t = r.text();
    assert!(!t.contains(TOKEN), "the token in an answer: {t}");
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

/// A TeslaFi car matched by its whole VIN (as the poller does it) leaves a `teslafi-car-matched` entry in the server's
/// name about its car alone: an admin of another car sees neither the account nor the entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_car_matched_by_its_vin_is_audited_in_the_servers_name_and_seen_only_by_its_cars_admins() {
    const VIN: &str = "5YJ3E1EA0PF000321";
    let w = world().await;
    let mut admin = w.s.admin().await;
    let e = &w._engine;
    // the engine knows the car's whole VIN from an import (made up): the sink names that car, a prefix alone none
    let tag = engine::rehome::vin_tag(e.db(), &import::FullVin::new(VIN));
    engine::rehome::add_vin_tag(e.db(), w.car, &tag).unwrap();
    let sink = engine::TeslafiSink::new(e.clone());
    assert_eq!(teslafi::Sink::car_for_vin(&sink, &tesla::FullVin::new(VIN)), Some(w.car));
    assert_eq!(teslafi::Sink::car_for_vin(&sink, &tesla::FullVin::new("5YJ3E1EA0PF000999")), None);
    let other = e
        .api_new_car_for(
            &tesla::NewCar {
                vin_prefix: Some("7SAYGDEE0PF".into()),
                model: Some('Y'),
                year: Some(2023),
                display_name: Some("Made-up why".into()),
            },
            model::Input::TeslafiApi,
        )
        .unwrap();

    let a = seed(&w);
    let car = w.car;
    let (a, ()) =
        w.svc.store().update(&a.id, None, None, |x| x.cars[0].matched = Some(teslafi::Match::Car { car })).unwrap();
    let (audit, writes) = (w.s.app.accounts.audit().clone(), w.s.app.web_writes.clone());
    let hook = web::resources::teslafi::auto_match_hook(e, audit, writes);
    hook(&a, &a.cars[0]);
    assert_eq!(w.s.app.web_writes.ended(std::time::Duration::from_secs(5)).await, 0);

    let entries = audit_actions(&mut admin).await;
    let m: Vec<&Value> = entries.iter().filter(|(x, _)| x == "teslafi-car-matched").map(|(_, e)| e).collect();
    assert_eq!(m.len(), 1, "{entries:?}");
    assert_eq!(m[0]["car"], format!("c{}", w.car));
    assert!(m[0]["account"].is_null(), "in the server's name: {}", m[0]);
    assert!(m[0].to_string().contains("automatically by its VIN"), "{}", m[0]);

    let mut mine = w.s.admin_of(&mut admin, &[w.car]).await;
    let matched = |r: &web::testkit::Res| {
        r.json()["items"].as_array().unwrap().iter().any(|e| e["action"] == "teslafi-car-matched")
    };
    let r = mine.get("/api/v1/audit?limit=200").await;
    assert!(matched(&r), "{}", r.text());
    let mut theirs = w.s.admin_named(&mut admin, "fleet-other", &[other]).await;
    let r = theirs.get(&format!("/api/v1/integrations/teslafi/accounts/{}", a.id)).await;
    assert_eq!((r.status, r.code().as_deref()), (404, Some("no_such_teslafi_account")));
    let r = theirs.get("/api/v1/audit?limit=200").await;
    assert!(!matched(&r), "{}", r.text());
    assert!(!r.text().contains("000321"), "no whole VIN anywhere");
}

#[tokio::test]
async fn off_until_a_token_admin_only_and_only_teslafis_host() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let o = admin.get("/api/v1/integrations/teslafi").await;
    assert_eq!(o.status, 200, "{}", o.text());
    let o = o.json();
    assert_eq!((o["enabled"].clone(), o["accounts"].clone(), o["hosts"].clone()), (json!(false), json!(0), json!([])));
    assert_eq!((o["clients_built"].clone(), o["polls"]["driving_s"].clone()), (json!(0), json!(60)));
    let net = admin.get("/api/v1/network").await.json();
    let row = net["outbound"].as_array().unwrap().iter().find(|r| r["purpose"] == "teslafi").cloned().unwrap();
    assert_eq!((row["host"].clone(), row["enabled"].clone()), (json!("www.teslafi.com"), json!(false)));
    assert_eq!(admin.get("/api/v1/system/health").await.json()["teslafi"]["accounts"], 0);

    // a watch account reads nothing of it and changes nothing
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    for path in
        ["/api/v1/integrations/teslafi", "/api/v1/integrations/teslafi/accounts", "/api/v1/integrations/teslafi/status"]
    {
        let r = watch.get(path).await;
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{path}");
    }
    let r =
        watch.post("/api/v1/integrations/teslafi/accounts", json!({ "token": TOKEN, "confirm_password": "x" })).await;
    assert_eq!(r.status, 403);
    assert_eq!(w.svc.clients_built(), 0);
    assert!(w.seen.lock().unwrap().is_empty(), "nothing connected before a token");

    // adding: the password first, a token that looks like one, a real time zone
    let add = "/api/v1/integrations/teslafi/accounts";
    let r = admin.post(add, json!({ "token": TOKEN })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.post(add, json!({ "token": "has space", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    let r =
        admin.post(add, json!({ "token": TOKEN, "time_zone": "Mars/Base", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    assert!(w.seen.lock().unwrap().is_empty());
    // checked with TeslaFi, through the owner's proxy, to TeslaFi's host alone: the token never in the clear
    let r = admin.post(add, json!({ "token": TOKEN, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (502, Some("teslafi_unreachable")), "{}", r.text());
    clean(&r);
    let seen = w.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("CONNECT www.teslafi.com:443 HTTP/1.1\r\n"), "{seen:?}");
    assert!(!seen[0].contains(TOKEN), "the token never goes to the proxy");
    assert!(w.svc.store().ids().is_empty(), "nothing kept");
    assert!(!audit_actions(&mut admin).await.iter().any(|(a, _)| a.starts_with("teslafi")));
}

#[tokio::test]
async fn accounts_cars_pause_notices_and_removal() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let a = seed(&w);
    let base = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let r = admin.get("/api/v1/integrations/teslafi/accounts").await;
    // the lists answer CSV as every list does, and no other format
    for list in ["accounts", "status"] {
        let csv = admin.get(&format!("/api/v1/integrations/teslafi/{list}?format=csv")).await;
        assert!(csv.header("content-type").unwrap_or("").starts_with("text/csv"), "{list}: {}", csv.text());
        assert_eq!(admin.get(&format!("/api/v1/integrations/teslafi/{list}?format=xml")).await.status, 400, "{list}");
    }
    assert_eq!(r.status, 200);
    clean(&r);
    let item = &r.json()["items"][0];
    assert_eq!((item["id"].clone(), item["status"].clone()), (json!("fa1"), json!("ok")));
    assert_eq!(item["hosts"], json!(["www.teslafi.com"]));
    assert_eq!(item["time_zone"], "America/Chicago");
    let car = &item["cars"][0];
    assert_eq!(
        (car["vehicle"].clone(), car["vin_prefix"].clone(), car["match"].clone()),
        (json!("fv1"), json!(PREFIX), Value::Null)
    );
    assert_eq!(car["suggested"], format!("c{}", w.car), "the one car with that VIN prefix is suggested");
    assert_eq!(
        admin.get("/api/v1/integrations/teslafi/accounts/fa99").await.code().as_deref(),
        Some("no_such_teslafi_account")
    );

    // an admin confirms the match
    let cars = format!("{base}/cars");
    // the admin session alone, no password asked again; a watch account is refused
    let mut watch = w.s.watch(&mut admin, &[w.car]).await;
    let r = watch
        .put(&cars, json!({ "version": a.version, "items": [{ "vehicle": "fv1", "match": format!("c{}", w.car) }] }))
        .await;
    assert_eq!(r.status, 403);
    let r = admin.put(&cars, json!({ "version": a.version, "items": [{ "vehicle": "fv9", "match": "new" }] })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    let r = admin
        .put(&cars, json!({ "version": a.version, "items": [{ "vehicle": "fv1", "match": format!("c{}", w.car) }] }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["items"][0]["match"], format!("c{}", w.car));
    let o = admin.get("/api/v1/integrations/teslafi").await.json();
    assert_eq!(
        (o["enabled"].clone(), o["cars"].clone(), o["hosts"].clone()),
        (json!(true), json!(1), json!(["www.teslafi.com"]))
    );

    // how often TeslaFi is read
    assert_eq!(
        (o["poll"].clone(), o["version"].clone(), o["polls"]["driving_s"].clone()),
        (json!("normal"), json!(1), json!(60))
    );
    let t = "/api/v1/integrations/teslafi";
    let r = admin.patch(t, json!({ "version": 1, "poll": "often" })).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.patch(t, json!({ "version": 1, "poll": "fast", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")));
    let r = admin.patch(t, json!({ "version": 1, "poll": "often", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        (r.json()["poll"].clone(), r.json()["polls"]["driving_s"].clone(), r.json()["polls"]["parked_s"].clone()),
        (json!("often"), json!(15), json!(60))
    );
    assert_eq!(w.svc.cadence(), teslafi::Pace::Often.cadence());
    let r = admin.patch(t, json!({ "version": 1, "poll": "gentle", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("stale_version")));
    assert!(audit_actions(&mut admin).await.iter().any(|(a, _)| a == "teslafi-poll-changed"));

    // pause, the time zone, the label
    let v1 = admin.get(&base).await.json()["version"].as_u64().unwrap();
    let r = admin
        .patch(&base, json!({ "version": v1, "paused": true, "time_zone": null, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!((r.json()["status"].clone(), r.json()["time_zone"].clone()), (json!("paused"), Value::Null));
    let r = admin.patch(&base, json!({ "version": v1, "label": "x", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!((r.status, r.code().as_deref()), (409, Some("stale_version")));
    let v2 = r.json()["error"]["version"].as_u64().unwrap();
    let r = admin
        .patch(&base, json!({ "version": v2, "paused": false, "label": "Paid TeslaFi", "time_zone": "Europe/Oslo", "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        (r.json()["label"].clone(), r.json()["time_zone"].clone()),
        (json!("Paid TeslaFi"), json!("Europe/Oslo"))
    );
    // a new token is checked with TeslaFi before it is kept (unreachable here)
    let v3 = r.json()["version"].as_u64().unwrap();
    let r = admin
        .patch(&base, json!({ "version": v3, "token": "0000other0000", "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!((r.status, r.code().as_deref()), (502, Some("teslafi_unreachable")));
    assert_eq!(w.svc.store().token(&a.id).unwrap().expose(), TOKEN);
    let actions: Vec<String> = audit_actions(&mut admin).await.into_iter().map(|(a, _)| a).collect();
    for want in ["teslafi-car-matched", "teslafi-account-paused", "teslafi-account-resumed", "teslafi-account-changed"]
    {
        assert!(actions.iter().any(|a| a == want), "{want} in {actions:?}");
    }

    // TeslaFi refuses the token: a notice for admins, not for a watch account
    w.svc
        .store()
        .update(&a.id, None, None, |acc| {
            acc.state = AccountState::Refused;
            acc.last_error = Some(teslafi::store::ErrorInfo {
                code: "token_refused".into(),
                message: "TeslaFi refused the token".into(),
                at_ms: 5,
            });
        })
        .unwrap();
    let n = admin.get("/api/v1/notices").await.json();
    let codes: Vec<&str> = n["items"].as_array().unwrap().iter().filter_map(|i| i["code"].as_str()).collect();
    assert!(codes.contains(&"teslafi_token_refused"), "{codes:?}");
    let n = watch.get("/api/v1/notices").await.json();
    assert!(!n["items"].as_array().unwrap().iter().any(|i| i["code"] == "teslafi_token_refused"));
    assert_eq!(admin.get(&base).await.json()["status"], "token_refused");
    let h = admin.get("/api/v1/system/health").await.json();
    assert_eq!(
        (h["teslafi"]["accounts"].clone(), h["teslafi"]["last_error"]["code"].clone()),
        (json!(1), json!("token_refused"))
    );

    // removed: the token goes
    let r = admin.delete(&base, json!({})).await;
    assert_eq!((r.status, r.code().as_deref()), (403, Some("password_needed")));
    let r = admin.delete(&base, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json(), json!({ "deleted": true, "id": a.id }));
    assert!(w.svc.store().token(&a.id).is_err());
    assert!(audit_actions(&mut admin).await.iter().any(|(a, _)| a == "teslafi-account-removed"));
}

#[tokio::test]
async fn a_change_with_a_token_teslafi_does_not_take_changes_nothing() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let a = seed(&w);
    let base = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let before = admin.get(&base).await.json();
    // the car as the rest of the API names a model
    assert_eq!(before["cars"][0]["model"], "Model 3");
    let r = admin
        .patch(
            &base,
            json!({ "version": a.version, "label": "Renamed", "paused": true, "time_zone": "Asia/Tokyo",
                    "token": "0000madeup0000eeeeffff", "confirm_password": ADMIN_PASSWORD }),
        )
        .await;
    assert_eq!((r.status, r.code().as_deref()), (502, Some("teslafi_unreachable")), "{}", r.text());
    clean(&r);
    let after = admin.get(&base).await.json();
    for k in ["label", "paused", "time_zone", "version", "status"] {
        assert_eq!(after[k], before[k], "{k} changed");
    }
    assert_eq!(w.svc.store().token(&a.id).unwrap().expose(), TOKEN);
    let actions: Vec<String> = audit_actions(&mut admin).await.into_iter().map(|(a, _)| a).collect();
    assert!(!actions.iter().any(|a| a.starts_with("teslafi-account")), "{actions:?}");
}

#[tokio::test]
async fn source_teslafi_api_filters_drives_charges_and_statistics() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let c = format!("c{}", w.car);
    for path in ["drives", "charges", "statistics"] {
        for word in ["teslafi_api", "tesla_api"] {
            let r = admin.get(&format!("/api/v1/cars/{c}/{path}?source={word}")).await;
            assert_eq!(r.status, 200, "{path} source={word}: {}", r.text());
        }
    }
    let r = admin.get(&format!("/api/v1/cars/{c}/drives?source=teslafi")).await;
    assert_eq!(r.status, 400);
    assert!(r.text().contains("teslafi_api"), "the word is listed: {}", r.text());
}

/// TeslaFi limits the requests (it answered 429): the admins are told as for the Tesla API, with a notice on the live
/// stream and an audit entry in the server's name (`teslafi-rate-limited`), and the overview's daily figures name no
/// cap of this server's own.
#[tokio::test(flavor = "multi_thread")]
async fn teslafi_limiting_requests_is_told_by_a_notice_and_an_audit_entry() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let a = seed(&w);
    let hook = web::resources::teslafi::rate_limit_hook(
        w.s.app.accounts.audit().clone(),
        w.s.app.events.clone(),
        w.s.app.web_writes.clone(),
    );
    let until = 1_800_021_930_000;
    let events = admin.events_for(1500);
    let fire = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        hook(&a, until);
    };
    let (frames, ()) = tokio::join!(events, fire);
    assert!(frames.contains("teslafi_rate_limited"), "{frames}");
    assert!(frames.contains("next try at 2027-01-15 14:05 UTC"), "{frames}");
    // the entry is written in the server's name, not an admin's
    let mut found = None;
    for _ in 0..50 {
        found = audit_actions(&mut admin).await.into_iter().find(|(act, _)| act == "teslafi-rate-limited");
        if found.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (_, e) = found.expect("an audit entry teslafi-rate-limited");
    assert!(e["summary"].as_str().unwrap_or_default().contains("TeslaFi is limiting requests"), "{e}");
    assert_eq!(e["target"], json!("teslafi:fa1"), "{e}");

    // no cap of the server's own: the settings answer has none, the connections row names none
    let o = admin.get("/api/v1/integrations/teslafi").await.json();
    assert!(o["polls"].get("daily_cap").is_none(), "{o}");
    assert_eq!(o["rate_limited_until_ms"], Value::Null);
    let c = admin.get("/api/v1/integrations/overview").await.json();
    let row = c["connections"].as_array().unwrap().iter().find(|c| c["id"] == "teslafi:fa1").unwrap();
    assert_eq!(row["today"]["cap"], Value::Null, "{row}");
}

/// An account with no zone of its own reads TeslaFi's times in the server's default zone as saved (not the one the
/// server started with), and follows a change of it.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_without_a_zone_follows_the_servers_default_zone() {
    let w = world().await;
    assert_eq!(w.svc.default_time_zone(), "UTC");
    let mut admin = w.s.admin().await;
    let r = admin.get("/api/v1/settings").await;
    assert_eq!(r.status, 200, "{}", r.text());
    let v = r.json()["version"].as_u64().unwrap();
    let r = admin.patch("/api/v1/settings", json!({ "version": v, "default_time_zone": "America/Chicago" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(w.svc.default_time_zone(), "America/Chicago");
}

/// Data stored while the account's zone was wrong, dated again: the moment and the zone before from the audit log
/// (none before a change of the zone), once (asked again, nothing moves), with an audit entry, admin only and with
/// the password again.
#[tokio::test(flavor = "multi_thread")]
async fn data_stored_in_a_wrong_zone_is_dated_again_once() {
    let w = world().await;
    let a = seed(&w);
    let mut admin = w.s.admin().await;
    let base = format!("/api/v1/integrations/teslafi/accounts/{}/redate", a.id);
    // the server's default zone is Berlin: with no change of the account's zone, the zone before is the server's
    let r = admin.get("/api/v1/settings").await;
    let sv = r.json()["version"].as_u64().unwrap();
    let r = admin.patch("/api/v1/settings", json!({ "version": sv, "default_time_zone": "Europe/Berlin" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let d = admin.get(&base).await;
    assert_eq!(d.status, 200, "{}", d.text());
    assert_eq!((d.json()["zone"].as_str(), d.json()["before_ms"].as_u64()), (Some("America/Chicago"), None));
    assert_eq!(d.json()["zone_before"], "Europe/Berlin", "{}", d.text());
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 422, "no change of the zone to start from: {}", r.text());
    // the zone set to UTC, then to Chicago: the audit log says when, and what it was before
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let r = admin
        .put(
            &format!("{one}/cars"),
            json!({ "version": a.version, "items": [{ "vehicle": "fv1", "match": format!("c{}", w.car) }] }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut version = r.json()["version"].as_u64().unwrap();
    for z in ["UTC", "America/Chicago"] {
        let r =
            admin.patch(&one, json!({ "version": version, "time_zone": z, "confirm_password": ADMIN_PASSWORD })).await;
        assert_eq!(r.status, 200, "{}", r.text());
        version = r.json()["version"].as_u64().unwrap();
    }
    let d = admin.get(&base).await.json();
    assert_eq!(d["zone_before"], "UTC", "{d}");
    let moment = d["before_ms"].as_u64().expect("when the zone was set");
    // TeslaFi's data stored before it, read as UTC
    let t0 = moment - 10 * 3_600_000;
    let samples: Vec<model::Sample> = (0..10u64)
        .map(|i| model::Sample { t_ms: t0 + i * 60_000, soc: Some(70.0), ..model::Sample::default() })
        .collect();
    // (this world's engine is started here: its data is stored in the background)
    w._engine.start().unwrap();
    w._engine.feed_points(model::Input::TeslafiApi, w.car, samples, Vec::new());
    w._engine.idle().await;
    for bad in [json!({ "zone_before": "Mars/Base" }), json!({ "zone_before": "UTC", "before_ms": u64::MAX / 2 })] {
        let mut body = bad.clone();
        body["confirm_password"] = json!(ADMIN_PASSWORD);
        assert_eq!(admin.post(&base, body).await.status, 422, "{bad}");
    }
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": "not it" })).await;
    assert_ne!(r.status, 200, "the password again");
    // TeslaFi's charge costs read back to the start already: read again once the data moved
    let mut p = w.svc.store().pacing(&a.id).unwrap();
    (p.costs.backfill_before, p.costs.backfill_done, p.costs.found) = (Some(19_000), true, 4);
    w.svc.store().set_pacing_exact(&a.id, &p).unwrap();
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let b = r.json();
    assert_eq!((b["cars"][0]["samples"].as_u64(), b["cars"][0]["already"].as_bool()), (Some(10), Some(false)), "{b}");
    assert_eq!(b["before_ms"].as_u64(), Some(moment));
    let audit = audit_actions(&mut admin).await;
    let (_, e) = audit.iter().find(|(act, _)| act == "teslafi-data-redated").expect("an audit entry");
    assert!(e.to_string().contains("America/Chicago, not UTC"), "{e}");
    let c = w.svc.store().pacing(&a.id).unwrap().costs;
    assert_eq!((c.backfill_before, c.backfill_done, c.found), (None, false, 4), "the costs read again from the start");
    // asked again: nothing moves, nothing more is written
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.json()["cars"][0]["already"], true, "{}", r.text());
    let n = audit_actions(&mut admin).await.iter().filter(|(act, _)| act == "teslafi-data-redated").count();
    assert_eq!(n, 1);
    // the page's old zone now is the zone the data before the moment is in (Chicago), not the one before the change
    let d = admin.get(&base).await.json();
    assert_eq!(d["zone_before"], "America/Chicago");
    // asked again as the page has it (its defaults): done already
    let r = admin.post(&base, json!({ "zone_before": d["zone_before"], "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        (r.json()["cars"][0]["already"].as_bool(), r.json()["cars"][0]["samples"].as_u64()),
        (Some(true), Some(0))
    );
    let n = audit_actions(&mut admin).await.iter().filter(|(act, _)| act == "teslafi-data-redated").count();
    assert_eq!(n, 1);
}

/// Two cars: one whose re-dating was finished outside this ask (a restart carried it on) and one that cannot be
/// dated now (a full rebuild of it under way). The first still gets what follows (its audit entry, the costs read
/// again), once; the second is said in `errors`.
#[tokio::test(flavor = "multi_thread")]
async fn what_follows_a_re_dating_is_done_whoever_finished_it_and_a_failing_car_stops_nothing() {
    let w = world().await;
    let mut a = seed(&w);
    let car2 = w
        ._engine
        .api_new_car_for(
            &tesla::NewCar {
                vin_prefix: Some(PREFIX.into()),
                model: Some('3'),
                year: Some(2024),
                display_name: Some("Made-up second car".into()),
            },
            model::Input::TeslafiApi,
        )
        .unwrap();
    a = w
        .svc
        .store()
        .update(&a.id, None, None, |acc| {
            let mut c = acc.cars[0].clone();
            c.vehicle = "fv2".into();
            acc.cars.push(c);
        })
        .unwrap()
        .0;
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let items = json!([{ "vehicle": "fv1", "match": format!("c{}", w.car) }, { "vehicle": "fv2", "match": format!("c{car2}") }]);
    let r = admin.put(&format!("{one}/cars"), json!({ "version": a.version, "items": items })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut version = r.json()["version"].as_u64().unwrap();
    for z in ["UTC", "America/Chicago"] {
        let r =
            admin.patch(&one, json!({ "version": version, "time_zone": z, "confirm_password": ADMIN_PASSWORD })).await;
        version = r.json()["version"].as_u64().unwrap();
    }
    let base = format!("{one}/redate");
    let moment = admin.get(&base).await.json()["before_ms"].as_u64().unwrap();
    w._engine.start().unwrap();
    for car in [w.car, car2] {
        let s = model::Sample { t_ms: moment - 10 * 3_600_000, soc: Some(70.0), ..model::Sample::default() };
        w._engine.feed_points(model::Input::TeslafiApi, car, vec![s], Vec::new());
    }
    w._engine.idle().await;
    // the first car's done already, as a restart would have carried it on; the second's under a full rebuild
    let (e, c1) = (w._engine.clone(), w.car);
    let r = tokio::task::spawn_blocking(move || {
        e.api_rezone(model::Input::TeslafiApi, c1, "UTC", "America/Chicago", moment).unwrap()
    })
    .await
    .unwrap();
    assert!(r.follow_up && !r.already);
    w._engine.full_rebuild_hold_at(Some(engine::full::Phase::Copying));
    w._engine.full_rebuild(Some(car2), engine::full::Reason::Owner, None).unwrap();
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let b = r.json();
    assert_eq!(b["cars"][0]["already"], true, "{b}");
    assert_eq!(b["errors"][0]["car"], format!("c{car2}"), "{b}");
    assert!(b["errors"][0]["message"].as_str().unwrap_or_default().contains("full rebuild"), "{b}");
    let entries: Vec<Value> = audit_actions(&mut admin)
        .await
        .into_iter()
        .filter(|(act, _)| act == "teslafi-data-redated")
        .map(|(_, e)| e)
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].to_string().contains("1 samples"), "what moved when it was done: {entries:?}");
    assert_eq!(w.svc.store().pacing(&a.id).unwrap().costs.backfill_before, None, "the costs read again");
    // asked again: what follows is done, nothing more is written
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let n = audit_actions(&mut admin).await.iter().filter(|(act, _)| act == "teslafi-data-redated").count();
    assert_eq!(n, 1);
    w._engine.full_rebuild_hold_at(None);
    let _ = version;
}

/// One car, its TeslaFi data stored as UTC before the zone was set to Chicago; the admin's page, the redate route
/// and the moment.
async fn redate_world() -> (World, Client, String, u64) {
    let w = world().await;
    let a = seed(&w);
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let items = json!([{ "vehicle": "fv1", "match": format!("c{}", w.car) }]);
    let r = admin.put(&format!("{one}/cars"), json!({ "version": a.version, "items": items })).await;
    let mut version = r.json()["version"].as_u64().unwrap();
    for z in ["UTC", "America/Chicago"] {
        let r =
            admin.patch(&one, json!({ "version": version, "time_zone": z, "confirm_password": ADMIN_PASSWORD })).await;
        version = r.json()["version"].as_u64().unwrap();
    }
    let base = format!("{one}/redate");
    let moment = admin.get(&base).await.json()["before_ms"].as_u64().unwrap();
    w._engine.start().unwrap();
    let samples: Vec<model::Sample> = (0..10u64)
        .map(|i| model::Sample { t_ms: moment - 10 * 3_600_000 + i * 60_000, soc: Some(70.0), ..Default::default() })
        .collect();
    w._engine.feed_points(model::Input::TeslafiApi, w.car, samples, Vec::new());
    w._engine.idle().await;
    (w, admin, base, moment)
}

fn redated(entries: &[(String, Value)]) -> Vec<String> {
    entries.iter().filter(|(a, _)| a == "teslafi-data-redated").map(|(_, e)| e.to_string()).collect()
}

/// A re-dating cut off half way, then asked again with another moment: the one under way is finished as it was
/// asked, the answer says done, and what follows it is done with its own moment.
#[tokio::test(flavor = "multi_thread")]
async fn a_re_dating_cut_off_then_asked_otherwise_is_finished_and_followed_up_as_it_was_asked() {
    let (w, mut admin, base, moment) = redate_world().await;
    let (e, car) = (w._engine.clone(), w.car);
    e.rezone_fail_after(Some(3));
    let err = tokio::task::spawn_blocking(move || {
        e.api_rezone(model::Input::TeslafiApi, car, "UTC", "America/Chicago", moment).is_err()
    })
    .await
    .unwrap();
    assert!(err);
    let r = admin
        .post(&base, json!({ "zone_before": "UTC", "before_ms": moment - 60_000, "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(r.json()["cars"][0]["already"], true, "{}", r.text());
    let entries = redated(&audit_actions(&mut admin).await);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let t = (moment / 60_000) * 60_000;
    let words = chrono::DateTime::from_timestamp_millis(t as i64).unwrap().format("%Y-%m-%d %H:%M").to_string();
    assert!(entries[0].contains(&words) && entries[0].contains("10 samples"), "its own moment: {}", entries[0]);
    assert!(w._engine.rezone_owed(model::Input::TeslafiApi, w.car).unwrap().is_empty());
}

/// A car owed what follows a re-dating, whose ask now fails (a full rebuild of it under way): what follows is done
/// all the same.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_car_is_owed_is_done_even_when_its_ask_fails() {
    let (w, mut admin, base, moment) = redate_world().await;
    let (e, car) = (w._engine.clone(), w.car);
    tokio::task::spawn_blocking(move || {
        e.api_rezone(model::Input::TeslafiApi, car, "UTC", "America/Chicago", moment).unwrap()
    })
    .await
    .unwrap();
    w._engine.full_rebuild_hold_at(Some(engine::full::Phase::Copying));
    w._engine.full_rebuild(Some(w.car), engine::full::Reason::Owner, None).unwrap();
    let r = admin.post(&base, json!({ "zone_before": "UTC", "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 409, "every car failed: {}", r.text());
    assert_eq!(redated(&audit_actions(&mut admin).await).len(), 1, "followed up all the same");
    assert!(w._engine.rezone_owed(model::Input::TeslafiApi, w.car).unwrap().is_empty());
    w._engine.full_rebuild_hold_at(None);
}

/// Two follow-ups of the same re-dating at once (an ask and a restart's hook): one audit entry, one reading of the
/// costs.
#[tokio::test(flavor = "multi_thread")]
async fn two_follow_ups_at_once_write_one_entry() {
    let (w, mut admin, _base, moment) = redate_world().await;
    let (e, car) = (w._engine.clone(), w.car);
    tokio::task::spawn_blocking(move || {
        e.api_rezone(model::Input::TeslafiApi, car, "UTC", "America/Chicago", moment).unwrap()
    })
    .await
    .unwrap();
    let both: Vec<_> = (0..2)
        .map(|_| {
            let (e, s, app) = (w._engine.clone(), (*w.svc).clone(), w.s.app.clone());
            std::thread::spawn(move || {
                web::resources::teslafi::redate_follow_up(&e, &s, app.accounts.audit(), car, None).unwrap()
            })
        })
        .collect();
    let did: Vec<bool> = both.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(did.iter().filter(|d| **d).count(), 1, "one did it, the other found nothing owed: {did:?}");
    assert_eq!(redated(&audit_actions(&mut admin).await).len(), 1);
}

/// The start's own look at live TeslaFi data ([`web::resources::teslafi::repair_live_times`]): polls read as UTC until
/// the zone was set right are dated again with no one asking, once, with an audit entry in the server's name and the
/// charge costs read again; a car no account reads is not looked at.
#[tokio::test(flavor = "multi_thread")]
async fn live_data_read_as_utc_is_dated_again_at_the_start_with_no_one_asking() {
    let w = world().await;
    let a = seed(&w);
    let mut admin = w.s.admin().await;
    w._engine.start().unwrap();
    // 2025-02-10: the car drives 24 km at noon and again at nine in the evening (UTC); its TeslaMate has it all day
    let (t0, h, min) = (1_739_145_600_000u64, 3_600_000u64, 60_000u64);
    let km = |t: u64| -> f64 {
        [12, 21].iter().map(|d| (t.clamp(t0 + d * h, t0 + d * h + 12 * min) - t0 - d * h) as f64 / 30_000.0).sum()
    };
    let polls = |a: u64, b: u64, early: u64| -> Vec<model::Sample> {
        (a..b)
            .step_by(60_000)
            .map(|t| model::Sample { t_ms: t - early, odometer_km: Some(4_200.0 + km(t)), ..Default::default() })
            .collect()
    };
    w._engine.feed_points(model::Input::TeslamateLocal, w.car, polls(t0, t0 + 24 * h, 0), Vec::new());
    // TeslaFi's of the noon drive six hours early, those of the evening right
    let noon = (t0 + 11 * h + 50 * min, t0 + 14 * h);
    w._engine.feed_points(model::Input::TeslafiApi, w.car, polls(noon.0, noon.1, 6 * h), Vec::new());
    w._engine.feed_points(model::Input::TeslafiApi, w.car, polls(t0 + 19 * h, t0 + 20 * h, 0), Vec::new());
    w._engine.idle().await;
    let times = || -> Vec<u64> {
        let s = w._engine.db().read_points::<model::Sample>(w.car, model::Stream::TeslafiApi, t0, t0 + 24 * h).unwrap();
        s.iter().map(|s| s.t_ms).collect()
    };
    let look = || {
        let app = w.s.app.clone();
        tokio::task::spawn_blocking(move || {
            web::resources::teslafi::repair_live_times(&app).map_err(|e| e.message).unwrap()
        })
    };
    // no account reads the car yet: nothing is known of its zone
    let before = times();
    look().await.unwrap();
    assert_eq!(times(), before);
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let items = json!([{ "vehicle": "fv1", "match": format!("c{}", w.car) }]);
    let r = admin.put(&format!("{one}/cars"), json!({ "version": a.version, "items": items })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let mut p = w.svc.store().pacing(&a.id).unwrap();
    (p.costs.backfill_before, p.costs.backfill_done) = (Some(19_000), true);
    w.svc.store().set_pacing_exact(&a.id, &p).unwrap();
    for _ in 0..2 {
        look().await.unwrap();
        w._engine.idle().await;
        let want: Vec<u64> =
            polls(noon.0, noon.1, 0).iter().chain(&polls(t0 + 19 * h, t0 + 20 * h, 0)).map(|s| s.t_ms).collect();
        assert_eq!(times(), want);
        let entries = redated(&audit_actions(&mut admin).await);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(entries[0].contains("read in America/Chicago, not UTC (130 samples"), "{}", entries[0]);
    }
    assert!(!w.svc.store().pacing(&a.id).unwrap().costs.backfill_done, "the charge costs read again");
}

/// An account added with a zone, then set to another: the re-dating starts from the zone it was read in (not the
/// server's default, though the log has no change before).
#[tokio::test(flavor = "multi_thread")]
async fn the_zone_before_is_the_zone_the_account_had_before_its_first_change() {
    let w = world().await;
    let a = seed(&w); // time_zone: America/Chicago, as added
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let items = json!([{ "vehicle": "fv1", "match": format!("c{}", w.car) }]);
    let r = admin.put(&format!("{one}/cars"), json!({ "version": a.version, "items": items })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let version = r.json()["version"].as_u64().unwrap();
    let r = admin
        .patch(&one, json!({ "version": version, "time_zone": "Europe/Oslo", "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    let d = admin.get(&format!("{one}/redate")).await;
    assert_eq!(d.status, 200, "{}", d.text());
    assert_eq!(d.json()["zone_before"], "America/Chicago", "{}", d.text());
}

/// A zone change logged before changes said the zone they replaced (no "(from ...)") and no change before it: the zone
/// before is not known, so none is given (not the server's, which would move the data by a wrong offset).
#[tokio::test(flavor = "multi_thread")]
async fn the_zone_before_an_old_change_that_does_not_say_it_is_not_guessed() {
    let w = world().await;
    let a = seed(&w);
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let details =
        format!("[teslafi:{}] Changed the TeslaFi account {}: set its time zone to America/Chicago.", a.id, a.label);
    w.s.app.accounts.audit().record(Some("admin"), None, "teslafi-account-changed", &details).unwrap();
    let d = admin.get(&format!("{one}/redate")).await;
    assert_eq!(d.status, 200, "{}", d.text());
    assert!(d.json()["before_ms"].is_u64(), "{}", d.text());
    assert_eq!(d.json()["zone_before"], Value::Null, "{}", d.text());
}

fn seed_zone(w: &World, zone: Option<&str>) -> Account {
    let mut a = seed_template();
    a.time_zone = zone.map(str::to_string);
    w.svc.store().add(a, &Secret::new(TOKEN)).unwrap()
}

fn seed_template() -> Account {
    Account {
        id: String::new(),
        label: "Made-up TeslaFi".into(),
        added_ms: 1_800_000_000_000,
        version: 0,
        paused: false,
        time_zone: None,
        state: AccountState::Ok,
        last_ok_ms: Some(1_800_000_000_000),
        last_error: None,
        cars: vec![AccountCar {
            vehicle: "fv1".into(),
            vin_prefix: Some(PREFIX.into()),
            vin_tag: Some("made-up-tag".into()),
            model: Some('3'),
            year: Some(2023),
            display_name: Some("Made-up car".into()),
            matched: None,
        }],
    }
}

/// An account with no zone of its own when the server's default zone changes: it is read in the new zone from then
/// on, so the change is in its audit entries as a change of its zone, and a re-dating starts from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_the_servers_zone_is_a_change_of_the_zone_of_an_account_with_none() {
    let w = world().await;
    let a = seed_zone(&w, None);
    let mut admin = w.s.admin().await;
    let base = format!("/api/v1/integrations/teslafi/accounts/{}/redate", a.id);
    let sv = admin.get("/api/v1/settings").await.json()["version"].as_u64().unwrap();
    let r = admin.patch("/api/v1/settings", json!({ "version": sv, "default_time_zone": "Europe/Berlin" })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let d = admin.get(&base).await.json();
    assert_eq!(d["zone"], "Europe/Berlin", "{d}");
    assert!(d["before_ms"].is_u64(), "{d}");
    assert_eq!(d["zone_before"], "UTC", "{d}");
}

/// A label that says what a change of the zone says is refused (the zone's changes are read back from the entries
/// that name the account by its label).
#[tokio::test(flavor = "multi_thread")]
async fn a_label_that_says_a_change_of_the_zone_is_refused() {
    let w = world().await;
    let a = seed(&w);
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let label = "Made-up set its time zone to Asia/Tokyo (from UTC)";
    let r =
        admin.patch(&one, json!({ "version": a.version, "label": label, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 422, "{}", r.text());
    assert!(admin.get(&format!("{one}/redate")).await.json()["before_ms"].is_null());
}

/// An account with no zone (read in the default, UTC) set to UTC: nothing it is read in changed, so a re-dating's
/// moment does not move to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_zone_set_to_the_one_it_is_read_in_is_no_moment_for_a_re_dating() {
    let w = world().await;
    let a = seed_zone(&w, None);
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let r = admin
        .patch(&one, json!({ "version": a.version, "time_zone": "UTC", "confirm_password": ADMIN_PASSWORD }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(admin.get(&format!("{one}/redate")).await.json()["before_ms"].is_null());
}

/// An account with its own zone equal to the server's default, cleared to follow the default: the zone it is read in
/// is unchanged, so a re-dating's moment does not move to it.
#[tokio::test(flavor = "multi_thread")]
async fn a_zone_cleared_to_a_default_equal_to_it_is_no_moment_for_a_re_dating() {
    let w = world().await;
    let a = seed_zone(&w, Some("UTC"));
    let mut admin = w.s.admin().await;
    let one = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let r =
        admin.patch(&one, json!({ "version": a.version, "time_zone": null, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    let d = admin.get(&format!("{one}/redate")).await.json();
    assert!(d["before_ms"].is_null(), "{d}");
    let acts = audit_actions(&mut admin).await;
    assert!(acts.iter().any(|(a, _)| a == "teslafi-account-changed"), "the change is still audited");
}

fn seed_with(
    w: &World,
    label: &str,
    state: AccountState,
    cars: &[(&str, &str, &str, Option<teslafi::Match>)],
) -> Account {
    let account = Account {
        id: String::new(),
        label: label.into(),
        added_ms: 1_800_000_000_000,
        version: 0,
        paused: false,
        time_zone: Some("America/Chicago".into()),
        state,
        last_ok_ms: Some(1_800_000_000_000),
        last_error: None,
        cars: cars
            .iter()
            .enumerate()
            .map(|(i, (vehicle, prefix, name, matched))| AccountCar {
                vehicle: (*vehicle).into(),
                vin_prefix: Some((*prefix).into()),
                vin_tag: Some(format!("made-up-tag-{i}")),
                model: Some('Y'),
                year: Some(2024),
                display_name: Some((*name).into()),
                matched: *matched,
            })
            .collect(),
    };
    w.svc.store().add(account, &Secret::new(TOKEN)).unwrap()
}

/// An admin limited to some cars sees only the TeslaFi accounts and cars of cars they see, nothing of a hidden car;
/// an account of hidden cars only answers as one that does not exist; account-wide changes and re-datings are for an
/// admin who sees every car; a match touches only their own cars.
#[tokio::test]
async fn an_admin_of_some_cars_sees_only_their_cars_teslafi_accounts() {
    let w = world().await;
    let mine = w.car;
    let hidden = w
        ._engine
        .api_new_car_for(
            &tesla::NewCar {
                vin_prefix: Some("7SAYGDEE1PF".into()),
                model: Some('Y'),
                year: Some(2024),
                display_name: Some("Hidden Y".into()),
            },
            model::Input::TeslafiApi,
        )
        .unwrap();
    let car = |c: CarId| teslafi::Match::Car { car: c };
    let both = seed_with(
        &w,
        "Shared TeslaFi",
        AccountState::Ok,
        &[
            ("fv1", PREFIX, "Mine three", Some(car(mine))),
            ("fv2", "7SAYGDEE1PF", "Hidden Y", Some(car(hidden))),
            ("fv3", "LRWYGCEK0PC", "Unmatched S", None),
        ],
    );
    let other =
        seed_with(&w, "Other family", AccountState::Refused, &[("fv1", "7SAYGDEE1PF", "Their Y", Some(car(hidden)))]);
    let mut admin = w.s.admin().await;
    let mut some = w.s.admin_of(&mut admin, &[mine]).await;
    let hid = format!("c{hidden}");
    let leaks = |r: &web::testkit::Res| {
        let t = r.text();
        for s in ["7SAYGDEE1PF", "LRWYGCEK0PC", "Hidden Y", "Unmatched S", "Their Y", "Other family", "fv2", "fv3"] {
            assert!(!t.contains(s), "{s} in {t}");
        }
        assert!(!t.contains(&format!("\"{hid}\"")), "the hidden car's id in {t}");
        assert!(!t.contains(&other.id), "the other account's id in {t}");
    };
    let o = admin.get("/api/v1/integrations/teslafi").await.json();
    assert_eq!((o["accounts"].clone(), o["cars"].clone()), (json!(2), json!(3)));
    assert!(admin.get("/api/v1/notices").await.text().contains("teslafi_token_refused"));

    let r = some.get("/api/v1/integrations/teslafi").await;
    assert_eq!(r.status, 200, "{}", r.text());
    leaks(&r);
    let o = r.json();
    assert_eq!((o["enabled"].clone(), o["accounts"].clone(), o["cars"].clone()), (json!(true), json!(1), json!(1)));
    for k in ["polls_today", "rate_limited_until_ms", "last_error", "clients_built", "invoices"] {
        assert_eq!(o[k], Value::Null, "{k}");
    }
    let r = some.get("/api/v1/integrations/teslafi/accounts").await;
    leaks(&r);
    let items = r.json()["items"].clone();
    assert_eq!(items.as_array().unwrap().len(), 1);
    assert_eq!(items[0]["cars"].as_array().unwrap().len(), 1);
    assert_eq!(items[0]["cars"][0]["vehicle"], "fv1");
    for k in ["mode", "last_ok_ms", "last_error", "polls_today", "rate_limited_until_ms"] {
        assert_eq!(items[0][k], Value::Null, "{k}");
    }
    for path in [
        format!("/api/v1/integrations/teslafi/accounts/{}", both.id),
        format!("/api/v1/integrations/teslafi/accounts/{}/cars", both.id),
        "/api/v1/integrations/teslafi/status".to_string(),
        "/api/v1/notices".to_string(),
    ] {
        let r = some.get(&path).await;
        assert_eq!(r.status, 200, "{path}");
        leaks(&r);
        assert!(!r.text().contains("teslafi_token_refused"), "{path}");
    }
    let missing = some.get("/api/v1/integrations/teslafi/accounts/fa99").await;
    assert_eq!((missing.status, missing.code().as_deref()), (404, Some("no_such_teslafi_account")));
    let pw = "a long enough password here";
    for (m, path) in [
        ("GET", format!("/api/v1/integrations/teslafi/accounts/{}", other.id)),
        ("GET", format!("/api/v1/integrations/teslafi/accounts/{}/cars", other.id)),
        ("GET", format!("/api/v1/integrations/teslafi/accounts/{}/redate", other.id)),
        ("PATCH", format!("/api/v1/integrations/teslafi/accounts/{}", other.id)),
        ("DELETE", format!("/api/v1/integrations/teslafi/accounts/{}", other.id)),
        ("PUT", format!("/api/v1/integrations/teslafi/accounts/{}/cars", other.id)),
        ("POST", format!("/api/v1/integrations/teslafi/accounts/{}/redate", other.id)),
    ] {
        let r = match m {
            "GET" => some.get(&path).await,
            "PATCH" => some.patch(&path, json!({ "version": 1, "paused": true, "confirm_password": pw })).await,
            "DELETE" => some.delete(&path, json!({ "confirm_password": pw })).await,
            "POST" => some.post(&path, json!({ "zone_before": "UTC", "before_ms": 1, "confirm_password": pw })).await,
            _ => some.put(&path, json!({ "version": 1, "items": [] })).await,
        };
        assert_eq!((r.status, r.json()), (404, missing.json()), "{m} {path}");
    }
    for (m, path, body) in [
        (
            "PATCH",
            format!("/api/v1/integrations/teslafi/accounts/{}", both.id),
            json!({ "version": both.version, "paused": true, "confirm_password": pw }),
        ),
        ("DELETE", format!("/api/v1/integrations/teslafi/accounts/{}", both.id), json!({ "confirm_password": pw })),
        ("GET", format!("/api/v1/integrations/teslafi/accounts/{}/redate", both.id), json!(null)),
        (
            "POST",
            format!("/api/v1/integrations/teslafi/accounts/{}/redate", both.id),
            json!({ "zone_before": "UTC", "before_ms": 1, "confirm_password": pw }),
        ),
        (
            "POST",
            "/api/v1/integrations/teslafi/accounts".to_string(),
            json!({ "token": "1111madeup1111aaaabbbbccccdddd", "confirm_password": pw }),
        ),
        (
            "PATCH",
            "/api/v1/integrations/teslafi".to_string(),
            json!({ "version": 1, "poll": "gentle", "confirm_password": pw }),
        ),
    ] {
        let r = match m {
            "GET" => some.get(&path).await,
            "PATCH" => some.patch(&path, body).await,
            "DELETE" => some.delete(&path, body).await,
            _ => some.post(&path, body).await,
        };
        assert_eq!((r.status, r.code().as_deref()), (403, Some("not_allowed")), "{m} {path}: {}", r.text());
    }
    let cars = format!("/api/v1/integrations/teslafi/accounts/{}/cars", both.id);
    for item in [
        json!({ "vehicle": "fv2", "match": null }),
        json!({ "vehicle": "fv3", "match": format!("c{mine}") }),
        json!({ "vehicle": "fv1", "match": hid }),
        json!({ "vehicle": "fv1", "match": "new" }),
    ] {
        let r = some.put(&cars, json!({ "version": both.version, "items": [item.clone()] })).await;
        assert_eq!((r.status, r.code().as_deref()), (422, Some("invalid")), "{item}: {}", r.text());
        leaks(&r);
    }
    let r = some
        .put(&cars, json!({ "version": both.version, "items": [{ "vehicle": "fv1", "match": "leave_out" }] }))
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    leaks(&r);
    assert_eq!(r.json()["items"], json!([]));
    let a = w.svc.account(&both.id).unwrap();
    assert_eq!(
        a.cars.iter().map(|c| c.matched).collect::<Vec<_>>(),
        [Some(teslafi::Match::LeaveOut), Some(car(hidden)), None]
    );
    assert_eq!(some.get(&format!("/api/v1/integrations/teslafi/accounts/{}", both.id)).await.status, 404);
    assert_eq!(some.get("/api/v1/integrations/teslafi").await.json()["accounts"], 0);
}

/// The car's Live inputs (`/cars/{car}/now` `inputs`) list TeslaFi only while an account not paused has a vehicle
/// matched to the car: paused or removed, it drops out at once (TeslaFi's old data stays the car's history); matched and
/// not paused, it is listed with its day-old time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_live_inputs_list_teslafi_only_while_its_account_reads_the_car() {
    let w = world().await;
    let mut admin = w.s.admin().await;
    let day_ago = w.s.app.now().saturating_sub(86_400_000);
    let m = engine::records::CarMeta { teslafi_last_ms: Some(day_ago), ..Default::default() };
    engine::records::put_car_meta(w._engine.db(), w.car, &m).unwrap();
    w._engine.set_inputs_set_up(web::resources::fleet::inputs_set_up(&w.s.app));
    let now = format!("/api/v1/cars/c{}/now", w.car);
    async fn listed(admin: &mut Client, now: &str) -> Vec<(String, Value)> {
        let r = admin.get(now).await;
        assert_eq!(r.status, 200, "{}", r.text());
        r.json()["inputs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| (i["kind"].as_str().unwrap().to_string(), i["last_ms"].clone()))
            .collect()
    }
    let fi = || vec![("teslafi_api".to_string(), json!(day_ago))];
    // an account whose vehicle is not matched yet: not listed, though TeslaFi sent the car's data once
    let a = seed(&w);
    assert!(listed(&mut admin, &now).await.is_empty());
    let base = format!("/api/v1/integrations/teslafi/accounts/{}", a.id);
    let r = admin
        .put(
            &format!("{base}/cars"),
            json!({ "version": a.version, "items": [{ "vehicle": "fv1", "match": format!("c{}", w.car) }] }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(listed(&mut admin, &now).await, fi());
    // paused: gone at once
    let v = admin.get(&base).await.json()["version"].as_u64().unwrap();
    let r = admin.patch(&base, json!({ "version": v, "paused": true, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(listed(&mut admin, &now).await.is_empty());
    // resumed: back
    let v = admin.get(&base).await.json()["version"].as_u64().unwrap();
    let r = admin.patch(&base, json!({ "version": v, "paused": false, "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(listed(&mut admin, &now).await, fi());
    // removed: gone at once, the history's time kept
    let r = admin.delete(&base, json!({ "confirm_password": ADMIN_PASSWORD })).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(listed(&mut admin, &now).await.is_empty());
    assert_eq!(engine::records::car_meta(w._engine.db(), w.car).unwrap().teslafi_last_ms, Some(day_ago));
}
