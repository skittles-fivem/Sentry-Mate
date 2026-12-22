#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! Whole made-up days of a driving car, played to the server as they would come: SMO's signed minute logs, its live
//! CAN stream frame by frame, and Tesla's API beside them. At every look the Overview must show the truth of the car,
//! and at the end its history must be the day that was (see [`sim`]). The car, its key and its VIN are made up, and
//! it drives on the open sea.

mod sim;

use engine::query::{Paging, Period, reports, software};
use logfmt::Frame;
use model::{Gear, Input};
use sim::{Api, Day, Edit, Eyes, as_sent, kit, live, none_odd, play, rt};
use std::sync::Arc;
use std::time::Duration;

/// 2026-03-02T00:00:00Z.
const T0: u64 = synth::DEFAULT_START_MS;
/// A live stream that never goes quiet by the machine's own clock.
const ALWAYS: u64 = 600_000;

/// A town with red lights, a motorway, a queue at walking pace and slower, someone let out (P for 25 s), a tunnel
/// without GPS, backing into a space; a ferry; a drive from where it landed; a sleep; and a drive home.
#[test]
fn a_whole_day_is_shown_as_it_was_and_kept_as_it_was() {
    rt().block_on(async {
        let mut d = Day::new(T0, 80.0, 27_672.0);
        d.park(90);
        d.go(50.0, 60);
        d.stop(25);
        d.turn(-60.0);
        d.go(50.0, 60);
        d.stop(35);
        d.go(115.0, 240);
        d.go(3.0, 120);
        d.stop(20);
        d.go(5.0, 90);
        d.go(1.0, 60);
        d.go(60.0, 60);
        d.park(25);
        d.go(40.0, 40);
        d.tunnel(70.0, 60);
        d.go(70.0, 30);
        d.stop(12);
        d.roll(Gear::R, 4.0, 12);
        d.roll(Gear::R, 0.0, 3);
        d.park(150);
        d.ferry(30.0, 300);
        d.park(70);
        d.turn(100.0);
        d.go(60.0, 150);
        d.stop(10);
        d.park(120);
        d.sleep(900);
        d.park(90);
        d.go(50.0, 180);
        d.stop(10);
        d.park(130);
        let day = Arc::new(d);
        assert_eq!(day.drives().len(), 3, "the script itself");
        let k = kit(ALWAYS);
        let mut eyes = play(&k, &day, &as_sent, 3, none_odd).await;
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// The bridge's uploads as a bad connection leaves them: out of order, twice, and one minute lost for good.
#[test]
fn logs_late_out_of_order_sent_twice_and_one_lost_are_still_one_drive() {
    rt().block_on(async {
        let mut d = Day::new(T0, 62.0, 12_345.0);
        d.park(90);
        d.go(50.0, 540);
        d.stop(10);
        d.park(140);
        let day = Arc::new(d);
        let k = kit(ALWAYS);
        let logs = day.logs(&as_sent);
        assert_eq!(logs.len(), 13);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        let mut newest = logs[0].to;
        let mut came = vec![0];
        // (the eighth, of the middle of the drive, never comes)
        for n in [1, 3, 2, 5, 4, 4, 6, 8, 9, 9, 11, 10, 12] {
            k.send(&logs[n]).await;
            k.settle().await;
            newest = newest.max(logs[n].to);
            came.push(n);
            // (with the eleventh still to come and the twelfth there, nobody knows yet when in it the car parked)
            let gone = (1..logs.len()).filter(|m| logs[*m].to < newest && !came.contains(m));
            eyes.missing = gone.map(|m| logs[m - 1].to..logs[m].to).collect();
            eyes.look(newest - 1, &format!("log {n} came"));
        }
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// The messages with the odometer are not sent once the car stands parked (another message, of no meaning, instead).
fn no_odometer_parked(i: usize, frames: &mut [Frame]) {
    for f in frames.iter_mut().filter(|f| i >= 310 && matches!(f.id, 0x3F3 | 0x3B6)) {
        f.id = 0x7FE;
    }
}

/// The car stands parked, awake, while one of its minute logs is lost and another comes late: parked since its drive
/// ended at every look, not since the first log after the lost one, whether it goes on sending its odometer or not.
#[test]
fn a_log_lost_or_late_while_the_car_is_parked_does_not_start_its_parked_since_again() {
    rt().block_on(async {
        let mut d = Day::new(T0, 62.0, 12_345.0);
        d.park(90);
        d.go(50.0, 200);
        d.stop(10);
        d.park(600);
        let day = Arc::new(d);
        let edits: [Edit; 2] = [&as_sent, &no_odometer_parked];
        for edit in edits {
            let k = kit(ALWAYS);
            let logs = day.logs(edit);
            assert_eq!(logs.len(), 15);
            k.send(&logs[0]).await;
            k.settle().await;
            let mut eyes = Eyes::new(&k, &day);
            let mut newest = logs[0].to;
            // (the eighth never comes, the eleventh after the twelfth)
            for n in [1, 2, 3, 4, 5, 6, 8, 9, 11, 10, 12, 13, 14] {
                k.send(&logs[n]).await;
                k.settle().await;
                newest = newest.max(logs[n].to);
                eyes.look(newest - 1, &format!("log {n} came"));
            }
            eyes.add(day.history(&k, eyes.car, 12, true));
            eyes.done();
        }
    });
}

/// The car creeps into the minute whose log comes late and parks in it: it moved a few metres in it, but it did not
/// stand parked as that minute began.
#[test]
fn a_car_that_creeps_into_a_missing_minute_and_parks_was_not_parked_before_it() {
    rt().block_on(async {
        let mut d = Day::new(T0, 62.0, 12_345.0);
        d.park(90);
        d.go(50.0, 150);
        d.go(3.0, 90);
        d.stop(10);
        d.park(140);
        let day = Arc::new(d);
        let k = kit(ALWAYS);
        let logs = day.logs(&as_sent);
        assert_eq!(logs.len(), 8);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        let mut newest = logs[0].to;
        // (the sixth, with the second it parks in, after the seventh)
        for n in [1, 2, 3, 4, 6, 5, 7] {
            k.send(&logs[n]).await;
            k.settle().await;
            newest = newest.max(logs[n].to);
            eyes.missing = (n == 6).then(|| logs[4].to..logs[5].to).into_iter().collect();
            eyes.look(newest - 1, &format!("log {n} came"));
        }
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// An API sees the drive only half a minute in, and SMO's live stream, which saw it begin, stops before the first log
/// of it is here: driving since the drive began all the same, with the km from there.
#[test]
fn a_live_stream_that_stops_before_its_first_log_keeps_the_start_of_the_drive() {
    rt().block_on(async {
        let mut d = Day::new(T0, 71.0, 40_123.0);
        d.park(75);
        d.go(90.0, 400);
        d.stop(15);
        d.park(150);
        let day = Arc::new(d);
        let k = kit(2_000);
        let logs = day.logs(&as_sent);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        eyes.lag_s = 70;
        k.engine.set_live_now_cars([eyes.car]);
        assert!(k.engine.live_can_open(eyes.car).is_some());
        for i in 60..170 {
            live(&k, &day, eyes.car, i, &as_sent);
            if i >= 120 && i % 10 == 0 {
                k.engine.api_points(eyes.car, vec![day.sample(i)], Vec::new());
                k.settle().await;
            }
            if i % 5 == 0 {
                eyes.look(i, "live");
            }
        }
        // (by the machine's own time the stream counts as stopped after two seconds)
        tokio::time::sleep(Duration::from_millis(2_300)).await;
        for i in (170..230).step_by(10) {
            k.engine.api_points(eyes.car, vec![day.sample(i)], Vec::new());
            k.settle().await;
            let n = eyes.look(i, "the stream stopped, no log yet");
            assert_eq!(n.live.map(|l| l.state), Some("stopped"));
        }
        for l in &logs[1..] {
            k.send(l).await;
        }
        k.settle().await;
        eyes.look(day.len() - 1, "the end");
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// The live stream breaks off in the middle of a drive, at speed, and comes back while the car creeps along; the logs
/// go on: the Overview falls back to them and takes the stream again, the drive's start as it was.
#[test]
fn a_live_stream_lost_mid_drive_falls_back_to_the_logs_and_comes_back() {
    rt().block_on(async {
        let mut d = Day::new(T0, 55.0, 8_800.0);
        d.park(90);
        d.go(50.0, 350);
        d.go(3.0, 180);
        d.stop(10);
        d.park(150);
        let day = Arc::new(d);
        let k = kit(2_000);
        let logs = day.logs(&as_sent);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        k.engine.set_live_now_cars([eyes.car]);
        assert!(k.engine.live_can_open(eyes.car).is_some());
        let gone = 250..480;
        let mut next = 1;
        for i in logs[0].to..day.len() {
            if i == gone.start {
                // (by the machine's own time the stream counts as stopped after two seconds)
                tokio::time::sleep(Duration::from_millis(2_300)).await;
                let n = eyes.look(i - 1, "the stream just stopped");
                assert_eq!(n.live.map(|l| l.state), Some("stopped"));
            }
            while next < logs.len() && logs[next].arrives <= i {
                k.send(&logs[next]).await;
                k.settle().await;
                next += 1;
            }
            if !gone.contains(&i) {
                live(&k, &day, eyes.car, i, &as_sent);
            }
            if i % 5 == 0 {
                let n = eyes.look(i, if gone.contains(&i) { "the logs alone" } else { "live" });
                if i == gone.end {
                    assert_eq!(n.live.map(|l| l.state), Some("live"), "the stream is taken again");
                }
            }
        }
        for l in &logs[next..] {
            k.send(l).await;
        }
        k.settle().await;
        eyes.look(day.len() - 1, "the end");
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// SMO goes quiet in the middle of a drive (its live stream and its logs), Tesla's API carries on, SMO comes back and
/// brings the logs it kept: one drive all along, and nothing jumps.
#[test]
fn the_api_takes_over_from_smo_mid_drive_and_hands_back() {
    rt().block_on(async {
        let mut d = Day::new(T0, 71.0, 40_123.0);
        d.park(90);
        d.go(50.0, 720);
        d.stop(10);
        d.park(240);
        let day = Arc::new(d);
        // (four seconds of the machine's own time: the one test that waits for a stream to count as stopped)
        let k = kit(4_000);
        let logs = day.logs(&as_sent);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        eyes.lag_s = 70;
        k.engine.set_live_now_cars([eyes.car]);
        assert!(k.engine.live_can_open(eyes.car).is_some());
        let mut api = Api::new(&k, &day, 60, tesla::Location::default(), true);
        let gone = 300..540;
        let mut next = 1;
        for i in 60..day.len() {
            if i == gone.start {
                tokio::time::sleep(Duration::from_millis(4_300)).await;
                let n = eyes.look(i - 1, "the stream just stopped");
                assert_eq!(n.live.map(|l| l.state), Some("stopped"));
            }
            if !gone.contains(&i) {
                while next < logs.len() && logs[next].arrives <= i {
                    k.send(&logs[next]).await;
                    k.settle().await;
                    next += 1;
                }
                live(&k, &day, eyes.car, i, &as_sent);
            }
            if i % 5 == 0 {
                api.second(i, &day.record(i)).await;
                k.settle().await;
                eyes.look(i, if gone.contains(&i) { "the API alone" } else { "both" });
            }
        }
        for l in &logs[next..] {
            k.send(l).await;
        }
        k.settle().await;
        eyes.look(day.len() - 1, "the end");
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// Three drives of six minutes in the night the clocks go forward in Berlin: over its midnight, over UTC's, and over
/// the hour that is left out.
#[test]
fn drives_over_midnight_and_over_the_clock_change_are_whole() {
    /// 2026-03-28T22:55:00Z, five minutes before midnight in Berlin.
    const EVE: u64 = 1_774_738_500_000;
    rt().block_on(async {
        let mut d = Day::new(EVE, 66.0, 5_050.0);
        for n in 0..3 {
            d.park(120);
            d.go(50.0, 350);
            d.stop(10);
            d.park(90);
            if n < 2 {
                d.sleep(3_030);
            }
        }
        let day = Arc::new(d);
        let k = kit(ALWAYS);
        let mut eyes = play(&k, &day, &as_sent, 5, none_odd).await;
        let mut car = k.db.car(eyes.car).unwrap().unwrap();
        car.time_zone = "Europe/Berlin".into();
        car.time_zone_typed = Some(true);
        k.db.update_car(car).unwrap();
        eyes.add(day.history(&k, eyes.car, 12, true));
        // (up to the day's end: a page has the newest days, and the made-up day is months before the machine's own)
        let (page, period) = (Paging::first(50), Period::new(None, Some(day.t(day.len()))));
        let days = reports::car_statistics(&k.engine, eyes.car, "day", &period, &page).unwrap().body.items;
        let mut days: Vec<_> = days.into_iter().filter(|r| r.drives > 0).collect();
        days.sort_by_key(|r| r.period_start_ms);
        assert_eq!(days.iter().map(|r| r.drives).collect::<Vec<_>>(), [1, 2], "by Berlin's days: {days:?}");
        assert_eq!(days[1].period_start_ms, EVE + 300_000, "midnight in Berlin");
        let km: f64 = days.iter().map(|r| r.distance_logged_km).sum();
        let driven = day.secs.last().unwrap().s.odometer_km - 5_050.0;
        assert!((km - driven).abs() < 0.5, "{km} km by day, {driven} km driven");
        eyes.done();
    });
}

/// Moving a car about a yard: walking pace, a door open, through N, back and forth, P for 20 s.
#[test]
fn walking_pace_with_doors_and_gears_is_one_drive() {
    rt().block_on(async {
        let mut d = Day::new(T0, 45.0, 300.0);
        d.park(90);
        d.door(true);
        d.go(3.0, 30);
        d.door(false);
        d.go(4.0, 60);
        d.roll(Gear::N, 2.0, 20);
        d.go(5.0, 60);
        d.stop(5);
        d.roll(Gear::R, 3.0, 25);
        d.roll(Gear::R, 0.0, 4);
        d.go(6.0, 60);
        d.door(true);
        d.park(20);
        d.door(false);
        d.go(4.0, 90);
        d.stop(5);
        d.park(150);
        let day = Arc::new(d);
        assert_eq!(day.drives().len(), 1, "the script itself");
        let k = kit(ALWAYS);
        let mut eyes = play(&k, &day, &as_sent, 1, none_odd).await;
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// The car installs an update between two drives: its buses are off for 25 minutes, and Tesla names a new version.
#[test]
fn a_software_update_between_two_drives_changes_neither() {
    rt().block_on(async {
        let mut d = Day::new(T0, 58.0, 61_000.0);
        d.park(90);
        d.go(50.0, 200);
        d.stop(10);
        d.park(120);
        d.sleep(1_500);
        d.park(90);
        d.go(60.0, 200);
        d.stop(10);
        d.park(120);
        let day = Arc::new(d);
        let k = kit(ALWAYS);
        let mut eyes = play(&k, &day, &as_sent, 5, none_odd).await;
        for (i, version) in [(400, "2026.32.5"), (1_930, "2026.36.1")] {
            let car_version = Some(version.to_string());
            let meta = tesla::ApiMeta { at_ms: day.t(i), car_version, ..Default::default() };
            k.engine.api_meta(Input::TeslaApi, eyes.car, meta);
            k.settle().await;
        }
        let n = eyes.look(day.len() - 1, "after the update");
        assert_eq!(n.software.version.as_deref(), Some("2026.36.1"));
        let page = Paging::first(20);
        let updates = software::updates(&k.engine, eyes.car, &Period::all(), &page).unwrap().body.items;
        let new = updates.iter().find(|u| u.version.as_deref() == Some("2026.36.1")).expect("the update");
        let drives = day.drives();
        let between = day.t(drives[0].to)..day.t(drives[1].from);
        assert!(between.contains(&new.start_ms), "the update began at {}, not between the drives", new.start_ms);
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}
