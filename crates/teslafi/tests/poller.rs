//! The poller with a scripted TeslaFi and its own clock: the pace by what the car does (never slower because another
//! input is live), the same poll never handed on twice, the back-off and TeslaFi's wait (told once), no cap of its own, a refused token
//! stopping the account, and a car TeslaFi names that is not this account's waiting for an admin. Made-up data only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{MemSink, TOKEN, VIN, vault};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use teslafi::api::Poll;
use teslafi::{Account, AccountState, Cadence, Feed, FeedError, Match, Mode, Poller, Read, Secret, Store};

const NOW: u64 = 1_800_000_000_000;

#[derive(Clone, Default)]
struct Script {
    answers: Arc<Mutex<VecDeque<Result<Value, FeedError>>>>,
    asked: Arc<Mutex<Vec<Read>>>,
}

impl Script {
    fn push(&self, a: Result<Value, FeedError>) {
        self.answers.lock().unwrap().push_back(a);
    }
}

impl Feed for Script {
    async fn read(&self, token: &Secret, what: Read) -> Result<Poll, FeedError> {
        assert_eq!(token.expose(), TOKEN);
        self.asked.lock().unwrap().push(what);
        match self.answers.lock().unwrap().pop_front() {
            Some(Ok(Value::Object(o))) => Ok(o),
            Some(Ok(_)) => Err(FeedError::NotData),
            Some(Err(e)) => Err(e),
            None => Err(FeedError::Server(500)),
        }
    }
}

fn poll(id: u64, date: &str, car_state: &str, extra: Value) -> Value {
    let mut v = json!({"data_id": id.to_string(), "Date": date, "carState": car_state, "vin": VIN,
                       "latitude": "12.5", "longitude": "-45.25", "battery_level": "70", "odometer": "1000"});
    if let (Value::Object(o), Value::Object(e)) = (&mut v, extra) {
        o.extend(e);
    }
    v
}

/// An account with its car matched to car 7.
fn account(store: &Store, matched: bool) -> String {
    let mut car = teslafi::AccountCar {
        vehicle: "fv1".into(),
        vin_prefix: Some("5YJ3E1EA0PF".into()),
        vin_tag: Some(store.vin_tag(&tesla::FullVin::new(VIN))),
        model: Some('3'),
        year: Some(2023),
        display_name: None,
        matched: None,
    };
    if matched {
        car.matched = Some(Match::Car { car: 7 });
    }
    let a = Account {
        id: String::new(),
        label: "Made-up".into(),
        added_ms: NOW,
        version: 0,
        paused: false,
        time_zone: Some("UTC".into()),
        state: AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: vec![car],
    };
    store.add(a, &Secret::new(TOKEN)).unwrap().id
}

fn poller(store: &Store, id: &str, script: &Script, sink: &Arc<MemSink>) -> Poller<Script, MemSink> {
    Poller::new(store.clone(), id, script.clone(), sink.clone(), Cadence::default(), chrono_tz::Tz::UTC).unwrap()
}

#[tokio::test]
async fn the_pace_follows_the_car_and_a_poll_goes_on_once() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);

    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Driving", json!({"shift_state": "D", "speed": "30"}))));
    let next = p.tick(NOW).await.unwrap();
    assert_eq!(next, NOW + 60_000, "driving: a minute");
    assert_eq!(p.status().mode, Mode::Driving);
    // the same poll again (TeslaFi did not poll the car meanwhile): not handed on again
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Driving", json!({"shift_state": "D", "speed": "30"}))));
    assert_eq!(p.tick(next).await.unwrap(), next + 60_000);
    script.push(Ok(poll(2, "2027-01-15 08:01:00", "Idling", json!({"shift_state": "P"}))));
    let next = p.tick(next + 60_000).await.unwrap();
    assert_eq!(p.status().mode, Mode::Idle);
    assert_eq!(next, NOW + 120_000 + 180_000, "parked: three minutes");
    // a sleeping car: ten minutes, its poll has no values (only the state)
    script.push(Ok(json!({"data_id": "3", "Date": "2027-01-15 09:00:00", "carState": "Sleeping", "state": "asleep"})));
    let next = p.tick(next).await.unwrap();
    assert_eq!(p.status().mode, Mode::Asleep);
    assert_eq!(next, NOW + 300_000 + 600_000);
    // driving again: the driving pace, whatever other input is live for the car (no input waits on another)
    script.push(Ok(poll(4, "2027-01-15 10:00:00", "Driving", json!({"shift_state": "D"}))));
    let t = next;
    assert_eq!(p.tick(t).await.unwrap(), t + 60_000);

    let pts = sink.points.lock().unwrap().clone();
    assert_eq!(pts.len(), 4, "polls 1, 2, 3 and 4, each once: {pts:?}");
    assert!(pts.iter().all(|x| x.0 == 7));
    // TeslaFi's poll time (UTC here), on whole seconds
    assert_eq!(pts[0].1[0].t_ms, 1_800_000_000_000, "2027-01-15 08:00:00 UTC");
    assert!(pts[2].1.is_empty(), "a sleeping poll has no sample");
    assert_eq!(pts[2].2[0].state, tesla::ApiState::Asleep);
    assert_eq!(pts[0].2[0].state, tesla::ApiState::Online);
    assert_eq!(pts[0].1[0].odometer_km, Some(1609.344));
    // only reads were asked, never anything else
    assert!(script.asked.lock().unwrap().iter().all(|r| *r == Read::Latest));
}

#[tokio::test]
async fn a_new_car_made_before_a_stop_is_the_one_matched_after_it() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, false);
    store.update(&id, None, None, |a| a.cars[0].matched = Some(Match::New)).unwrap();
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    // the server stopped once car 55 was made, before its match was saved
    sink.asks.lock().unwrap().push((tesla::store::new_car_ask(&id, NOW, "fv1"), 55));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    p.tick(NOW).await.unwrap();
    assert_eq!(store.get(&id).unwrap().cars[0].matched, Some(Match::Car { car: 55 }));
    assert!(sink.new_cars.lock().unwrap().is_empty(), "a second, empty car");
    assert!(sink.asks.lock().unwrap().is_empty());
}

/// 2026-11-01 00:00 UTC, the night the clocks go back in Chicago: 01:00 comes at 06:00 UTC (CDT) and at 07:00 (CST).
const NOV_1: u64 = 1_793_491_200_000;

fn utc(hour: u64, min: u64) -> u64 {
    NOV_1 + (hour * 60 + min) * 60_000
}

/// The times (UTC) the polls (`Date`, read at) of a car in Chicago are handed on with, and the steady offset said last.
async fn handed_on(polls: &[Value], read_ms: &[u64]) -> (Vec<u64>, Option<i64>) {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    store.update(&id, None, None, |a| a.time_zone = Some("America/Chicago".into())).unwrap();
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    for (v, at) in polls.iter().zip(read_ms) {
        script.push(Ok(v.clone()));
        p.tick(*at).await.unwrap();
    }
    assert_eq!(script.asked.lock().unwrap().len(), polls.len(), "a poll was not read");
    let times = sink.points.lock().unwrap().iter().map(|x| x.1[0].t_ms).collect();
    (times, p.status().steady_offset_ms)
}

#[tokio::test]
async fn polls_of_the_second_pass_through_the_repeated_hour_are_dated_in_it() {
    let at = |id: u64, time: &str| poll(id, &format!("2026-11-01 {time}:00"), "Idling", json!({}));
    let late = |t: u64| t + 30_000;
    // the last poll is from before the hour, the next one from its second pass: that one and all after it are right
    let want = [utc(5, 40), utc(7, 10), utc(7, 14), utc(8, 5)];
    let polls = [at(1, "00:40"), at(2, "01:10"), at(3, "01:14"), at(4, "02:05")];
    assert_eq!(handed_on(&polls, &want.map(late)).await, (want.to_vec(), Some(30_000)));
    // a poll in the first pass, the next in the second, its wall time later
    let want = [utc(6, 5), utc(7, 20)];
    assert_eq!(handed_on(&[at(1, "01:05"), at(2, "01:20")], &want.map(late)).await.0, want);
    // the first pass stays the first
    let want = [utc(5, 40), utc(6, 10), utc(6, 14)];
    assert_eq!(handed_on(&[at(1, "00:40"), at(2, "01:10"), at(3, "01:14")], &want.map(late)).await.0, want);
    // also when its poll is first read hours later (an outage)
    let read = [late(utc(5, 40)), utc(11, 0)];
    assert_eq!(handed_on(&[at(1, "00:40"), at(2, "01:50")], &read).await.0, [utc(5, 40), utc(6, 50)]);
}

#[tokio::test]
async fn a_sleeping_cars_poll_read_again_an_hour_later_is_no_new_poll() {
    let with_id = poll(1, "2026-11-01 01:10:00", "Idling", json!({}));
    let mut without = with_id.clone();
    without.as_object_mut().unwrap().remove("data_id");
    for p in [with_id, without] {
        let read = [utc(6, 10) + 30_000, utc(7, 10) + 30_000];
        assert_eq!(handed_on(&[p.clone(), p], &read).await.0, [utc(6, 10)]);
    }
}

#[tokio::test]
async fn a_new_poll_hands_on_the_values_not_on_the_can_bus_once() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    let extra = json!({"locked": "1", "fd_window": "0", "fp_window": "0", "rd_window": "0", "rp_window": "0",
                       "car_version": "2026.32.5 abcdef", "newVersion": "2026.38.1", "newVersionStatus": "Available"});
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", extra.clone())));
    let next = p.tick(NOW).await.unwrap();
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", extra)));
    let next = p.tick(next).await.unwrap();
    // a poll with none of them: nothing handed on
    script.push(Ok(poll(2, "2027-01-15 08:05:00", "Idling", json!({}))));
    p.tick(next).await.unwrap();
    let got = sink.off_can.lock().unwrap().clone();
    assert_eq!(got.len(), 1, "once, for the new poll only: {got:?}");
    let (car, at, o) = &got[0];
    assert_eq!((*car, *at), (7, 1_800_000_000_000));
    assert_eq!(o.locked, Some(true));
    assert_eq!(o.windows, [Some(false); 4]);
    assert_eq!(o.version.as_deref(), Some("2026.32.5"));
    assert_eq!((o.update_status.as_deref(), o.update_version.as_deref()), (Some("available"), Some("2026.38.1")));
}

#[tokio::test]
async fn errors_back_off_teslafis_wait_is_kept_and_a_refused_token_stops_it() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);

    script.push(Err(FeedError::Server(502)));
    assert_eq!(p.tick(NOW).await.unwrap(), NOW + 60_000);
    assert_eq!(p.status().mode, Mode::Backoff);
    script.push(Err(FeedError::NotData));
    assert_eq!(p.tick(NOW + 60_000).await.unwrap(), NOW + 60_000 + 120_000, "doubling");
    // asking early asks nothing
    let asked = script.asked.lock().unwrap().len();
    assert_eq!(p.tick(NOW + 100_000).await.unwrap(), NOW + 180_000);
    assert_eq!(script.asked.lock().unwrap().len(), asked);
    // TeslaFi's own wait, kept across a restart
    script.push(Err(FeedError::RateLimited { retry_after_s: Some(900) }));
    let until = p.tick(NOW + 180_000).await.unwrap();
    assert_eq!(until, NOW + 180_000 + 900_000);
    let mut again = poller(&store, &id, &script, &sink);
    assert_eq!(again.tick(NOW + 200_000).await.unwrap(), until, "a restart does not ask early");
    // a good answer: back to the normal pace
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    assert_eq!(again.tick(until).await.unwrap(), until + 180_000);
    assert_eq!(again.status().state, AccountState::Ok);
    // refused: the account stops, the admin is told, nothing is asked until a new token
    script.push(Err(FeedError::Refused));
    again.tick(until + 180_000).await.unwrap();
    assert_eq!(again.status().state, AccountState::Refused);
    assert_eq!(again.status().mode, Mode::Off);
    assert_eq!(again.status().last_error.unwrap().code, "token_refused");
    assert_eq!(sink.changed.lock().unwrap().last(), Some(&AccountState::Refused));
    let asked = script.asked.lock().unwrap().len();
    for k in 1..5 {
        again.tick(until + 180_000 + k * 3_600_000).await.unwrap();
    }
    assert_eq!(script.asked.lock().unwrap().len(), asked);
    // a new token (an admin's change) starts it again
    store.update(&id, None, Some(&Secret::new(TOKEN)), |a| a.state = AccountState::Ok).unwrap();
    script.push(Ok(poll(2, "2027-01-15 09:00:00", "Idling", json!({}))));
    again.tick(until + 6 * 3_600_000).await.unwrap();
    assert_eq!(script.asked.lock().unwrap().len(), asked + 1);
}

/// A 403 of whatever stands before TeslaFi says nothing about the token: waited out, and read again by itself.
#[tokio::test]
async fn a_403_in_passing_does_not_stop_the_account() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Err(FeedError::Forbidden));
    let next = p.tick(NOW).await.unwrap();
    assert_eq!(p.status().state, AccountState::Ok);
    assert_eq!((p.status().mode, p.status().last_error.unwrap().code.as_str()), (Mode::Backoff, "forbidden"));
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    p.tick(next).await.unwrap();
    assert_eq!((p.status().state, p.status().last_error), (AccountState::Ok, None));
}

/// An account an older server stopped (perhaps for such a 403): its token is tried once more after the update. It
/// goes on when TeslaFi takes it; it stays stopped, without being told again, when TeslaFi does not.
#[tokio::test]
async fn an_account_an_older_server_stopped_is_tried_once_more() {
    for works in [true, false] {
        let (_t, data, v) = vault();
        let store = Store::new(&data, v);
        let id = account(&store, true);
        store.update(&id, None, None, |a| a.state = AccountState::Refused).unwrap();
        let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
        let mut p = poller(&store, &id, &script, &sink);
        let good = poll(1, "2027-01-15 08:00:00", "Idling", json!({}));
        script.push(if works { Ok(good) } else { Err(FeedError::Refused) });
        p.tick(NOW).await.unwrap();
        assert_eq!(script.asked.lock().unwrap().len(), 1);
        if works {
            assert_eq!(p.status().state, AccountState::Ok);
            continue;
        }
        assert_eq!((p.status().state, p.status().mode), (AccountState::Refused, Mode::Off));
        assert!(sink.changed.lock().unwrap().is_empty(), "told when it was stopped");
        // once: not at the next tick, nor after a restart
        p.tick(NOW + 3_600_000).await.unwrap();
        poller(&store, &id, &script, &sink).tick(NOW + 7_200_000).await.unwrap();
        assert_eq!(script.asked.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn no_daily_cap_only_a_gap_between_requests() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let cad = Cadence { driving_ms: 1_000, ..Cadence::default() };
    let mut p = Poller::new(store.clone(), &id, script.clone(), sink.clone(), cad, chrono_tz::Tz::UTC).unwrap();
    let day = NOW - NOW % 86_400_000;
    let mut t = day + 1000;
    // more requests in a day than the cap of 1,500 an older server kept: TeslaFi does the limiting
    for i in 0..1_700 {
        script.push(Ok(poll(i + 1, "2027-01-15 08:00:00", "Driving", json!({"shift_state": "D"}))));
        let next = p.tick(t).await.unwrap();
        assert_eq!(next, t + 10_000, "never two requests less than 10 s apart, and nothing else holds them back");
        t = next;
    }
    assert_eq!(script.asked.lock().unwrap().len(), 1_700);
    let st = p.status();
    assert_eq!(st.polls_today, 1_700, "the day's count is kept, for showing");
    assert!(st.last_error.is_none(), "{:?}", st.last_error);
    assert_eq!(st.rate_limited_until_ms, None);
}

#[tokio::test]
async fn teslafis_429_is_waited_out_and_told_once_per_episode() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);

    // no Retry-After: five minutes; one request, the sink told once
    script.push(Err(FeedError::RateLimited { retry_after_s: None }));
    let until = p.tick(NOW).await.unwrap();
    assert_eq!(until, NOW + 300_000);
    assert_eq!(*sink.limited.lock().unwrap(), vec![(id.clone(), until)]);
    let st = p.status();
    assert_eq!(st.rate_limited_until_ms, Some(until));
    assert_eq!(st.last_error.as_ref().unwrap().code, "rate_limited");
    assert_eq!(st.mode, Mode::Backoff);
    // asking early asks nothing and tells nothing more
    p.tick(NOW + 60_000).await.unwrap();
    assert_eq!(script.asked.lock().unwrap().len(), 1);
    assert_eq!(sink.limited.lock().unwrap().len(), 1);
    // the wait is kept across a restart
    let mut again = poller(&store, &id, &script, &sink);
    assert_eq!(again.tick(NOW + 61_000).await.unwrap(), until);
    assert_eq!(again.status().rate_limited_until_ms, Some(until));
    assert_eq!(sink.limited.lock().unwrap().len(), 1, "the same episode");
    // the wait ends with a good answer
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    again.tick(until).await.unwrap();
    assert_eq!(again.status().rate_limited_until_ms, None);
    // a 429 after that is a new episode, with TeslaFi's own wait (at least a minute)
    script.push(Err(FeedError::RateLimited { retry_after_s: Some(10) }));
    let next = again.tick(until + 180_000).await.unwrap();
    assert_eq!(next, until + 180_000 + 60_000);
    assert_eq!(sink.limited.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_car_not_matched_is_not_read_and_another_vin_waits_for_an_admin() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, false);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    p.tick(NOW).await.unwrap();
    assert!(script.asked.lock().unwrap().is_empty(), "nothing matched: nothing read");
    assert_eq!(p.status().mode, Mode::Off);

    store.update(&id, None, None, |a| a.cars[0].matched = Some(Match::Car { car: 7 })).unwrap();
    // TeslaFi now sends polls of another car (the owner changed cars at TeslaFi)
    let other = "7SAYGDEE0PF000999";
    let mut v = poll(1, "2027-01-15 08:00:00", "Idling", json!({}));
    v["vin"] = json!(other);
    script.push(Ok(v));
    p.tick(NOW + 1000).await.unwrap();
    let a = store.get(&id).unwrap();
    assert_eq!(a.cars.len(), 2);
    assert_eq!(a.cars[1].vehicle, "fv2");
    assert_eq!(a.cars[1].vin_prefix.as_deref(), Some("7SAYGDEE0PF"));
    assert_eq!(a.cars[1].matched, None);
    assert!(sink.points.lock().unwrap().is_empty(), "another car's poll never goes to car 7");
    assert_eq!(p.status().vehicle.as_deref(), Some("fv2"));
}

#[tokio::test]
async fn a_poll_that_names_no_car_goes_to_none_when_the_account_has_two() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let other = "7SAYGDEE0PF000099";
    sink.vin_cars.lock().unwrap().push((other.into(), 8));
    let mut p = poller(&store, &id, &script, &sink);
    let mut v = poll(1, "2027-01-15 08:00:00", "Idling", json!({}));
    v["vin"] = json!(other);
    script.push(Ok(v));
    let next = p.tick(NOW).await.unwrap();
    assert_eq!(p.status().car, Some(8));
    let told = sink.points.lock().unwrap().len();
    // asleep, of one of the two: which one it does not say
    script.push(Ok(json!({"data_id": "2", "Date": "2027-01-15 08:01:00", "carState": "Sleeping", "state": "asleep"})));
    p.tick(next).await.unwrap();
    assert_eq!(p.status().car, None);
    assert_eq!(sink.points.lock().unwrap().len(), told, "neither is shown asleep");
}

#[tokio::test]
async fn a_poll_dated_years_ahead_does_not_stop_those_after_it() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2036-01-15 08:00:00", "Idling", json!({}))));
    let next = p.tick(NOW).await.unwrap();
    assert!(sink.points.lock().unwrap().is_empty());
    script.push(Ok(poll(2, "2027-01-15 08:01:00", "Idling", json!({}))));
    p.tick(next).await.unwrap();
    assert_eq!(sink.points.lock().unwrap().len(), 1, "the next true poll counts");
}

#[tokio::test]
async fn a_poll_years_ahead_an_older_server_took_as_the_last_stops_no_true_poll() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let years = 9 * 365 * 86_400_000;
    let old = teslafi::store::Pacing {
        last_data_id: Some(1),
        last_poll_ms: Some(NOW + years),
        poll_zone: Some("UTC".into()),
        ..teslafi::store::Pacing::default()
    };
    store.set_pacing(&id, &old).unwrap();
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(2, "2027-01-15 08:00:00", "Idling", json!({}))));
    p.tick(NOW).await.unwrap();
    assert_eq!(sink.points.lock().unwrap().len(), 1, "the first true poll counts");
    assert_eq!(store.pacing(&id).unwrap().last_poll_ms, Some(NOW));
}

/// The data moved here from a server whose clock was three days ahead: its last request is no reason to wait.
#[tokio::test]
async fn a_last_request_saved_by_a_clock_ahead_does_not_hold_the_first_read_back() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let old =
        teslafi::store::Pacing { last_request_ms: Some(NOW + 3 * 86_400_000), ..teslafi::store::Pacing::default() };
    store.set_pacing(&id, &old).unwrap();
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    let next = p.tick(NOW).await.unwrap();
    assert_eq!(next, NOW + 10_000, "only the gap between two requests");
    p.tick(next).await.unwrap();
    assert_eq!(sink.points.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn another_vin_that_is_one_cars_whole_vin_is_matched_to_it_and_read_at_once() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let other = "7SAYGDEE0PF000999";
    sink.vin_cars.lock().unwrap().push((other.into(), 8));
    let mut p = poller(&store, &id, &script, &sink);
    let mut v = poll(1, "2027-01-15 08:00:00", "Idling", json!({}));
    v["vin"] = json!(other);
    script.push(Ok(v));
    p.tick(NOW).await.unwrap();
    let a = store.get(&id).unwrap();
    assert_eq!(a.cars.len(), 2);
    assert_eq!(a.cars[0].matched, Some(Match::Car { car: 7 }), "the admin's match is kept");
    assert_eq!(a.cars[1].matched, Some(Match::Car { car: 8 }));
    let auto = sink.auto.lock().unwrap().clone();
    assert_eq!(auto, vec![(id.clone(), "fv2".to_string(), Some(Match::Car { car: 8 }))]);
    let pts = sink.points.lock().unwrap().clone();
    assert!(!pts.is_empty() && pts.iter().all(|x| x.0 == 8), "{pts:?}");
}

#[tokio::test]
async fn another_vin_waits_for_an_admin_when_it_is_no_one_cars_or_its_car_is_taken() {
    let other = "7SAYGDEE0PF000999";
    // the same prefix with another serial, two cars of the VIN, the car taken by this account's car, the car taken
    // by another TeslaFi account
    let cases: [(&[(&str, u32)], bool); 4] = [
        (&[("7SAYGDEE0PF000555", 8)], false),
        (&[(other, 8), (other, 9)], false),
        (&[(other, 7)], false),
        (&[(other, 8)], true),
    ];
    for (known, elsewhere) in cases {
        let (_t, data, v) = vault();
        let store = Store::new(&data, v);
        if elsewhere {
            let x = account(&store, false);
            store.update(&x, None, None, |a| a.cars[0].matched = Some(Match::Car { car: 8 })).unwrap();
        }
        let id = account(&store, true);
        let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
        sink.vin_cars.lock().unwrap().extend(known.iter().map(|(v, c)| ((*v).to_string(), *c)));
        let mut p = poller(&store, &id, &script, &sink);
        let mut v = poll(1, "2027-01-15 08:00:00", "Idling", json!({}));
        v["vin"] = json!(other);
        script.push(Ok(v));
        p.tick(NOW).await.unwrap();
        let a = store.get(&id).unwrap();
        assert_eq!(a.cars[1].matched, None, "{known:?} {elsewhere}");
        assert!(sink.auto.lock().unwrap().is_empty(), "{known:?} {elsewhere}");
        assert!(sink.points.lock().unwrap().is_empty(), "{known:?} {elsewhere}");
    }
}

#[tokio::test]
async fn another_vin_left_out_on_another_account_is_not_matched_by_it() {
    let other = "7SAYGDEE0PF000999";
    // another TeslaFi account has that car, left out by an admin: not read here behind the admin's back
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let x = account(&store, false);
    let tag = store.vin_tag(&tesla::FullVin::new(other));
    store
        .update(&x, None, None, |a| {
            a.cars[0].vin_tag = Some(tag);
            a.cars[0].matched = Some(Match::LeaveOut);
        })
        .unwrap();
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    sink.vin_cars.lock().unwrap().push((other.into(), 8));
    let mut p = poller(&store, &id, &script, &sink);
    let mut v = poll(1, "2027-01-15 08:00:00", "Idling", json!({}));
    v["vin"] = json!(other);
    script.push(Ok(v));
    p.tick(NOW).await.unwrap();
    let a = store.get(&id).unwrap();
    assert_eq!(a.cars[1].matched, None);
    assert!(sink.auto.lock().unwrap().is_empty());
    assert!(sink.points.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_whole_vin_of_a_matched_car_is_handed_to_its_car_once() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    let next = p.tick(NOW).await.unwrap();
    script.push(Ok(poll(2, "2027-01-15 08:03:00", "Idling", json!({}))));
    p.tick(next).await.unwrap();
    assert_eq!(*sink.whole_vins.lock().unwrap(), vec![(7, VIN.to_string())]);
    // a car not matched: nothing
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, false);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Idling", json!({}))));
    p.tick(NOW).await.unwrap();
    assert!(sink.whole_vins.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_new_account_whose_car_sleeps_asks_once_for_the_last_poll_awake() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let a = Account {
        id: String::new(),
        label: "x".into(),
        added_ms: NOW,
        version: 0,
        paused: false,
        time_zone: None,
        state: AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: Vec::new(),
    };
    let id = store.add(a, &Secret::new(TOKEN)).unwrap().id;
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(json!({"data_id": "5", "Date": "2027-01-15 09:00:00", "carState": "Sleeping", "vin": null})));
    let t = p.tick(NOW).await.unwrap();
    script.push(Ok(poll(4, "2027-01-15 08:00:00", "Idling", json!({}))));
    p.tick(t).await.unwrap();
    assert_eq!(*script.asked.lock().unwrap(), vec![Read::Latest, Read::LastGood]);
    assert_eq!(store.get(&id).unwrap().cars.len(), 1, "the car named by the last poll awake");
    assert!(sink.points.lock().unwrap().is_empty());
}

fn no_car_account(store: &Store) -> String {
    let a = Account {
        id: String::new(),
        label: "x".into(),
        added_ms: NOW,
        version: 0,
        paused: false,
        time_zone: None,
        state: AccountState::Ok,
        last_ok_ms: None,
        last_error: None,
        cars: Vec::new(),
    };
    store.add(a, &Secret::new(TOKEN)).unwrap().id
}

#[tokio::test]
async fn an_awake_car_whose_polls_name_no_car_is_not_asked_every_10_s() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = no_car_account(&store);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    for i in 0..20 {
        script.push(Ok(json!({"data_id": format!("10{i}"), "Date": "2027-01-15 09:00:00", "carState": "Idling",
                              "state": "online", "vin": null})));
    }
    let mut t = NOW;
    let mut gaps = Vec::new();
    for _ in 0..20 {
        let next = p.tick(t).await.unwrap();
        gaps.push(next - t);
        t = next;
    }
    let asked = script.asked.lock().unwrap().clone();
    // the latest poll, then once the last poll awake 10 s later, then the parked pace
    assert_eq!(&asked[..2], &[Read::Latest, Read::LastGood]);
    assert!(asked[2..].iter().all(|r| *r == Read::Latest), "{asked:?}");
    assert_eq!(gaps[0], 10_000);
    assert!(gaps[1..].iter().all(|g| *g == 180_000), "{gaps:?}");
    assert_eq!(p.status().mode, Mode::Idle);
}

#[tokio::test]
async fn a_zone_east_of_the_old_one_does_not_drop_teslafis_polls() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Driving", json!({"shift_state": "D"}))));
    let mut t = p.tick(NOW).await.unwrap();
    assert_eq!(sink.points.lock().unwrap().len(), 1);

    store.update(&id, None, None, |a| a.time_zone = Some("Asia/Tokyo".into())).unwrap();
    for k in 1..=5u64 {
        script.push(Ok(poll(1 + k, &format!("2027-01-15 08:0{k}:00"), "Driving", json!({"shift_state": "D"}))));
        t = p.tick(t).await.unwrap();
    }
    let pts = sink.points.lock().unwrap().clone();
    assert_eq!(pts.len(), 6, "every new poll after the change goes on: {}", pts.len());
    // read in the new zone: 08:01 in Tokyo is 23:01 UTC the day before
    assert_eq!(pts[1].1[0].t_ms, 1_800_000_000_000 - 9 * 3_600_000 + 60_000);
    // the same poll again is still not handed on twice
    script.push(Ok(poll(6, "2027-01-15 08:05:00", "Driving", json!({"shift_state": "D"}))));
    p.tick(t).await.unwrap();
    assert_eq!(sink.points.lock().unwrap().len(), 6);
}

#[tokio::test]
async fn the_status_keeps_teslafis_time_of_its_data_apart_from_when_a_new_poll_was_read() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    let six_hours = 6 * 3_600_000;
    // TeslaFi's newest poll is dated six hours before the moment it is read, and the car is awake
    script.push(Ok(poll(1, "2027-01-15 02:00:00", "Idling", json!({}))));
    let next = p.tick(NOW).await.unwrap();
    let st = p.status();
    assert_eq!(st.last_data_ms, Some(NOW - six_hours), "TeslaFi's own time of its data");
    assert_eq!(st.last_new_ms, Some(NOW), "when this server read a poll it had not had");
    assert!(st.awake);
    assert_eq!(teslafi::data_health(&st, NOW), teslafi::DataHealth::Fine, "one poll is no steady distance yet");
    // the next poll, three minutes on, dated as far before: a zone read wrong
    script.push(Ok(poll(2, "2027-01-15 02:03:00", "Idling", json!({}))));
    let mut t = p.tick(next).await.unwrap();
    let st = p.status();
    let read = next;
    assert_eq!(teslafi::data_health(&st, read), teslafi::DataHealth::TimeOffset { skew_ms: six_hours, behind: true });
    // the same poll again, every few minutes for hours: the connection works, nothing is new
    for _ in 0..130 {
        script.push(Ok(poll(2, "2027-01-15 02:03:00", "Idling", json!({}))));
        t = p.tick(t).await.unwrap();
    }
    assert!(t >= NOW + 2 * 3_600_000, "{}", t - NOW);
    let st = p.status();
    let data = read - six_hours;
    assert_eq!((st.last_data_ms, st.last_new_ms), (Some(data), Some(read)), "nothing new was read");
    assert_eq!(st.last_error, None);
    assert_eq!(
        teslafi::data_health(&st, t),
        teslafi::DataHealth::NoData { age_ms: t - read, last_data_ms: data },
        "TeslaFi has had nothing new while this server polled without errors"
    );
    // kept across a restart
    assert_eq!(store.pacing(&id).unwrap().last_new_ms, Some(read));
}

/// TeslaFi writes the local time of its account's zone; `NOW` (08:00 UTC) is 02:00 in Chicago.
fn chicago(minute: u64) -> String {
    format!("2027-01-15 02:{minute:02}:00")
}

#[tokio::test]
async fn a_parked_cars_old_data_read_in_the_right_zone_raises_no_zone_notice() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    store.update(&id, None, None, |a| a.time_zone = Some("America/Chicago".into())).unwrap();
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    // parked in Sentry: TeslaFi's newest data is from six hours ago, the same poll every time
    let mut t = NOW;
    for _ in 0..20 {
        script.push(Ok(poll(1, "2027-01-14 20:00:00", "Sentry", json!({"shift_state": "P"}))));
        t = p.tick(t).await.unwrap();
        assert_eq!(teslafi::data_health(&p.status(), t), teslafi::DataHealth::Fine);
    }
    // and when TeslaFi does write new polls of a parked car, hours apart and old: no steady whole offset
    for (k, date) in ["2027-01-14 21:13:00", "2027-01-14 21:41:00"].iter().enumerate() {
        script.push(Ok(poll(2 + k as u64, date, "Sentry", json!({"shift_state": "P"}))));
        let now = t;
        t = p.tick(t).await.unwrap();
        assert_eq!(teslafi::data_health(&p.status(), now), teslafi::DataHealth::Fine, "{date}");
    }
}

#[tokio::test]
async fn a_wrong_zone_raises_the_notice_and_a_change_of_zone_clears_it_at_the_next_read() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    // the account reads UTC, TeslaFi writes Chicago time
    let id = account(&store, true);
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    let mut t = NOW;
    for k in 0..3u64 {
        let minute = (t - NOW) / 60_000;
        script.push(Ok(poll(1 + k, &chicago(minute), "Idling", json!({"shift_state": "P"}))));
        t = p.tick(t).await.unwrap();
    }
    let six_hours = 6 * 3_600_000;
    assert_eq!(
        teslafi::data_health(&p.status(), t),
        teslafi::DataHealth::TimeOffset { skew_ms: six_hours, behind: true }
    );
    let stored = sink.points.lock().unwrap().len();
    assert_eq!(sink.points.lock().unwrap().last().unwrap().1[0].t_ms, t - 180_000 - six_hours, "read six hours early");
    // the admin sets TeslaFi's zone: at the next read (the same poll, the car parked) the notice is gone, and that
    // poll is handed on once more, dated right, so the car's newest values are not six hours old any more
    store.update(&id, None, None, |a| a.time_zone = Some("America/Chicago".into())).unwrap();
    script.push(Ok(poll(3, &chicago(6), "Idling", json!({"shift_state": "P"}))));
    let now = t;
    t = p.tick(t).await.unwrap();
    assert_eq!(teslafi::data_health(&p.status(), now), teslafi::DataHealth::Fine);
    let pts = sink.points.lock().unwrap().clone();
    assert_eq!(pts.len(), stored + 1, "the same poll, once more in the new zone");
    assert_eq!(pts.last().unwrap().1[0].t_ms, NOW + 6 * 60_000, "02:06 in Chicago is 08:06 UTC");
    assert_eq!(p.status().last_new_ms, Some(now - 180_000), "no new poll from TeslaFi for that");
    // and the same poll after that is not handed on again
    script.push(Ok(poll(3, &chicago(6), "Idling", json!({"shift_state": "P"}))));
    t = p.tick(t).await.unwrap();
    assert_eq!(sink.points.lock().unwrap().len(), stored + 1);
    // and new polls read in the new zone are current: no notice, the data dated as it should be
    for _ in 0..3 {
        let minute = (t - NOW) / 60_000;
        script.push(Ok(poll(10 + minute, &chicago(minute), "Idling", json!({"shift_state": "P"}))));
        let now = t;
        t = p.tick(t).await.unwrap();
        let st = p.status();
        assert_eq!(teslafi::data_health(&st, now), teslafi::DataHealth::Fine);
        assert_eq!(st.last_data_ms, Some(now), "read in Chicago, the poll is of the moment it was read");
    }
    let pts = sink.points.lock().unwrap().clone();
    assert_eq!(pts.last().unwrap().1[0].t_ms, t - 180_000, "the car's newest data is dated in the right zone");
}

#[tokio::test]
async fn a_car_whose_tag_was_left_behind_by_a_plain_restore_takes_a_new_tag_and_waits_for_an_admin() {
    let (_t, data, v) = vault();
    let store = Store::new(&data, v);
    let id = account(&store, true);
    // a plain export's restore leaves the car with no tag (made with the old server's key), its match kept
    store.update(&id, None, None, |a| a.cars[0].vin_tag = None).unwrap();
    let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(1, "2027-01-15 08:00:00", "Driving", json!({"shift_state": "D"}))));
    p.tick(NOW).await.unwrap();
    let a = store.get(&id).unwrap();
    assert_eq!(a.cars.len(), 1, "no new car: {:?}", a.cars);
    assert_eq!(a.cars[0].vin_tag, Some(store.vin_tag(&tesla::FullVin::new(VIN))));
    // TeslaFi has no id of its own for a car: another car of that prefix could be this poll's, so an admin confirms
    assert_eq!(a.cars[0].matched, None);
    assert!(sink.points.lock().unwrap().is_empty(), "nothing lands before the admin says which car it is");
    // confirmed: its polls land on the restored car
    store.update(&id, None, None, |a| a.cars[0].matched = Some(Match::Car { car: 7 })).unwrap();
    let mut p = poller(&store, &id, &script, &sink);
    script.push(Ok(poll(2, "2027-01-15 08:01:00", "Driving", json!({"shift_state": "D"}))));
    p.tick(NOW + 60_000).await.unwrap();
    let pts = sink.points.lock().unwrap().clone();
    assert_eq!(pts.len(), 1);
    assert_eq!(pts[0].0, 7);
}

/// The poll that made the restored car wait for an admin is TeslaFi's newest for as long as the car sleeps: it lands
/// once the admin said which car it is, and once only.
#[tokio::test]
async fn the_poll_read_before_its_car_was_matched_lands_once_it_is() {
    let with_id = poll(1, "2027-01-15 07:50:00", "Idling", json!({}));
    let mut without = with_id.clone();
    without.as_object_mut().unwrap().remove("data_id");
    for v1 in [with_id, without] {
        let (_t, data, v) = vault();
        let store = Store::new(&data, v);
        let id = account(&store, true);
        store.update(&id, None, None, |a| a.cars[0].vin_tag = None).unwrap();
        let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
        let mut p = poller(&store, &id, &script, &sink);
        script.push(Ok(v1.clone()));
        p.tick(NOW).await.unwrap();
        assert!(sink.points.lock().unwrap().is_empty(), "nothing lands before the admin says which car it is");
        store.update(&id, None, None, |a| a.cars[0].matched = Some(Match::Car { car: 7 })).unwrap();
        // (a new poller, as after a restart: what waits is kept)
        let mut p = poller(&store, &id, &script, &sink);
        let mut t = NOW + 60_000;
        for _ in 0..3 {
            script.push(Ok(v1.clone()));
            t = p.tick(t).await.unwrap();
            let pts = sink.points.lock().unwrap().clone();
            assert_eq!(pts.len(), 1, "the same poll, once: {pts:?}");
            assert_eq!((pts[0].0, pts[0].1[0].t_ms), (7, NOW - 600_000), "with its own time");
        }
        assert_eq!(store.pacing(&id).unwrap().last_new_ms, Some(NOW), "no new poll from TeslaFi");
    }
}

/// An older server noted the poll as its last one without noting that it went to no car: after the update it lands
/// too, when its car is the account's only one and when another one is read beside it.
#[tokio::test]
async fn a_poll_an_older_server_read_before_its_car_was_matched_lands_after_the_update() {
    let other = "7SAYGDEE0PF000999";
    for beside in [false, true] {
        let (_t, data, v) = vault();
        let store = Store::new(&data, v);
        let id = account(&store, beside);
        let mut last = poll(1, "2027-01-15 07:50:00", "Idling", json!({}));
        if beside {
            last["vin"] = json!(other);
            let tag = store.vin_tag(&tesla::FullVin::new(other));
            store
                .update(&id, None, None, |a| {
                    let second = teslafi::AccountCar {
                        vehicle: "fv2".into(),
                        vin_prefix: Some("7SAYGDEE0PF".into()),
                        vin_tag: Some(tag),
                        matched: None,
                        ..a.cars[0].clone()
                    };
                    a.cars.push(second);
                })
                .unwrap();
        }
        let old = teslafi::store::Pacing {
            last_data_id: Some(1),
            last_poll_ms: Some(NOW - 600_000),
            last_new_ms: Some(NOW - 300_000),
            poll_zone: Some("UTC".into()),
            ..teslafi::store::Pacing::default()
        };
        store.set_pacing(&id, &old).unwrap();
        let (script, sink) = (Script::default(), Arc::new(MemSink::default()));
        let mut p = poller(&store, &id, &script, &sink);
        if beside {
            script.push(Ok(last.clone()));
        }
        let mut t = p.tick(NOW).await.unwrap();
        assert!(sink.points.lock().unwrap().is_empty(), "no car of it is matched");
        store.update(&id, None, None, |a| a.cars.last_mut().unwrap().matched = Some(Match::Car { car: 8 })).unwrap();
        for _ in 0..3 {
            script.push(Ok(last.clone()));
            t = p.tick(t).await.unwrap();
            let pts = sink.points.lock().unwrap().clone();
            assert_eq!(pts.len(), 1, "the same poll, once: {pts:?}");
            assert_eq!((pts[0].0, pts[0].1[0].t_ms), (8, NOW - 600_000));
        }
        assert_eq!(store.pacing(&id).unwrap().last_new_ms, Some(NOW - 300_000), "no new poll from TeslaFi");
    }
}
