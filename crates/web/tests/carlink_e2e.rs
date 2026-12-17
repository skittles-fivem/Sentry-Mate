#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Car control from end to end (docs/car-control.md, K.3, 1 to 19): commands from the routes over the real broker to a
//! fake Sentry USB (the Pi) that signs in over TLS, checks them as the Pi does and answers from a simulated car, and
//! its answers back to the history, the events and the audit log; and the schedules the Pi signs, and their edits.
//! Made-up cars and keys only.

mod carlink_kit;

use carlink::carcode::{self, Slot};
use carlink::envelope::{self, Kind};
use carlink_kit::scheds::{args, charge, heat, warmup};
use carlink_kit::{Acts, HOUR, Kit, Link, MIN, account_id, events, is, member, ok, wait};
use serde_json::{Value, json};
use web::testkit::read_until;

#[tokio::test]
async fn a_pairing_is_verified_by_the_pis_first_good_word() {
    let (k, mut admin) = Kit::paired().await;
    let link = k.connect().await;
    let url = k.url("/control/pairing");
    assert_eq!(ok(admin.get(&url).await)["state"], "pinned");
    link.status();
    k.verified(&mut admin).await;
    let got = k.world().got.clone();
    let ping: Vec<&Value> = got.iter().filter(|r| r["verb"] == "ping").collect();
    assert_eq!(ping.len(), 1, "{got:?}");
    assert_eq!((&ping[0]["actor"], &ping[0]["seq"]), (&json!("sys"), &json!(1)));
    assert!(ping[0].get("idem").is_none() && ping[0].get("cc").is_none());
    // Sentry Mate's own commands are in nobody's history or audit log
    assert!(k.history(&mut admin).await.is_empty());
    assert!(k.audit(&mut admin, "car-command-").await.is_empty());
    // the Pi's log came over and fits together, the entry of the request for it too
    k.later(&mut admin, &link, 1000).await;
    wait("the Pi's log is here", async || {
        let held = ok(admin.get(&k.url("/control/pi-log")).await)["items"][0]["n"].as_u64();
        let log = k.world().log.len() as u64;
        log > 2 && held == Some(log)
    })
    .await;
    let v = ok(admin.get(&k.url("/control/pi-log")).await);
    assert_eq!(v["gaps"], json!([]));
    assert!(v["items"].as_array().unwrap().iter().all(|e| e["flags"] == json!([])), "{v}");
    let asked = k.world().got.len();
    k.later(&mut admin, &link, MIN).await;
    k.later(&mut admin, &link, MIN).await;
    assert_eq!(k.world().got.len(), asked, "nothing more is asked for: the log is whole");
}

#[tokio::test]
async fn a_pi_with_another_key_than_the_one_pinned_gets_nothing() {
    let (k, mut admin) = Kit::paired().await;
    let link = k.connect().await;
    let forged = {
        let w = k.world();
        envelope::seal(Kind::Status, &envelope::signing_key(&[99; 32]), w.status(&link.conn, 1).to_string().as_bytes())
    };
    link.publish(Kind::Status, forged.into());
    let url = k.url("/control/pairing");
    wait("the key is not the one pinned", async || ok(admin.get(&url).await)["state"] == "pi_key_mismatch").await;
    k.audited(&mut admin, "car-link-bad-signature", 1).await;
    assert!(k.world().got.is_empty(), "nothing was sent to it");

    // the right Pi's first status ends it (someone else had the login first, or its key was put right)
    link.status();
    k.verified(&mut admin).await;
}

#[tokio::test]
async fn a_pi_that_refuses_the_first_ping_is_not_asked_all_the_time() {
    let (k, mut admin) = Kit::paired().await;
    let link = k.connect().await;
    let pings = || k.world().got.iter().filter(|r| r["verb"] == "ping").count();
    // (a clock that is not set refuses everything: not asked at all)
    k.world().clock_synced = false;
    k.later(&mut admin, &link, 1000).await;
    assert_eq!(pings(), 0);
    k.world().clock_synced = true;
    k.world().clock_off_ms = -(HOUR as i64);
    for _ in 0..20 {
        k.later(&mut admin, &link, 5000).await;
    }
    // (at 5 s, 35 s and 95 s)
    assert_eq!(pings(), 3);
    let url = k.url("/control/pairing");
    let v = ok(admin.get(&url).await);
    assert_eq!((&v["state"], &v["ping_refused"]), (&json!("pinned"), &json!("clock_skew")));
    k.world().clock_off_ms = 0;
    k.later(&mut admin, &link, 5 * MIN).await;
    k.verified(&mut admin).await;
    assert_eq!(ok(admin.get(&url).await)["ping_refused"], json!(null));
}

#[tokio::test]
async fn a_final_that_comes_late_says_how_the_car_was_then() {
    let (k, mut admin, link) = Kit::ready().await;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.world().acts = Acts::Silent;
    let late = k.sent(&mut admin, "climate-off", json!({})).await;
    k.came(&late).await;
    // (made now, and it comes four minutes later)
    let out = k.world().finish(&late, "done", "ok", "");
    k.later(&mut admin, &link, 4 * MIN).await;
    link.publish_all(out);
    k.until(&mut admin, &late, "done").await;
    let v = ok(admin.get(&k.url("/control")).await)["car_state"]["hvac_on"].clone();
    assert_eq!(v["value"], json!(false), "{v}");
    let age = v["age_ms"].as_u64().unwrap();
    assert!((4 * MIN - 2000..=4 * MIN + 2000).contains(&age), "{age}");
}

/// The last values a Pi's status may have (D.7, `vehicle.state`), every one, `age_ms` old.
fn every_value(age_ms: u64) -> Value {
    let mut all = serde_json::Map::new();
    let mut put = |k: &str, v: Value| drop(all.insert(k.into(), json!({ "v": v, "age_ms": age_ms })));
    for k in [
        "hvac_on",
        "defrost_on",
        "wheel_heat",
        "bioweapon",
        "windows_open",
        "sentry_on",
        "valet_on",
        "limit_on",
        "guest_on",
        "keep_acc",
        "low_power",
        "p2d_on",
        "drive_enabled",
        "cable_latched",
        "charging",
        "precond_on",
        "locked",
        "frunk_open",
        "trunk_open",
        "charge_port_open",
        "tonneau_open",
    ] {
        put(k, json!(false));
    }
    for k in ["set_dc", "limit_pct", "amps", "limit_mph", "volume", "sunroof_pct", "doors_open"] {
        put(k, json!(if k == "doors_open" { 15 } else { 100 }));
    }
    for (k, v) in [("keeper", "camp"), ("cop", "fan_only"), ("cop_level", "medium"), ("update_state", "downloading")] {
        put(k, json!(v));
    }
    Value::Object(all)
}

#[tokio::test]
async fn a_status_says_the_cars_last_values() {
    let (k, mut admin, link) = Kit::ready().await;
    // (numbers of this connection after those of the statuses so far)
    let mut n = 100;
    let mut says = |vehicle: Value| {
        n += 1;
        let mut v = k.world().status(&link.conn, n);
        for (key, x) in vehicle.as_object().unwrap() {
            v["vehicle"][key] = x.clone();
        }
        link.say(Kind::Status, &v);
    };
    k.s.advance(1000);
    says(json!({ "bcs": null, "state": {
        "hvac_on": { "v": true, "age_ms": 20_000 },
        "set_dc": { "v": 215, "age_ms": 20_000 },
        "update_state": { "v": "available", "age_ms": 0 },
        // (newer than what the last status said of it, and older)
        "frunk_open": { "v": true, "age_ms": 0 },
        "trunk_open": { "v": true, "age_ms": 600_000 },
        // of the wrong type, unknown, or with no age
        "sentry_on": { "v": 1, "age_ms": 0 },
        "valet_on": { "v": null, "age_ms": 0 },
        "limit_pct": { "v": -80, "age_ms": 0 },
        "keeper": { "v": "party", "age_ms": 0 },
        "charging": { "v": true },
        "precond_on": { "v": true, "age_ms": -1 },
        "amps": 16,
        "a_later_key": { "v": true, "age_ms": 0 },
        "asleep": { "v": true, "age_ms": 0 },
    } }));
    k.heard(&mut admin).await;
    let v = ok(admin.get(&k.url("/control")).await)["car_state"].clone();
    let said = |key: &str| (v[key]["value"].clone(), v[key]["source"].clone(), v[key]["age_ms"].clone());
    assert_eq!(said("hvac_on"), (json!(true), json!("pi"), json!(20_000)), "{v}");
    assert_eq!(said("set_dc"), (json!(215), json!("pi"), json!(20_000)), "{v}");
    assert_eq!(said("update_state"), (json!("available"), json!("pi"), json!(0)), "{v}");
    assert_eq!(said("frunk_open").0, json!(true), "{v}");
    assert_eq!(said("trunk_open").0, json!(false), "the newer one counts: {v}");
    assert_eq!(said("asleep").0, json!(false), "{v}");
    // (what the status before said of the locks stays, though this one says nothing of them)
    assert_eq!(said("locked"), (json!(true), json!("pi"), json!(1500)), "{v}");
    for key in ["sentry_on", "valet_on", "limit_pct", "keeper", "charging", "precond_on", "amps", "a_later_key"] {
        assert_eq!(v[key], Value::Null, "{key}: {v}");
    }

    // a command that ended later counts, and the status that still has the value of before does not
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.s.advance(1000);
    says(json!({ "state": { "hvac_on": { "v": true, "age_ms": 21_000 } } }));
    k.heard(&mut admin).await;
    let v = ok(admin.get(&k.url("/control")).await)["car_state"].clone();
    assert_eq!((&v["hvac_on"]["value"], &v["set_dc"]["age_ms"]), (&json!(false), &json!(21_000)), "{v}");

    // a block that is no object, and one with everything, which fits in a status
    k.s.advance(1000);
    says(json!({ "state": [1] }));
    k.heard(&mut admin).await;
    k.s.advance(1000);
    let all = every_value(599_999);
    let sealed = {
        let w = k.world();
        let mut v = w.status(&link.conn, 1000);
        v["vehicle"]["state"] = all.clone();
        w.seal(Kind::Status, &v).len()
    };
    assert!(sealed <= Kind::Status.cap(), "{sealed} bytes");
    says(json!({ "state": every_value(0) }));
    k.heard(&mut admin).await;
    let v = ok(admin.get(&k.url("/control")).await)["car_state"].clone();
    for (key, x) in all.as_object().unwrap() {
        assert_eq!(v[key]["value"], x["v"], "{key}: {v}");
    }
}

#[tokio::test]
async fn a_command_from_the_button_to_the_car_and_back() {
    let (k, mut admin, _link) = Kit::ready().await;
    k.watched_frame(0x2f3, &[("UI_hvacReqUserPowerState", 0.0)]).await;
    let cookies: Vec<String> = admin.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut s = admin.open_stream("/api/v1/events", &[("Cookie", &cookies.join("; "))]).await;
    read_until(&mut s, ": connected", 5000).await;
    let r = k.send(&mut admin, json!({ "verb": "climate-on" })).await;
    assert_eq!(r.status, 202, "{}", r.text());
    let v = r.json();
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!((&v["status"], &v["verb"], &v["tier"]), (&json!("queued"), &json!("climate-on"), &json!(0)));
    assert_eq!(v["replayed"], json!(false));
    let done = k.until(&mut admin, &id, "done").await;
    assert_eq!((&done["code"], &done["after"]), (&json!("ok"), &json!({ "hvac_on": true })));
    // the Pi says it reads it; that is never called confirmed
    assert_eq!((&done["confirm"]["state"], &done["confirm"]["source"]), (&json!("reported"), &json!("pi")));
    k.s.advance(1000);
    k.watched_frame(0x2f3, &[("UI_hvacReqUserPowerState", 1.0)]).await;
    let sure = k.confirm(&mut admin, &id, "confirmed").await;
    assert_eq!(sure["confirm"]["source"], "can");

    let text = read_until(&mut s, "\"state\":\"confirmed\"", 5000).await;
    let all = events(&format!("{text}\n\n"), "command");
    assert!(all.iter().all(|e| e["id"] == json!(id) && e["car"] == json!(k.slug())), "{all:?}");
    let seen: Vec<(&Value, &Value)> = all.iter().map(|e| (&e["status"], &e["confirm"]["state"])).collect();
    let [queued, accepted, done] = ["queued", "accepted", "done"].map(|s| json!(s));
    let [reported, confirmed] = ["reported", "confirmed"].map(|s| json!(s));
    let none = Value::Null;
    assert_eq!(seen, [(&queued, &none), (&accepted, &none), (&done, &reported), (&done, &confirmed)]);

    // what went over the wire
    let req = k.world().req(&id);
    assert_eq!((&req["args"], &req["tier"], &req["v"]), (&json!({}), &json!(0), &json!(1)));
    assert!(req["actor"].as_str().unwrap().starts_with("u-") && req["idem"].is_string() && req.get("cc").is_none());
    assert_eq!(v["exec_deadline_ms"], req["exec_deadline_ms"]);
    assert_eq!(k.world().sends.len(), 1);
    k.audited(&mut admin, "car-command-sent", 1).await;
    let said = k.audited(&mut admin, "car-command-done", 1).await;
    assert_eq!(said[0], "\"Turn climate on\" to Red Car: done.");
    wait("it is in the Pi's log", async || k.history(&mut admin).await[0]["in_pi_log"] == true).await;
    let first = k.history(&mut admin).await.remove(0);
    assert_eq!((&first["id"], &first["actor"]["kind"]), (&json!(id), &json!("account")));
}

#[tokio::test]
async fn what_was_so_already_is_said_so() {
    let (k, mut admin, _link) = Kit::ready().await;
    k.world().state.insert("sentry_on".into(), json!(true));
    let id = k.sent(&mut admin, "sentry-on", json!({})).await;
    let v = k.until(&mut admin, &id, "done").await;
    assert_eq!((&v["code"], &v["confirm"]["state"]), (&json!("already"), &json!("already")), "{v}");
}

#[tokio::test]
async fn a_car_that_takes_too_long() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Waits;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    let v = k.until(&mut admin, &id, "accepted").await;
    k.s.advance(v["answer_by_ms"].as_u64().unwrap() - k.now() + 1);
    k.until(&mut admin, &id, "unknown").await;
    k.audited(&mut admin, "car-command-unknown", 1).await;
    link.finish(&id, "expired", "expired", "");
    let v = k.until(&mut admin, &id, "expired").await;
    assert_eq!(v["code"], "expired");
    k.audited(&mut admin, "car-command-expired", 1).await;
    assert!(k.world().sends.is_empty(), "nothing went to the car after the deadline");
    let times = k.world().got.iter().filter(|r| r["verb"] == "climate-on").count();
    assert_eq!(times, 1, "never sent again");
}

#[tokio::test]
async fn a_command_delivered_twice_runs_once() {
    let (k, mut admin, link) = Kit::ready().await;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    // the broker sends it again: the Pi answers with what it keeps, and the history has one answer
    let again = k.world().again(&id);
    assert_eq!(again.len(), 1, "the cached answer alone");
    link.publish_all(again);
    k.later(&mut admin, &link, 1000).await;
    assert_eq!(k.world().sends.len(), 1);
    k.audited(&mut admin, "car-command-done", 1).await;
    let v = k.command(&mut admin, &id).await;
    assert_eq!((&v["status"], &v["conflict"]), (&json!("done"), &json!(false)));
}

#[tokio::test]
async fn the_pi_connecting_again_is_no_takeover() {
    let (k, mut admin, mut link) = Kit::ready().await;
    // five times a new connection before the old one is gone, as one that changes between networks does
    for _ in 0..5 {
        let next = k.connect().await;
        // nothing is sent until it showed who it is
        is(&k.send(&mut admin, json!({ "verb": "climate-on" })).await, 409, "pi_offline");
        next.status();
        k.heard(&mut admin).await;
        link.closed().await;
        link = next;
        k.later(&mut admin, &link, MIN).await;
    }
    k.audited(&mut admin, "car-link-reconnect", 1).await;
    assert!(k.audit(&mut admin, "car-link-takeover").await.is_empty());
    assert!(!k.banners(&mut admin).await.contains_key("takeover"));
    assert!(k.notice(&mut admin, "car_link_takeover").await.is_none());
    let v = ok(admin.get(&k.url("/control")).await);
    assert_eq!(v["reachability"]["control"], "on");
}

#[tokio::test]
async fn a_stolen_login_is_noticed_and_the_third_time_turns_the_control_off() {
    let (k, mut admin, mut link) = Kit::ready().await;
    k.later(&mut admin, &link, 1000).await;
    // (that status has the server ask for the Pi's log: once it is whole, nothing is on its way to the Pi any more)
    wait("the Pi's log is here", async || {
        let held = ok(admin.get(&k.url("/control/pi-log")).await)["items"][0]["n"].as_u64();
        let log = k.world().log.len() as u64;
        log > 2 && held == Some(log)
    })
    .await;
    for times in 1..=3 {
        let before = k.world().got.len();
        // someone with the broker's password, who can't sign
        let thief = Link::open(&k, &k.login, None, Some("127.0.0.2")).await;
        link.closed().await;
        is(&k.send(&mut admin, json!({ "verb": "climate-on" })).await, 409, "pi_offline");
        k.s.advance(10_001);
        let said = k.audited(&mut admin, "car-link-takeover", times).await;
        assert!(said[0].contains("127.0.0.2"), "{said:?}");
        assert_eq!(k.world().got.len(), before);
        drop(thief);
        if times == 3 {
            break;
        }
        link = k.connect().await;
        link.status();
        k.heard(&mut admin).await;
    }
    let b = k.banners(&mut admin).await;
    assert_eq!(b["takeover"]["address"], "127.0.0.2");
    let n = k.notice(&mut admin, "car_link_takeover").await.unwrap();
    assert!(n["message"].as_str().unwrap().contains("127.0.0.2"));
    wait("the control is off", async || {
        ok(admin.get(&k.url("/control")).await)["reachability"]["control"] == "takeover"
    })
    .await;
    let r = k.send(&mut admin, json!({ "verb": "climate-on" })).await;
    is(&r, 403, "not_allowed");
    assert_eq!(r.json()["error"]["reason"], "car_off");
}

/// Puts away what the banner `what` is of.
async fn put_away(k: &Kit, admin: &mut web::testkit::Client, what: &str) {
    ok(admin.post(&k.url("/control/acknowledge"), json!({ "what": what })).await);
}

#[tokio::test]
async fn a_lock_that_failed_after_unlocking_is_said() {
    let (mut k, mut admin, link) = Kit::ready().await;
    let (mut a, who) = member(&k, &mut admin, "driver-a").await;
    let (mut b, other) = member(&k, &mut admin, "driver-b").await;
    let grant = json!({ "role": "driver", "groups": ["access", "comfort"], "t2": true });
    k.grant(&mut admin, &who, grant.clone()).await;
    k.grant(&mut admin, &other, grant).await;
    let id = k.sent(&mut a, "unlock", json!({})).await;
    k.until(&mut a, &id, "done").await;
    let mut s = stream(&a).await;
    k.later(&mut admin, &link, MIN).await;
    let fails = json!({ "id": id, "why": "no_door", "status": "failed", "code": "timeout", "attempts": 3 });
    let line = k.world().note("relock", fails);
    let at = k.now();
    link.publish_all(vec![line]);
    let said = k.audited(&mut admin, "car-link-relock-failed", 1).await;
    assert_eq!(said[0], "The Sentry USB could not lock Red Car again by itself. The car may be unlocked.");
    // every admin and who unlocked it are told, by an event too; another driver is not
    for c in [&mut admin, &mut a] {
        assert_eq!(k.banners(c).await["relock_failed"], json!({ "code": "relock_failed", "at_ms": at }));
    }
    read_until(&mut s, "\"relock_failed\":true", 5000).await;
    assert!(!k.banners(&mut b).await.contains_key("relock_failed"));
    let n = k.notice(&mut admin, "car_link_relock_failed").await.unwrap();
    assert_eq!((&n["level"], &n["fix_link"]), (&json!("error"), &json!(format!("/cars/{}/controls", k.slug()))));
    // it is there after a restart, and nothing else puts it away
    drop(link);
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    for what in ["takeover", "pi_log", "bad_signature"] {
        put_away(&k, &mut admin, what).await;
    }
    ok(admin.post(&k.url("/control/acknowledge"), json!({})).await);
    assert!(k.banners(&mut admin).await.contains_key("relock_failed"));
    put_away(&k, &mut admin, "relock").await;
    assert!(!k.banners(&mut admin).await.contains_key("relock_failed"));
    assert!(k.notice(&mut admin, "car_link_relock_failed").await.is_none());
    // the same line of its log says nothing new when it is read again, also when its clock seems to be some ms off now
    k.world().clock_off_ms = -40;
    let link = k.connect().await;
    k.later(&mut admin, &link, MIN).await;
    k.later(&mut admin, &link, MIN).await;
    assert!(!k.banners(&mut admin).await.contains_key("relock_failed"));
    k.audited(&mut admin, "car-link-relock-failed", 1).await;

    // one that the Sentry USB dropped when it started again; the car is locked later
    k.later(&mut admin, &link, 10 * MIN).await;
    let id = k.sent(&mut admin, "unlock", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.s.advance(1000);
    let line = k.world().note("relock", json!({ "id": id, "dropped": "restart" }));
    link.publish_all(vec![line]);
    wait("it is said", async || k.banners(&mut admin).await.contains_key("relock_failed")).await;
    k.s.advance(1000);
    let id = k.sent(&mut admin, "lock", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    wait("it is over", async || !k.banners(&mut admin).await.contains_key("relock_failed")).await;
    assert!(k.notice(&mut admin, "car_link_relock_failed").await.is_none());
}

/// What an unlock that ended as `failed` may have done all the same is locked again too (I.6): its relock is told alike.
#[tokio::test]
async fn a_failed_lock_after_an_unlock_that_may_have_happened_is_said() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Waits;
    let id = k.sent(&mut admin, "unlock", json!({})).await;
    k.until(&mut admin, &id, "accepted").await;
    link.finish(&id, "failed", "timeout", "the car did not answer; it may have happened");
    k.until(&mut admin, &id, "failed").await;
    let said = k.audited(&mut admin, "car-command-failed", 1).await;
    assert!(said[0].contains("may have happened") && !said[0].contains("did not work"), "{said:?}");
    k.later(&mut admin, &link, MIN).await;
    let mut s = stream(&admin).await;
    let fails = json!({ "id": id, "why": "no_door", "status": "failed", "code": "timeout", "attempts": 3 });
    let line = k.world().note("relock", fails);
    link.publish_all(vec![line]);
    wait("it is said", async || k.banners(&mut admin).await.contains_key("relock_failed")).await;
    read_until(&mut s, "\"relock_failed\":true", 5000).await;
    assert!(!k.banners(&mut admin).await.contains_key("not_in_history"));
}

/// A version that knew nothing of relocks kept the entry and said nothing: after the update it is said, unless the car
/// was locked since.
#[tokio::test]
async fn a_failed_lock_of_before_the_update_is_said_after_it() {
    for locked_since in [false, true] {
        let (mut k, mut admin, link) = Kit::ready().await;
        let id = k.sent(&mut admin, "unlock", json!({})).await;
        k.until(&mut admin, &id, "done").await;
        k.later(&mut admin, &link, MIN).await;
        for code in ["timeout", "ble_error"] {
            k.s.advance(1000);
            let fails = json!({ "id": id, "why": "no_door", "status": "failed", "code": code, "attempts": 3 });
            let line = k.world().note("relock", fails);
            link.publish_all(vec![line]);
        }
        let at = k.now();
        k.audited(&mut admin, "car-link-relock-failed", 2).await;
        if locked_since {
            k.s.advance(1000);
            let id = k.sent(&mut admin, "lock", json!({})).await;
            k.until(&mut admin, &id, "done").await;
            // (its next status says nothing of the locks: only the history knows)
            k.world().state.insert("locked".into(), Value::Null);
        }
        k.later(&mut admin, &link, MIN).await;
        wait("the log is held", async || {
            let v = ok(admin.get(&k.url("/control/pi-log")).await);
            v["items"].as_array().unwrap().iter().filter(|e| e["kind"] == "relock").count() == 2
        })
        .await;
        // the record as the older version left it
        drop(link);
        let kv = || k.engine.db().kv();
        let mut v: Value = serde_json::from_slice(&kv().get("car-links", &k.slug()).unwrap().unwrap()).unwrap();
        for field in ["relock", "relock_seen_ms"] {
            v.as_object_mut().unwrap().remove(field);
        }
        kv().put("car-links", &k.slug(), v.to_string().as_bytes()).unwrap();
        k.restart().await;
        let mut admin = k.s.sign_in_admin().await;
        let link = k.connect().await;
        link.status();
        k.heard(&mut admin).await;
        if locked_since {
            k.later(&mut admin, &link, MIN).await;
            assert!(!k.banners(&mut admin).await.contains_key("relock_failed"));
            continue;
        }
        wait("it is said", async || k.banners(&mut admin).await.contains_key("relock_failed")).await;
        assert_eq!(k.banners(&mut admin).await["relock_failed"]["at_ms"], json!(at), "the last one");
        assert!(k.notice(&mut admin, "car_link_relock_failed").await.is_some());
        // once: put away, it stays so
        put_away(&k, &mut admin, "relock").await;
        k.later(&mut admin, &link, 11 * MIN).await;
        assert!(!k.banners(&mut admin).await.contains_key("relock_failed"));
        // and a lock clears it in any case
        k.audited(&mut admin, "car-link-relock-failed", 3).await;
    }
}

#[tokio::test]
async fn each_banner_is_put_away_alone() {
    let (k, mut admin, mut link) = Kit::ready().await;
    k.later(&mut admin, &link, 1000).await;
    let thief = Link::open(&k, &k.login, None, Some("127.0.0.2")).await;
    link.closed().await;
    k.s.advance(10_001);
    k.audited(&mut admin, "car-link-takeover", 1).await;
    drop(thief);
    link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    let stranger = json!({ "id": "01JF0000000000000000000000", "seq": 9000, "verb": "flash", "actor": "u-1",
                           "status": "done", "code": "ok" });
    let line = k.world().note("cmd", stranger);
    link.publish_all(vec![line]);
    // (the entries before it may have been asked for over the connection that went: they are asked for again after 30 s)
    k.later(&mut admin, &link, 31_000).await;
    wait("a command nobody sent", async || k.banners(&mut admin).await.contains_key("not_in_history")).await;
    let forged = {
        let w = k.world();
        let text = w.status(&link.conn, 10_000).to_string();
        envelope::seal(Kind::Status, &envelope::signing_key(&[99; 32]), text.as_bytes())
    };
    link.publish(Kind::Status, forged.into());
    wait("a forged one", async || k.banners(&mut admin).await.contains_key("bad_signature")).await;

    let left = async |admin: &mut web::testkit::Client| {
        let b = k.banners(admin).await;
        ["bad_signature", "not_in_history", "takeover"].map(|c| b.contains_key(c))
    };
    assert_eq!(left(&mut admin).await, [true, true, true]);
    is(&admin.post(&k.url("/control/acknowledge"), json!({ "what": "all" })).await, 400, "bad_input");
    put_away(&k, &mut admin, "relock").await;
    assert_eq!(left(&mut admin).await, [true, true, true]);
    put_away(&k, &mut admin, "takeover").await;
    assert_eq!(left(&mut admin).await, [true, true, false]);
    assert!(k.notice(&mut admin, "car_link_takeover").await.is_none());
    // a page of before says not what: the signature first, then the log
    ok(admin.post(&k.url("/control/acknowledge"), json!({})).await);
    assert_eq!(left(&mut admin).await, [false, true, false]);
    put_away(&k, &mut admin, "pi_log").await;
    assert_eq!(left(&mut admin).await, [false, false, false]);
    // only what was there is in the audit log
    assert_eq!(k.audited(&mut admin, "car-link-acknowledged", 3).await.len(), 3);
}

#[tokio::test]
async fn what_keeps_the_controls_from_working_has_its_banner() {
    const BROKER: &str = "/api/v1/integrations/mqtt-broker";
    let (k, mut admin) = Kit::paired().await;
    let car = json!({ "enabled": true, "groups": ["comfort"] });
    k.settings(&mut admin, json!({ "enabled": true, "cars": { k.slug(): car } })).await;
    let all = async |admin: &mut web::testkit::Client| k.banners(admin).await.into_keys().collect::<Vec<_>>();
    assert_eq!(all(&mut admin).await, ["not_verified"], "its first signed answer has not come");
    let link = k.connect().await;
    link.status();
    k.verified(&mut admin).await;
    k.later(&mut admin, &link, 1000).await;
    assert_eq!(all(&mut admin).await, Vec::<String>::new());
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "groups": [] } } })).await;
    assert_eq!(all(&mut admin).await, ["no_groups"]);
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "groups": ["comfort"] } } })).await;

    let on = async |admin: &mut web::testkit::Client, on: bool| {
        let version = ok(admin.get(BROKER).await)["version"].clone();
        let body = json!({ "version": version, "enabled": on, "confirm_password": web::testkit::ADMIN_PASSWORD });
        ok(admin.put(BROKER, body).await);
    };
    on(&mut admin, false).await;
    assert_eq!(all(&mut admin).await, ["broker_off"]);
    on(&mut admin, true).await;
    assert_eq!(all(&mut admin).await, ["pi_offline"], "it has to connect again");
    // (its login goes with everything else of the broker)
    let gone = json!({ "confirm_password": web::testkit::ADMIN_PASSWORD, "paired_pis": true });
    ok(admin.delete(BROKER, gone).await);
    assert_eq!(all(&mut admin).await, ["broker_off"]);
    let body = json!({ "version": 0, "enabled": true, "confirm_password": web::testkit::ADMIN_PASSWORD });
    ok(admin.put(BROKER, body).await);
    wait("its login is gone", async || all(&mut admin).await == ["no_login"]).await;
}

#[tokio::test]
async fn unlocking_relocks_and_the_pis_car_code() {
    let (k, mut admin, link) = Kit::ready().await;
    let id = k.sent(&mut admin, "unlock", json!({})).await;
    let v = k.until(&mut admin, &id, "done").await;
    assert_eq!((&v["tier"], &v["confirm"]["state"]), (&json!(2), &json!("reported")));
    assert!(k.world().req(&id).get("cc").is_none());
    k.s.advance(MIN);
    let out = k.world().relocks();
    link.publish_all(out);
    assert_eq!(k.world().state["locked"], json!(true));
    k.later(&mut admin, &link, 1).await;
    wait("the relock is in the Pi's log", async || {
        let v = ok(admin.get(&k.url("/control/pi-log")).await);
        v["items"].as_array().unwrap().iter().any(|e| e["kind"] == "relock" && e["id"] == json!(id))
    })
    .await;

    // the Pi's switch is turned on: a command sent before that is known is refused by the Pi
    let secret = b"12345678901234567890".to_vec();
    {
        let mut w = k.world();
        w.car_code_switch = true;
        w.slots.insert("cc-1a2b3c4d".into(), Slot { secret: secret.clone(), ..Slot::default() });
    }
    let id = k.sent(&mut admin, "unlock", json!({})).await;
    assert_eq!(k.until(&mut admin, &id, "refused").await["code"], "car_code_needed");
    k.world().told_car_code = true;
    k.later(&mut admin, &link, 10 * MIN).await;
    is(&k.send(&mut admin, json!({ "verb": "unlock" })).await, 403, "no_car_code_slot");
    let me = account_id(&mut admin, web::testkit::ADMIN).await;
    let path = format!("/api/v1/accounts/{me}/car-control");
    k.put(&mut admin, &path, json!({ "admin_cc": { k.slug(): "cc-1a2b3c4d" } })).await;
    let r = k.send(&mut admin, json!({ "verb": "unlock" })).await;
    is(&r, 403, "step_needed");
    assert_eq!(r.json()["error"]["needs"], json!(["car_code"]));
    let code = carcode::code_for_step(&secret, carcode::step_at(k.now()));
    let r = k.send(&mut admin, json!({ "verb": "unlock", "car_code": code })).await;
    assert_eq!(r.status, 202, "{}", r.text());
    let id = r.json()["id"].as_str().unwrap().to_string();
    k.until(&mut admin, &id, "done").await;
    assert_eq!(k.world().req(&id)["cc"], json!({ "slot": "cc-1a2b3c4d", "code": code }));
    let history = json!(k.history(&mut admin).await).to_string();
    let audit = ok(admin.get("/api/v1/audit?limit=500").await).to_string();
    let row = web::control::store::get(k.engine.db(), &k.slug(), &id).unwrap().unwrap();
    let row = serde_json::to_string(&row).unwrap();
    for (what, text) in [("history", history), ("audit", audit), ("database", row)] {
        assert!(!text.contains(&format!("\"{code}\"")), "the car code is in the {what}");
    }
}

#[tokio::test]
async fn the_pi_decides_the_gear() {
    let (k, mut admin, _link) = Kit::ready().await;
    k.world().gear = "D";
    let id = k.sent(&mut admin, "frunk-open", json!({})).await;
    assert_eq!(k.until(&mut admin, &id, "refused").await["code"], "not_in_park");
    assert!(k.world().sends.is_empty());
    k.audited(&mut admin, "car-command-refused", 1).await;
}

#[tokio::test]
async fn a_gear_that_changes_before_a_retry_ends_it() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Waits;
    let id = k.sent(&mut admin, "charge-port-close", json!({})).await;
    k.until(&mut admin, &id, "accepted").await;
    // (the first gate read said P; before the next send the car is in D)
    k.world().gear = "D";
    link.finish(&id, "done", "ok", "");
    assert_eq!(k.until(&mut admin, &id, "refused").await["code"], "not_in_park");
    assert!(k.world().sends.is_empty());
}

#[tokio::test]
async fn a_command_taken_out_of_the_history_is_found_by_the_pis_log() {
    let (k, mut admin, link) = Kit::ready().await;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    wait("it is in the Pi's log", async || k.command(&mut admin, &id).await["in_pi_log"] == true).await;
    // (until then its effect is looked for, and it is kept in memory)
    k.later(&mut admin, &link, 30_000).await;
    let mut hours = web::control::store::Hours::default();
    web::control::store::remove(k.engine.db(), &mut hours, &k.slug(), &id).unwrap();
    let v = ok(admin.get(&k.url("/control/pi-log")).await);
    let flagged = |v: &Value| -> Vec<Value> {
        let all = v["items"].as_array().unwrap().iter();
        all.filter(|e| e["flags"] == json!(["not_in_history"])).map(|e| e["id"].clone()).collect()
    };
    assert_eq!(flagged(&v), [json!(id)], "{v}");
    let n = k.notice(&mut admin, "car_command_not_in_history").await.unwrap();
    assert_eq!(n["detail"]["ids"], json!([id]));
    ok(admin.post(&k.url("/control/acknowledge"), json!({})).await);
    assert!(k.notice(&mut admin, "car_command_not_in_history").await.is_none());
    k.audited(&mut admin, "car-link-acknowledged", 1).await;
    let v = ok(admin.get(&k.url("/control/pi-log")).await);
    assert_eq!(flagged(&v), [json!(id)], "still marked in the log");
}

#[tokio::test]
async fn a_pi_that_restarts_in_the_middle_does_not_run_it_again() {
    let (k, mut admin, link) = Kit::ready().await;
    k.world().acts = Acts::Silent;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.came(&id).await;
    let again = {
        let mut w = k.world();
        w.restarted();
        w.again(&id)
    };
    link.publish_all(again);
    let v = k.until(&mut admin, &id, "failed").await;
    assert_eq!(v["code"], "internal");
    assert!(v["msg"].as_str().unwrap().contains("may have happened"));
    assert!(k.world().sends.is_empty());
}

// ---------------------------------------------------------------- the schedules (S; K.3, 12 to 19)

const HOME: &str = "ch-1790000001";
const WORK: &str = "ch-1790000002";
const HEAT: &str = "bh-1790000003";

/// An item of the page's list.
fn item<'a>(v: &'a Value, id: &str) -> Option<&'a Value> {
    v["items"].as_array().unwrap().iter().find(|i| i["id"] == id)
}

async fn stream(admin: &web::testkit::Client) -> tokio_rustls::client::TlsStream<tokio::net::TcpStream> {
    let cookies: Vec<String> = admin.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let mut s = admin.open_stream("/api/v1/events", &[("Cookie", &cookies.join("; "))]).await;
    read_until(&mut s, ": connected", 5000).await;
    s
}

#[tokio::test]
async fn an_edit_of_what_changed_on_the_pi_meanwhile_is_not_made() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120)), (WORK, charge("Work", 60))]).await;
    let base = k.schedules(&mut admin).await["ver"].as_u64().unwrap();
    let mine = |base: u64, id: &str| args(base, charge("Mine", 200), json!({ "item": id, "type": "charge" }));
    // the Pi's page was faster, and its list is still on its way
    let news = k.world().page_puts(HOME, charge("Theirs", 90));
    let id = k.edited(&mut admin, "sched-edit", mine(base, HOME)).await;
    let v = k.until(&mut admin, &id, "refused").await;
    assert_eq!((&v["code"], &v["sched"]["ver"]), (&json!("changed_on_pi"), &json!(base + 1)));
    let said = k.audited(&mut admin, "car-sched-edit-conflict", 1).await;
    assert!(said[0].contains(HOME), "{said:?}");
    assert!(k.world().sends.is_empty(), "nothing was written");
    link.publish_all(news);
    let v = k.listed(&mut admin).await;
    assert_eq!((&item(&v, HOME).unwrap()["name"], &v["ver"]), (&json!("Theirs"), &json!(base + 1)));
    let p = &v["pending"][0];
    assert_eq!((&p["code"], &p["ver"], &p["outcome"]), (&json!("changed_on_pi"), &json!(base + 1), &Value::Null));

    // the same again is refused here now, with nothing sent
    let asked = k.world().got.len();
    let r = k.edit(&mut admin, "sched-edit", mine(base, HOME)).await;
    is(&r, 409, "changed_on_pi");
    assert_eq!(r.json()["error"]["current_ver"], json!(base + 1));
    k.audited(&mut admin, "car-sched-edit-conflict", 2).await;
    assert_eq!(k.world().got.len(), asked);
    // another item did not change since; and applied again on the new list, it goes through
    let id = k.edited(&mut admin, "sched-edit", mine(base, WORK)).await;
    k.outcome(&mut admin, &id, "saved").await;
    let id = k.edited(&mut admin, "sched-edit", mine(base + 1, HOME)).await;
    k.outcome(&mut admin, &id, "saved").await;
    let v = k.schedules(&mut admin).await;
    let home = item(&v, HOME).unwrap();
    assert_eq!((&home["name"], &home["origin"]), (&json!("Mine"), &json!("sm")));
    assert_eq!(k.world().car_list[HOME]["name"], "Mine");
}

#[tokio::test]
async fn what_is_deleted_on_the_pi_is_gone_here() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120)), (HEAT, heat("Morning", 300))]).await;
    let mut s = stream(&admin).await;
    for id in [HEAT, HOME] {
        assert!(item(&k.schedules(&mut admin).await, id).is_some());
        let out = k.world().page_removes(id);
        link.publish_all(out);
        // an open page is told of it
        let ver = k.world().scheds.ver;
        let text = read_until(&mut s, &format!("\"ver\":{ver},"), 5000).await;
        let told = events(&format!("{text}\n\n"), "sched");
        assert_eq!(told.last().unwrap()["ver"], json!(ver), "{text}");
        let v = k.listed(&mut admin).await;
        assert!(item(&v, id).is_none(), "{v}");
        let last = &v["recent"][0];
        assert_eq!((&last["removed"], &last["origin"], &last["by"]), (&json!([id]), &json!("pi"), &Value::Null));
    }
}

#[tokio::test]
async fn what_the_tesla_app_changed_comes_with_the_next_read_of_the_car() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120))]).await;
    let sleeps = |on: bool| k.world().state.insert("asleep".into(), json!(on));
    let before = k.schedules(&mut admin).await;
    let asked = k.world().got.len();
    sleeps(true);
    k.world().car_list.insert(WORK.into(), charge("App", 60));
    // the car sleeps: it is neither read nor woken, and its copy says how old it is
    k.later(&mut admin, &link, HOUR).await;
    link.publish_all(k.world().read_car());
    wait("the Pi said so", async || k.schedules(&mut admin).await["car_read"]["state"] == "asleep").await;
    let v = k.schedules(&mut admin).await;
    assert!(item(&v, WORK).is_none());
    assert_eq!((&v["car_read"]["ok_ms"], &v["ver"]), (&before["car_read"]["ok_ms"], &before["ver"]));
    let old = v["recv_ms"].as_u64().unwrap() - v["car_read"]["as_of_ms"].as_u64().unwrap();
    assert!((HOUR..HOUR + MIN).contains(&old), "{old}");
    assert!(k.world().sends.is_empty());
    let more: Vec<Value> = k.world().got[asked..].iter().filter(|r| r["verb"] != "log-sync").cloned().collect();
    assert!(more.is_empty(), "nothing of it woke the car: {more:?}");
    // awake, and found by a read; then one more, at the next read of a car that stays awake
    sleeps(false);
    let mut name = "App";
    for wait_ms in [1000, 10 * MIN] {
        k.world().car_list.insert(WORK.into(), charge(name, 60));
        k.later(&mut admin, &link, wait_ms).await;
        link.publish_all(k.world().read_car());
        let v = k.listed(&mut admin).await;
        let i = item(&v, WORK).unwrap();
        assert_eq!((&i["origin"], &i["name"]), (&json!("car"), &json!(name)));
        assert_eq!(v["recent"][0]["origin"], "car");
        name = "App again";
    }
}

#[tokio::test]
async fn an_edit_is_pending_until_the_pis_list_shows_it() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120))]).await;
    // (a little off, as a Pi's clock may be: it must not be mixed with this server's)
    k.world().clock_off_ms = 2000;
    k.later(&mut admin, &link, 1000).await;
    k.world().acts = Acts::Waits;
    let base = k.schedules(&mut admin).await["ver"].as_u64().unwrap();
    let id = k.edited(&mut admin, "sched-add", args(base, charge("New", 30), json!({ "type": "charge" }))).await;
    k.until(&mut admin, &id, "accepted").await;
    let v = k.schedules(&mut admin).await;
    assert_eq!((&v["pending"][0]["id"], &v["pending"][0]["status"]), (&json!(id), &json!("accepted")));
    assert_eq!(v["items"].as_array().unwrap().len(), 2, "the list is the Pi's still");

    // the new list first, then the answer that names its version
    let mut out = k.world().finish(&id, "done", "ok", "");
    let end = out.pop().unwrap();
    assert_eq!(end.0, Kind::Res);
    link.publish_all(out);
    let v = k.listed(&mut admin).await;
    let new = v["items"].as_array().unwrap().iter().find(|i| i["name"] == "New").unwrap();
    assert_eq!((&new["origin"], &v["pending"][0]["outcome"]), (&json!("sm"), &Value::Null));
    link.publish_all(vec![end]);
    let p = k.outcome(&mut admin, &id, "saved").await;
    assert_eq!((&p["item"], &p["ver"], &p["you"]), (&new["id"], &v["ver"], &json!(true)));
    let done = k.confirm(&mut admin, &id, "in_pi_list").await;
    assert_eq!(done["confirm"]["source"], "pi");
    assert_eq!(k.schedules(&mut admin).await["recent"][0]["by"]["name"], web::testkit::ADMIN);

    k.world().acts = Acts::Runs;
    let ver = k.world().scheds.ver;
    let id = k.edited(&mut admin, "warmup-set", args(ver, warmup(true, -44), json!({}))).await;
    k.outcome(&mut admin, &id, "saved").await;
    let v = k.schedules(&mut admin).await;
    assert_eq!((&v["warmup"]["settings"]["on"], &v["warmup"]["settings"]["low_dc"]), (&json!(true), &json!(-44)));

    // the read after the write failed: only a read of the car after the answer tells, by the Pi's own clock
    k.world().scheds.read_back_fails = true;
    let ver = k.world().scheds.ver;
    let edit = args(ver, charge("Later", 90), json!({ "item": HOME, "type": "charge" }));
    let id = k.edited(&mut admin, "sched-edit", edit).await;
    let v = k.until(&mut admin, &id, "done").await;
    assert_eq!(v["sched"], json!({ "ver": ver, "item": HOME, "read_back": false }));
    let answered = k.now() + 2000;
    let pending = async |admin: &mut web::testkit::Client| {
        let v = k.schedules(admin).await;
        let p = v["pending"].as_array().unwrap().iter().find(|p| p["id"] == json!(id)).unwrap().clone();
        assert_eq!((&p["at_ms"], &p["read_back"]), (&json!(answered), &json!(false)));
        p["outcome"].clone()
    };
    assert_eq!(pending(&mut admin).await, Value::Null);
    // (a new version with the car read a second before the answer, which is after it by this server's clock)
    link.publish_all(k.world().page_puts(HEAT, heat("Night", 60)));
    k.listed(&mut admin).await;
    assert_eq!(pending(&mut admin).await, Value::Null, "a newer list, not a newer read");
    k.later(&mut admin, &link, 1000).await;
    k.world().scheds.read_back_fails = false;
    link.publish_all(k.world().read_car());
    k.outcome(&mut admin, &id, "saved").await;
    let v = k.listed(&mut admin).await;
    assert_eq!((&item(&v, HOME).unwrap()["name"], &v["recent"][0]["origin"]), (&json!("Later"), &json!("sm")));
    // it stays what it is, however long nothing more comes
    k.confirm(&mut admin, &id, "in_pi_list").await;
    k.later(&mut admin, &link, 31 * MIN).await;
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert_eq!(k.command(&mut admin, &id).await["confirm"]["state"], "in_pi_list");
    let edits = k.world().got.iter().filter(|r| r["actor"] != "sys").count();
    assert_eq!(edits, 3, "each was sent once, and nothing for how it ended");
}

#[tokio::test]
async fn an_old_list_is_shown_as_old() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120)), (HEAT, heat("Morning", 300))]).await;
    let before = k.schedules(&mut admin).await;
    assert_eq!(before["pi"], json!({ "online": true, "ble": "connected", "control_on": true }));
    drop(link);
    k.s.advance(76_000);
    let v = k.schedules(&mut admin).await;
    assert_eq!((&v["pi"]["online"], &v["items"]), (&json!(false), &before["items"]), "still there");
    assert_eq!(v["recv_ms"], before["recv_ms"]);
    let delete = json!({ "base_version": v["ver"], "item": HEAT });
    is(&k.edit(&mut admin, "sched-delete", delete.clone()).await, 409, "pi_offline");

    // connected again: it says its list at once; the car has slept for two hours since it was read
    k.world().state.insert("asleep".into(), json!(true));
    k.s.advance(2 * HOUR - 76_000);
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    link.publish_all(k.world().read_car());
    wait("the list is of now", async || k.schedules(&mut admin).await["recv_ms"] == json!(k.now())).await;
    let v = k.schedules(&mut admin).await;
    assert_eq!((&v["pi"]["online"], &v["car_read"]["state"]), (&json!(true), &json!("asleep")));
    assert_eq!(k.now() - v["car_read"]["as_of_ms"].as_u64().unwrap(), 2 * HOUR, "the car's copy");
    let id = k.edited(&mut admin, "sched-delete", delete).await;
    k.outcome(&mut admin, &id, "saved").await;
    assert_eq!(k.world().state["asleep"], json!(true), "the Pi's own schedules need no car");
}

#[tokio::test]
async fn heating_now_needs_park_and_the_settings_do_not() {
    let (k, mut admin, link) = Kit::scheds(&[(HEAT, heat("Morning", 300))]).await;
    let id = k.edited(&mut admin, "warmup-test-start", json!({})).await;
    assert_eq!(k.until(&mut admin, &id, "done").await["after"], json!({ "warmup_state": "heating" }));
    k.later(&mut admin, &link, 2000).await;
    let status = async |admin: &mut web::testkit::Client, state: &str| {
        wait(state, async || k.schedules(admin).await["warmup"]["status"]["state"] == state).await;
        k.schedules(admin).await["warmup"]["status"].clone()
    };
    let v = status(&mut admin, "heating").await;
    assert_eq!((&v["test"], &v["how"]), (&json!(true), &json!("manual")));
    assert_eq!((&v["pack_min_dc"], &v["pack_max_dc"]), (&json!(-31), &json!(12)));
    let id = k.edited(&mut admin, "warmup-test-stop", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.later(&mut admin, &link, 6000).await;
    k.confirm(&mut admin, &id, "reported").await;
    let v = status(&mut admin, "off").await;
    assert_eq!((&v["test"], v.get("how")), (&json!(false), None));

    // a Stop whose off failed: the heating is held back, and Start heating makes it a test, with nothing sent (Q117)
    k.world().scheds.heating = Some(false);
    k.later(&mut admin, &link, 6000).await;
    let v = status(&mut admin, "heating").await;
    assert_eq!((&v["test"], &v["held"]), (&json!(false), &json!(true)));
    let sends = k.world().sends.len();
    let id = k.edited(&mut admin, "warmup-test-start", json!({})).await;
    assert_eq!(k.until(&mut admin, &id, "done").await["code"], "already");
    k.later(&mut admin, &link, 6000).await;
    wait("it is a test", async || k.schedules(&mut admin).await["warmup"]["status"]["test"] == true).await;
    assert_eq!(k.schedules(&mut admin).await["warmup"]["status"]["held"], json!(true));
    assert_eq!(k.world().sends.len(), sends);
    k.world().scheds.heating = None;

    // in D: no heating, and what is only the Pi's own is saved with nothing sent to the car
    k.world().gear = "D";
    k.later(&mut admin, &link, MIN).await;
    let sends = k.world().sends.len();
    let id = k.edited(&mut admin, "warmup-test-start", json!({})).await;
    assert_eq!(k.until(&mut admin, &id, "refused").await["code"], "not_in_park");
    let ver = k.world().scheds.ver;
    let id = k.edited(&mut admin, "warmup-set", args(ver, warmup(true, -100), json!({}))).await;
    k.outcome(&mut admin, &id, "saved").await;
    let edit = args(ver, heat("Earlier", 270), json!({ "item": HEAT, "type": "battery_heat" }));
    let id = k.edited(&mut admin, "sched-edit", edit).await;
    k.outcome(&mut admin, &id, "saved").await;
    let v = k.listed(&mut admin).await;
    assert_eq!((&v["ver"], &item(&v, HEAT).unwrap()["start"]), (&json!(ver + 2), &json!(270)));
    assert_eq!(v["warmup"]["settings"]["low_dc"], json!(-100));
    assert_eq!(k.world().sends.len(), sends);
}

#[tokio::test]
async fn a_pi_that_shares_nothing_any_more() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120))]).await;
    k.later(&mut admin, &link, 1).await;
    assert_eq!(k.schedules(&mut admin).await["warmup"]["status"]["state"], "off");
    let out = k.world().share(false);
    link.publish_all(out);
    let v = k.listed(&mut admin).await;
    assert_eq!((&v["shared"], &v["items"]), (&json!(false), &json!([])));
    k.later(&mut admin, &link, 6000).await;
    wait("its status says nothing of the warm-up", async || {
        k.schedules(&mut admin).await["warmup"]["status"].is_null()
    })
    .await;
    let asked = k.world().got.len();
    let ver = v["ver"].as_u64().unwrap();
    for (verb, a) in [
        ("sched-delete", json!({ "base_version": ver, "item": HOME })),
        ("sched-add", args(ver, heat("New", 60), json!({ "type": "battery_heat" }))),
        ("warmup-set", args(ver, warmup(true, 44), json!({}))),
        ("warmup-test-start", json!({})),
    ] {
        is(&k.edit(&mut admin, verb, a).await, 409, "sched_sharing_off");
    }
    assert_eq!(k.world().got.len(), asked);
    // shared again: the list is back, of a newer version
    let out = k.world().share(true);
    link.publish_all(out);
    assert!(item(&k.listed(&mut admin).await, HOME).is_some());
    k.audited(&mut admin, "car-sched-sharing-changed", 2).await;
}

#[tokio::test]
async fn the_list_is_there_after_a_restart() {
    let (mut k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120))]).await;
    let (_, kept) = k.world().sched();
    link.publish(Kind::Sched, kept.clone());
    let at = k.now();
    let n = k.world().scheds.n;
    let held = || -> Value {
        let b = k.engine.db().kv().get(web::control::sched::NS, &k.slug()).unwrap().unwrap();
        serde_json::from_slice::<Value>(&b).unwrap()["last_n"].clone()
    };
    wait("the list is kept", async || held() == json!(n)).await;
    let before = k.schedules(&mut admin).await;
    drop(link);
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    let v = k.schedules(&mut admin).await;
    assert_eq!((&v["items"], &v["ver"], &v["recv_ms"]), (&before["items"], &before["ver"], &json!(at)));
    assert_eq!(v["pi"]["online"], json!(false));
    // the very message the broker kept, once more: old
    k.s.advance(5000);
    let link = k.connect().await;
    link.status();
    link.publish(Kind::Sched, kept);
    k.heard(&mut admin).await;
    k.later(&mut admin, &link, 1000).await;
    assert_eq!(k.schedules(&mut admin).await["recv_ms"], json!(at), "not taken for a new one");
    link.sched();
    wait("the next one counts", async || k.schedules(&mut admin).await["recv_ms"] == json!(k.now())).await;
}

#[tokio::test]
async fn a_list_the_pinned_key_did_not_sign() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120))]).await;
    let before = k.schedules(&mut admin).await;
    // the Pi's own list with one thing changed, signed by another under the Pi's name
    let forged = {
        let mut w = k.world();
        let (_, good) = w.sched();
        let good = envelope::read_outer(&good).unwrap();
        let mut v: Value = serde_json::from_slice(&carlink::enc::b64url_decode(&good.p).unwrap()).unwrap();
        (v["ver"], v["items"]) = (json!(99), json!([v["items"][1]]));
        let bad = envelope::seal(Kind::Sched, &envelope::signing_key(&[99; 32]), v.to_string().as_bytes());
        let bad = envelope::read_outer(&bad).unwrap();
        envelope::outer(&bad.t, &good.kid, &bad.p, &bad.sig)
    };
    link.publish(Kind::Sched, forged.clone().into());
    let said = k.audited(&mut admin, "car-link-bad-signature", 1).await;
    assert!(said[0].contains("Red Car"), "{said:?}");
    assert!(k.banners(&mut admin).await.contains_key("bad_signature"));
    assert!(k.notice(&mut admin, "car_link_bad_signature").await.is_some());
    // once in ten minutes, and nothing of it is used
    link.publish(Kind::Sched, forged.into());
    link.sched();
    k.later(&mut admin, &link, 1000).await;
    let v = k.listed(&mut admin).await;
    assert_eq!((&v["items"], &v["ver"]), (&before["items"], &before["ver"]));
    k.audited(&mut admin, "car-link-bad-signature", 1).await;
}

// ---- what the pages read

/// Looks for the field `path` of `ui/shared/tests/control-fields.json` in an answer: whether it is there (`seen`), and
/// whether what should hold it is there without it (`lacks`).
fn look(v: &Value, path: &[&str], seen: &mut bool, lacks: &mut bool) {
    let Some((step, rest)) = path.split_first() else {
        *seen = true;
        return;
    };
    let Some(o) = v.as_object() else { return };
    if *step == "*" {
        o.values().for_each(|x| look(x, rest, seen, lacks));
        return;
    }
    let (name, maybe) = step.strip_suffix('?').map_or((*step, false), |s| (s, true));
    let (name, list) = name.strip_suffix("[]").map_or((name, false), |s| (s, true));
    match o.get(name) {
        None => *lacks |= !maybe,
        Some(Value::Array(all)) if list => all.iter().for_each(|x| look(x, rest, seen, lacks)),
        Some(x) => look(x, rest, seen, lacks),
    }
}

/// The server's answers of one kind, as the pages read them.
struct Read {
    fields: Value,
    all: std::collections::BTreeMap<String, Vec<Value>>,
}

impl Read {
    fn new() -> Read {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../ui/shared/tests/control-fields.json");
        Read { fields: serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap(), all: Default::default() }
    }

    fn add(&mut self, kind: &str, v: Value) -> Value {
        self.all.entry(kind.into()).or_default().push(v.clone());
        v
    }

    /// What `GET`s say now: the car's control, history, log and schedules, the account's own rights.
    async fn pages(&mut self, k: &Kit, c: &mut web::testkit::Client) {
        self.add("control", ok(c.get(&k.url("/control")).await));
        let v = self.add("commands", ok(c.get(&k.url("/commands")).await));
        v["items"].as_array().unwrap().iter().for_each(|r| drop(self.add("command", r.clone())));
        self.add("pi_log", ok(c.get(&k.url("/control/pi-log")).await));
        self.add("pi_log", ok(c.get(&k.url("/control/pi-log?limit=1")).await));
        self.add("schedules", k.schedules(c).await);
        self.add("own", ok(c.get("/api/v1/account/car-control").await));
    }

    /// The body of a refusal, which must be `code`.
    fn refused(&mut self, r: &web::testkit::Res, status: u16, code: &str) -> Value {
        is(r, status, code);
        self.add(&format!("error {code}"), r.json()["error"].clone())
    }

    /// Every field the pages read of the kinds that start with `kinds` is in what came.
    fn check(&self, kinds: impl Fn(&str) -> bool) {
        let mut wrong = Vec::new();
        for (kind, paths) in self.fields.as_object().unwrap().iter().filter(|(k, _)| *k != "about" && kinds(k)) {
            for p in paths.as_array().unwrap().iter().map(|p| p.as_str().unwrap()) {
                let (mut seen, mut lacks) = (false, false);
                let path: Vec<&str> = p.split('.').collect();
                self.all.get(kind).into_iter().flatten().for_each(|v| look(v, &path, &mut seen, &mut lacks));
                if lacks || !seen {
                    wrong.push(format!(
                        "{kind}: {p} is {}",
                        if lacks { "missing in an answer" } else { "in no answer" }
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
}

#[tokio::test]
async fn the_answers_and_events_have_every_field_the_pages_read() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120)), (HEAT, heat("Night", 60))]).await;
    let mut read = Read::new();
    let mut s = stream(&admin).await;
    let (mut a, who) = member(&k, &mut admin, "driver-a").await;
    let grant = json!({ "role": "driver", "groups": ["comfort", "security", "access"], "t2": true, "sched": "edit" });
    k.grant(&mut admin, &who, grant).await;

    // commands of both, one refused, and what the car's frames say
    k.watched_frame(573, &[("CP_acChargeCurrentLimit", 32.0)]).await;
    for c in [&mut admin, &mut a] {
        let r =
            k.send(c, json!({ "verb": "climate-set-temp", "args": { "driver_dc": 210, "passenger_dc": 210 } })).await;
        assert_eq!(r.status, 202, "{}", r.text());
        let id = read.add("sent", r.json())["id"].as_str().unwrap().to_string();
        k.until(c, &id, "done").await;
    }
    k.world().gear = "D";
    let id = k.sent(&mut admin, "honk", json!({})).await;
    k.until(&mut admin, &id, "refused").await;
    k.world().gear = "P";

    // edits: one the list shows, one sent by the driver and not read back; and the heating
    let ver = k.schedules(&mut admin).await["ver"].as_u64().unwrap();
    let r =
        k.edit(&mut admin, "sched-edit", args(ver, heat("Dawn", 90), json!({ "item": HEAT, "type": "battery_heat" })));
    let r = r.await;
    assert_eq!(r.status, 202, "{}", r.text());
    let id = read.add("sent", r.json())["id"].as_str().unwrap().to_string();
    k.outcome(&mut admin, &id, "saved").await;
    k.world().scheds.read_back_fails = true;
    let ver = k.world().scheds.ver;
    let edit = args(ver, charge("Later", 90), json!({ "item": HOME, "type": "charge" }));
    let id = k.edited(&mut a, "sched-edit", edit).await;
    k.until(&mut a, &id, "done").await;
    k.later(&mut admin, &link, 2 * MIN).await;
    let id = k.edited(&mut admin, "warmup-test-start", json!({})).await;
    k.until(&mut admin, &id, "done").await;
    k.later(&mut admin, &link, 1000).await;
    wait("it heats", async || k.schedules(&mut a).await["warmup"]["status"]["how"] == "manual").await;
    read.pages(&k, &mut a).await;

    // the Pi has more to say of its lists, and its log every kind of line
    let parts = json!({
        "list": { "pi_invalid": 1 }, "read": { "unaddressable": 2, "truncated": true },
        "warmup": { "state": "error", "held": true, "msg": "The car refused" },
    });
    k.world().scheds.heating = None;
    k.world().scheds.more = parts.as_object().unwrap().clone();
    link.publish_all(k.world().page_puts(HEAT, heat("Night", 60)));
    k.listed(&mut admin).await;
    const STRANGER: &str = "01JF0000000000000000000000";
    let lines = [
        ("boot", json!({ "version": "1.0.0" })),
        ("dropped", json!({ "count": 2, "from_ms": 1, "to_ms": 2, "reasons": { "old_seq": 2 } })),
        ("kill", json!({ "what": "cancel", "ids": [STRANGER], "more": 1 })),
        (
            "relock",
            json!({ "id": STRANGER, "why": "no_door", "status": "failed", "code": "timeout", "attempts": 3,
                           "dropped": "restart" }),
        ),
        (
            "cmd",
            json!({ "id": STRANGER, "seq": 9000, "verb": "flash", "actor": "u-1", "status": "done", "code": "ok" }),
        ),
    ];
    for (kind, more) in lines {
        let line = k.world().note(kind, more);
        link.publish_all(vec![line]);
    }
    // and its last line once more with other bytes
    let n = k.world().log.len() as u64;
    let log = k.url("/control/pi-log");
    wait("the log is here", async || ok(admin.get(&log).await)["items"][0]["n"] == json!(n)).await;
    let other = k.world().log.last().unwrap().replace("\"done\"", "\"failed\"");
    let batch = json!({ "v": 1, "car": k.slug(), "first_n": n, "entries": [carlink::enc::b64url(other.as_bytes())] });
    link.say(Kind::Log, &batch);
    wait("a gap", async || ok(admin.get(&log).await)["gaps"] != json!([])).await;
    k.later(&mut admin, &link, 1000).await;
    // someone else took the link's place
    let thief = Link::open(&k, &k.login, None, Some("127.0.0.2")).await;
    link.closed().await;
    k.s.advance(10_001);
    k.audited(&mut admin, "car-link-takeover", 1).await;
    drop(thief);
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    read.pages(&k, &mut admin).await;

    let v = read.add("notices", ok(admin.get("/api/v1/notices").await));
    let of_car = format!("/cars/{}/controls", k.slug());
    for code in ["car_link_takeover", "car_command_not_in_history"] {
        let n = v["items"].as_array().unwrap().iter().find(|n| n["code"] == code).unwrap();
        assert_eq!(n["fix_link"], json!(of_car));
    }
    let b = k.banners(&mut admin).await;
    assert_eq!(b["not_in_history"]["ids"], json!([STRANGER]));
    let theirs = k.banners(&mut a).await;
    assert!(!theirs.contains_key("not_in_history") && theirs["takeover"].get("address").is_none(), "{theirs:?}");
    ok(admin.post(&k.url("/control/acknowledge"), json!({})).await);
    assert!(!k.banners(&mut admin).await.contains_key("not_in_history"));

    // the events of all this, up to a command that the Pi ran although it was cancelled
    k.world().acts = Acts::Silent;
    let id = k.sent(&mut admin, "climate-on", json!({})).await;
    k.came(&id).await;
    let out = k.world().finish(&id, "done", "ok", "");
    let off = json!({ "confirm_password": web::testkit::ADMIN_PASSWORD });
    ok(admin.post("/api/v1/car-control/off", off).await);
    link.publish_all(out);
    let text = read_until(&mut s, "\"late\":true", 10_000).await;
    let text = format!("{text}{}\n\n", read_until(&mut s, "\n\n", 5000).await);
    for (event, kind) in [("command", "event command"), ("carlink", "event carlink"), ("sched", "event sched")] {
        events(&text, event).into_iter().for_each(|e| drop(read.add(kind, e)));
    }
    let late = read.all["event command"].iter().find(|e| e["late"] == true).unwrap();
    assert_eq!((&late["id"], &late["status"], &late["late_status"]), (&json!(id), &json!("cancelled"), &json!("done")));
    read.check(|kind| !kind.starts_with("error "));
}

#[tokio::test]
async fn the_refusals_have_every_field_the_pages_read() {
    let (k, mut admin, link) = Kit::scheds(&[(HOME, charge("Home", 120))]).await;
    let mut read = Read::new();
    let (mut a, who) = member(&k, &mut admin, "driver-a").await;
    k.grant(&mut admin, &who, json!({ "role": "driver", "groups": ["comfort"] })).await;
    let bad = json!({ "verb": "set-charge-limit", "args": { "pct": 20 } });
    read.refused(&k.send(&mut admin, bad).await, 400, "bad_args");
    read.refused(&k.send(&mut a, json!({ "verb": "unlock" })).await, 403, "not_allowed");

    // the schedules' route says it the same way
    let ver = k.schedules(&mut admin).await["ver"].as_u64().unwrap();
    let edit = |base: u64, start: u64| args(base, charge("Mine", start), json!({ "item": HOME, "type": "charge" }));
    for (base, start, field) in [(ver, 5000, "start"), (ver + 5, 30, "base_version")] {
        let e = read.refused(&k.edit(&mut admin, "sched-edit", edit(base, start)).await, 400, "bad_args");
        assert_eq!((&e["field"], &e["fields"][field]), (&json!(field), &e["why"]));
    }
    link.publish_all(k.world().page_puts(HOME, charge("Home", 60)));
    k.listed(&mut admin).await;
    read.refused(&k.edit(&mut admin, "sched-edit", edit(ver, 30)).await, 409, "changed_on_pi");

    k.watched_frame(0x118, &[("DI_gear", 4.0)]).await;
    read.refused(&k.send(&mut admin, json!({ "verb": "climate-on" })).await, 409, "not_in_park");
    tokio::time::sleep(std::time::Duration::from_millis(5200)).await;
    k.world().clock_off_ms = -4000;
    k.later(&mut admin, &link, 1).await;
    k.later(&mut admin, &link, 1).await;
    read.refused(&k.send(&mut admin, json!({ "verb": "climate-on" })).await, 409, "clock_skew");
    k.world().clock_off_ms = 0;
    k.later(&mut admin, &link, 1).await;
    // (one of an older version takes so many a minute)
    k.world().more = json!({ "limits": null }).as_object().unwrap().clone();
    k.later(&mut admin, &link, 2 * MIN).await;
    for _ in 0..8 {
        let id = k.sent(&mut admin, "volume", json!({ "abs_x10": 30 })).await;
        k.until(&mut admin, &id, "done").await;
    }
    read.refused(&k.send(&mut admin, json!({ "verb": "wake" })).await, 429, "rate_limited");
    k.world().more.clear();
    k.later(&mut admin, &link, 2 * MIN).await;
    k.world().acts = Acts::Waits;
    let id = k.sent(&mut admin, "climate-off", json!({})).await;
    k.until(&mut admin, &id, "accepted").await;
    let mut waits = Vec::new();
    for _ in 0..5 {
        waits.push(k.sent(&mut admin, "volume", json!({ "abs_x10": 30 })).await);
    }
    read.refused(&k.send(&mut admin, json!({ "verb": "climate-on" })).await, 409, "busy");
    k.s.advance(15_000);
    for w in &waits {
        k.until(&mut admin, w, "failed").await;
    }
    link.finish(&id, "failed", "timeout", "");
    k.until(&mut admin, &id, "failed").await;
    k.later(&mut admin, &link, 2 * MIN).await;

    let steps = json!({ "cars": { k.slug(): { "min": { "password": true } } } });
    k.settings(&mut admin, steps).await;
    read.refused(&k.send(&mut admin, json!({ "verb": "unlock" })).await, 403, "step_needed");
    let wrong = json!({ "verb": "unlock", "confirm": { "password": "not the password at all" } });
    for _ in 0..5 {
        is(&k.send(&mut admin, wrong.clone()).await, 403, "step_failed");
        k.later(&mut admin, &link, 10 * MIN).await;
    }
    read.refused(&k.send(&mut admin, wrong).await, 403, "t2_locked");
    read.check(|kind| kind.starts_with("error "));
}
