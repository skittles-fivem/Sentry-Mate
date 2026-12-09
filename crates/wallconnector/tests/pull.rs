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
