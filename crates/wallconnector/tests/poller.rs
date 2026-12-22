#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The poller against a fake Wall Connector: both firmware shapes, missing fields, a Gen 2-like 404, timeouts, a
//! redirect, an answer too large, sessions built from plug-in to unplug, and only the four `GET`s ever sent.

mod common;

use common::{Mode, Scene, options, start, until, vault};
use wallconnector::{Draft, Read, ReadError, Service, State};

fn draft(name: &str) -> Draft {
    Draft { name: name.into(), host: "127.0.0.1".into(), cars: vec![1], place: Some(7) }
}

const ALLOWED: [&str; 4] = ["GET /api/1/vitals", "GET /api/1/lifetime", "GET /api/1/version", "GET /api/1/wifi_status"];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_from_plug_in_to_unplug_and_only_the_four_gets() {
    let fake = start(Scene::default()).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v.clone(), options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).state == State::Ok).await, "{:?}", s.status(&c.id));
    // what it says it is, and its totals
    assert!(until(|| s.store().get(&c.id).unwrap().identity.serial_number.is_some()).await);
    // (the version, lifetime and Wi-Fi reads come one after another: wait for the last of them too)
    assert!(
        until(|| {
            let st = s.status(&c.id);
            st.lifetime.is_some() && st.wifi.is_some() && st.firmware_version.is_some()
        })
        .await
    );
    let st = s.status(&c.id);
    assert_eq!(st.firmware_version.as_deref(), Some("99.1.0-test"));
    assert_eq!(st.lifetime.as_ref().and_then(|l| l.charge_starts), Some(912));
    assert_eq!(st.wifi.as_ref().and_then(|w| w.wifi_signal_strength), Some(72.0));
    assert!(st.session.is_none());

    fake.set(|s| {
        s.plugged = true;
        s.charging = true;
        s.session_wh = 1500.0;
    });
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    // while a car is plugged in it is read every `active`
    assert_eq!(s.status(&c.id).pace_s, 0);
    fake.set(|s| s.session_wh = 4200.0);
    assert!(until(|| s.status(&c.id).session.as_ref().and_then(|x| x.energy_wh) == Some(4200.0)).await);
    let live = s.live_for(1, Some(7)).expect("live");
    assert!(live.contactor_closed);
    assert_eq!(live.current_a, Some(32.0));
    assert_eq!(live.phases, Some(1));
    assert!((live.power_kw.unwrap() - 32.0 * 240.4 / 1000.0).abs() < 1e-9);
    assert_eq!(live.session_energy_kwh, Some(4.2));
    assert_eq!(live.source, "Data from the Wall Connector");
    // another car, or the car elsewhere: not this connector's
    assert!(s.live_for(2, Some(7)).is_none());
    assert!(s.live_for(1, Some(8)).is_none());
    assert!(s.live_for(1, None).is_none());
    // an admin said the open session is another car's: not this car's Now (until the word is taken back)
    let open = s.status(&c.id).session.unwrap();
    s.store().assign(&c.id, open.id, Some(3)).unwrap();
    assert!(s.live_for(1, Some(7)).is_none());
    s.store().assign(&c.id, open.id, None).unwrap();
    assert!(s.live_for(1, Some(7)).is_some());
    // a connector with no place (it could be anywhere) comes after the one at the car's place, whatever is fresher
    let loose = s.add(Draft { name: "Loose".into(), host: "localhost".into(), cars: vec![1], place: None }).unwrap();
    assert!(until(|| s.lives_for(1, Some(7)).len() == 2).await, "{:?}", s.status(&loose.id));
    let ids: Vec<String> = s.lives_for(1, Some(7)).into_iter().map(|l| l.connector).collect();
    assert_eq!(ids, [c.id.clone(), loose.id.clone()]);
    // elsewhere (or nowhere known), only the one with no place
    let ids: Vec<String> = s.lives_for(1, Some(8)).into_iter().map(|l| l.connector).collect();
    assert_eq!(ids, vec![loose.id.clone()]);
    s.remove(&loose.id, s.store().get(&loose.id).unwrap().version).unwrap();

    fake.set(|s| {
        s.plugged = false;
        s.charging = false;
    });
    assert!(until(|| s.status(&c.id).session.is_none()).await);
    let log = s.sessions(&c.id).unwrap();
    assert_eq!(log.len(), 1);
    let x = &log[0];
    assert!(x.end_ms.is_some() && x.charged);
    assert_eq!(x.energy_wh, Some(4200.0));
    assert_eq!(x.current_peak_a, Some(32.0));
    assert_eq!(x.phases, Some(1));
    assert_eq!(x.handle_temp_max_c, Some(24.5));
    assert!(x.points.is_empty(), "a list carries no curves");
    assert!(!s.session(&c.id, x.id).unwrap().points.is_empty());

    // the sessions of a charge give it its energy from the wall
    let (conn, _) = s.get(&c.id).unwrap();
    let (from, to) = (x.start_ms.saturating_sub(1000), x.end_ms.unwrap() + 1000);
    assert!(wallconnector::overlaps(x, from, to).is_some());
    assert!(wallconnector::overlaps(x, 0, 1000).is_none(), "another time");
    let w = wallconnector::WallEnergy::of(&conn, &[x], from, to).expect("matched");
    assert_eq!(w.energy_kwh, 4.2);
    assert_eq!(w.sessions, vec![x.id]);
    assert_eq!(w.efficiency(Some(3.9)).map(|e| (e * 1000.0).round()), Some(929.0));
    assert_eq!(w.efficiency(Some(9.0)), None, "more into the pack than from the wall is no efficiency");

    s.stop();
    let reqs = fake.requests();
    assert!(!reqs.is_empty());
    for r in &reqs {
        assert!(ALLOWED.contains(&r.as_str()), "sent {r}");
    }
    // the ring of recent reads holds no serial number
    let ring = s.readings(&c.id).unwrap();
    assert!(ring.iter().any(|r| r.read == Read::Version));
    assert!(!serde_json::to_string(&ring).unwrap().contains("WC-TEST-0001"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_other_firmwares_names_and_unknown_fields() {
    let fake = start(Scene {
        mode: Mode::FirmwareB,
        plugged: true,
        charging: true,
        amps: 16.0,
        session_s: 1200,
        ..Scene::default()
    })
    .await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(draft("Drive")).unwrap();
    assert!(until(|| s.status(&c.id).vitals.is_some()).await);
    let st = s.status(&c.id);
    let vit = st.vitals.unwrap();
    assert_eq!(vit.contactor_closed, Some(true));
    assert_eq!(vit.current_a_a, Some(16.0));
    assert_eq!(vit.grid_hz, Some(60.01));
    assert_eq!(vit.grid_v, Some(240.4));
    assert_eq!(vit.session_s, Some(1200));
    assert!(vit.raw.contains_key("a_field_from_newer_firmware"));
    s.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_fields_are_no_failure() {
    let fake = start(Scene { mode: Mode::Empty, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(draft("Bare")).unwrap();
    assert!(until(|| s.status(&c.id).vitals.is_some()).await);
    let st = s.status(&c.id);
    assert_eq!(st.state, State::Ok);
    assert!(st.session.is_none());
    assert!(s.live_for(1, Some(7)).is_none());
    s.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_gen_2_like_404_is_said_as_no_api() {
    let fake = start(Scene { mode: Mode::NotFound, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    assert_eq!(s.test("127.0.0.1").await.unwrap_err(), ReadError::NoApi);
    s.start();
    let c = s.add(draft("Old one")).unwrap();
    assert!(until(|| s.status(&c.id).state == State::NoApi).await);
    let st = s.status(&c.id);
    let e = st.last_error.unwrap();
    assert_eq!(e.code, "no_api");
    assert!(e.message.contains("Gen 2"), "{}", e.message);
    let problems = s.problems();
    assert!(problems.iter().any(|p| p.kind == wallconnector::ProblemKind::NoApi), "{problems:?}");
    s.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_silent_connector_times_out_and_backs_off() {
    let fake = start(Scene { mode: Mode::Silent, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    let t0 = std::time::Instant::now();
    let e = s.test("127.0.0.1").await.unwrap_err();
    assert_eq!(e.code(), "timeout");
    assert!(t0.elapsed() < std::time::Duration::from_secs(3), "the timeout holds");
    s.start();
    let c = s.add(draft("Quiet")).unwrap();
    assert!(until(|| s.status(&c.id).errors >= 2).await);
    let st = s.status(&c.id);
    assert_eq!(st.state, State::Unreachable);
    assert!(st.failing_since_ms.is_some());
    s.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redirects_and_huge_answers_are_refused() {
    let fake = start(Scene { mode: Mode::Redirect, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v.clone(), options(fake.port));
    assert_eq!(s.test("127.0.0.1").await.unwrap_err().code(), "redirect");
    // the redirect's target is never asked
    assert_eq!(fake.requests().len(), 1);
    fake.set(|s| s.mode = Mode::Huge);
    assert_eq!(s.test("127.0.0.1").await.unwrap_err().code(), "too_large");
}

#[tokio::test]
async fn only_an_address_on_the_local_network_is_read() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    // documentation and public addresses never get a connection
    for host in ["192.0.2.10", "8.8.8.8", "2001:db8::1"] {
        assert_eq!(s.test(host).await.unwrap_err().code(), "not_local", "{host}");
    }
    assert_eq!(s.test("http://192.0.2.5/").await.unwrap_err().code(), "bad_host");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notices_for_alerts_heat_and_new_foldbacks() {
    let fake = start(Scene::default()).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.store().get(&c.id).unwrap().foldbacks_seen.is_some()).await);
    assert!(s.problems().is_empty(), "{:?}", s.problems());
    fake.set(|s| {
        s.alerts = vec!["ground_fault_test".into()];
        s.handle_c = 71.0;
    });
    assert!(until(|| s.problems().len() >= 2).await, "{:?}", s.problems());
    let kinds: Vec<_> = s.problems().iter().map(|p| p.kind).collect();
    assert!(kinds.contains(&wallconnector::ProblemKind::Alert));
    assert!(kinds.contains(&wallconnector::ProblemKind::HandleHot));
    s.stop();
}

/// The open session is saved every few minutes; a stop in between writes its curve up to the last read, not the totals
/// alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_during_a_charge_keeps_the_curve_read_since_the_last_save() {
    let fake = start(Scene { plugged: true, charging: true, session_wh: 800.0, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    fake.set(|s| s.session_wh = 1600.0);
    assert!(until(|| s.status(&c.id).session.as_ref().and_then(|x| x.energy_wh) == Some(1600.0)).await);
    s.stop();
    let open = s.status(&c.id).session.unwrap();
    let one = s.session(&c.id, open.id).unwrap();
    assert_eq!(one.points.last().unwrap().energy_wh, Some(1600.0), "{} points", one.points.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_stops_the_reads_and_ends_the_open_session() {
    let fake = start(Scene { plugged: true, charging: true, session_wh: 800.0, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v.clone(), options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    let started = s.status(&c.id).session.unwrap().start_ms;
    let (_, after) =
        s.change(&c.id, c.version, wallconnector::Change { paused: Some(true), ..Default::default() }).unwrap();
    assert!(after.paused);
    assert!(until(|| s.status(&c.id).state == State::Paused).await);
    let n = fake.requests().len();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(fake.requests().len(), n, "nothing is read while paused");
    // what comes after a pause is not known to be the same plug-in: the session ended at its last reading
    let log = s.sessions(&c.id).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].start_ms, started);
    assert_eq!(log[0].end_ms, Some(log[0].last_ms));
    assert!(s.status(&c.id).session.is_none());
    s.change(&c.id, after.version, wallconnector::Change { paused: Some(false), ..Default::default() }).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some_and(|x| x.start_ms > started)).await);
    s.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_goes_on_with_the_open_session_unless_another_plug_in_came_in_the_gap() {
    let fake = start(Scene { plugged: true, charging: true, session_wh: 800.0, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v.clone(), options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    let started = s.status(&c.id).session.unwrap().start_ms;
    s.stop();

    // an admin said the open session was car 3's before the restart
    s.store().assign(&c.id, started, Some(3)).unwrap();

    // a new start of the server soon after: the session goes on
    let s2 = Service::new(&data, v.clone(), options(fake.port));
    s2.start();
    assert!(until(|| s2.status(&c.id).session.is_some()).await);
    let open = s2.status(&c.id).session.unwrap();
    assert_eq!(open.start_ms, started);
    assert_eq!((open.car, open.assigned), (None, false), "the poller's copy carries no admin's word");
    // the admin says car 5 now; the poller's next write (its save on a stop) never puts car 3 back
    s2.store().assign(&c.id, started, Some(5)).unwrap();
    s2.stop();
    let saved = s2.sessions(&c.id).unwrap().into_iter().find(|x| x.id == started).unwrap();
    assert_eq!((saved.car, saved.assigned), (Some(5), true));
    // and a word taken back stays taken back
    s2.store().assign(&c.id, started, None).unwrap();

    // the server was off for an hour, and the connector's session is a minute old: car A left, car B came
    let mut open = s2.sessions(&c.id).unwrap().into_iter().find(|x| x.is_open()).unwrap();
    let hour_ago = wallconnector::now_ms() - 3_600_000;
    open.start_ms = hour_ago - 60_000;
    open.last_ms = hour_ago;
    s2.store().put_session(&open).unwrap();
    fake.set(|x| {
        x.session_s = 60;
        x.session_wh = 200.0;
    });
    let s3 = Service::new(&data, v, options(fake.port));
    s3.start();
    // (the session loaded from the store is the status's before the first read: the new one is told by its start)
    assert!(until(|| s3.status(&c.id).session.is_some_and(|x| x.start_ms > hour_ago)).await);
    let log = s3.sessions(&c.id).unwrap();
    let old = log.iter().find(|x| x.id == open.id).unwrap();
    assert_eq!(old.end_ms, Some(hour_ago), "ended at its last reading, not when the server came back");
    let new = s3.status(&c.id).session.unwrap();
    assert!(new.start_ms > hour_ago);
    assert_eq!(new.energy_wh, Some(200.0), "a minute in: the count is the new session's");
    s3.stop();
}

/// The car found for the session going on is kept over the poller's own writes and a restart, and is the list's and
/// the detail's both (the poller's copy of an open session carries no car); an admin's word wins and drops it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_keeps_the_car_found_for_the_open_session_and_the_detail_shows_it() {
    let fake = start(Scene { plugged: true, charging: true, session_wh: 800.0, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v.clone(), options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    let started = s.status(&c.id).session.unwrap().start_ms;
    // the server's upkeep found car 4 for it
    assert!(s.note_auto(&c.id, started, 4, false).unwrap());
    assert!(!s.note_auto(&c.id, started, 4, false).unwrap(), "it was noted already");
    // found with a charge of its own later: written again, once, and never marked back as found from live values alone
    assert!(s.note_auto(&c.id, started, 4, true).unwrap());
    assert!(!s.note_auto(&c.id, started, 4, true).unwrap());
    assert!(!s.note_auto(&c.id, started, 4, false).unwrap());
    // the poller goes on writing (its saves, then its stop) and never takes it back
    let wrote = s.status(&c.id).session.unwrap().last_ms;
    assert!(until(|| s.status(&c.id).session.is_some_and(|x| x.last_ms > wrote)).await);
    s.stop();
    let listed = s.sessions(&c.id).unwrap().into_iter().find(|x| x.id == started).unwrap();
    assert_eq!((listed.car, listed.assigned, listed.auto_car, listed.auto_charged), (None, false, Some(4), true));

    // the server comes back while the connector does not answer: its open session is the status's from the start (the
    // cars charging now can be laid over it before a first read), and the poller's copy carries no car
    fake.set(|x| x.mode = Mode::Silent);
    let s2 = Service::new(&data, v.clone(), options(fake.port));
    s2.start();
    assert!(until(|| s2.status(&c.id).session.is_some()).await);
    let st = s2.status(&c.id);
    assert!(st.vitals.is_none(), "nothing was read yet");
    let open = st.session.unwrap();
    assert_eq!((open.id, open.car, open.assigned, open.auto_car), (started, None, false, None));
    // the list and the detail both say the car found
    let listed = s2.sessions(&c.id).unwrap().into_iter().find(|x| x.id == started).unwrap();
    let one = s2.session(&c.id, started).unwrap();
    for x in [&listed, &one] {
        assert_eq!((x.car, x.assigned, x.auto_car, x.auto_charged), (None, false, Some(4), true), "{x:?}");
    }
    assert!(!one.points.is_empty(), "the detail has its curve");

    // an admin's word shows in both, drops the car found, and nothing is noted over it
    s2.store().assign(&c.id, started, Some(5)).unwrap();
    let listed = s2.sessions(&c.id).unwrap().into_iter().find(|x| x.id == started).unwrap();
    let one = s2.session(&c.id, started).unwrap();
    for x in [&listed, &one] {
        assert_eq!((x.car, x.assigned, x.auto_car, x.auto_charged), (Some(5), true, None, false), "{x:?}");
    }
    assert!(!s2.note_auto(&c.id, started, 6, false).unwrap());
    // taking the word back leaves no car found: it is worked out again, from nothing found before (not as one found
    // with a charge)
    s2.store().assign(&c.id, started, None).unwrap();
    assert!(s2.note_auto(&c.id, started, 6, false).unwrap());
    let again = s2.sessions(&c.id).unwrap().into_iter().find(|x| x.id == started).unwrap();
    assert_eq!((again.auto_car, again.auto_charged), (Some(6), false));
    s2.stop();
}

/// A session the store held open from before a gap longer than the session gap is not the connector's session
/// going on before a good read has said so (another plug-in may have come in the gap): the cars charging now are not
/// laid over it, nor is a car written down for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_does_not_show_an_open_session_older_than_a_gap_before_a_read() {
    let fake = start(Scene { plugged: true, charging: true, session_wh: 800.0, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v.clone(), options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    s.stop();
    // the server was off for an hour: its last reading of the session is an hour old
    let mut open = s.sessions(&c.id).unwrap().into_iter().find(|x| x.is_open()).unwrap();
    let hour_ago = wallconnector::now_ms() - 3_600_000;
    open.start_ms = hour_ago - 60_000;
    open.last_ms = hour_ago;
    s.store().put_session(&open).unwrap();

    // it comes back while the connector does not answer: no session is the status's, no read told it was going on
    fake.set(|x| x.mode = Mode::Silent);
    let s2 = Service::new(&data, v, options(fake.port));
    s2.start();
    assert!(until(|| s2.status(&c.id).errors >= 1).await, "{:?}", s2.status(&c.id));
    let st = s2.status(&c.id);
    assert!(st.vitals.is_none(), "nothing was read");
    assert!(st.session.is_none(), "a session an hour old is not going on: {:?}", st.session);
    s2.stop();
}

#[test]
fn an_admins_word_on_the_car_never_rolls_back_the_pollers_writes() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(draft("Garage")).unwrap();
    let store = s.store().clone();
    let mut x = wallconnector::Session::start(&c.id, 1_000);
    store.put_session(&x).unwrap();
    // the poller writes its totals while an admin says, again and again, which car it was
    let writer = {
        let store = store.clone();
        std::thread::spawn(move || {
            for i in 1..=200u64 {
                x.last_ms = 1_000 + i;
                x.energy_wh = Some(i as f64);
                if i == 200 {
                    x.end(1_200);
                }
                store.put_session(&x).unwrap();
            }
        })
    };
    for i in 0..200u64 {
        store.assign(&c.id, 1_000, if i % 2 == 0 { Some(1) } else { None }).unwrap();
    }
    writer.join().unwrap();
    store.assign(&c.id, 1_000, Some(1)).unwrap();
    let got = s.sessions(&c.id).unwrap().into_iter().find(|y| y.id == 1_000).unwrap();
    assert_eq!((got.end_ms, got.energy_wh, got.car, got.assigned), (Some(1_200), Some(200.0), Some(1), true));
}

#[tokio::test]
async fn stale_versions_taken_hosts_and_removal() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(Draft { name: "  ".into(), host: "192.0.2.40".into(), cars: vec![2, 1, 2], place: None }).unwrap();
    assert_eq!(c.name, "Wall Connector");
    assert_eq!(c.cars, vec![1, 2]);
    assert!(matches!(
        s.add(Draft { host: "192.0.2.40".into(), ..Draft::default() }),
        Err(wallconnector::ServiceError::HostTaken)
    ));
    assert!(matches!(
        s.change(&c.id, c.version + 1, wallconnector::Change::default()),
        Err(wallconnector::ServiceError::Stale)
    ));
    let (_, a) = s
        .change(&c.id, c.version, wallconnector::Change { name: Some("Carport".into()), ..Default::default() })
        .unwrap();
    assert_eq!(a.name, "Carport");
    // removed: its feed of what came in goes with it (a new connector may take the same id)
    let fid = wallconnector::poller::feed_id(&c.id);
    model::feed::push(&fid, model::feed::Entry::new(1, "vitals"));
    s.remove(&c.id, a.version).unwrap();
    assert!(!model::feed::seqs().iter().any(|(k, _)| *k == fid));
    assert!(s.list().is_empty());
    assert!(matches!(s.sessions(&c.id), Err(wallconnector::ServiceError::NotFound)));
    // the export copy has no serial number
    let mut k = a.clone();
    k.identity.serial_number = Some("WC-TEST-0001".into());
    assert_eq!(k.for_export().identity.serial_number, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_north_american_connector_reads_one_phase_and_the_cars_power() {
    // the real vitals of a North American connector charging at 48 A on one phase: its channels sum to 15.0 kW
    let fake = start(Scene { mode: Mode::NorthAmerica, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.store().get(&c.id).unwrap().identity.part_number.is_some()).await);
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    // (the first readings come before the part number is read: the voltages say the same)
    let live = s.live_for(1, Some(7)).expect("live");
    assert_eq!((live.current_a, live.voltage_v, live.phases), (Some(48.5), Some(238.7), Some(1)));
    assert!((live.power_kw.unwrap() - 48.5 * 238.7 / 1000.0).abs() < 1e-9, "{:?}", live.power_kw);
    assert!(until(|| s.status(&c.id).session.is_some_and(|x| x.phases == Some(1) && x.power_peak_kw.is_some())).await);
    let open = s.status(&c.id).session.unwrap();
    assert!((open.power_peak_kw.unwrap() - 11.57695).abs() < 1e-9, "{:?}", open.power_peak_kw);
    s.stop();
}

#[test]
fn a_session_saved_with_three_phases_is_read_as_one_for_a_north_american_connector_and_never_rewritten() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(draft("Garage")).unwrap();
    // what a version that added the three channels saved for the 48 A charge
    let mut x = wallconnector::Session::start(&c.id, 1_000);
    x.end(61_000);
    x.charged = true;
    x.energy_wh = Some(800.0);
    x.current_peak_a = Some(48.5);
    x.voltage_avg_v = Some(238.7);
    x.phases = Some(3);
    x.power_peak_kw = Some(15.0);
    x.points.push(wallconnector::session::Point {
        t_ms: 1_000,
        current_a: Some(48.5),
        voltage_v: Some(238.7),
        power_kw: Some(15.0),
        energy_wh: Some(0.0),
        handle_temp_c: None,
    });
    s.store().put_session(&x).unwrap();
    let phases = |s: &Service| s.sessions(&c.id).unwrap()[0].phases;
    let peak = |s: &Service| s.sessions(&c.id).unwrap()[0].power_peak_kw.unwrap();

    // the part number is not known yet: as saved
    assert_eq!((phases(&s), peak(&s)), (Some(3), 15.0));
    // read: one phase at the car's power, in the list and in the curve; the energy as the connector counted it
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    assert_eq!(phases(&s), Some(1));
    assert!((peak(&s) - 11.57695).abs() < 1e-9);
    let one = s.session(&c.id, x.id).unwrap();
    assert_eq!(one.energy_wh, Some(800.0));
    assert!((one.points[0].power_kw.unwrap() - 11.57695).abs() < 1e-9);
    // a session written again after (the poller's save) is read the same way
    s.store().put_session(&x).unwrap();
    assert_eq!(phases(&s), Some(1));
    // the saved session itself was never changed: with another part number it reads as it was saved
    s.store().note(&c.id, |c| c.identity.part_number = Some("TEST-PART-01".into())).unwrap();
    assert_eq!((phases(&s), peak(&s)), (Some(3), 15.0));
    assert_eq!(s.session(&c.id, x.id).unwrap().points[0].power_kw, Some(15.0));
    // and the charge's energy from the wall carries the phases it is read with
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    let (conn, _) = s.get(&c.id).unwrap();
    let log = s.sessions(&c.id).unwrap();
    let w = wallconnector::WallEnergy::of(&conn, &[&log[0]], 1_000, 61_000).expect("matched");
    assert_eq!(w.phases, Some(1));
}

#[test]
fn sessions_of_a_north_american_connector_stay_read_that_way_when_its_address_changes() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(draft("Garage")).unwrap();
    // what a version that added the three channels saved for a 48 A charge
    let mut x = wallconnector::Session::start(&c.id, 1_000);
    x.end(61_000);
    x.charged = true;
    x.energy_wh = Some(800.0);
    x.current_peak_a = Some(48.5);
    x.voltage_avg_v = Some(238.7);
    x.phases = Some(3);
    x.power_peak_kw = Some(15.0);
    s.store().put_session(&x).unwrap();
    let read = |s: &Service| {
        let y = s.sessions(&c.id).unwrap().remove(0);
        (y.phases, y.power_peak_kw.unwrap())
    };
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    assert_eq!(read(&s).0, Some(1));
    assert!((read(&s).1 - 11.57695).abs() < 1e-9);

    // a new address forgets the part number until the unit there says it, and the saved sessions are read the same
    let (conn, _) = s.get(&c.id).unwrap();
    let change = wallconnector::Change { host: Some("192.0.2.41".into()), ..Default::default() };
    let (_, after) = s.change(&c.id, conn.version, change).unwrap();
    assert_eq!(after.identity.part_number, None);
    assert_eq!(after.market(), wallconnector::api::Market::Unknown, "what it shows live is told from the voltages");
    assert_eq!(read(&s).0, Some(1));
    assert!((read(&s).1 - 11.57695).abs() < 1e-9);
    // the list the summaries are cached for (the table, the report) reads them the same
    assert_eq!(s.sessions(&c.id).unwrap()[0].phases, Some(1));

    // the unit there says it is another part: its own number reads them as it says
    s.store().note(&c.id, |c| c.identity.part_number = Some("TEST-PART-01".into())).unwrap();
    assert_eq!(read(&s), (Some(3), 15.0));
    // and that it is North American again
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    assert_eq!(read(&s).0, Some(1));
}

#[test]
fn a_connector_never_known_stays_read_as_saved_after_its_address_changes() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(draft("Garage")).unwrap();
    let mut x = wallconnector::Session::start(&c.id, 1_000);
    x.end(61_000);
    x.phases = Some(3);
    x.power_peak_kw = Some(15.0);
    s.store().put_session(&x).unwrap();
    let change = wallconnector::Change { host: Some("192.0.2.41".into()), ..Default::default() };
    s.change(&c.id, c.version, change).unwrap();
    let y = s.sessions(&c.id).unwrap().remove(0);
    assert_eq!((y.phases, y.power_peak_kw), (Some(3), Some(15.0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_part_number_decides_where_the_vitals_look_three_phase() {
    // the same vitals (three supply voltages, three currents above 1 A, the car at 32 A): one phase for the North
    // American part number, three for another. The car plugs in after the part number is read.
    for (mode, phases, kw) in
        [(Mode::NorthAmericaLooksThreePhase, 1, 32.0 * 240.0), (Mode::LooksThreePhase, 3, 22_321.0)]
    {
        let fake = start(Scene { mode, ..Scene::default() }).await;
        let (_t, data, v) = vault();
        let s = Service::new(&data, v, options(fake.port));
        s.start();
        let c = s.add(draft("Garage")).unwrap();
        assert!(until(|| s.store().get(&c.id).unwrap().identity.part_number.is_some()).await, "{mode:?}");
        fake.set(|x| (x.plugged, x.charging) = (true, true));
        assert!(until(|| s.status(&c.id).session.is_some()).await, "{mode:?}");
        // what the Charging now card gets
        let live = s.live_for(1, Some(7)).expect("live");
        assert_eq!((live.current_a, live.voltage_v, live.phases), (Some(32.0), Some(240.0), Some(phases)), "{mode:?}");
        assert!((live.power_kw.unwrap() - kw / 1000.0).abs() < 1e-9, "{mode:?}: {:?}", live.power_kw);
        // what the open session records (the session began with the part number read)
        assert!(until(|| s.status(&c.id).session.is_some_and(|x| x.power_peak_kw.is_some())).await, "{mode:?}");
        let open = s.status(&c.id).session.unwrap();
        assert_eq!(open.phases, Some(phases), "{mode:?}");
        assert!((open.power_peak_kw.unwrap() - kw / 1000.0).abs() < 1e-9, "{mode:?}: {:?}", open.power_peak_kw);
        s.stop();
    }
}

/// What a version that added the three channels up saved for the owner's 48 A charge with no count from the connector:
/// every step of the curve (5 min) summed from 15.0 kW (1250 Wh), the last point at rest.
fn summed_before(connector: &str) -> wallconnector::Session {
    let mut x = wallconnector::Session::start(connector, 1_000);
    x.end(901_000);
    x.charged = true;
    x.energy_source = wallconnector::EnergySource::Summed;
    x.current_peak_a = Some(48.5);
    x.voltage_avg_v = Some(238.7);
    x.phases = Some(3);
    x.power_peak_kw = Some(15.0);
    for (i, (kw, amps, wh)) in
        [(15.0, 48.5, 0.0), (15.0, 48.5, 1250.0), (15.0, 48.5, 2500.0), (0.0, 0.0, 3750.0)].into_iter().enumerate()
    {
        x.points.push(wallconnector::session::Point {
            t_ms: 1_000 + i as u64 * 300_000,
            current_a: Some(amps),
            voltage_v: Some(238.7),
            power_kw: Some(kw),
            energy_wh: Some(wh),
            handle_temp_c: None,
        });
    }
    x.energy_wh = Some(3750.0);
    x
}

#[test]
fn a_summed_energy_saved_for_a_north_american_connector_is_read_with_the_corrected_power() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(draft("Garage")).unwrap();
    let x = summed_before(&c.id);
    let right_wh = 3750.0 * (48.5 * 238.7 / 1000.0) / 15.0;
    // (the list the table and the report read, without curves)
    let listed = |s: &Service| s.sessions(&c.id).unwrap()[0].energy_wh.unwrap();
    let full = |s: &Service| s.session(&c.id, x.id).unwrap();
    s.store().put_session(&x).unwrap();
    // the part number is not known yet: as saved
    assert_eq!(listed(&s), 3750.0);
    // read: the energy of the car's power over the same time (11.58 kW, not the 15.0 kW of the channels)
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    assert!((listed(&s) - right_wh).abs() < 1e-6, "{}", listed(&s));
    let one = full(&s);
    assert!((one.energy_wh.unwrap() - right_wh).abs() < 1e-6);
    assert_eq!(one.energy_wh, one.points.last().unwrap().energy_wh);
    let step = right_wh / 3.0;
    for (i, p) in one.points.iter().enumerate() {
        assert!((p.energy_wh.unwrap() - step * i as f64).abs() < 1e-6, "{i}: {:?}", p.energy_wh);
    }
    // a session written again (the poller's save) is read the same way in the list too
    s.store().put_session(&x).unwrap();
    assert!((listed(&s) - right_wh).abs() < 1e-6, "{}", listed(&s));
    // the efficiency of the charge (2.6 kWh into the pack) is the real one, not the 69 % the summed 3.75 kWh gave
    let (conn, _) = s.get(&c.id).unwrap();
    let log = s.sessions(&c.id).unwrap();
    let w = wallconnector::WallEnergy::of(&conn, &[&log[0]], 1_000, 901_000).expect("matched");
    assert_eq!(w.efficiency(Some(2.6)).map(|e| (e * 100.0).round()), Some(90.0));
    // the saved session itself was never changed: with another part number it reads as it was saved
    s.store().note(&c.id, |c| c.identity.part_number = Some("TEST-PART-01".into())).unwrap();
    assert_eq!(listed(&s), 3750.0);
    assert_eq!(full(&s).points.last().unwrap().energy_wh, Some(3750.0));
}

#[test]
fn a_connectors_own_energy_count_is_never_put_right_for_a_north_american_connector() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(draft("Garage")).unwrap();
    let mut x = summed_before(&c.id);
    x.energy_source = wallconnector::EnergySource::Connector;
    s.store().put_session(&x).unwrap();
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    assert_eq!(s.sessions(&c.id).unwrap()[0].energy_wh, Some(3750.0));
    assert_eq!(s.session(&c.id, x.id).unwrap().points.last().unwrap().energy_wh, Some(3750.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_session_the_poller_goes_on_with_is_written_as_it_was_saved_not_as_it_is_read() {
    // the owner's real vitals (a North American unit at 48 A) while a session saved by the version that added the
    // channels up is open (3 phases, 15.0 kW, the energy summed from it): the poller goes on from the saved one and
    // saves it again on its first reading and again on its stop, and neither reads it for the part number first
    let fake = start(Scene { mode: Mode::NorthAmerica, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    let c = s.add(draft("Garage")).unwrap();
    let now = wallconnector::now_ms();
    let mut x = summed_before(&c.id);
    // (open, begun a few seconds ago, its last reading a second ago: the same plug-in)
    x.end_ms = None;
    x.start_ms = now - 10_000;
    x.id = x.start_ms;
    x.last_ms = now - 1_000;
    for (i, p) in x.points.iter_mut().enumerate() {
        p.t_ms = x.start_ms + i as u64 * 2_000;
    }
    s.store().put_session(&x).unwrap();
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    s.start();
    assert!(until(|| s.status(&c.id).session.is_some_and(|o| o.id == x.id)).await, "{:?}", s.status(&c.id));
    s.stop();
    // (a reading under way when its task is stopped is still taken in: nothing is compared before it has been)
    let (mut seen, mut same) = (format!("{:?}", s.status(&c.id)), 0);
    while same < 5 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let next = format!("{:?}", s.status(&c.id));
        same = if next == seen { same + 1 } else { 0 };
        seen = next;
    }
    // as saved (another part number reads what the poller wrote as it was): not the corrected phases, power and energy
    s.store().note(&c.id, |c| c.identity.part_number = Some("TEST-PART-01".into())).unwrap();
    let one = s.session(&c.id, x.id).unwrap();
    assert_eq!((one.phases, one.power_peak_kw), (Some(3), Some(15.0)));
    assert_eq!(one.points[0].power_kw, Some(15.0));
    assert_eq!(one.points[0].energy_wh, Some(0.0));
    assert_eq!(one.points[3].energy_wh, Some(3750.0), "the curve's summed energy as it was saved");
    assert_eq!(one.points[1].power_kw, Some(15.0));
    // and for the part number it reads as before: the open session's own totals too (the task's copy of it still has
    // the saved 3 phases and 15.0 kW, the maxima of what it went on from)
    s.store().note(&c.id, |c| c.identity.part_number = Some("1457768-02-H".into())).unwrap();
    assert_eq!(s.status(&c.id).session.unwrap().phases, Some(3));
    let right_kw = 48.5 * 238.7 / 1000.0;
    let one = s.session(&c.id, x.id).unwrap();
    assert_eq!((one.phases, one.points[1].power_kw), (Some(1), Some(right_kw)));
    assert!((one.power_peak_kw.unwrap() - right_kw).abs() < 1e-6, "{:?}", one.power_peak_kw);
    // (the list, the connector's status and the detail say the same of it)
    let listed = s.sessions(&c.id).unwrap().into_iter().find(|y| y.id == x.id).unwrap();
    assert_eq!((listed.phases, listed.energy_wh), (one.phases, one.energy_wh));
    assert!((listed.power_peak_kw.unwrap() - right_kw).abs() < 1e-6, "{:?}", listed.power_peak_kw);
    let shown = s.get(&c.id).unwrap().1.session.unwrap();
    assert_eq!((shown.phases, shown.energy_wh), (one.phases, one.energy_wh));
    assert!((shown.power_peak_kw.unwrap() - right_kw).abs() < 1e-6, "{:?}", shown.power_peak_kw);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sensor_with_no_reading_is_no_live_value_no_maximum_and_no_notice() {
    let fake = start(Scene { plugged: true, charging: true, handle_c: 255.0, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(draft("Garage")).unwrap();
    assert!(until(|| s.status(&c.id).session.is_some()).await);
    let st = s.status(&c.id);
    let v = st.vitals.unwrap();
    assert_eq!((v.handle_temp_c, v.pcba_temp_c, v.mcu_temp_c), (None, Some(41.2), Some(38.0)));
    assert_eq!(st.session.unwrap().handle_temp_max_c, None);
    assert!(s.problems().is_empty(), "{:?}", s.problems());
    // the sensor answers again
    fake.set(|s| s.handle_c = 33.0);
    assert!(until(|| s.status(&c.id).vitals.is_some_and(|v| v.handle_temp_c == Some(33.0))).await);
    fake.set(|s| s.handle_c = 255.0);
    assert!(until(|| s.status(&c.id).vitals.is_some_and(|v| v.handle_temp_c.is_none())).await);
    assert_eq!(s.status(&c.id).session.unwrap().handle_temp_max_c, Some(33.0));
    assert!(s.problems().is_empty(), "{:?}", s.problems());
    s.stop();
}
