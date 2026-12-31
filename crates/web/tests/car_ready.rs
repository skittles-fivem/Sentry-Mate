#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used, clippy::result_large_err)]
//! "Ready by" (docs/car-control.md, J.10) from the request to the Sentry USB and back: the charge limit raised in time
//! and put back after, by the rights of who made the plan, and what is said when that can't be. The Pi is the fake one
//! of [`carlink_kit`]. Made-up cars and keys only.

mod carlink_kit;

use carlink_kit::{Acts, HOUR, Kit, Link, MIN, is, member, ok, wait};
use model::{Now, Sample, SampleExtra, State};
use serde_json::{Value, json};
use web::testkit::Client;

const DAY: u64 = 24 * HOUR;

fn url(k: &Kit) -> String {
    format!("/api/v1/cars/{}/control/ready", k.slug())
}

/// The car's clock (UTC) in `ms`, in minutes after midnight.
fn minute_in(k: &Kit, ms: u64) -> u64 {
    (k.now() + ms) % DAY / MIN
}

/// What the car's own data says now.
fn car(k: &Kit, soc: f64, plugged: bool) {
    car_at(k, soc, plugged, None);
}

/// The same, with the battery's temperature (°C).
fn car_at(k: &Kit, soc: f64, plugged: bool, battery_temp_c: Option<f64>) {
    let extra = SampleExtra { plugged_in: Some(plugged), ..SampleExtra::default() };
    let sample = Sample { t_ms: k.now(), soc: Some(soc), battery_temp_c, extra, ..Sample::default() };
    let now = Now {
        range_estimated_km: None,
        healthy: None,
        car: k.car,
        at_ms: k.now(),
        state: Some(State::Online),
        driving: false,
        sample,
        place: None,
        since_ms: None,
        trim: None,
        off_can: Box::default(),
        software: None,
    };
    k.engine.db().set_now(now).unwrap();
}

/// A car that takes commands, with the switch for commands at set times on.
async fn kit() -> (Kit, Client, Link) {
    let (k, mut admin, link) = Kit::ready().await;
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "schedules": true } } })).await;
    car(&k, 80.0, true);
    k.world().state.insert("limit_pct".into(), json!(80));
    (k, admin, link)
}

async fn plans(k: &Kit, c: &mut Client) -> Value {
    ok(c.get(&url(k)).await)
}

async fn add(k: &Kit, c: &mut Client, in_ms: u64) -> String {
    let body = json!({ "minute": minute_in(k, in_ms), "pct": 90, "back_pct": 80 });
    let r = c.post(&url(k), body).await;
    assert_eq!(r.status, 201, "{}", r.text());
    r.json()["id"].as_str().unwrap().to_string()
}

/// The limits set in the car so far.
fn limits(k: &Kit) -> Vec<u64> {
    let got = k.world().got.clone();
    got.iter().filter(|r| r["verb"] == "set-charge-limit").map(|r| r["args"]["pct"].as_u64().unwrap()).collect()
}

/// Lets time pass, a look at a time, until `done`.
async fn until(k: &Kit, admin: &mut Client, link: &Link, what: &str, done: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..60 {
        last = plans(k, admin).await;
        if done(&last) {
            return last;
        }
        k.later(admin, link, 25_000).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    panic!("{what}: {last}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_limit_goes_up_in_time_and_back_after() {
    let (k, mut admin, link) = kit().await;
    // hours before it has to start: nothing is sent
    let id = add(&k, &mut admin, 12 * HOUR).await;
    k.later(&mut admin, &link, MIN).await;
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    let v = plans(&k, &mut admin).await;
    let p = &v["items"][0];
    assert_eq!(
        (&p["id"], &p["phase"], &p["takes_from"], &p["why_not"]),
        (&json!(id), &json!("waiting"), &json!("guess"), &Value::Null)
    );
    assert!(p["start_ms"].as_u64().unwrap() > k.now() && p["start_ms"].as_u64() < p["ready_ms"].as_u64(), "{p}");
    assert_eq!((&v["level"], &v["car"]["soc_pct"]), (&json!("edit"), &json!(80.0)));
    assert!(limits(&k).is_empty());

    // changed to a time that is near: it starts now, signed as the plan's
    let near = json!({ "minute": minute_in(&k, HOUR), "pct": 90, "back_pct": 80 });
    ok(admin.put(&format!("{}/{id}", url(&k)), near).await);
    let v = until(&k, &mut admin, &link, "charging", |v| v["items"][0]["phase"] == "charging").await;
    assert_eq!(limits(&k), [90], "{v}");
    let req = k.world().got.iter().find(|r| r["verb"] == "set-charge-limit").cloned().unwrap();
    assert_eq!(req["actor"], json!(format!("sched-{id}")));
    let all = k.history(&mut admin).await;
    let sent = all.iter().find(|r| r["verb"] == "set-charge-limit").unwrap();
    assert_eq!(sent["actor"]["kind"], "sched", "{sent}");
    assert!(sent["actor"]["name"].as_str().unwrap().ends_with(" at 90%"), "{sent}");

    let said = k.audited(&mut admin, "car-control-ready-changed", 2).await;
    assert!(said[0].starts_with("Red Car: added \"Ready by ") && said[1].starts_with("Red Car: changed "), "{said:?}");

    // there before the time: the limit stays up until then
    car(&k, 90.0, true);
    until(&k, &mut admin, &link, "ready", |v| v["items"][0]["phase"] == "ready").await;
    assert_eq!(limits(&k), [90]);
    let left = v["items"][0]["ready_ms"].as_u64().unwrap() - k.now();
    k.later(&mut admin, &link, left).await;
    let v = until(&k, &mut admin, &link, "put back", |v| v["items"][0]["phase"] == "waiting").await;
    assert_eq!(limits(&k), [90, 80]);
    assert_eq!(v["items"][0]["last"]["end"], "ready", "{v}");
    assert_eq!(k.world().state["limit_pct"], 80);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_goes_on_and_a_removed_plan_puts_the_limit_back() {
    let (mut k, mut admin, link) = kit().await;
    let id = add(&k, &mut admin, HOUR).await;
    until(&k, &mut admin, &link, "charging", |v| v["items"][0]["phase"] == "charging").await;
    drop(link);
    k.restart().await;
    let mut admin = k.s.sign_in_admin().await;
    let link = k.connect().await;
    link.status();
    k.heard(&mut admin).await;
    k.later(&mut admin, &link, MIN).await;
    assert_eq!(plans(&k, &mut admin).await["items"][0]["phase"], "charging");
    assert_eq!(limits(&k), [90], "not sent again");
    let r = admin.delete(&format!("{}/{id}", url(&k)), json!({})).await;
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(plans(&k, &mut admin).await["items"], json!([]));
    until(&k, &mut admin, &link, "put back", |_| limits(&k) == [90, 80]).await;
    k.audited(&mut admin, "car-control-ready-changed", 2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_can_not_be_sent_is_tried_again_and_then_said() {
    let (k, mut admin, link) = kit().await;
    k.world().ble = "error";
    link.status();
    k.heard(&mut admin).await;
    add(&k, &mut admin, 40 * MIN).await;
    let v = until(&k, &mut admin, &link, "held", |v| v["items"][0]["why"] == "ble_down").await;
    assert_eq!(v["items"][0]["phase"], "starting");
    // back in time: it charges
    k.world().ble = "connected";
    until(&k, &mut admin, &link, "charging", |v| v["items"][0]["phase"] == "charging").await;

    // one that never could be: said to the admin, and nothing to put back
    let (k, mut admin, link) = kit().await;
    k.world().ble = "error";
    link.status();
    k.heard(&mut admin).await;
    add(&k, &mut admin, 10 * MIN).await;
    until(&k, &mut admin, &link, "held", |v| v["items"][0]["why"] == "ble_down").await;
    let v = until(&k, &mut admin, &link, "missed", |v| v["items"][0]["last"]["end"] == "missed").await;
    assert_eq!(v["items"][0]["last"]["why"], "ble_down", "{v}");
    let n = k.notice(&mut admin, "car_ready_missed").await.unwrap();
    assert!(n["message"].as_str().unwrap().contains("had no Bluetooth link to it"), "{n}");
    k.audited(&mut admin, "car-control-ready-missed", 1).await;
    assert!(limits(&k).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_may_plan_and_when_it_runs() {
    let (k, mut admin, link) = Kit::ready().await;
    car(&k, 80.0, true);
    let url = url(&k);
    let body = json!({ "minute": minute_in(&k, 12 * HOUR), "pct": 90, "back_pct": 80 });
    // an account with no role on the car: there is no such car
    let (mut ann, ann_id) = member(&k, &mut admin, "Ann").await;
    is(&ann.get(&url).await, 404, "no_such_car");
    is(&ann.post(&url, body.clone()).await, 404, "no_such_car");
    // one that only looks, or may not charge
    for (role, groups) in [("viewer", json!([])), ("driver", json!(["comfort"]))] {
        k.grant(&mut admin, &ann_id, json!({ "role": role, "groups": groups })).await;
        assert_eq!(ok(ann.get(&url).await)["level"], "view");
        assert_eq!(ann.post(&url, body.clone()).await.status, 403, "{role}");
    }
    k.grant(&mut admin, &ann_id, json!({ "role": "driver", "groups": ["charging"] })).await;
    let r = ann.post(&url, body.clone()).await;
    assert_eq!(r.status, 201, "{}", r.text());
    // the switch is off: said, and nothing is sent
    let v = ok(ann.get(&url).await);
    assert_eq!((&v["level"], &v["why_not"]), (&json!("edit"), &json!("set_times_off")), "{v}");
    assert_eq!((&v["items"][0]["you"], &v["items"][0]["by"]), (&json!(true), &Value::Null));
    let v = plans(&k, &mut admin).await;
    assert_eq!((&v["items"][0]["you"], &v["items"][0]["by"]), (&json!(false), &json!("Ann")));
    // an admin's plan is not a driver's to change; the driver's is an admin's too
    let r = admin.post(&url, body.clone()).await;
    assert_eq!(r.json()["id"], "2");
    is(&ann.delete(&format!("{url}/2"), json!({})).await, 403, "not_allowed");
    is(&ann.delete(&format!("{url}/7"), json!({})).await, 404, "not_found");
    let mut soon = body.clone();
    soon["minute"] = json!(minute_in(&k, 40 * MIN));
    assert_eq!(admin.delete(&format!("{url}/2"), json!({})).await.status, 200);
    ok(admin.put(&format!("{url}/1"), soon).await);
    until(&k, &mut admin, &link, "off", |v| v["items"][0]["why"] == "car_off").await;
    assert!(limits(&k).is_empty());
    // on, it runs by what the driver may; what it raised goes back only as long as that holds, and is said
    k.settings(&mut admin, json!({ "cars": { k.slug(): { "schedules": true } } })).await;
    until(&k, &mut admin, &link, "charging", |v| v["items"][0]["phase"] == "charging").await;
    k.grant(&mut admin, &ann_id, json!({ "role": "driver", "groups": ["comfort"] })).await;
    assert_eq!(plans(&k, &mut admin).await["items"][0]["why_not"], "group_not_granted");
    is(&admin.post(&url, json!({ "minute": 1, "pct": 80, "back_pct": 90 })).await, 422, "invalid");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_battery_is_heated_along_with_it() {
    let (k, mut admin, link) = kit().await;
    let body = json!({ "minute": minute_in(&k, 30 * MIN), "pct": 90, "back_pct": 80, "heat": true, "heat_to_dc": 280 });
    let r = admin.post(&url(&k), body.clone()).await;
    assert_eq!(r.status, 201, "{}", r.text());
    let v = until(&k, &mut admin, &link, "heating", |v| v["items"][0]["heating"] == true).await;
    assert_eq!((&v["items"][0]["phase"], &v["items"][0]["heat"]), (&json!("charging"), &json!(true)), "{v}");
    assert_eq!(k.world().state["precond_on"], true);
    assert_eq!(v["items"][0]["heat_to_dc"], 280);
    // as warm as asked for: the heating ends, long before the time
    car_at(&k, 84.0, true, Some(28.3));
    let v = until(&k, &mut admin, &link, "warm", |v| v["items"][0]["heating"] == false).await;
    assert_eq!((&v["items"][0]["heat_warm"], &v["car"]["battery_c"]), (&json!(true), &json!(28.3)), "{v}");
    assert_eq!(k.world().state["precond_on"], false);
    // held there: on again once it is 5 °F cooler
    car_at(&k, 86.0, true, Some(25.1));
    until(&k, &mut admin, &link, "held", |v| v["items"][0]["heating"] == true).await;
    assert_eq!(k.world().state["precond_on"], true);
    car(&k, 90.0, true);
    let left = v["items"][0]["ready_ms"].as_u64().unwrap() - k.now();
    k.later(&mut admin, &link, left).await;
    until(&k, &mut admin, &link, "off again", |v| v["items"][0]["phase"] == "waiting").await;
    assert_eq!(k.world().state["precond_on"], false);
    assert_eq!(limits(&k), [90, 80]);
    // it needs the right to it
    let (mut ann, ann_id) = member(&k, &mut admin, "Ann").await;
    k.grant(&mut admin, &ann_id, json!({ "role": "driver", "groups": ["charging"] })).await;
    let url = url(&k);
    assert_eq!(ok(ann.get(&url).await)["may_heat"], false);
    let r = ann.post(&url, body).await;
    assert_eq!((r.status, &r.json()["error"]["reason"]), (403, &json!("heat_not_granted")), "{}", r.text());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unplugged_the_heating_goes_off_and_the_limit_back() {
    let (k, mut admin, link) = kit().await;
    let body = json!({ "minute": minute_in(&k, 40 * MIN), "pct": 90, "back_pct": 80, "heat": true });
    assert_eq!(admin.post(&url(&k), body).await.status, 201);
    until(&k, &mut admin, &link, "heating", |v| v["items"][0]["heating"] == true).await;
    // (the latch says engaged all the while: it is no word of a cable)
    k.watched_frame(0x25D, &[("CP_latchState", 2.0)]).await;
    car_at(&k, 85.0, false, Some(12.0));
    until(&k, &mut admin, &link, "over", |v| v["items"][0]["phase"] == "waiting").await;
    assert_eq!(k.world().state["precond_on"], false);
    assert_eq!(limits(&k), [90, 80]);
    // plugged in again before the time: nothing starts once more
    car_at(&k, 85.0, true, Some(12.0));
    for _ in 0..4 {
        k.later(&mut admin, &link, 25_000).await;
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    }
    let v = plans(&k, &mut admin).await;
    assert_eq!((&v["items"][0]["phase"], &v["items"][0]["last"]["end"]), (&json!("waiting"), &json!("left")), "{v}");
    assert_eq!(limits(&k), [90, 80]);
    assert_eq!(k.world().state["precond_on"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_command_without_an_answer_is_put_back_too() {
    let (k, mut admin, link) = kit().await;
    k.world().acts = Acts::Silent;
    add(&k, &mut admin, 10 * MIN).await;
    wait("it was sent", async || {
        k.s.advance(0);
        !limits(&k).is_empty()
    })
    .await;
    assert_eq!(limits(&k), [90]);
    until(&k, &mut admin, &link, "over", |v| v["items"][0]["phase"] == "putting_back").await;
    k.world().acts = Acts::Runs;
    until(&k, &mut admin, &link, "put back", |v| v["items"][0]["phase"] == "waiting").await;
    assert_eq!(limits(&k).last(), Some(&80));
}
