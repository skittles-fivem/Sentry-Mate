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
    assert_eq!(live.phases, Some(2));
    assert!((live.power_kw.unwrap() - 32.0 * 240.4 / 1000.0).abs() < 1e-9);
    assert_eq!(live.session_energy_kwh, Some(4.2));
    assert_eq!(live.source, "Data from the Wall Connector");
    // another car, or the car elsewhere: not this connector's
    assert!(s.live_for(2, Some(7)).is_none());
    assert!(s.live_for(1, Some(8)).is_none());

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
    assert_eq!(x.phases, Some(2));
    assert_eq!(x.handle_temp_max_c, Some(24.5));
    assert!(x.points.is_empty(), "a list carries no curves");
    assert!(!s.session(&c.id, x.id).unwrap().points.is_empty());

    // the charge it overlaps gets its energy from the wall
    let w = s.wall_energy(1, Some(7), x.start_ms.saturating_sub(1000), x.end_ms.unwrap() + 1000).expect("matched");
    assert_eq!(w.energy_kwh, 4.2);
    assert_eq!(w.sessions, vec![x.id]);
    assert_eq!(w.efficiency(Some(3.9)).map(|e| (e * 1000.0).round()), Some(929.0));
    assert_eq!(w.efficiency(Some(9.0)), None, "more into the pack than from the wall is no efficiency");
    assert!(s.wall_energy(1, Some(8), x.start_ms, x.end_ms.unwrap()).is_none(), "another place");
    assert!(s.wall_energy(1, None, x.start_ms, x.end_ms.unwrap()).is_none(), "no place: not this connector's");
    assert!(s.wall_energy(1, Some(7), 0, 1000).is_none(), "another time");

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
    let fake =
        start(Scene { mode: Mode::FirmwareB, plugged: true, charging: true, amps: 16.0, ..Scene::default() }).await;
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
    assert_eq!(s.test("http://192.168.1.5/").await.unwrap_err().code(), "bad_host");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_stops_the_reads_and_a_restart_goes_on_with_the_open_session() {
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
    s.stop();

    // a new start of the server: the session goes on
    let s2 = Service::new(&data, v, options(fake.port));
    s2.start();
    s2.change(&c.id, after.version, wallconnector::Change { paused: Some(false), ..Default::default() }).unwrap();
    assert!(until(|| s2.status(&c.id).session.is_some()).await);
    assert_eq!(s2.status(&c.id).session.unwrap().start_ms, started);
    s2.stop();
}

#[tokio::test]
async fn stale_versions_taken_hosts_and_removal() {
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(9));
    let c = s.add(Draft { name: "  ".into(), host: "192.168.1.40".into(), cars: vec![2, 1, 2], place: None }).unwrap();
    assert_eq!(c.name, "Wall Connector");
    assert_eq!(c.cars, vec![1, 2]);
    assert!(matches!(
        s.add(Draft { host: "192.168.1.40".into(), ..Draft::default() }),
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
    s.remove(&c.id, a.version).unwrap();
    assert!(s.list().is_empty());
    assert!(matches!(s.sessions(&c.id), Err(wallconnector::ServiceError::NotFound)));
    // the export copy has no serial number
    let mut k = a.clone();
    k.identity.serial_number = Some("WC-TEST-0001".into());
    assert_eq!(k.for_export().identity.serial_number, None);
}
