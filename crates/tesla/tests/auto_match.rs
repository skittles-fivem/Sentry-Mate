//! A new account's vehicles matched by their whole VIN, against a fake Tesla on this machine: a vehicle whose whole
//! VIN is that of exactly one car here is matched to it at once; any other waits for an admin. Everything is made up.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fake, MemSink, VIN_A, vault};
use std::sync::Arc;
use tesla::{Match, Options, Secret, Service};

const NOW: u64 = 1_800_000_000_000;

fn service(f: &Fake, data: &std::path::Path, v: Arc<vault::Vault>) -> (Service<MemSink>, Arc<MemSink>) {
    let sink = Arc::new(MemSink::default());
    let s = Service::new(data, v, sink.clone(), Options::default().with_endpoints(f.endpoints()));
    (s, sink)
}

#[tokio::test]
async fn a_new_accounts_vehicle_whose_whole_vin_is_one_car_here_is_matched_at_once() {
    let f = Fake::start(true).await;
    f.add_refresh("made-up-refresh-0");
    let (_t, data, v) = vault();
    let (s, sink) = service(&f, &data, v);
    // the first vehicle's whole VIN is car 7's; the second's prefix is car 8's only (another serial)
    sink.vin_cars.lock().unwrap().extend([(VIN_A.to_string(), 7), ("7SAYGDEE0PF000999".to_string(), 8)]);
    let a =
        s.add_with_refresh_token("Family", tesla::Region::Global, Secret::new("made-up-refresh-0"), NOW).await.unwrap();
    assert_eq!(a.cars.len(), 2);
    assert_eq!(a.cars[0].matched, Some(Match::Car { car: 7 }));
    assert_eq!(a.cars[1].matched, None, "a VIN prefix alone never matches");
    let auto = sink.auto.lock().unwrap().clone();
    assert_eq!(auto, vec![("ta1".to_string(), "tv1".to_string(), Some(Match::Car { car: 7 }))]);
    // what is stored is what was answered, and it is read at once
    assert_eq!(s.store().get("ta1").unwrap().cars, a.cars);
    for _ in 0..300 {
        if s.status().first().is_some_and(|st| st.cars.iter().any(|c| c.last_data_ms.is_some())) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let st = s.status();
    assert_eq!(st[0].cars[0].car, Some(7));
    assert!(st[0].cars[0].last_data_ms.is_some(), "{st:?}");
    // an admin's choice afterwards is the admin's: left out, it stays left out
    // (the poller saved the account since: the version is the stored one)
    let version = s.store().get("ta1").unwrap().version;
    let a = s.set_matches("ta1", version, &[("tv1".into(), Some(Match::LeaveOut))]).unwrap();
    assert_eq!(a.cars[0].matched, Some(Match::LeaveOut));
    s.stop();
}

#[tokio::test]
async fn two_cars_of_one_vin_or_none_leave_the_vehicles_to_an_admin() {
    let f = Fake::start(true).await;
    f.add_refresh("made-up-refresh-0");
    let (_t, data, v) = vault();
    let (s, sink) = service(&f, &data, v);
    // two cars here say they are VIN_A; VIN_B is no car's
    sink.vin_cars.lock().unwrap().extend([(VIN_A.to_string(), 7), (VIN_A.to_string(), 9)]);
    let a =
        s.add_with_refresh_token("Family", tesla::Region::Global, Secret::new("made-up-refresh-0"), NOW).await.unwrap();
    assert!(a.cars.iter().all(|c| c.matched.is_none()), "{:?}", a.cars);
    assert!(sink.auto.lock().unwrap().is_empty());
    s.stop();
}
