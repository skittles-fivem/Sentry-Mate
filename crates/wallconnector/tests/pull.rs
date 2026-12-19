#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! "Pull now" of a Wall Connector against a fake one: a read after the ask, the same outcome again within 15 s
//! (nothing read for it), and a paused connector or a stopped service not read. Made-up data only.

mod common;

use common::{Scene, options, start, until, vault};
use std::time::Duration;
use wallconnector::{Change, Draft, Service, ServiceError, State};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pull_reads_now_and_a_second_within_the_gap_repeats_it() {
    let fake = start(Scene::default()).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![1], place: None }).unwrap();
    assert!(until(|| s.status(&c.id).state == State::Ok).await);

    let before = wallconnector::now_ms();
    let o = s.pull(&c.id, Duration::from_secs(10)).await.unwrap();
    assert_eq!(o.state, "read", "{o:?}");
    assert!(o.data_ms.is_some_and(|t| t >= before), "{o:?}");
    assert!(!o.repeated && !o.pending);

    let again = s.pull(&c.id, Duration::from_secs(10)).await.unwrap();
    assert!(again.repeated, "{again:?}");
    assert_eq!(again.data_ms, o.data_ms);

    // only the four GETs, as ever
    assert!(fake.requests().iter().all(|r| r.starts_with("GET /api/1/")));
    s.stop();
}

/// The settings file that can't be read for a moment (damaged bytes, then missing): the status says so, and once it is
/// back the reads go on by themselves, in the same session, and a pull is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_go_on_after_the_settings_could_not_be_read() {
    let fake = start(Scene { plugged: true, charging: true, ..Scene::default() }).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![1], place: None }).unwrap();
    // (the Wi-Fi is the last of the first reads: nothing writes the settings after it)
    assert!(until(|| s.status(&c.id).wifi.is_some()).await);
    let session = s.status(&c.id).session.unwrap().id;
    let file = data.join("wall-connector").join("connectors.json");
    let good = std::fs::read(&file).unwrap();
    for missing in [false, true] {
        if missing {
            std::fs::remove_file(&file).unwrap();
        } else {
            std::fs::write(&file, b"made-up damage").unwrap();
        }
        assert!(until(|| s.status(&c.id).state == State::Error).await, "missing: {missing}");
        let st = s.status(&c.id);
        assert_eq!(st.last_error.map(|e| e.code).as_deref(), Some("storage"));
        assert!(st.failing_since_ms.is_some() && st.next_ms.is_some());
        std::fs::write(&file, &good).unwrap();
        assert!(until(|| s.status(&c.id).state == State::Ok).await, "missing: {missing}: the reads ended");
    }
    let st = s.status(&c.id);
    assert_eq!(st.failing_since_ms, None);
    assert_eq!(st.session.map(|x| x.id), Some(session));
    let o = s.pull(&c.id, Duration::from_secs(10)).await.unwrap();
    assert_eq!(o.state, "read", "{o:?}");
    s.stop();
}

/// The settings file that can't be read at the moment of the start: it is read again, and the connector is read once it
/// can be. With nothing added, a start writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_cannot_read_the_settings_starts_once_it_can() {
    let fake = start(Scene::default()).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    s.stop();
    assert!(!data.join("wall-connector").exists());
    // (added while stopped: not read yet)
    let c = s.add(Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![1], place: None }).unwrap();
    let file = data.join("wall-connector").join("connectors.json");
    let good = std::fs::read(&file).unwrap();
    std::fs::write(&file, b"made-up damage").unwrap();
    s.start();
    assert!(fake.requests().is_empty());
    std::fs::write(&file, &good).unwrap();
    assert!(until(|| s.status(&c.id).state == State::Ok).await, "the connector is not read");
    s.stop();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_paused_connector_and_an_unknown_one_are_not_pulled() {
    let fake = start(Scene::default()).await;
    let (_t, data, v) = vault();
    let s = Service::new(&data, v, options(fake.port));
    s.start();
    let c = s.add(Draft { name: "Garage".into(), host: "127.0.0.1".into(), cars: vec![1], place: None }).unwrap();
    let version = s.store().get(&c.id).unwrap().version;
    s.change(&c.id, version, Change { paused: Some(true), ..Change::default() }).unwrap();
    assert!(matches!(s.pull(&c.id, Duration::from_secs(1)).await, Err(ServiceError::NotReading)));
    assert!(matches!(s.pull("wc-none", Duration::from_secs(1)).await, Err(ServiceError::NotFound)));
    s.stop();
    // a stopped service reads nothing
    let version = s.store().get(&c.id).unwrap().version;
    s.change(&c.id, version, Change { paused: Some(false), ..Change::default() }).unwrap();
    assert!(matches!(s.pull(&c.id, Duration::from_secs(1)).await, Err(ServiceError::NotReading)));
}
