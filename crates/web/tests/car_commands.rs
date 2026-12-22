#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The command service's routes (docs/car-control.md, K.2): who may send what and who sees what was sent, the
//! `Idempotency-Key`, the steps of risky commands, the limits, what refuses a command before it is signed, what is
//! cancelled when control is turned off, and what is taken of the Sentry USB's answers. Against a fake Pi on the real
//! broker (`carlink_kit`). Made-up cars, accounts and keys only.

mod carlink_kit;

use carlink::envelope::{self, Kind};
use carlink_kit::scheds::{args, charge, heat, warmup};
use carlink_kit::{
    Acts, HOUR, Kit, Link, MIN, PASSWORD, SETTINGS, World, account_id, events, is, member, new_key, ok, wait,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use web::testkit::{ADMIN, ADMIN_PASSWORD, Client, read_until};

const OWN: &str = "/api/v1/account/car-control";
/// A driver that may open the car.
async fn driver(k: &Kit, admin: &mut Client, name: &str) -> (Client, String) {
    let (c, id) = member(k, admin, name).await;
    k.grant(admin, &id, json!({ "role": "driver", "groups": ["comfort", "security", "access"], "t2": true })).await;
    (c, id)
}

fn ids(all: &[Value]) -> Vec<String> {
    all.iter().map(|v| v["id"].as_str().unwrap().to_string()).collect()
}

/// How many commands of people the Pi got (Sentry Mate asks for its log by itself).
async fn count(k: &Kit) -> usize {
    k.world().got.iter().filter(|r| r["actor"] != "sys").count()
}

#[tokio::test]
async fn who_may_send_and_how() {
    let (k, mut admin, _link) = Kit::ready().await;
    let before = count(&k).await;
    let (url, body) = (k.url("/commands"), json!({ "verb": "climate-on" }).to_string());
    let json_key = |key: &'static str| vec![("content-type", "application/json"), ("idempotency-key", key)];
    const KEY: &str = "0123456789abcdef";

    let mut nobody = k.s.client();
    is(&nobody.request("POST", &url, Some(body.as_bytes()), &json_key(KEY)).await, 401, "not_signed_in");
    let mut with = json_key(KEY);
    with.push(("authorization", "Bearer x"));
    is(&admin.request("POST", &url, Some(body.as_bytes()), &with).await, 401, "session_only");
    let token = format!("{url}?token=x");
    is(&admin.request("POST", &token, Some(body.as_bytes()), &json_key(KEY)).await, 401, "session_only");
    for path in ["/commands", "/control", "/control/pi-log", "/control/last-known"] {
        is(&admin.request("GET", &k.url(path), None, &[("authorization", "Bearer x")]).await, 401, "session_only");
        is(&nobody.get(&k.url(path)).await, 401, "not_signed_in");
    }
    let mut with = json_key(KEY);
    with.push(("x-sentry-mate", ""));
    is(&admin.request("POST", &url, Some(body.as_bytes()), &with).await, 403, "csrf");
    let form = [("content-type", "application/x-www-form-urlencoded"), ("idempotency-key", KEY)];
    is(&admin.request("POST", &url, Some(b"verb=climate-on"), &form).await, 415, "json_only");
    for key in [None, Some("short"), Some("0123456789abcde!")] {
        let mut h = vec![("content-type", "application/json")];
        h.extend(key.map(|k| ("idempotency-key", k)));
        is(&admin.request("POST", &url, Some(body.as_bytes()), &h).await, 400, "bad_input");
    }

    // an account with no rights, a car it does not see, and an admin of other cars
    let (mut watch, _) = member(&k, &mut admin, "guest").await;
    is(&k.send(&mut watch, json!({ "verb": "climate-on" })).await, 403, "not_allowed");
    let blue = format!("/api/v1/cars/c{}", k.blue);
    is(
        &watch.request("POST", &format!("{blue}/commands"), Some(body.as_bytes()), &json_key(KEY)).await,
        404,
        "no_such_car",
    );
    let mut other = k.s.admin_of(&mut admin, &[k.blue]).await;
    is(&k.send(&mut other, json!({ "verb": "climate-on" })).await, 404, "no_such_car");
    for c in [&mut watch, &mut other] {
        for path in
            ["/commands", "/control", "/control/pi-log", "/control/last-known", "/commands/01JF0000000000000000000000"]
        {
            is(&c.get(&k.url(path)).await, 404, "no_such_car");
        }
    }
    is(&other.post(&k.url("/control/acknowledge"), json!({})).await, 404, "no_such_car");
    is(&watch.post(&k.url("/control/acknowledge"), json!({})).await, 403, "not_allowed");

    // what this route never takes, of anybody
    let (mut drives, _) = driver(&k, &mut admin, "driver-a").await;
    for c in [&mut admin, &mut drives] {
        for verb in [
            "rotate-key",
            "cancel",
            "ping",
            "log-sync",
            "log-push-now",
            "sched-add",
            "warmup-test-start",
            "charge-schedule-add",
            "navigation-share",
            "boombox",
            "calendar-sync",
            "no-such-thing",
            "",
        ] {
            is(&k.send(c, json!({ "verb": verb })).await, 400, "unknown_verb");
        }
        is(&k.send(c, json!({ "args": {} })).await, 400, "unknown_verb");
        let slot = json!({ "verb": "unlock", "cc_slot": "cc-1a2b3c4d" });
        is(&k.send(c, slot).await, 400, "bad_args");
        let slot = json!({ "verb": "unlock", "car_code": { "slot": "cc-1a2b3c4d", "code": "123456" } });
        is(&k.send(c, slot).await, 400, "bad_args");
        let r = k.send(c, json!({ "verb": "climate-set-temp", "args": { "driver_dc": 900 } })).await;
        is(&r, 400, "bad_args");
        assert_eq!(r.json()["error"]["field"], "driver_dc", "{}", r.text());
        is(&k.send(c, json!({ "verb": "climate-on", "confirm": { "password": "x" } })).await, 400, "bad_args");
        is(&k.send(c, json!({ "verb": "honk", "car_code": "123456" })).await, 400, "bad_args");
    }
    // not granted, an admin's only, and a risky one without the right to risky ones
    is(&k.send(&mut drives, json!({ "verb": "charge-start" })).await, 403, "not_allowed");
    let r = k.send(&mut drives, json!({ "verb": "valet-mode", "args": { "on": true, "pin": "1234" } })).await;
    assert_eq!((r.status, r.json()["error"]["reason"].clone()), (403, json!("admin_only")), "{}", r.text());
    assert_eq!(count(&k).await, before, "nothing of it went to the Pi");
    assert!(k.history(&mut admin).await.is_empty());
}

#[tokio::test]
async fn each_account_sees_its_own_commands() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    let (mut b, _) = driver(&k, &mut admin, "driver-b").await;
    let (mut viewer, id) = member(&k, &mut admin, "viewer").await;
    k.grant(&mut admin, &id, json!({ "role": "viewer" })).await;

    let mut streams = Vec::new();
    for c in [&a, &b, &admin, &viewer] {
        let cookies: Vec<String> = c.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let mut s = c.open_stream("/api/v1/events", &[("Cookie", &cookies.join("; "))]).await;
        read_until(&mut s, ": connected", 5000).await;
        streams.push(s);
    }
    let of_a = k.sent(&mut a, "climate-on", json!({})).await;
    k.until(&mut a, &of_a, "done").await;
    k.world().acts = Acts::Waits;
    k.s.advance(1000);
    let of_b = k.sent(&mut b, "lock", json!({})).await;
    k.until(&mut b, &of_b, "accepted").await;

    assert_eq!(ids(&k.history(&mut a).await), [of_a.as_str()]);
    assert_eq!(ids(&k.history(&mut b).await), [of_b.as_str()]);
    assert_eq!(ids(&k.history(&mut admin).await), [of_b.clone(), of_a.clone()], "the newest first");
    assert!(k.history(&mut viewer).await.is_empty());
    is(&a.get(&k.url(&format!("/commands/{of_b}"))).await, 404, "not_found");
    is(&viewer.get(&k.url(&format!("/commands/{of_a}"))).await, 404, "not_found");
    let control = k.url("/control");
    let (of_a_now, of_b_now) = (ok(a.get(&control).await), ok(b.get(&control).await));
    assert_eq!((&of_a_now["pending"], &of_b_now["pending"]), (&json!([]), &json!([of_b])));
    assert_eq!((&of_a_now["role"], &of_a_now["reachability"]["online"]), (&json!("driver"), &json!(true)));
    assert_eq!(ok(admin.get(&control).await)["pending"], json!([of_b]));
    let verbs: Vec<String> =
        of_a_now["verbs"].as_array().unwrap().iter().map(|v| v["verb"].as_str().unwrap().into()).collect();
    let has = |v: &str| verbs.iter().any(|x| x == v);
    assert!(
        has("climate-on") && has("unlock") && has("wake") && !has("charge-start") && !has("rotate-key"),
        "{verbs:?}"
    );
    assert!(!has("valet-mode") && !has("sched-add"), "{verbs:?}");
    // who a driver's command was sent by is not said to it, and no one's to the viewer
    assert!(k.history(&mut a).await[0]["actor"].is_null());
    assert_eq!(k.history(&mut admin).await[0]["actor"]["name"], "driver-b");

    // the Pi's log: an admin every entry, a driver the entries of its own commands, a viewer none
    k.later(&mut admin, &link, 1000).await;
    let log = k.url("/control/pi-log");
    let mut held = Vec::new();
    wait("the entry is there", async || {
        held = ok(a.get(&log).await)["items"].as_array().unwrap().clone();
        !held.is_empty()
    })
    .await;
    assert_eq!(ids(&held), [of_a.as_str()]);
    assert!(held[0].get("actor").is_none());
    assert_eq!(ok(b.get(&log).await)["items"], json!([]));
    assert_eq!(ok(viewer.get(&log).await)["items"], json!([]));
    assert!(ok(admin.get(&log).await)["items"].as_array().unwrap().len() > 2);

    // a viewer sees the state, sends nothing, and is told no address
    link.closed_by_thief(&k).await;
    k.s.advance(10_001);
    k.audited(&mut admin, "car-link-takeover", 1).await;
    let v = ok(viewer.get(&control).await);
    assert_eq!((&v["role"], &v["verbs"], &v["pending"]), (&json!("viewer"), &json!([]), &json!([])));
    assert!(v["banners"].as_array().unwrap().iter().any(|b| b["code"] == "takeover"));
    assert!(!v.to_string().contains("127.0.0.2") && !ok(a.get(&control).await).to_string().contains("127.0.0.2"));
    let r = k.send(&mut viewer, json!({ "verb": "climate-on" })).await;
    is(&r, 403, "not_allowed");

    // the live events
    let mut seen = Vec::new();
    for s in &mut streams {
        let text = read_until(s, "never said", 700).await;
        let mut of: Vec<String> = ids(&events(&format!("{text}\n\n"), "command"));
        of.dedup();
        seen.push(of);
    }
    assert_eq!(seen, [vec![of_a.clone()], vec![of_b.clone()], vec![of_a, of_b], vec![]]);
}

/// Someone else takes the place of the Pi's connection.
trait Thief {
    async fn closed_by_thief(&self, k: &Kit);
}

impl Thief for Link {
    async fn closed_by_thief(&self, k: &Kit) {
        let thief = Link::open(k, &k.login, None, Some("127.0.0.2")).await;
        self.closed().await;
        drop(thief);
    }
}

#[tokio::test]
async fn the_same_request_again_is_the_same_command() {
    let (mut k, mut admin, link) = Kit::ready().await;
    let (key, body) = (new_key(), json!({ "verb": "climate-set-temp", "args": { "driver_dc": 210 } }));
    let first = k.send_with(&mut admin, body.clone(), &key).await;
    assert_eq!((first.status, &first.json()["replayed"]), (202, &json!(false)));
    let id = first.json()["id"].clone();
    let again = k.send_with(&mut admin, body.clone(), &key).await;
    assert_eq!((again.status, &again.json()["id"], &again.json()["replayed"]), (202, &id, &json!(true)));
    let other = json!({ "verb": "climate-set-temp", "args": { "driver_dc": 220 } });
    is(&k.send_with(&mut admin, other, &key).await, 409, "idempotency_mismatch");
    k.until(&mut admin, id.as_str().unwrap(), "done").await;
    // another account's same key is its own
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    let r = k.send_with(&mut a, body.clone(), &key).await;
    assert_eq!((r.status, &r.json()["replayed"]), (202, &json!(false)));
    assert_ne!(r.json()["id"], id);
    k.until(&mut a, r.json()["id"].as_str().unwrap(), "done").await;
    let r = k.send(&mut admin, body.clone()).await;
    assert_ne!(r.json()["id"], id, "a new key is a new command");
    let times = || k.world().got.iter().filter(|r| r["verb"] == "climate-set-temp").count();
    assert_eq!(times(), 3);

    // two at the same moment are one
    let key = new_key();
    k.until(&mut admin, r.json()["id"].as_str().unwrap(), "done").await;
    let mut twin = k.s.client();
    twin.cookies.clone_from(&admin.cookies);
    let (x, y) = tokio::join!(k.send_with(&mut admin, body.clone(), &key), k.send_with(&mut twin, body.clone(), &key));
    assert_eq!((x.status, y.status, &x.json()["id"]), (202, 202, &y.json()["id"]));
    k.until(&mut admin, x.json()["id"].as_str().unwrap(), "done").await;

    // and after a restart of the server
    let before = k.world().got.len();
    drop(link);
    k.restart().await;
    let link = k.connect().await;
    k.later(&mut admin, &link, 1000).await;
    let r = k.send_with(&mut admin, body, &key).await;
    assert_eq!((r.status, &r.json()["id"], &r.json()["replayed"]), (202, &x.json()["id"], &json!(true)));
    let more: Vec<Value> = k.world().got[before..].iter().filter(|r| r["actor"] != "sys").cloned().collect();
    assert!(more.is_empty(), "{more:?}");
}

#[tokio::test]
async fn with_nothing_set_a_command_asks_for_nothing_more() {
    let (k, mut admin, _link) = Kit::ready().await;
    for (verb, tier) in [("lock", 0), ("honk", 1), ("unlock", 2)] {
        let id = k.sent(&mut admin, verb, json!({})).await;
        let v = k.until(&mut admin, &id, "done").await;
        assert_eq!(v["tier"], json!(tier));
        let req = k.world().req(&id);
        assert!(req.get("cc").is_none(), "{req}");
        assert_eq!(req["tier"], json!(tier));
    }
    let v = ok(admin.get(&k.url("/control")).await);
    let none = json!({ "password": false, "code": false, "car_code": false, "car_code_slot": false,
                       "set_by_admin": [], "outside_password": true, "outside": false });
    assert_eq!(v["steps"], none);
}

/// Away from home a risky command asks for the password, whoever sends it, until an admin turns that off.
#[tokio::test]
async fn away_from_home_a_risky_command_asks_for_the_password() {
    let (k, mut admin, _link) = Kit::ready().await;
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    // (a proxy that passes a visitor from the internet on: that makes a request one from outside, as its address does)
    let from = async |c: &mut Client, body: Value| {
        let (key, body) = (new_key(), body.to_string());
        let h = [("content-type", "application/json"), ("idempotency-key", &*key), ("x-forwarded-for", "203.0.113.9")];
        c.request("POST", &k.url("/commands"), Some(body.as_bytes()), &h).await
    };
    let steps = async |c: &mut Client| {
        let r = c.request("GET", &k.url("/control"), None, &[("x-forwarded-for", "203.0.113.9")]).await;
        ok(r)["steps"].clone()
    };
    let unlock = || json!({ "verb": "unlock" });
    let before = count(&k).await;
    for c in [&mut admin, &mut a] {
        let s = steps(c).await;
        assert_eq!((&s["password"], &s["outside"], &s["code"]), (&json!(true), &json!(true), &json!(false)));
        assert_eq!(s["set_by_admin"], json!([]));
        assert_eq!(needs(&from(c, unlock()).await), json!(["password"]));
        let wrong = json!({ "verb": "unlock", "confirm": { "password": "not the password at all" } });
        is(&from(c, wrong).await, 403, "step_failed");
        assert_eq!(count(&k).await, before, "nothing was sent");
    }
    let right = json!({ "verb": "unlock", "confirm": { "password": PASSWORD } });
    let r = from(&mut a, right).await;
    assert_eq!(r.status, 202, "{}", r.text());
    k.until(&mut a, r.json()["id"].as_str().unwrap(), "done").await;
    // what opens nothing asks for nothing, and at home neither does an unlock
    let r = from(&mut a, json!({ "verb": "lock" })).await;
    assert_eq!(r.status, 202, "{}", r.text());
    k.until(&mut a, r.json()["id"].as_str().unwrap(), "done").await;
    let id = k.sent(&mut a, "unlock", json!({})).await;
    k.until(&mut a, &id, "done").await;
    // wrong ones typed from outside stop it there for an hour, and never at home, where none is asked for
    for _ in 0..4 {
        let wrong = json!({ "verb": "unlock", "confirm": { "password": "not the password at all" } });
        is(&from(&mut a, wrong).await, 403, "step_failed");
    }
    is(&from(&mut a, unlock()).await, 403, "t2_locked");
    let v = ok(a.get(&k.url("/control")).await);
    assert_eq!(v["limits"]["steps_locked_until_ms"], Value::Null);
    let id = k.sent(&mut a, "unlock", json!({})).await;
    k.until(&mut a, &id, "done").await;
    // turned off: as at home
    k.settings(&mut admin, json!({ "outside_password": false })).await;
    assert_eq!(steps(&mut a).await["password"], json!(false));
    let r = from(&mut a, unlock()).await;
    assert_eq!(r.status, 202, "{}", r.text());
    k.until(&mut a, r.json()["id"].as_str().unwrap(), "done").await;
}

/// Two-step sign-in turned on for an account; each call gives a code not used yet.
async fn two_step<'a>(k: &'a Kit, c: &mut Client, password: &str) -> impl Fn() -> String + use<'a> {
    let r = c.post("/api/v1/me/two-step", json!({})).await;
    let secret = accounts::totp::base32_decode(r.json()["secret"].as_str().unwrap()).unwrap();
    let next = move || {
        k.s.advance(MIN);
        accounts::totp::code_for_step(&secret, accounts::totp::step_at(k.now()))
    };
    ok(c.post("/api/v1/me/two-step/confirm", json!({ "password": password, "code": next() })).await);
    next
}

fn needs(r: &web::testkit::Res) -> Value {
    is(r, 403, "step_needed");
    r.json()["error"]["needs"].clone()
}

#[tokio::test]
async fn the_steps_of_a_risky_command() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, id) = driver(&k, &mut admin, "driver-a").await;
    let before = count(&k).await;
    let unlock = || json!({ "verb": "unlock" });
    let with = |c: Value| json!({ "verb": "unlock", "confirm": c });
    let failed = async |admin: &mut Client| k.audit(admin, "car-command-step-failed").await.len();

    // its own wish: the password
    ok(a.put(OWN, json!({ "steps": { "password": true }, "confirm_password": PASSWORD })).await);
    assert_eq!(ok(a.get(&k.url("/control")).await)["steps"]["password"], json!(true));
    assert_eq!(needs(&k.send(&mut a, unlock()).await), json!(["password"]));
    assert_eq!(failed(&mut admin).await, 0, "a dialog that only opened counts for nothing");
    let wrong = "not the password at all";
    let r = k.send(&mut a, with(json!({ "password": wrong }))).await;
    is(&r, 403, "step_failed");
    assert_eq!((&r.json()["error"]["left"], r.json()["error"].get("until_ms")), (&json!(4), None));
    assert_eq!(failed(&mut admin).await, 1);
    assert_eq!(count(&k).await, before);
    let r = k.send(&mut a, with(json!({ "password": PASSWORD }))).await;
    assert_eq!(r.status, 202, "{}", r.text());
    k.until(&mut a, r.json()["id"].as_str().unwrap(), "done").await;
    // the others ask for nothing, whatever is set
    let easy = k.sent(&mut a, "lock", json!({})).await;
    k.until(&mut a, &easy, "done").await;

    // what an admin asks: a code of an account with no two-step sign-in can't be given
    let grant =
        |min: Value| json!({ "role": "driver", "groups": ["comfort", "security", "access"], "t2": true, "min": min });
    k.grant(&mut admin, &id, grant(json!({ "code": true }))).await;
    k.later(&mut admin, &link, HOUR).await;
    is(&k.send(&mut a, with(json!({ "password": PASSWORD }))).await, 403, "two_step_needed");
    let next = two_step(&k, &mut a, PASSWORD).await;
    k.later(&mut admin, &link, MIN).await;
    assert_eq!(needs(&k.send(&mut a, unlock()).await), json!(["password", "code"]));
    let v = ok(a.get(&k.url("/control")).await);
    assert_eq!(v["steps"]["set_by_admin"], json!(["code"]));
    let code = next();
    k.later(&mut admin, &link, 1).await;
    let both = |code: &str| with(json!({ "password": PASSWORD, "code": code }));
    let r = k.send(&mut a, both(&code)).await;
    assert_eq!(r.status, 202, "{}", r.text());
    k.until(&mut a, r.json()["id"].as_str().unwrap(), "done").await;
    is(&k.send(&mut a, both(&code)).await, 403, "step_failed");
    is(&k.send(&mut a, both("abcde-fghij")).await, 403, "step_failed");

    // the car's own minimum holds for the admin too
    let car = json!({ "cars": { k.slug(): { "min": { "password": true } } } });
    k.settings(&mut admin, car).await;
    assert_eq!(needs(&k.send(&mut admin, unlock()).await), json!(["password"]));

    // five wrong ones in an hour: nothing risky for an hour, the rest goes on
    k.later(&mut admin, &link, HOUR).await;
    for left in (0..5).rev() {
        let r = k.send(&mut a, with(json!({ "password": wrong, "code": "000000" }))).await;
        is(&r, 403, "step_failed");
        let until = if left == 0 { json!(k.now() + HOUR) } else { Value::Null };
        assert_eq!((&r.json()["error"]["left"], &r.json()["error"]["until_ms"]), (&json!(left), &until));
        k.later(&mut admin, &link, 10 * MIN).await;
    }
    let r = k.send(&mut a, with(json!({ "password": PASSWORD, "code": "000000" }))).await;
    is(&r, 403, "t2_locked");
    assert!(r.json()["error"]["until_ms"].as_u64().unwrap() > k.now());
    assert!(k.notice(&mut admin, "car_command_steps_locked").await.is_some());
    k.sent(&mut a, "climate-on", json!({})).await;
    k.later(&mut admin, &link, HOUR).await;
    assert_eq!(needs(&k.send(&mut a, unlock()).await), json!(["password", "code"]));

    // none of what was typed is kept
    let kept =
        [ok(admin.get("/api/v1/audit?limit=500").await).to_string(), json!(k.history(&mut admin).await).to_string()];
    assert!(kept.iter().all(|t| !t.contains(wrong) && !t.contains(PASSWORD) && !t.contains(&code)));
}

#[tokio::test]
async fn the_cars_code() {
    let (k, mut admin, _link) = Kit::ready().await;
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "car_code": true } } })).await;
    is(&k.send(&mut admin, json!({ "verb": "unlock" })).await, 403, "no_car_code_slot");
    let me = account_id(&mut admin, ADMIN).await;
    let path = format!("/api/v1/accounts/{me}/car-control");
    k.put(&mut admin, &path, json!({ "admin_cc": { k.slug(): "cc-1a2b3c4d" } })).await;
    assert_eq!(needs(&k.send(&mut admin, json!({ "verb": "unlock" })).await), json!(["car_code"]));
    for bad in [json!("12345"), json!("12345a"), json!(123456)] {
        is(&k.send(&mut admin, json!({ "verb": "unlock", "car_code": bad })).await, 400, "bad_args");
    }
    let r = k.send(&mut admin, json!({ "verb": "unlock", "car_code": "482913" })).await;
    assert_eq!(r.status, 202, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    let req = k.came(&id).await;
    assert_eq!(req["cc"], json!({ "slot": "cc-1a2b3c4d", "code": "482913" }));
    // (this Pi has no such slot)
    k.until(&mut admin, &id, "refused").await;
    // and one that is not risky is sent without
    let id = k.sent(&mut admin, "lock", json!({})).await;
    assert!(k.came(&id).await.get("cc").is_none());
}

#[tokio::test]
async fn a_pin_is_nowhere() {
    let (k, mut admin, _link) = Kit::ready().await;
    let id = k.sent(&mut admin, "valet-mode", json!({ "on": true, "pin": "7391" })).await;
    assert_eq!(k.came(&id).await["args"]["pin"], "7391", "the car gets it");
    k.until(&mut admin, &id, "done").await;
    let row = web::control::store::get(k.engine.db(), &k.slug(), &id).unwrap().unwrap();
    let texts = [
        serde_json::to_string(&row.args).unwrap(),
        k.command(&mut admin, &id).await["args"].to_string(),
        json!(k.audit(&mut admin, "car-command-").await).to_string(),
    ];
    assert!(texts.iter().all(|t| !t.contains("7391")), "{texts:?}");
}

/// No command has a limit but one the owner set on the Sentry USB.
#[tokio::test]
async fn no_command_is_held_back_for_the_ones_before_it() {
    let (k, mut admin, _link) = Kit::ready().await;
    for verb in ["unlock", "frunk-open", "windows-vent", "honk", "flash", "wake", "sentry-off"] {
        for _ in 0..7 {
            let id = k.sent(&mut admin, verb, json!({})).await;
            k.until(&mut admin, &id, "done").await;
        }
    }
    let v = ok(admin.get(&k.url("/control")).await)["limits"].clone();
    assert_eq!(v, json!({ "car_left": null, "car_next_ms": null, "steps_locked_until_ms": null }));
}

/// A Sentry USB of an older version says nothing of its limits: it takes ten a minute, a lock among them.
#[tokio::test]
async fn a_lock_always_fits_beside_what_an_older_sentry_usb_takes() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().more = json!({ "limits": null }).as_object().unwrap().clone();
    k.later(&mut admin, &link, 2 * MIN).await;
    let limits = async |admin: &mut Client| ok(admin.get(&k.url("/control")).await)["limits"].clone();
    assert!(limits(&mut admin).await["car_left"].as_u64().unwrap() >= 6);
    let mut sent = 0;
    let r = loop {
        let r = k.send(&mut admin, json!({ "verb": "unlock" })).await;
        if r.status != 202 {
            break r;
        }
        sent += 1;
        k.until(&mut admin, r.json()["id"].as_str().unwrap(), "done").await;
    };
    is(&r, 429, "rate_limited");
    assert!((6..=8).contains(&sent), "{sent}");
    let wait = r.json()["error"]["retry_after_s"].as_u64().unwrap();
    assert!((1..=62).contains(&wait) && r.header("retry-after") == Some(wait.to_string().as_str()), "{}", r.text());
    let v = limits(&mut admin).await;
    assert_eq!(v["car_left"], json!(0), "{v}");
    assert!(v["car_next_ms"].as_u64().unwrap() > k.now(), "{v}");
    let id = k.sent(&mut admin, "lock", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    // it was updated: nothing is held back any more
    k.world().more.clear();
    k.later(&mut admin, &link, 1).await;
    assert_eq!(limits(&mut admin).await["car_left"], Value::Null);
    let id = k.sent(&mut admin, "unlock", json!({})).await;
    k.until(&mut admin, &id, "done").await;
}

// ---- one after the other

/// A command cancelled here runs on at the Sentry USB until it stops it: the next one waits for its final.
#[tokio::test]
async fn the_next_one_waits_for_the_final_of_a_cancelled_one() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, id) = driver(&k, &mut admin, "driver-a").await;
    k.later(&mut admin, &link, 2 * MIN).await;
    (k.world().acts, k.world().slow_stop) = (Acts::Waits, true);
    let of_a = k.sent(&mut a, "climate-on", json!({})).await;
    k.until(&mut admin, &of_a, "accepted").await;
    let next = k.sent(&mut admin, "sentry-on", json!({})).await;
    k.grant(&mut admin, &id, json!({ "role": "none" })).await;
    assert_eq!(k.command(&mut admin, &of_a).await["status"], "cancelled");
    // (the cancel itself waits for nothing)
    wait("the Pi was told", async || cancels(&k) == [json!({ "ids": [of_a] })]).await;
    k.later(&mut admin, &link, 1000).await;
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert_eq!(k.command(&mut admin, &next).await["waiting"], json!(true));
    assert_eq!(got(&k), ["climate-on"]);
    link.finish(&of_a, "cancelled", "cancelled", "stopped; it may have happened");
    k.came(&next).await;
    let said = k.audited(&mut admin, "car-command-cancelled", 2).await;
    assert!(said.iter().any(|s| s.contains("may have happened")), "{said:?}");
    link.finish(&next, "done", "ok", "");
    k.until(&mut admin, &next, "done").await;

    // with no final at all: 20 s after its deadline, not before
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    k.until(&mut admin, &id, "accepted").await;
    let by = k.command(&mut admin, &id).await["exec_deadline_ms"].as_u64().unwrap();
    k.later(&mut admin, &link, by + 19_000 - k.now()).await;
    let next = k.sent(&mut admin, "sentry-off", json!({})).await;
    assert_eq!(k.command(&mut admin, &next).await["waiting"], json!(true));
    k.later(&mut admin, &link, 1000).await;
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert_eq!(k.command(&mut admin, &next).await["waiting"], json!(true));
    k.later(&mut admin, &link, 1).await;
    k.came(&next).await;
}

/// The Sentry USB works on something of its own page: what it answers `busy` was not looked at, and goes out again.
#[tokio::test]
async fn one_the_sentry_usb_is_too_busy_for_goes_out_again() {
    let (k, mut admin, link) = Kit::ready().await;
    k.later(&mut admin, &link, 2 * MIN).await;
    let own = || Some(("01JF0000000000000000000000".to_string(), "wake".to_string()));
    k.world().busy = own();
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    wait("it waits again", async || k.command(&mut admin, &id).await["waiting"] == true).await;
    let v = k.command(&mut admin, &id).await;
    assert_eq!((&v["status"], &v["code"]), (&json!("queued"), &Value::Null), "{v}");
    k.s.advance(1);
    let second = k.sent(&mut admin, "sentry-on", json!({})).await;
    assert_eq!(k.command(&mut admin, &second).await["waiting"], json!(true));
    k.world().busy = None;
    k.s.advance(3000);
    for id in [&id, &second] {
        k.until(&mut admin, id, "done").await;
    }
    // (first come, first served still; a new id each time, as the Pi never takes one twice)
    assert_eq!(got(&k), ["climate-on", "climate-on", "sentry-on"]);
    assert_eq!(k.world().sends.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["climate-on", "sentry-on"]);
    assert_eq!(ids(&k.history(&mut admin).await)[..2], [second.clone(), id.clone()], "one command, not two");
    assert!(k.audit(&mut admin, "car-command-refused").await.is_empty());
    k.later(&mut admin, &link, 2 * MIN).await;
    wait("the log is here", async || {
        let v = ok(admin.get(&k.url("/control/pi-log")).await);
        v["items"].as_array().unwrap().iter().filter(|e| e["verb"] == "climate-on").count() == 2
    })
    .await;
    assert!(!k.banners(&mut admin).await.contains_key("not_in_history"), "each id is known");

    // its status says that it is busy: nothing is tried, and nothing is sent 15 s after the press
    k.world().busy = own();
    k.later(&mut admin, &link, 1).await;
    let had = got(&k).len();
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    assert_eq!(k.command(&mut admin, &id).await["waiting"], json!(true));
    k.s.advance(15_000);
    assert_eq!(k.until(&mut admin, &id, "failed").await["code"], "waited_too_long");
    assert_eq!(got(&k).len(), had);
    // the same for one it answered busy all along
    k.world().busy = None;
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().busy = own();
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    wait("it waits again", async || k.command(&mut admin, &id).await["waiting"] == true).await;
    k.s.advance(15_000);
    assert_eq!(k.until(&mut admin, &id, "failed").await["code"], "waited_too_long");
}

/// A lock pressed before the Pi's `busy` to an unlock came: the unlock does not go out again.
#[tokio::test]
async fn an_unlock_it_was_too_busy_for_stays_undone_after_a_lock() {
    let (k, mut admin, link) = Kit::ready().await;
    k.later(&mut admin, &link, 2 * MIN).await;
    (k.world().busy, k.world().holds) = (Some(("01JF0000000000000000000000".into(), "wake".into())), true);
    let unlock = k.sent(&mut admin, "unlock", json!({})).await;
    k.came(&unlock).await;
    k.s.advance(1000);
    let lock = k.sent(&mut admin, "lock", json!({})).await;
    assert_eq!(k.command(&mut admin, &lock).await["waiting"], json!(true));
    (k.world().busy, k.world().holds) = (None, false);
    let held = std::mem::take(&mut k.world().held);
    link.publish_all(held);
    let v = k.until(&mut admin, &unlock, "cancelled").await;
    assert_eq!(v["cancel_why"], "superseded", "{v}");
    k.s.advance(3000);
    k.until(&mut admin, &lock, "done").await;
    assert_eq!(got(&k), ["unlock", "lock"]);
    assert_eq!(k.world().sends.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["lock"]);
}

/// Stop pressed while the trunk is told to open: the Pi is told to end that one, and the stop goes out after its final,
/// whatever it says.
#[tokio::test]
async fn a_stop_ends_the_motion_under_way_first() {
    for (verb, args, stop, how) in [
        ("trunk-open", json!({}), ("trunk-stop", json!({})), "cancelled"),
        ("trunk-close", json!({}), ("trunk-stop", json!({})), "failed"),
        ("trunk-open", json!({}), ("trunk-stop", json!({})), "done"),
    ] {
        let (k, mut admin, link) = Kit::ready().await;
        k.later(&mut admin, &link, 2 * MIN).await;
        (k.world().acts, k.world().slow_stop) = (Acts::Waits, true);
        let id = k.sent(&mut admin, verb, args).await;
        k.until(&mut admin, &id, "accepted").await;
        k.s.advance(1000);
        let halt = k.sent(&mut admin, stop.0, stop.1).await;
        assert_eq!(k.command(&mut admin, &halt).await["waiting"], json!(true));
        wait("the Pi is told to end it", async || {
            k.world().got.iter().any(|r| r["verb"] == "cancel" && r["args"] == json!({ "ids": [id] }))
        })
        .await;
        assert_eq!(got(&k).iter().filter(|v| *v == "trunk-stop").count(), 0, "not before the final");
        assert_eq!(k.command(&mut admin, &id).await["status"], "accepted", "what became of it is for the Pi to say");
        k.world().acts = Acts::Runs;
        let (code, msg) = match how {
            "cancelled" => ("cancelled", ""),
            "failed" => ("timeout", "the car did not answer; it may have happened"),
            _ => ("ok", ""),
        };
        link.finish(&id, how, code, msg);
        k.until(&mut admin, &id, how).await;
        k.until(&mut admin, &halt, "done").await;
        assert_eq!(got(&k).iter().filter(|v| *v == "trunk-stop").count(), 1);
    }
}

/// A driver finds both tries of its command in the Pi's log, and no one else's.
#[tokio::test]
async fn a_driver_sees_the_later_try_in_the_log() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    let (mut b, _) = driver(&k, &mut admin, "driver-b").await;
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().busy = Some(("01JF0000000000000000000000".into(), "wake".into()));
    let id = k.sent(&mut a, "climate-on", json!({})).await;
    wait("it waits again", async || k.command(&mut admin, &id).await["waiting"] == true).await;
    k.world().busy = None;
    k.s.advance(3000);
    k.until(&mut a, &id, "done").await;
    k.later(&mut admin, &link, 1000).await;
    let log = k.url("/control/pi-log");
    wait("both are there", async || ok(a.get(&log).await)["items"].as_array().unwrap().len() == 2).await;
    assert_eq!(ok(b.get(&log).await)["items"], json!([]));
}

/// Control turned off while a later try of a command is under way: the Pi is told the id it knows.
#[tokio::test]
async fn a_later_try_is_cancelled_by_the_id_it_went_out_with() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, who) = driver(&k, &mut admin, "driver-a").await;
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().busy = Some(("01JF0000000000000000000000".into(), "wake".into()));
    let id = k.sent(&mut a, "climate-on", json!({})).await;
    wait("it waits again", async || k.command(&mut admin, &id).await["waiting"] == true).await;
    (k.world().busy, k.world().acts) = (None, Acts::Waits);
    k.s.advance(3000);
    k.until(&mut admin, &id, "accepted").await;
    let last = k.world().got.iter().rfind(|r| r["verb"] == "climate-on").unwrap()["id"].clone();
    assert_ne!(last, json!(id));
    k.grant(&mut admin, &who, json!({ "role": "none" })).await;
    wait("the Pi was told", async || cancels(&k) == [json!({ "ids": [last] })]).await;
    nothing_owed(&k).await;
    let v = k.command(&mut admin, &id).await;
    assert_eq!((&v["status"], &v["cancel_told"]), (&json!("cancelled"), &json!(true)));
}

/// The contract's words in a final that is not `done` are told with every status.
#[tokio::test]
async fn what_may_have_happened_is_said_so() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Waits;
    for (status, code) in [("refused", "not_in_park"), ("failed", "ble_error"), ("expired", "expired")] {
        for maybe in [true, false] {
            k.later(&mut admin, &link, 2 * MIN).await;
            let id = k.sent(&mut admin, "climate-on", json!({})).await;
            k.until(&mut admin, &id, "accepted").await;
            let msg = if maybe { "BUSY; a send had no answer, It may have happened" } else { "BUSY" };
            link.finish(&id, status, code, msg);
            k.until(&mut admin, &id, status).await;
            let said = k.audited(&mut admin, &format!("car-command-{status}"), if maybe { 1 } else { 2 }).await;
            let said = said.last().unwrap();
            let not = said.contains("not done") || said.contains("did not work");
            assert_eq!((said.contains(": it may have happened"), not), (maybe, !maybe), "{said}");
        }
    }
}

/// Why there is no Bluetooth link, and that the schedules do not run (D.7): only the words known here, and only where
/// they mean something.
#[tokio::test]
async fn why_the_bluetooth_link_is_down() {
    let (k, mut admin, link) = Kit::ready().await;
    let told = async |admin: &mut Client| {
        let v = ok(admin.get(&k.url("/control")).await)["reachability"].clone();
        (v["ble"].clone(), v["ble_why"].clone(), v["sched_off"].clone())
    };
    let say = |ble: &'static str, more: Value| {
        let mut w = k.world();
        (w.ble, w.more) = (ble, more.as_object().unwrap().clone());
    };
    assert_eq!(told(&mut admin).await, (json!("connected"), Value::Null, Value::Null));
    say("error", json!({ "ble_why": "repair_required", "sched_off": "tz_unknown" }));
    k.later(&mut admin, &link, 1).await;
    assert_eq!(told(&mut admin).await, (json!("error"), json!("repair_required"), json!("tz_unknown")));
    let r = k.send(&mut admin, json!({ "verb": "climate-on" })).await;
    is(&r, 409, "ble_down");
    assert_eq!(r.json()["error"]["ble_why"], "repair_required");
    assert!(r.json()["error"]["message"].as_str().unwrap().contains("key card"), "{}", r.text());
    // a word of a later version, one of no text, and one beside a link that is there
    for (ble, why, off) in [("error", json!("gremlins"), json!("later")), ("error", json!(7), json!({}))] {
        say(ble, json!({ "ble_why": why, "sched_off": off }));
        k.later(&mut admin, &link, 1).await;
        assert_eq!(told(&mut admin).await, (json!(ble), Value::Null, Value::Null));
    }
    let r = k.send(&mut admin, json!({ "verb": "climate-on" })).await;
    assert_eq!((r.status, r.json()["error"].get("ble_why")), (409, None));
    say("connected", json!({ "ble_why": "paused" }));
    k.later(&mut admin, &link, 1).await;
    assert_eq!(told(&mut admin).await, (json!("connected"), Value::Null, Value::Null));
}

/// One command turned off for a car is told apart from the whole car being off.
#[tokio::test]
async fn a_command_turned_off_says_so() {
    let (k, mut admin, _link) = Kit::ready().await;
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "verbs_off": ["honk"] } } })).await;
    let r = k.send(&mut admin, json!({ "verb": "honk" })).await;
    is(&r, 403, "not_allowed");
    assert_eq!(r.json()["error"]["reason"], "verb_off");
}

/// The verbs of people that the Pi got, in their order.
fn got(k: &Kit) -> Vec<String> {
    let w = k.world();
    let all = w.got.iter().filter(|r| r["actor"] != "sys");
    all.map(|r| r["verb"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn commands_wait_for_each_other_in_order() {
    let (k, mut admin, link) = Kit::ready().await;
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().acts = Acts::Waits;
    let first = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &first, "accepted").await;
    let mut more = Vec::new();
    for (verb, a) in
        [("sentry-on", json!({})), ("climate-set-temp", json!({ "driver_dc": 210 })), ("frunk-open", json!({}))]
    {
        let r = k.send(&mut admin, json!({ "verb": verb, "args": a })).await;
        assert_eq!((r.status, &r.json()["waiting"]), (202, &json!(true)), "{}", r.text());
        more.push(r.json()["id"].as_str().unwrap().to_string());
    }
    let v = k.command(&mut admin, &more[0]).await;
    assert_eq!((&v["status"], &v["waiting"]), (&json!("queued"), &json!(true)));
    let pending = ok(admin.get(&k.url("/control")).await)["pending"].as_array().unwrap().len();
    assert_eq!((pending, got(&k)), (4, vec!["climate-on".to_string()]));
    // a lock goes before them, and what would open the car after it goes no more
    let lock = k.sent(&mut admin, "lock", json!({})).await;
    let v = k.command(&mut admin, &more[2]).await;
    assert_eq!((&v["status"], &v["waiting"]), (&json!("cancelled"), &json!(false)));
    assert_eq!((&v["cancel_why"], &v["cancel_told"]), (&json!("superseded"), &Value::Null));
    assert!(v["msg"].as_str().unwrap().starts_with("It was not sent: "), "{v}");
    for id in [&first, &lock, &more[0], &more[1]] {
        k.until(&mut admin, id, "accepted").await;
        assert_eq!(k.command(&mut admin, id).await["waiting"], json!(false));
        link.finish(id, "done", "ok", "");
        k.until(&mut admin, id, "done").await;
    }
    assert_eq!(got(&k), ["climate-on", "lock", "sentry-on", "climate-set-temp"]);
    let dropped = k.world().drops.clone();
    assert!(dropped.is_empty(), "{dropped:?}");
}

#[tokio::test]
async fn a_press_that_waited_too_long_is_not_sent() {
    let (mut k, mut admin, link) = Kit::ready().await;
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().acts = Acts::Waits;
    let first = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &first, "accepted").await;
    let volume = || json!({ "verb": "volume", "args": { "abs_x10": 30 } });
    let mut more = Vec::new();
    for _ in 0..5 {
        let r = k.send(&mut admin, volume()).await;
        assert_eq!(r.status, 202, "{}", r.text());
        more.push(r.json()["id"].as_str().unwrap().to_string());
    }
    // five wait at most, whoever asks; a driver is told nothing of the others' commands
    let r = k.send(&mut a, json!({ "verb": "climate-off" })).await;
    is(&r, 409, "busy");
    assert!(!r.text().contains("volume") && !r.text().contains("climate-on"), "{}", r.text());
    k.s.advance(14_999);
    assert_eq!(k.command(&mut admin, &more[0]).await["status"], "queued");
    k.s.advance(1);
    for id in &more {
        let v = k.until(&mut admin, id, "failed").await;
        assert_eq!((&v["code"], &v["waiting"]), (&json!("waited_too_long"), &json!(false)));
    }
    assert!(k.audited(&mut admin, "car-command-failed", 5).await[0].contains("not sent"));
    // its turn never came after all, and nothing is sent later
    link.finish(&first, "done", "ok", "");
    k.until(&mut admin, &first, "done").await;
    assert_eq!(got(&k), ["climate-on"]);

    // a server that starts again sends nothing that waited
    k.later(&mut admin, &link, 2 * MIN).await;
    let first = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &first, "accepted").await;
    let waits = k.sent(&mut admin, "sentry-on", json!({})).await;
    drop(link);
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    let v = k.until(&mut admin, &waits, "failed").await;
    assert_eq!(v["code"], "server_restarted");
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    link.finish(&first, "done", "ok", "");
    k.until(&mut admin, &first, "done").await;
    assert_eq!(got(&k), ["climate-on", "climate-on"]);
}

#[tokio::test]
async fn what_stops_a_command_before_it_is_sent() {
    let (k, mut admin, link) = Kit::ready().await;
    let climate = || json!({ "verb": "climate-on" });
    let ours = async || count(&k).await;

    // the Pi's last word is too old
    k.s.advance(76_000);
    is(&k.send(&mut admin, climate()).await, 409, "pi_offline");
    k.later(&mut admin, &link, 1).await;

    k.world().control_on = false;
    k.later(&mut admin, &link, 1).await;
    is(&k.send(&mut admin, climate()).await, 409, "pi_control_off");
    k.world().control_on = true;

    k.world().ble = "connecting";
    k.later(&mut admin, &link, 1).await;
    is(&k.send(&mut admin, climate()).await, 409, "ble_down");
    let id = k.sent(&mut admin, "wake", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.world().ble = "connected";

    k.world().clock_synced = false;
    k.later(&mut admin, &link, 1).await;
    is(&k.send(&mut admin, climate()).await, 409, "clock_skew");
    k.world().clock_synced = true;
    // four seconds off: once may be a slow message, twice is the clock
    k.world().clock_off_ms = -4000;
    k.later(&mut admin, &link, 1).await;
    assert!(!k.banners(&mut admin).await.contains_key("clock"));
    k.later(&mut admin, &link, 1).await;
    let r = k.send(&mut admin, climate()).await;
    is(&r, 409, "clock_skew");
    assert_eq!(r.json()["error"]["skew_ms"], json!(-4000));
    assert!(k.banners(&mut admin).await.contains_key("clock"));
    k.world().clock_off_ms = 0;
    k.later(&mut admin, &link, 1).await;
    assert_eq!(ours().await, 1, "the wake alone");

    // the gear of the car's own frames, while it is fresh
    k.watched_frame(0x118, &[("DI_gear", 4.0)]).await;
    let r = k.send(&mut admin, climate()).await;
    is(&r, 409, "not_in_park");
    assert_eq!(r.json()["error"]["gear"], "D");
    assert!(k.banners(&mut admin).await.contains_key("not_in_park"));
    tokio::time::sleep(std::time::Duration::from_millis(5200)).await;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "done").await;

    // no answer: the same one waits until something of the car is known again
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().acts = Acts::Waits;
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    k.until(&mut admin, &id, "accepted").await;
    let v = k.command(&mut admin, &id).await;
    let (by, end) = (v["exec_deadline_ms"].as_u64().unwrap(), v["answer_by_ms"].as_u64().unwrap());
    // (its Sentry USB may still be at it, and say so, for a while after the deadline)
    assert!(end >= by + 40_000, "{v}");
    k.later(&mut admin, &link, by + 30_000 - k.now()).await;
    assert_eq!(k.command(&mut admin, &id).await["status"], "accepted");
    k.later(&mut admin, &link, end + 1 - k.now()).await;
    k.until(&mut admin, &id, "unknown").await;
    is(&k.send(&mut admin, json!({ "verb": "climate-off" })).await, 409, "pending_unknown");
    k.world().acts = Acts::Runs;
    k.world().finish(&id, "failed", "timeout", "");
    k.later(&mut admin, &link, 1).await;
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    k.until(&mut admin, &id, "done").await;

    // nobody listens: nothing is kept or sent
    let (had, sent) = (k.history(&mut admin).await.len(), ours().await);
    drop(link);
    wait("the Pi is gone", async || ok(admin.get(&k.url("/control")).await)["reachability"]["online"] == false).await;
    is(&k.send(&mut admin, climate()).await, 409, "pi_offline");
    assert!(k.banners(&mut admin).await.contains_key("pi_offline"));
    assert_eq!((k.history(&mut admin).await.len(), ours().await), (had, sent));
}

#[tokio::test]
async fn turning_it_off_cancels_what_is_under_way() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, id) = driver(&k, &mut admin, "driver-a").await;
    k.world().acts = Acts::Silent;
    // an account's right: its commands alone
    let of_a = k.sent(&mut a, "climate-on", json!({})).await;
    k.came(&of_a).await;
    let of_admin = k.sent(&mut admin, "honk", json!({})).await;
    let waits = k.sent(&mut a, "sentry-on", json!({})).await;
    k.grant(&mut admin, &id, json!({ "role": "none" })).await;
    let row = async |admin: &mut Client, id: &str| k.command(admin, id).await;
    let v = row(&mut admin, &of_a).await;
    assert_eq!((&v["status"], &v["code"]), (&json!("cancelled"), &json!("cancelled")));
    assert_eq!((&v["cancel_why"], &v["cancel_told"]), (&json!("permission"), &json!(true)));
    // (the Pi never had the one that only waited: it is not told of it)
    let v = row(&mut admin, &waits).await;
    assert_eq!((&v["status"], &v["cancel_told"]), (&json!("cancelled"), &Value::Null));
    assert_ne!(row(&mut admin, &of_admin).await["status"], "cancelled");
    let cancels = || -> Vec<Value> {
        k.world().got.iter().filter(|r| r["verb"] == "cancel").map(|r| r["args"].clone()).collect()
    };
    wait("the Pi was told", async || cancels() == [json!({ "ids": [of_a] })]).await;
    // the one after it has its turn
    k.came(&of_admin).await;
    is(&k.send(&mut a, json!({ "verb": "climate-on" })).await, 403, "not_allowed");

    // the car's switch, with the password alone
    let off = k.url("/control/off");
    is(&admin.post(&off, json!({})).await, 403, "password_needed");
    ok(admin.post(&off, json!({ "confirm_password": ADMIN_PASSWORD })).await);
    let v = row(&mut admin, &of_admin).await;
    assert_eq!(v["status"], "cancelled", "at once, not when the Pi answers");
    assert_eq!(v["cancel_why"], "control_off");
    wait("the Pi was told", async || cancels().last() == Some(&json!({ "all": true }))).await;
    k.audited(&mut admin, "car-command-cancelled", 3).await;
    k.later(&mut admin, &link, 1).await;
    let sent = count(&k).await;
    let r = k.send(&mut admin, json!({ "verb": "lock" })).await;
    assert_eq!((r.status, r.json()["error"]["reason"].clone()), (403, json!("car_off")));
    assert_eq!(count(&k).await, sent);
    assert!(k.world().sends.is_empty());
}

/// An account that loses the car, and a car that is unpaired, end what is under way in the same step.
#[tokio::test]
async fn a_car_taken_away_or_unpaired_cancels_what_is_under_way() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, id) = driver(&k, &mut admin, "driver-a").await;
    k.world().acts = Acts::Silent;
    let of_a = k.sent(&mut a, "climate-on", json!({})).await;
    k.came(&of_a).await;
    let of_admin = k.sent(&mut admin, "honk", json!({})).await;

    let account = format!("/api/v1/accounts/{id}");
    let version = ok(admin.get(&account).await)["version"].clone();
    let cars = json!({ "version": version, "cars": [format!("c{}", k.blue)], "confirm_password": ADMIN_PASSWORD });
    ok(admin.patch(&account, cars).await);
    assert_eq!(k.command(&mut admin, &of_a).await["status"], "cancelled");
    assert_ne!(k.command(&mut admin, &of_admin).await["status"], "cancelled");
    k.came(&of_admin).await;
    is(&k.send(&mut a, json!({ "verb": "climate-on" })).await, 404, "no_such_car");

    let before = cancels(&k).len();
    ok(admin.delete(&k.url("/control/pairing"), json!({ "confirm_password": ADMIN_PASSWORD })).await);
    assert_eq!(k.command(&mut admin, &of_admin).await["status"], "cancelled");
    // (its login is gone: what ends it at the Pi goes out before)
    link.closed().await;
    assert_eq!(cancels(&k)[before..], [json!({ "all": true })]);
    let said = k.audited(&mut admin, "car-command-cancelled", 2).await;
    assert!(!said[1].contains("could not be told"), "{said:?}");
}

/// Without a paired car, the server no longer picks the signals that confirm commands out of the live frames (here the
/// Pi was away, so it was sent no cancel).
#[tokio::test]
async fn after_the_last_unpairing_no_signal_is_watched() {
    let (k, mut admin, link) = Kit::ready().await;
    let watched = || {
        k.frame(0x118, &[("DI_gear", 1.0)]);
        k.engine.live_can_watched(k.car, "DI_gear").is_some()
    };
    wait("the gear is watched", async || watched()).await;
    drop(link);
    offline(&k, &mut admin).await;
    ok(admin.delete(&k.url("/control/pairing"), json!({ "confirm_password": ADMIN_PASSWORD })).await);
    wait("the gear is not watched any more", async || !watched()).await;
}

#[tokio::test]
async fn a_pi_that_was_faster_than_the_cancel() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Silent;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.came(&id).await;
    // (its done is on the way when control is turned off)
    let out = k.world().finish(&id, "done", "ok", "");
    ok(admin.post("/api/v1/car-control/off", json!({ "confirm_password": ADMIN_PASSWORD })).await);
    assert_eq!(k.command(&mut admin, &id).await["status"], "cancelled");
    link.publish_all(out);
    wait("the answer came", async || k.command(&mut admin, &id).await["late"] == true).await;
    let v = k.command(&mut admin, &id).await;
    assert_eq!((&v["status"], &v["late_status"]), (&json!("cancelled"), &json!("done")));
    let said = k.audited(&mut admin, "car-command-done", 1).await;
    assert!(said[0].contains("after it was cancelled"), "{said:?}");
}

#[tokio::test]
async fn what_is_taken_of_the_pis_answers() {
    let (k, mut admin, link) = Kit::ready().await;
    // the other car with a Pi of its own
    let theirs = Arc::new(Mutex::new(World::new(&format!("c{}", k.blue), k.s.clock_ms.clone())));
    theirs.lock().unwrap().seed = [8; 32];
    let login = Kit::pair_car(&mut admin, k.blue, &theirs).await;
    let blue = Link::open(&k, &login, Some(theirs.clone()), None).await;
    blue.status();

    k.world().acts = Acts::Silent;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    let req = k.came(&id).await;
    let answer = |code: &str, msg: &str| k.world().result(&req, "failed", code, msg);
    let unchanged = async |admin: &mut Client| {
        // (what was published before this status was read before it)
        k.later(admin, &link, 1).await;
        assert_eq!(k.command(admin, &id).await["status"], "queued");
    };

    // not signed by its key
    let key = envelope::signing_key(&[99; 32]);
    let forged = envelope::seal(Kind::Res, &key, answer("timeout", "").to_string().as_bytes());
    link.publish(Kind::Res, forged.into());
    unchanged(&mut admin).await;
    k.audited(&mut admin, "car-link-bad-signature", 1).await;
    assert!(k.banners(&mut admin).await.contains_key("bad_signature"));
    assert!(k.notice(&mut admin, "car_link_bad_signature").await.is_some());
    ok(admin.post(&k.url("/control/acknowledge"), json!({})).await);
    assert!(!k.banners(&mut admin).await.contains_key("bad_signature"));
    // signed by the other car's Pi, on its own topic with this car's id; and of another number
    let sealed = theirs.lock().unwrap().seal(Kind::Res, &answer("timeout", ""));
    blue.publish(Kind::Res, sealed);
    let mut wrong = answer("timeout", "");
    wrong["seq"] = json!(999_999);
    link.say(Kind::Res, &wrong);
    // a final without what a final has
    let mut half = answer("timeout", "");
    half.as_object_mut().unwrap().remove("log_n");
    link.say(Kind::Res, &half);
    unchanged(&mut admin).await;

    // the real one: its words made plain, its state only what the verb may say
    let mut v = answer("timeout", "<script>alert(1)</script>\u{202e}\u{7}\nno  link");
    v["after"] = json!({ "hvac_on": false, "vin": "x", "locked": true });
    link.say(Kind::Res, &v);
    let got = k.until(&mut admin, &id, "failed").await;
    assert_eq!(got["msg"], "<script>alert(1)</script> no link");
    assert_eq!((&got["code"], &got["after"]), (&json!("timeout"), &json!({ "hvac_on": false })));
    // the same again is nothing new; another one is a conflict, and the first counts
    link.say(Kind::Res, &v);
    k.later(&mut admin, &link, 1).await;
    k.audited(&mut admin, "car-command-failed", 1).await;
    assert_eq!(k.command(&mut admin, &id).await["conflict"], json!(false));
    let mut other = k.world().result(&req, "done", "ok", "");
    other["after"] = json!({ "hvac_on": true });
    link.say(Kind::Res, &other);
    k.audited(&mut admin, "car-command-conflict", 1).await;
    let got = k.command(&mut admin, &id).await;
    assert_eq!((&got["status"], &got["conflict"]), (&json!("failed"), &json!(true)));

    // a code it may not say
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    let req = k.came(&id).await;
    let v = k.world().result(&req, "failed", "anything at all", "");
    link.say(Kind::Res, &v);
    assert_eq!(k.until(&mut admin, &id, "failed").await["code"], "other");
}

#[tokio::test]
async fn an_old_status_says_nothing() {
    let (k, mut admin, link) = Kit::ready().await;
    k.later(&mut admin, &link, 1000).await;
    let mut old = k.world().status(&link.conn, 1);
    old["ble"] = json!("down");
    link.say(Kind::Status, &old);
    // (an answer published after it is read after it)
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    let r = ok(admin.get(&k.url("/control")).await)["reachability"].clone();
    assert_eq!((&r["ble"], &r["online"]), (&json!("connected"), &json!(true)));
}

#[tokio::test]
async fn a_server_that_restarts_never_sends_again() {
    let (mut k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Waits;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "accepted").await;
    let by = k.command(&mut admin, &id).await["answer_by_ms"].as_u64().unwrap();
    drop(link);
    k.restart().await;
    assert_eq!(k.command(&mut admin, &id).await["status"], "accepted");
    k.s.advance(by + 1 - k.now());
    k.until(&mut admin, &id, "unknown").await;
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    assert_eq!(k.world().got.iter().filter(|r| r["id"] == json!(id)).count(), 1);
    assert_eq!(k.world().got.iter().filter(|r| r["verb"] == "climate-on").count(), 1);
    // the final the Pi sends again when it is back still counts, also days of commands later the number goes on
    let mut seqs: Vec<u64> = Vec::new();
    link.finish(&id, "failed", "timeout", "");
    k.until(&mut admin, &id, "failed").await;
    k.world().acts = Acts::Runs;
    let next = k.sent(&mut admin, "lock", json!({})).await;
    k.until(&mut admin, &next, "done").await;
    seqs.extend(k.world().got.iter().map(|r| r["seq"].as_u64().unwrap()));
    assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{seqs:?}");
}

#[tokio::test]
async fn nothing_is_paired() {
    let (k, mut admin) = Kit::unpaired().await;
    ok(admin.get(SETTINGS).await);
    let v = ok(admin.get(&k.url("/control")).await);
    assert_eq!(v["reachability"]["control"], "unpaired");
    assert!(k.banners(&mut admin).await.contains_key("unpaired"));
    assert!(k.history(&mut admin).await.is_empty());
    let r = k.send(&mut admin, json!({ "verb": "climate-on" })).await;
    is(&r, 403, "not_allowed");
    is(&admin.post(&k.url("/control/acknowledge"), json!({})).await, 409, "not_paired");
    ok(admin.get(&k.url("/control/pi-log")).await);
    assert!(web::control::store::link(k.engine.db(), &k.slug()).unwrap().is_none(), "nothing is written");
    assert!(k.engine.db().setting(web::control::settings::KEY).unwrap().is_none());
}

// ---------------------------------------------------------------- the schedules' commands, as the service takes them

const HOME: &str = "ch-1790000001";
const HEAT: &str = "bh-1790000003";

fn edit_home(base: u64) -> Value {
    args(base, charge("Home", 100), json!({ "item": HOME, "type": "charge" }))
}

fn edit_heat(base: u64, start: u64) -> Value {
    args(base, heat("Morning", start), json!({ "item": HEAT, "type": "battery_heat" }))
}

async fn scheds() -> (Kit, Client, carlink_kit::Link) {
    Kit::scheds(&[(HOME, charge("Home", 120)), (HEAT, heat("Morning", 300))]).await
}

#[tokio::test]
async fn each_route_has_its_own_verbs() {
    let (k, mut admin, _link) = scheds().await;
    let ver = k.world().scheds.ver;
    let before = count(&k).await;
    for (verb, a) in [
        ("sched-add", args(ver, heat("New", 60), json!({ "type": "battery_heat" }))),
        ("sched-edit", edit_home(ver)),
        ("sched-delete", json!({ "base_version": ver, "item": HOME })),
        ("warmup-set", args(ver, warmup(true, 44), json!({}))),
        ("warmup-test-start", json!({})),
        ("warmup-test-stop", json!({})),
    ] {
        is(&k.send(&mut admin, json!({ "verb": verb, "args": a })).await, 400, "unknown_verb");
    }
    for verb in ["wake", "climate-on", "charge-schedule-add", "ping", "cancel", "boombox"] {
        is(&k.edit(&mut admin, verb, json!({})).await, 400, "unknown_verb");
    }
    let r = k.edit(&mut admin, "sched-edit", edit_home(ver + 1)).await;
    is(&r, 400, "bad_args");
    assert_eq!(r.json()["error"]["field"], "base_version");
    assert_eq!(count(&k).await, before);
    // one that was sent is in the history and the audit log like any other
    let id = k.edited(&mut admin, "sched-edit", edit_home(ver)).await;
    k.until(&mut admin, &id, "done").await;
    let v = k.history(&mut admin).await.remove(0);
    assert_eq!((&v["id"], &v["group"], &v["args"]["item"]), (&json!(id), &json!("schedules"), &json!(HOME)));
    assert!(k.audited(&mut admin, "car-command-sent", 1).await[0].contains("\"Change a schedule\""));
}

#[tokio::test]
async fn what_is_only_the_pis_own_needs_no_car() {
    let (k, mut admin, link) = scheds().await;
    let ver = k.world().scheds.ver;
    let heat_now = || json!({});

    // no Bluetooth: the Pi's own schedules alone
    k.world().ble = "no_key";
    k.later(&mut admin, &link, 1).await;
    is(&k.edit(&mut admin, "sched-edit", edit_home(ver)).await, 409, "ble_down");
    is(&k.edit(&mut admin, "warmup-test-start", heat_now()).await, 409, "ble_down");
    let id = k.edited(&mut admin, "sched-edit", edit_heat(ver, 290)).await;
    k.outcome(&mut admin, &id, "saved").await;
    k.world().ble = "connected";
    k.later(&mut admin, &link, MIN).await;

    // the car's frames say D
    k.watched_frame(0x118, &[("DI_gear", 4.0)]).await;
    for (verb, a) in [("sched-edit", edit_home(ver)), ("warmup-test-start", heat_now())] {
        let r = k.edit(&mut admin, verb, a).await;
        is(&r, 409, "not_in_park");
        assert_eq!(r.json()["error"]["gear"], "D");
    }
    let new = args(ver, charge("New", 60), json!({ "type": "charge" }));
    is(&k.edit(&mut admin, "sched-add", new).await, 409, "not_in_park");
    let id = k.edited(&mut admin, "warmup-set", args(ver, warmup(true, 44), json!({}))).await;
    k.outcome(&mut admin, &id, "saved").await;
    let id = k.edited(&mut admin, "sched-edit", edit_heat(ver + 1, 280)).await;
    k.outcome(&mut admin, &id, "saved").await;
    assert!(k.world().sends.is_empty());
    tokio::time::sleep(std::time::Duration::from_millis(5200)).await;
    k.later(&mut admin, &link, MIN).await;

    // a command under way holds back every other, but never what is only the Pi's own
    let ver = k.world().scheds.ver;
    k.world().acts = Acts::Waits;
    let first = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &first, "accepted").await;
    let r = k.edit(&mut admin, "warmup-test-start", heat_now()).await;
    assert_eq!((r.status, &r.json()["waiting"]), (202, &json!(true)), "{}", r.text());
    let test = r.json()["id"].as_str().unwrap().to_string();
    let v = k.schedules(&mut admin).await;
    let of = |id: &str| v["pending"].as_array().unwrap().iter().find(|p| p["id"] == *id).cloned().unwrap();
    assert_eq!(of(&test)["waiting"], json!(true), "{v}");
    let settings = k.edited(&mut admin, "warmup-set", args(ver, warmup(false, 44), json!({}))).await;
    k.until(&mut admin, &settings, "accepted").await;
    link.finish(&first, "done", "ok", "");
    k.until(&mut admin, &first, "done").await;
    k.until(&mut admin, &test, "accepted").await;
    link.finish(&test, "done", "ok", "");
    k.until(&mut admin, &test, "done").await;
    // (that one is under way still: it holds back nothing)
    let mine = k.edited(&mut admin, "sched-edit", edit_home(ver)).await;
    k.until(&mut admin, &mine, "accepted").await;
    for id in [&settings, &mine] {
        link.finish(id, "done", "ok", "");
        k.outcome(&mut admin, id, "saved").await;
    }
    k.later(&mut admin, &link, MIN).await;
    let ver = k.world().scheds.ver;
    let risky = k.sent(&mut admin, "unlock", json!({})).await;
    k.until(&mut admin, &risky, "accepted").await;
    let r = k.edit(&mut admin, "sched-edit", edit_home(ver)).await;
    assert_eq!((r.status, &r.json()["waiting"]), (202, &json!(true)), "{}", r.text());
    let id = k.edited(&mut admin, "sched-edit", edit_heat(ver, 270)).await;
    k.until(&mut admin, &id, "accepted").await;

    // nobody listens
    let had = k.history(&mut admin).await.len();
    drop(link);
    wait("the Pi is gone", async || k.schedules(&mut admin).await["pi"]["online"] == false).await;
    for (verb, a) in [("sched-edit", edit_heat(ver, 260)), ("warmup-test-stop", heat_now())] {
        is(&k.edit(&mut admin, verb, a).await, 409, "pi_offline");
    }
    assert_eq!(k.history(&mut admin).await.len(), had);
}

#[tokio::test]
async fn edits_and_warm_up_tests_have_no_limit() {
    let (k, mut admin, _link) = scheds().await;
    for verb in ["warmup-test-start"; 6] {
        let id = k.edited(&mut admin, verb, json!({})).await;
        k.until(&mut admin, &id, "done").await;
    }
    let id = k.edited(&mut admin, "warmup-test-stop", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    for _ in 0..25 {
        let gone = json!({ "base_version": 1, "item": "ch-1790000009" });
        is(&k.edit(&mut admin, "sched-delete", gone).await, 409, "changed_on_pi");
    }
}

#[tokio::test]
async fn the_schedules_turned_off_cancel_their_commands() {
    let (k, mut admin, link) = scheds().await;
    k.world().acts = Acts::Silent;
    let ver = k.world().scheds.ver;
    let key = carlink_kit::new_key();
    let body = json!({ "verb": "sched-edit", "args": edit_heat(ver, 200) }).to_string();
    let h = [("content-type", "application/json"), ("idempotency-key", key.as_str())];
    let url = k.url("/schedules/commands");
    let r = admin.request("POST", &url, Some(body.as_bytes()), &h).await;
    assert_eq!((r.status, &r.json()["replayed"]), (202, &json!(false)), "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    // the same press again is the same command
    let again = admin.request("POST", &url, Some(body.as_bytes()), &h).await;
    assert_eq!((&again.json()["id"], &again.json()["replayed"]), (&json!(id), &json!(true)));
    k.came(&id).await;
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "groups": ["comfort"] } } })).await;
    assert_eq!(k.command(&mut admin, &id).await["status"], "cancelled");
    wait("the Pi was told", async || {
        k.world().got.iter().any(|r| r["verb"] == "cancel" && r["args"] == json!({ "ids": [id] }))
    })
    .await;
    is(&admin.get(&k.url("/schedules")).await, 404, "no_such_car");
    let r = k.edit(&mut admin, "sched-edit", edit_heat(ver, 200)).await;
    is(&r, 404, "no_such_car");
    // turned on again, the list is back from what the broker holds, and nothing is sent for it
    let before = count(&k).await;
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "groups": ["comfort", "schedules"] } } })).await;
    let v = k.schedules(&mut admin).await;
    assert_eq!((&v["ver"], v["items"].as_array().unwrap().len()), (&json!(ver), 3));
    k.later(&mut admin, &link, 1000).await;
    assert_eq!(count(&k).await, before);
}

// ---- a message the Sentry USB did not sign (H.2)

/// Something comes over the link that the pinned key did not sign, and the server has read it.
async fn forged(k: &Kit, admin: &mut Client, link: &carlink_kit::Link) {
    let key = envelope::signing_key(&[99; 32]);
    let bad = envelope::seal(Kind::Status, &key, k.world().status(&link.conn, 900).to_string().as_bytes());
    link.publish(Kind::Status, bad.into());
    wait("it is marked", async || k.banners(admin).await.contains_key("bad_signature")).await;
}

#[tokio::test]
async fn nothing_new_goes_out_until_an_admin_looked_at_a_wrong_signature() {
    let (k, mut admin, link) = scheds().await;
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    let ack = k.url("/control/acknowledge");
    // a command and an edit the Sentry USB has and did not end yet
    k.world().acts = Acts::Waits;
    let ver = k.world().scheds.ver;
    let command = k.sent(&mut a, "climate-on", json!({})).await;
    let edit = k.edited(&mut admin, "sched-edit", edit_heat(ver, 200)).await;
    for id in [&command, &edit] {
        k.until(&mut admin, id, "accepted").await;
    }
    forged(&k, &mut admin, &link).await;

    // new ones are refused on both routes, by everyone, what is only the Pi's own too; nothing of them went out
    let sent = count(&k).await;
    let key = carlink_kit::new_key();
    let lock = json!({ "verb": "lock" });
    is(&k.send_with(&mut admin, lock.clone(), &key).await, 409, "bad_signature");
    is(&k.send(&mut a, json!({ "verb": "wake" })).await, 409, "bad_signature");
    is(&k.edit(&mut admin, "sched-edit", edit_home(ver)).await, 409, "bad_signature");
    is(&k.edit(&mut admin, "warmup-set", args(ver, warmup(true, 44), json!({}))).await, 409, "bad_signature");
    is(&k.edit(&mut admin, "warmup-test-stop", json!({})).await, 409, "bad_signature");
    assert_eq!(count(&k).await, sent);
    // what was under way is not lost: it waits and ends as it would have
    for id in [&command, &edit] {
        assert_eq!(k.command(&mut admin, id).await["status"], "accepted");
    }
    link.finish(&edit, "done", "ok", "");
    k.outcome(&mut admin, &edit, "saved").await;
    link.finish(&command, "done", "ok", "");
    k.until(&mut a, &command, "done").await;

    // a driver can't end it; an admin can, and the same press then goes out
    is(&a.post(&ack, json!({})).await, 403, "not_allowed");
    k.world().acts = Acts::Runs;
    ok(admin.post(&ack, json!({})).await);
    assert!(!k.banners(&mut admin).await.contains_key("bad_signature"));
    let r = k.send_with(&mut admin, lock, &key).await;
    assert_eq!((r.status, &r.json()["replayed"]), (202, &json!(false)), "{}", r.text());
    let ver = k.world().scheds.ver;
    let id = k.edited(&mut admin, "sched-edit", edit_home(ver)).await;
    k.outcome(&mut admin, &id, "saved").await;
}

#[tokio::test]
async fn a_wrong_signature_stops_no_stop_and_can_always_be_looked_at() {
    let (mut k, mut admin, link) = Kit::ready().await;
    let cookies: Vec<String> = admin.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut s = admin.open_stream("/api/v1/events", &[("Cookie", &cookies.join("; "))]).await;
    let ack = k.url("/control/acknowledge");
    k.world().acts = Acts::Silent;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.came(&id).await;
    forged(&k, &mut admin, &link).await;
    // the open pages are told
    read_until(&mut s, "\"bad_signature_ms\":1", 10_000).await;
    drop(s);
    // turning control off still cancels, here and at the Sentry USB
    let off = json!({ "confirm_password": ADMIN_PASSWORD });
    ok(admin.post(&k.url("/control/off"), off.clone()).await);
    assert_eq!(k.command(&mut admin, &id).await["status"], "cancelled");
    wait("the Pi was told", async || k.world().got.iter().any(|r| r["verb"] == "cancel")).await;

    // with the Sentry USB gone, a restart later and its control off: it is there still, and an admin ends it
    drop(link);
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    assert!(k.banners(&mut admin).await.contains_key("bad_signature"));
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "enabled": true } } })).await;
    // (said before that it is offline: that ends by itself, this does not)
    is(&k.send(&mut admin, json!({ "verb": "lock" })).await, 409, "bad_signature");
    ok(admin.post("/api/v1/car-control/off", off.clone()).await);
    ok(admin.post(&ack, json!({})).await);
    assert!(!k.banners(&mut admin).await.contains_key("bad_signature"));
    assert!(k.notice(&mut admin, "car_link_bad_signature").await.is_none());
    k.settings(&mut admin, json!({ "enabled": true })).await;
    is(&k.send(&mut admin, json!({ "verb": "lock" })).await, 409, "pi_offline");
    // looked at with nothing to look at: no harm
    ok(admin.post(&ack, json!({})).await);

    // and a car with one can be unpaired; paired again it has none
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    forged(&k, &mut admin, &link).await;
    ok(admin.delete(&k.url("/control/pairing"), off).await);
    is(&admin.post(&ack, json!({})).await, 409, "not_paired");
    k.pair(&mut admin).await;
    let link = k.connect().await;
    link.status();
    k.verified(&mut admin).await;
    assert!(!k.banners(&mut admin).await.contains_key("bad_signature"));
}

/// F.4: the Sentry USB's own switches, as its signed status says them, are beside ours in the settings.
#[tokio::test]
async fn the_settings_show_what_the_sentry_usbs_own_switches_say() {
    let (k, mut admin) = Kit::paired().await;
    let pi = async |admin: &mut Client| ok(admin.get(carlink_kit::SETTINGS).await)["cars"][0]["pi"].clone();
    assert_eq!(pi(&mut admin).await, Value::Null, "not heard yet");
    let version = ok(admin.get(carlink_kit::SETTINGS).await)["version"].clone();
    k.world().control_on = false;
    k.world().allow = vec![carlink::registry::Group::Comfort];
    let link = k.connect().await;
    link.status();
    k.verified(&mut admin).await;
    let v = pi(&mut admin).await;
    assert_eq!((&v["control_on"], &v["allow"], &v["online"]), (&json!(false), &json!(["comfort"]), &json!(true)));
    assert_eq!((&v["car_code_required"], &v["car_code_slots"]), (&json!(false), &json!(0)));
    assert_eq!((&v["remote_start"], &v["version"]), (&json!(true), &json!("1.0.0")));
    for k in ["key_add", "key_remove", "key_temporary"] {
        assert_eq!(v[k], json!(true), "{k}");
    }
    let verbs = json!(["lock", "key-remove"]);
    k.world().more.insert("verbs".into(), verbs);
    k.later(&mut admin, &link, 1).await;
    let v = pi(&mut admin).await;
    let knows = ["remote_start", "key_add", "key_remove", "key_temporary"].map(|k| v[k] == json!(true));
    assert_eq!(knows, [false, false, true, false], "{v}");
    {
        let mut w = k.world();
        (w.control_on, w.told_car_code) = (true, true);
        w.allow.push(carlink::registry::Group::Access);
    }
    k.later(&mut admin, &link, 1000).await;
    let v = pi(&mut admin).await;
    assert_eq!((&v["control_on"], &v["car_code_required"]), (&json!(true), &json!(true)));
    assert_eq!(v["allow"], json!(["comfort", "access"]));
    // gone for a while: what it said last, and how long ago; what it says is no change of the settings
    k.s.advance(10 * carlink_kit::MIN);
    let v = pi(&mut admin).await;
    assert_eq!((&v["online"], &v["status_age_ms"]), (&json!(false), &json!(10 * carlink_kit::MIN)));
    assert_eq!(ok(admin.get(carlink_kit::SETTINGS).await)["version"], version);
    // the car that is not paired has none
    assert_eq!(ok(admin.get(carlink_kit::SETTINGS).await)["cars"][1]["pi"], Value::Null);
}

// ---- what the Pi is owed (G.5)

/// The cancels the Pi got: their args.
fn cancels(k: &Kit) -> Vec<Value> {
    k.world().got.iter().filter(|r| r["verb"] == "cancel").map(|r| r["args"].clone()).collect()
}

/// The Pi's answer to the last cancel is here: nothing is owed any more.
async fn nothing_owed(k: &Kit) {
    wait("its answer is here", async || {
        let rec = k.engine.db().kv().get("car-links", &k.slug()).unwrap().unwrap();
        let owed = serde_json::from_slice::<Value>(&rec).unwrap()["owed"].clone();
        owed["all"] != json!(true) && owed["ids"].as_array().is_none_or(Vec::is_empty)
    })
    .await;
}

async fn offline(k: &Kit, admin: &mut Client) {
    let url = k.url("/control");
    wait("the Pi is gone", async || ok(admin.get(&url).await)["reachability"]["online"] == false).await;
}

#[tokio::test]
async fn a_pi_that_was_away_is_told_to_stop_once_it_is_back() {
    let (mut k, mut admin, mut link) = Kit::ready().await;
    for restart in [false, true] {
        k.world().acts = Acts::Silent;
        let id = k.sent(&mut admin, "climate-on", json!({})).await;
        k.came(&id).await;
        drop(link);
        offline(&k, &mut admin).await;
        let before = cancels(&k).len();
        ok(admin.post("/api/v1/car-control/off", json!({ "confirm_password": ADMIN_PASSWORD })).await);
        assert_eq!(k.command(&mut admin, &id).await["status"], "cancelled");
        let said = k.audited(&mut admin, "car-command-cancelled", 1 + usize::from(restart)).await;
        assert!(said.last().unwrap().contains("could not be told yet"), "{said:?}");
        if restart {
            k.restart().await;
            admin = k.s.sign_in_admin().await;
        }
        link = k.connect().await;
        link.status();
        wait("the Pi was told", async || cancels(&k).len() > before).await;
        assert_eq!(cancels(&k)[before..], [json!({ "all": true })]);
        // answered: it is not told again, and what is sent after it is not ended by it (the clock goes on only once
        // the answer is here, or it would be due again)
        nothing_owed(&k).await;
        k.later(&mut admin, &link, MIN).await;
        k.settings(&mut admin, json!({ "enabled": true })).await;
        k.world().acts = Acts::Runs;
        let id = k.sent(&mut admin, "climate-on", json!({})).await;
        k.until(&mut admin, &id, "done").await;
        k.later(&mut admin, &link, 10 * MIN).await;
        assert_eq!(cancels(&k).len(), before + 1, "{restart} {:?}", k.world().got);
    }
}

#[tokio::test]
async fn a_cancel_the_pi_refused_goes_out_again() {
    let (k, mut admin, link) = Kit::ready().await;
    let (mut a, of_a) = driver(&k, &mut admin, "driver-a").await;
    k.world().acts = Acts::Silent;
    let id = k.sent(&mut a, "climate-on", json!({})).await;
    k.came(&id).await;
    // (a Pi that lost its clock refuses every command, this one too)
    k.world().clock_synced = false;
    k.grant(&mut admin, &of_a, json!({ "role": "viewer" })).await;
    let want = json!({ "ids": [id] });
    wait("the Pi was told", async || cancels(&k) == [want.clone()]).await;
    k.later(&mut admin, &link, 10_000).await;
    assert_eq!(cancels(&k).len(), 1, "not again at once");
    k.later(&mut admin, &link, 21_000).await;
    wait("told again", async || cancels(&k).len() == 2).await;
    k.world().clock_synced = true;
    k.later(&mut admin, &link, 61_000).await;
    wait("and again", async || cancels(&k) == [want.clone(), want.clone(), want.clone()]).await;
    nothing_owed(&k).await;
    for _ in 0..10 {
        k.later(&mut admin, &link, 5 * MIN).await;
    }
    assert_eq!(cancels(&k).len(), 3, "it said that it did");
}

#[tokio::test]
async fn heating_started_from_here_ends_with_the_right_to_it() {
    let (k, mut admin, link) = scheds().await;
    let id = k.edited(&mut admin, "warmup-test-start", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    // (its effect is looked for, then it is an ended command like any other)
    k.later(&mut admin, &link, 2 * MIN).await;
    assert!(cancels(&k).is_empty());
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "groups": ["comfort"] } } })).await;
    wait("the Pi was told", async || cancels(&k) == [json!({ "ids": [id] })]).await;
    assert_eq!(k.command(&mut admin, &id).await["status"], "done", "what it was stays");
    let said = k.audited(&mut admin, "car-command-cancelled", 1).await;
    assert!(said[0].contains("the heating it started ends"), "{said:?}");
}

// ---- who is told of whom

#[tokio::test]
async fn an_admin_of_some_cars_is_not_told_of_accounts_of_others() {
    let (k, mut admin, link) = scheds().await;
    let mut some = k.s.admin_of(&mut admin, &[k.car]).await;
    let (mut a, _) = driver(&k, &mut admin, "driver-a").await;
    // (the admin sees every car, and this account one that the limited admin does not)
    let of_a = k.sent(&mut a, "climate-on", json!({})).await;
    k.until(&mut a, &of_a, "done").await;
    k.later(&mut admin, &link, MIN).await;
    let of_admin = k.sent(&mut admin, "lock", json!({})).await;
    k.until(&mut admin, &of_admin, "done").await;
    let ver = k.world().scheds.ver;
    let edit = k.edited(&mut admin, "sched-edit", edit_heat(ver, 250)).await;
    k.outcome(&mut admin, &edit, "saved").await;
    for (c, sees) in [(&mut admin, true), (&mut some, false)] {
        let name = if sees { json!(ADMIN) } else { json!(null) };
        assert_eq!(k.command(c, &of_a).await["actor"]["name"], "driver-a");
        let v = k.command(c, &of_admin).await;
        assert_eq!((&v["actor"]["kind"], &v["actor"]["name"]), (&json!("account"), &name));
        let mut by = Vec::new();
        wait("who made the change is told", async || {
            let v = k.schedules(c).await;
            let all = v["recent"].as_array().unwrap().iter().map(|r| r["by"].clone());
            by = all.filter(|b| !b.is_null()).collect();
            !by.is_empty()
        })
        .await;
        assert_eq!((by.len(), &by[0]["name"], by[0]["account"].is_null()), (1, &name, !sees), "{by:?}");
        wait("the end is in the audit log", async || {
            let all = ok(c.get("/api/v1/audit?limit=500").await);
            all["items"].as_array().unwrap().iter().filter(|r| r["action"] == "car-command-done").count() >= 3
        })
        .await;
        let all = ok(c.get("/api/v1/audit?limit=500").await);
        for r in all["items"].as_array().unwrap().iter().filter(|r| r["action"] == "car-command-done") {
            let said = r["summary"].as_str().unwrap();
            assert!(!said.contains(ADMIN) && !said.contains("driver-a"), "{said}");
            let who = if said.contains("Turn climate on") { json!("driver-a") } else { name.clone() };
            assert_eq!(r["account"], who, "{r}");
        }
    }
}

#[tokio::test]
async fn a_driver_with_no_right_left_hears_of_no_command() {
    let (k, mut admin, _link) = Kit::ready().await;
    let (mut a, of_a) = driver(&k, &mut admin, "driver-a").await;
    let cookies: Vec<String> = a.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut s = a.open_stream("/api/v1/events", &[("Cookie", &cookies.join("; "))]).await;
    read_until(&mut s, ": connected", 5000).await;
    k.world().acts = Acts::Silent;
    let id = k.sent(&mut a, "climate-on", json!({})).await;
    read_until(&mut s, "\"status\":\"queued\"", 5000).await;
    k.grant(&mut admin, &of_a, json!({ "role": "none" })).await;
    assert_eq!(k.command(&mut admin, &id).await["status"], "cancelled");
    let more = read_until(&mut s, "event: command", 1500).await;
    assert!(events(&more, "command").is_empty(), "{more}");
}

/// Sends a `POST` whose body comes only after `between`.
async fn slow_post(k: &Kit, c: &Client, path: &str, body: &str, between: impl AsyncFnOnce()) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let tcp = tokio::net::TcpStream::connect(k.s.addr).await.unwrap();
    let name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
    let mut s = tokio_rustls::TlsConnector::from(k.s.tls.clone()).connect(name, tcp).await.unwrap();
    let cookies: Vec<String> = c.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nX-Sentry-Mate: 1\r\nCookie: {}\r\n\
         Content-Type: application/json\r\nIdempotency-Key: {}\r\nContent-Length: {}\r\n\r\n",
        cookies.join("; "),
        new_key(),
        body.len()
    );
    s.write_all(head.as_bytes()).await.unwrap();
    s.flush().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    between().await;
    s.write_all(body.as_bytes()).await.unwrap();
    s.flush().await.unwrap();
    let mut raw = Vec::new();
    let _ = s.read_to_end(&mut raw).await;
    String::from_utf8_lossy(&raw).into_owned()
}

#[tokio::test]
async fn a_session_ended_meanwhile_sends_nothing() {
    let (k, mut admin, _link) = Kit::ready().await;
    let (a, _) = driver(&k, &mut admin, "driver-a").await;
    let before = count(&k).await;
    // signed in when the request came, and signed out before its command was read
    let mut same = a.clone();
    let out = async || ok(same.delete("/api/v1/session", json!({})).await);
    let mut out = Some(out);
    let answer = slow_post(&k, &a, &k.url("/commands"), "{\"verb\":\"climate-on\"}", async || {
        (out.take().unwrap())().await;
    })
    .await;
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert_eq!(count(&k).await, before);
    assert!(k.history(&mut admin).await.is_empty());
}

#[tokio::test]
async fn a_record_that_cant_be_read_stops_no_car() {
    let (mut k, mut admin, link) = Kit::ready().await;
    let blue = Arc::new(Mutex::new(World::new(&format!("c{}", k.blue), k.s.clock_ms.clone())));
    blue.lock().unwrap().seed = [8; 32];
    let login = Kit::pair_car(&mut admin, k.blue, &blue).await;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    // (some of the first log has to be held, so that the one after the damage is the second)
    wait("its first log is held", async || {
        let v = ok(admin.get(&k.url("/control/pi-log")).await);
        v["items"].as_array().unwrap().iter().any(|e| e["id"] == json!(id) && e["segment"] == 1)
    })
    .await;
    k.later(&mut admin, &link, MIN).await;
    // (that status may have the server ask for the rest of the log, and an entry that comes after the records are
    // damaged below has it write its good link record over the damaged one: none does once the log is held whole)
    wait("all of its first log is held", async || {
        let held = ok(admin.get(&k.url("/control/pi-log")).await)["items"][0]["n"].as_u64();
        held == Some(k.world().log.len() as u64)
    })
    .await;
    drop(link);
    let hour = web::control::store::hour_of(&id).unwrap();
    let damaged = [("car-links", k.slug()), ("car-commands", format!("{}/{hour:08}", k.slug()))];
    for (ns, key) in &damaged {
        assert!(k.engine.db().kv().get(ns, key).unwrap().is_some(), "{ns} {key}");
    }
    // (damaged while the server is stopped: no part of the old one is left to write them again)
    let e = k.engine.clone();
    k.restart_with(move || {
        for (ns, key) in &damaged {
            e.db().kv().put(ns, key, b"not a record").unwrap();
        }
    })
    .await;
    admin = k.s.sign_in_admin().await;
    // the other car's Pi, paired and never heard
    let other = Link::open(&k, &login, Some(blue.clone()), None).await;
    other.status();
    let url = format!("/api/v1/cars/c{}/control/pairing", k.blue);
    wait("the other car is verified", async || ok(admin.get(&url).await)["state"] == "verified").await;
    // and this one works again, its Pi's log beside the one that was held
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.later(&mut admin, &link, MIN).await;
    // (what was seen last is said: whether the entry is in another segment, never came, or its log is still asked for)
    let mut seen = Value::Null;
    for _ in 0..400 {
        seen = ok(admin.get(&k.url("/control/pi-log")).await);
        if seen["items"].as_array().unwrap().iter().any(|e| e["id"] == json!(id) && e["segment"] == 2) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let reach = ok(admin.get(&k.url("/control")).await)["reachability"].clone();
    panic!("its log is not here within 10 s: {seen}; {reach}; the Pi's log has {} entries", k.world().log.len());
}

/// The CAN key of the made-up logs.
const CAN_KEY: &str = "cafe5eed0042";
/// 2026-01-01T00:00:00Z.
const LOGS_FROM: u64 = 1_767_225_600_000;

/// Uploads a made-up log of one minute that starts `hour` o'clock and has these frames, one a second, and waits until
/// the history has it. When its first frame was.
async fn logged(k: &Kit, judge: &ingest::Judge, hour: u64, frames: &[&[(&str, f64)]]) -> u64 {
    use sha2::Digest;
    let start = LOGS_FROM + hour * HOUR;
    let dbc = dbc::Profile::Tesla3Y.dbc();
    let mut log = String::from("# canbridge v1 app=test\n");
    for i in 0..60u64 {
        let parked: &[(&str, f64)] = &[("DI_gear", 1.0)];
        for (values, at) in [(parked, 0), (frames.get(i as usize).copied().unwrap_or(parked), 5)] {
            let msg = dbc.messages.values().find(|m| m.signals.iter().any(|s| s.name == values[0].0)).unwrap();
            assert_eq!(msg.bus, "VehicleBus");
            let (bytes, _) = dbc::encode_message(msg, values).unwrap();
            let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
            log += &format!("({}.{:06}) can0 {:03X}#{hex}\n", start / 1000 + i, at * 1000, msg.id);
        }
    }
    let xz = synth::xz::pack(log.as_bytes(), 1).unwrap();
    let side = json!({
        "format": "canbridge-candump-xz/1", "start_wall_ms": start, "end_wall_ms": start + MIN,
        "closed_because": "rotate",
    });
    let name = format!("{CAN_KEY}_20260101T{hour:02}0000Z_{hour}.log.xz");
    for (name, bytes) in [(name.clone(), xz), (format!("{name}.json"), side.to_string().into_bytes())] {
        let sha = hex::encode(sha2::Sha256::digest(&bytes));
        let size = bytes.len() as u64;
        assert!(k.engine.store().receive(&name, bytes.into(), 0, size, &sha).await.unwrap().complete);
        judge.arrived(&name).await.unwrap();
    }
    k.engine.idle().await;
    assert_eq!(k.engine.stats().failures, 0, "{:?}", k.engine.stats().last_error);
    start + 5
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_cars_logs_last_said() {
    let (mut k, mut admin) = Kit::unpaired().await;
    k.engine.assign_key(CAN_KEY, k.car).unwrap();
    k.engine.start().unwrap();
    let judge = ingest::Judge::new(k.engine.store().clone()).on_judged(k.engine.listener());
    let url = k.url("/control/last-known");
    let nothing = json!({ "state": {}, "amps_max": null, "fitted": { "homelink": null, "rear_seat_heat": null } });

    // four logs: the oldest is not looked at
    logged(&k, &judge, 1, &[&[("UI_accessoryPowerRequest", 1.0)]]).await;
    let two = logged(
        &k,
        &judge,
        2,
        &[
            &[("UI_speedLimit", 121.0)],
            &[("GTW_homelinkType", 0.0), ("GTW_rearSeatHeaters", 1.0)],
            &[("UI_hvacReqUserPowerState", 1.0)],
        ],
    )
    .await;
    logged(&k, &judge, 3, &[&[("BMS_uiChargeStatus", 3.0)]]).await;
    let four =
        logged(&k, &judge, 4, &[&[("UI_hvacReqUserPowerState", 1.0)], &[("UI_hvacReqUserPowerState", 0.0)]]).await;
    assert_eq!(ok(admin.get(&url).await), nothing, "not paired: its logs are not read");

    k.pair(&mut admin).await;
    let v = ok(admin.get(&url).await);
    let of = |v: &Value, key: &str| v["state"][key].clone();
    assert_eq!(of(&v, "hvac_on"), json!({ "value": false, "source": "smo", "at_ms": four + 1000 }), "{v}");
    assert_eq!(of(&v, "charging")["value"], json!(true), "{v}");
    assert_eq!(of(&v, "limit_mph"), json!({ "value": 75, "source": "smo", "at_ms": two }), "{v}");
    assert_eq!(v["fitted"], json!({ "homelink": false, "rear_seat_heat": true }), "{v}");
    for key in ["gear", "amps"] {
        assert_eq!(of(&v, key), Value::Null, "{key}: {v}");
    }
    // what only a log before them said is still recorded
    assert_eq!(of(&v, "keep_acc")["value"], json!(true), "{v}");

    // every turn to decode logs is taken: the same answer comes from what is kept
    let mut turns = Vec::new();
    for i in 0..web::heavy::RUNNING as u64 {
        turns.push(k.s.app.heavy.turn(u64::MAX - i).await.unwrap());
    }
    let soon = std::time::Duration::from_secs(5);
    assert_eq!(ok(tokio::time::timeout(soon, admin.get(&url)).await.unwrap()), v);
    // the other car has no logs: nothing to wait for either
    let blue = format!("/api/v1/cars/c{}/control/last-known", k.blue);
    assert_eq!(ok(tokio::time::timeout(soon, admin.get(&blue)).await.unwrap()), nothing);
    // a paired car with no log either, but with other values stored (from an import)
    let theirs = Arc::new(Mutex::new(World::new(&format!("c{}", k.blue), k.s.clock_ms.clone())));
    theirs.lock().unwrap().seed = [8; 32];
    Kit::pair_car(&mut admin, k.blue, &theirs).await;
    assert_eq!(ok(admin.get(&blue).await), nothing);
    let at_ms = k.now() - HOUR;
    let extra = model::SampleExtra { charge_limit_pct: Some(80.0), ..Default::default() };
    let sample = model::Sample { t_ms: at_ms, soc: Some(60.0), extra, ..Default::default() };
    let now = model::Now { car: k.blue, at_ms, sample, ..Default::default() };
    k.engine.db().set_now(now).unwrap();
    let times = json!({ "extra.charge_limit_pct": at_ms }).to_string();
    k.engine.db().kv().put("engine", &format!("car/{}/now_at", k.blue), times.as_bytes()).unwrap();
    let v = ok(tokio::time::timeout(soon, admin.get(&blue)).await.unwrap());
    assert_eq!(v["state"]["limit_pct"]["value"], json!(80), "{v}");
    // a newer log: what is kept is old, and it waits for its turn
    let five = logged(&k, &judge, 5, &[&[("UI_hvacReqUserPowerState", 2.0)]]).await;
    let half = std::time::Duration::from_millis(500);
    assert!(tokio::time::timeout(half, admin.get(&url)).await.is_err(), "it did not look at the new log");
    drop(turns);
    let mut admin = k.s.sign_in_admin().await;
    let v = ok(admin.get(&url).await);
    assert_eq!(of(&v, "hvac_on"), json!({ "value": true, "source": "smo", "at_ms": five }), "{v}");
    assert_eq!(of(&v, "limit_mph"), Value::Null, "the log that had it is the fourth now: {v}");
}

/// A car that charges with 48 A all along, and was driven since: the newest logs say nothing of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_current_is_that_of_the_last_ac_charge() {
    use model::{Charge, ChargeKind, ChargePoint, Source};
    let (mut k, mut admin) = Kit::unpaired().await;
    k.engine.assign_key(CAN_KEY, k.car).unwrap();
    k.engine.start().unwrap();
    let judge = ingest::Judge::new(k.engine.store().clone()).on_judged(k.engine.listener());
    let asked = [("UI_acChargeCurrentLimit", 48.0), ("UI_chargeTerminationPct", 80.0)];
    let most = [("CP_acChargeCurrentLimit", 48.0)];
    let one = logged(&k, &judge, 1, &[&asked, &most, &asked]).await;
    for hour in 2..6 {
        logged(&k, &judge, hour, &[&[("UI_acChargeCurrentLimit", 127.0)]]).await;
    }
    k.pair(&mut admin).await;
    let url = k.url("/control/last-known");
    let v = ok(admin.get(&url).await);
    assert_eq!(v["amps_max"], Value::Null, "no charge is stored yet: {v}");

    // (the car's own logs cover the first two: they are its own, as an import's copy of that time is not shown)
    let charge = |id, start_ms: u64, kind| {
        let source = if start_ms < LOGS_FROM + 6 * HOUR { "can" } else { "teslamate" };
        let mut c: Charge = serde_json::from_value(json!({ "id": id, "car": k.car, "start_ms": start_ms,
                "end_ms": start_ms + 50_000, "source": source, "rules_version": 0 }))
        .unwrap();
        c.kind = Some(kind);
        c
    };
    let ac = charge(1, one - 5, ChargeKind::Ac);
    // (a fast charge since then says nothing of it)
    k.engine.db().upsert(k.car, &[ac, charge(2, one + 2 * HOUR, ChargeKind::Dc)]).unwrap();
    let v = ok(admin.get(&url).await);
    let amps = &v["state"]["amps"];
    assert_eq!((&amps["value"], &amps["source"]), (&json!(48), &json!("smo")), "{v}");
    assert!((one..one + MIN).contains(&amps["at_ms"].as_u64().unwrap()), "as old as it is: {v}");
    assert_eq!(v["amps_max"]["value"], json!(48), "{v}");

    // a car with no logs of its charge: the current that is kept of it
    let late = LOGS_FROM + 10 * HOUR;
    let points: Vec<ChargePoint> = [2.0, 31.0, 32.0, 32.0, 32.0, 10.0]
        .iter()
        .enumerate()
        .map(|(i, a)| ChargePoint {
            t_ms: late + i as u64 * 1000,
            voltage_v: Some(240.0),
            current_a: Some(*a),
            ..ChargePoint::default()
        })
        .collect();
    let (k2, mut admin2) = Kit::paired().await;
    for k in [&k2, &k] {
        let mut weaker = charge(3, late, ChargeKind::Ac);
        weaker.car = k.car;
        k.engine.db().write_points(k.car, Source::Teslamate, late, late + MIN, &points).unwrap();
        k.engine.db().upsert(k.car, &[weaker]).unwrap();
    }
    let v = ok(admin2.get(&k2.url("/control/last-known")).await);
    let ran = json!({ "value": 32, "source": "smo", "at_ms": late + 50_000 });
    assert_eq!((&v["state"]["amps"], &v["amps_max"]), (&ran, &ran), "{v}");
    // a weaker charger since: what the car was asked for stays, and is no more than the most it takes
    let v = ok(admin.get(&url).await);
    assert_eq!((&v["state"]["amps"]["value"], &v["amps_max"]["value"]), (&json!(48), &json!(48)), "{v}");
}

#[tokio::test]
async fn the_menu_knows_which_cars_were_paired() {
    let (k, mut admin) = Kit::paired().await;
    let v = ok(admin.get(OWN).await);
    let of =
        |car| v["cars"].as_array().unwrap().iter().find(|c| c["car"] == format!("c{car}")).unwrap()["paired"].clone();
    assert_eq!((of(k.car), of(k.blue)), (json!(true), json!(false)), "{v}");
}
