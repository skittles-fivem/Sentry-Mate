//! A new TeslaFi account's car matched by its whole VIN, against a fake TeslaFi: matched at once when its whole VIN
//! is exactly one car's here, else left to an admin. Made-up tokens and VINs only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Fake, MemSink, TOKEN, VIN, vault};
use std::sync::Arc;
use teslafi::{Match, Options, Secret, Service};

const NOW: u64 = 1_800_000_000_000;

async fn added(known: &[(&str, u32)]) -> (teslafi::Account, Arc<MemSink>) {
    let f = Fake::start(true, true).await;
    let (_t, data, v) = vault();
    let sink = Arc::new(MemSink::default());
    sink.vin_cars.lock().unwrap().extend(known.iter().map(|(v, c)| ((*v).to_string(), *c)));
    let s = Service::new(&data, v, sink.clone(), Options::default().with_endpoint(f.endpoint()));
    let a = s.add("Family", Secret::new(TOKEN), None, NOW).await.unwrap();
    s.stop();
    (a, sink)
}

#[tokio::test]
async fn a_new_accounts_car_whose_whole_vin_is_one_car_here_is_matched_at_once() {
    let (a, sink) = added(&[(VIN, 7)]).await;
    assert_eq!(a.cars[0].matched, Some(Match::Car { car: 7 }));
    let auto = sink.auto.lock().unwrap().clone();
    assert_eq!(auto, vec![("fa1".to_string(), "fv1".to_string(), Some(Match::Car { car: 7 }))]);
}

#[tokio::test]
async fn a_vin_prefix_alone_or_two_cars_of_the_vin_leave_it_to_an_admin() {
    for known in [&[("5YJ3E1EA0PF000999", 7)][..], &[(VIN, 7), (VIN, 8)][..], &[][..]] {
        let (a, sink) = added(known).await;
        assert_eq!(a.cars[0].matched, None, "{known:?}");
        assert!(sink.auto.lock().unwrap().is_empty(), "{known:?}");
    }
}
