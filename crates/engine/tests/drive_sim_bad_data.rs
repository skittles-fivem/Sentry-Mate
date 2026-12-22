#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The incident again, on purpose: a car creeping along while a record of Tesla's driving stream, which names none of
//! its values, came laid out one place off. The Overview then showed a battery almost empty, a negative
//! range, the heading as the latitude and "Parked" for a moment. Here every such shift, and the same kinds of bad
//! values through every other input, are played into a slow drive: the truth must stay on the screen and in the
//! history (see [`sim`]). The car, its key and its VIN are made up, and it drives on the open sea.

mod sim;

use logfmt::Frame;
use model::{Input, Sample};
use serde_json::{Value, json};
use sim::{Api, Day, Eyes, Kit, Log, as_sent, encoded, kit, live, play, put, rt};
use std::sync::Arc;
use synth::CarState;
use tesla::stream::parse_record;
use timeline::{ApiSpan, ApiState};

/// 2026-03-02T00:00:00Z.
const T0: u64 = synth::DEFAULT_START_MS;
/// SMO's last log ends here (s); the drive goes on.
const SMO_ENDS: usize = 240;
/// The bad data begins here (s): SMO's last battery % is over ten minutes old by then, so another input's is shown.
const BAD_BEGINS: usize = 880;

/// Parked, a minute at 50 km/h, then `secs` at 3 km/h (a queue), and parked again.
fn creep(secs: usize) -> Arc<Day> {
    let mut d = Day::new(T0, 80.0, 27_672.0);
    d.park(90);
    d.go(50.0, 60);
    d.go(3.0, secs);
    d.stop(5);
    d.park(240);
    Arc::new(d)
}

/// The creeping car once SMO went quiet, its later logs kept back by the bridge.
struct Scene {
    k: Kit,
    day: Arc<Day>,
    logs: Vec<Log>,
    eyes: Eyes,
    /// The second it is.
    i: usize,
}

impl Scene {
    async fn new(secs: usize) -> Scene {
        let day = creep(secs);
        let k = kit(15_000);
        let logs = day.logs(&as_sent);
        for l in logs.iter().filter(|l| l.to <= SMO_ENDS) {
            k.send(l).await;
        }
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        eyes.lag_s = 70;
        eyes.look(SMO_ENDS - 1, "SMO alone");
        Scene { k, day, logs, eyes, i: SMO_ENDS }
    }

    /// This record in Tesla's stream now, and a look.
    async fn give(&mut self, api: &mut Api, items: &[String], what: &str) {
        api.second(self.i, items).await;
        self.k.settle().await;
        self.eyes.look(self.i, what);
    }

    /// The right record now, a look, and `on` seconds pass.
    async fn right(&mut self, api: &mut Api, on: usize) {
        let items = self.day.record(self.i);
        self.give(api, &items, "a right record").await;
        self.i += on;
    }

    /// The rest of the day with right records alone.
    async fn rest(&mut self, api: &mut Api) {
        assert!(self.day.drives()[0].to > self.i + 20, "the car still drives at second {}", self.i);
        api.limit(false);
        while self.i < self.day.len() {
            self.right(api, 10).await;
        }
    }

    /// The history as the other input alone makes it (its readings `every` seconds apart), then once the bridge has
    /// sent the logs it kept.
    async fn end(mut self, every: u64) {
        self.eyes.add(self.day.history(&self.k, self.eyes.car, 10 + every, false));
        for l in self.logs.iter().filter(|l| l.to > SMO_ENDS) {
            self.k.send(l).await;
        }
        self.k.settle().await;
        self.eyes.look(self.day.len() - 1, "SMO's late logs came");
        self.eyes.add(self.day.history(&self.k, self.eyes.car, 12, true));
        self.eyes.done();
    }
}

/// What Tesla's API says beside its stream.
#[derive(Clone, Copy, PartialEq)]
enum Answers {
    /// Its answers come.
    Come,
    /// It answers 429 from 150 s before the bad records on: nothing that names its values is younger than that.
    Limited,
    /// They come without the car's place (the account's location is off).
    NoPlace,
}

/// The creeping car read by Tesla's API and its driving stream, up to where the bad records begin.
async fn streaming(answers: Answers) -> (Scene, Api) {
    let mut s = Scene::new(1_350).await;
    let location = match answers {
        Answers::NoPlace => tesla::Location::Never,
        Answers::Come | Answers::Limited => tesla::Location::default(),
    };
    let mut api = Api::new(&s.k, &s.day, s.i, location, true);
    while s.i < BAD_BEGINS {
        if answers == Answers::Limited && s.i + 150 >= BAD_BEGINS {
            api.limit(true);
        }
        s.right(&mut api, 10).await;
    }
    assert!(api.streaming(), "Tesla's stream is open");
    (s, api)
}

/// The record `items` laid out one place off in every way: an item too many at each place (an empty one, a number, the
/// one there twice) with the last one cut off, and each item left out with an empty one at the end; with power and
/// gear there, and without, as in the incident.
fn shifts(items: &[String]) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    for blank in [true, false] {
        let mut right = items.to_vec();
        if blank {
            right[7].clear();
            right[8].clear();
        }
        let how = if blank { "no power, no gear" } else { "all items" };
        for at in 0..right.len() {
            for new in [String::new(), "3".to_string(), right[at].clone()] {
                let what = format!("{how}, {new:?} put in at item {at}");
                let mut r = right.clone();
                r.insert(at, new);
                r.pop();
                out.push((what, r));
            }
            let mut r = right.clone();
            r.remove(at);
            r.push(String::new());
            out.push((format!("{how}, item {at} left out"), r));
        }
    }
    out
}

/// Every shift that still looks like a record, and some that do not, each between two right records.
async fn every_shift(answers: Answers) {
    let (mut s, mut api) = streaming(answers).await;
    let mut read = 0;
    for n in 0..shifts(&s.day.record(s.i)).len() {
        let (what, items) = shifts(&s.day.record(s.i)).swap_remove(n);
        let fits = parse_record(&s.day.line(s.i, &items)).is_ok();
        if !fits && n % 9 != 0 {
            continue;
        }
        read += usize::from(fits);
        s.give(&mut api, &items, &what).await;
        s.i += 2;
        s.right(&mut api, 2).await;
    }
    assert!(read >= 20, "only {read} shifted records have every value within its bounds");
    s.rest(&mut api).await;
    s.end(10).await;
}

#[test]
fn a_shifted_stream_record_is_never_shown_beside_tesla_answers() {
    rt().block_on(every_shift(Answers::Come));
}

#[test]
fn a_shifted_stream_record_is_never_shown_while_tesla_limits_the_answers() {
    rt().block_on(every_shift(Answers::Limited));
}

#[test]
fn a_shifted_stream_record_is_never_shown_with_no_place_in_the_answers() {
    rt().block_on(every_shift(Answers::NoPlace));
}

/// Tesla changes the layout in the middle of a stream and stays with it: the incident as it was.
async fn a_shift_that_stays(answers: Answers) {
    let (mut s, mut api) = streaming(answers).await;
    for n in 0..8 {
        // (an item more before the battery %, power and gear empty: the heading reads as the latitude)
        let mut items = s.day.record(s.i);
        items[7].clear();
        items[8].clear();
        items.insert(2, "3".to_string());
        items.pop();
        assert!(parse_record(&s.day.line(s.i, &items)).is_ok(), "it has every value within its bounds");
        s.give(&mut api, &items, &format!("shifted record {n} in a row")).await;
        s.i += 1;
    }
    s.rest(&mut api).await;
    s.end(10).await;
}

#[test]
fn a_shift_that_starts_mid_stream_and_stays_is_never_shown() {
    rt().block_on(a_shift_that_stays(Answers::Come));
}

#[test]
fn a_shift_that_starts_mid_stream_while_tesla_limits_the_answers_is_never_shown() {
    rt().block_on(a_shift_that_stays(Answers::Limited));
}

/// The incident as it was seen: SMO sends its live stream all along and its logs a little late, so for some seconds a
/// minute the place shown is the API's, and Tesla's stream has a shifted record between right ones.
#[test]
fn a_shifted_stream_record_is_never_shown_beside_smos_own_data() {
    rt().block_on(async {
        let day = creep(400);
        let k = kit(600_000);
        let logs = day.logs(&as_sent);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        eyes.lag_s = 70;
        eyes.fresh_s = Some(8);
        k.engine.set_live_now_cars([eyes.car]);
        assert!(k.engine.live_can_open(eyes.car).is_some());
        let mut api = Api::new(&k, &day, logs[0].to, tesla::Location::default(), true);
        let (mut next, mut played) = (1, 0);
        for i in logs[0].to..day.len() {
            while next < logs.len() && logs[next].arrives + 20 <= i {
                k.send(&logs[next]).await;
                k.settle().await;
                next += 1;
            }
            live(&k, &day, eyes.car, i, &as_sent);
            if i % 3 != 0 {
                continue;
            }
            let (mut what, mut items) = ("a right record".to_string(), day.record(i));
            if (240..510).contains(&i) && i % 6 == 3 {
                let mut fit = shifts(&items);
                fit.retain(|(_, r)| parse_record(&day.line(i, r)).is_ok());
                assert!(api.streaming(), "Tesla's stream is open");
                (what, items) = fit.swap_remove(played % fit.len());
                played += 1;
            }
            api.second(i, &items).await;
            k.settle().await;
            eyes.look(i, &what);
        }
        assert_eq!(played, 45);
        for l in &logs[next..] {
            k.send(l).await;
        }
        k.settle().await;
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// What is wrong, and how it is put into a record's items, an answer of Tesla's or a reading.
type OddItems = (&'static str, fn(&mut [String]));
type OddAnswer = (&'static str, fn(&mut Value));
type OddReading = (&'static str, fn(&mut Sample));

/// Records laid out right with something wrong in them, each between two right ones.
async fn records(answers: Answers, wrong: &[OddItems]) {
    let (mut s, mut api) = streaming(answers).await;
    for (what, how) in wrong {
        let mut items = s.day.record(s.i);
        how(&mut items);
        assert!(parse_record(&s.day.line(s.i, &items)).is_ok(), "{what}: laid out right");
        s.give(&mut api, &items, what).await;
        s.i += 2;
        s.right(&mut api, 3).await;
    }
    s.rest(&mut api).await;
    s.end(10).await;
}

#[test]
fn one_wrong_value_in_a_stream_record_is_never_shown() {
    rt().block_on(records(
        Answers::Limited,
        &[
            ("3 %", |r| r[2] = "3".into()),
            ("3 miles of range", |r| r[9] = "3".into()),
            ("0 % and no range", |r| {
                r[2] = "0".into();
                r[9] = "0".into();
            }),
            ("200 mph", |r| r[0] = "200".into()),
            ("the longitude as the power", |r| r[7] = r[6].clone()),
            ("an odometer of 0", |r| r[1] = "0".into()),
            ("an odometer 3,000 miles on", |r| r[1] = "20195.0".into()),
        ],
    ));
}

/// The estimated range where the range should be: each value within its field, some 115 km off (a car driven hard).
fn without_range(r: &mut [String], last: &str) {
    r[9] = "175".into();
    r[10] = r[11].clone();
    r[11] = last.into();
}

/// A record that lacks its range alone: the estimated one, in its place, is not shown as the car's range.
#[test]
fn an_estimated_range_in_the_ranges_place_is_never_shown() {
    rt().block_on(records(
        Answers::Limited,
        &[
            ("the range left out, nothing at the end", |r| without_range(r, "")),
            ("the range left out, another value at the end", |r| without_range(r, "3")),
            ("the range left out, no estimated heading", |r| {
                without_range(r, "");
                r[4].clear();
            }),
            ("the range left out again", |r| without_range(r, "")),
        ],
    ));
}

/// A record with neither speed nor gear is no word on the car being parked.
#[test]
fn a_stream_record_without_speed_and_gear_does_not_park_the_car() {
    rt().block_on(records(
        Answers::Come,
        &[
            ("speed and gear empty", |r| {
                r[0].clear();
                r[8].clear();
            }),
            ("speed empty, gear SNA", |r| {
                r[0].clear();
                r[8] = "SNA".into();
            }),
            ("speed empty, gear <invalid>", |r| {
                r[0].clear();
                r[8] = "<invalid>".into();
            }),
        ],
    ));
}

/// One wrong answer of Tesla's `vehicle_data` between right ones, no stream beside it.
#[test]
fn one_wrong_tesla_answer_is_never_shown() {
    let wrong: [OddAnswer; 8] = [
        ("the incident: 3 %, -57 miles, the latitude as the longitude", |v| {
            v["charge_state"]["battery_level"] = json!(3);
            v["charge_state"]["battery_range"] = json!(-57);
            v["drive_state"]["longitude"] = v["drive_state"]["latitude"].clone();
            v["drive_state"]["latitude"] = json!(88);
        }),
        ("3 % and 5 miles", |v| {
            v["charge_state"]["battery_level"] = json!(3);
            v["charge_state"]["battery_range"] = json!(5);
        }),
        ("0 % and no range", |v| {
            v["charge_state"]["battery_level"] = json!(0);
            v["charge_state"]["battery_range"] = json!(0);
        }),
        ("the heading as the latitude", |v| {
            v["drive_state"]["longitude"] = v["drive_state"]["latitude"].clone();
            v["drive_state"]["latitude"] = json!(88);
        }),
        ("latitude and longitude swapped", |v| {
            let lat = v["drive_state"]["latitude"].take();
            v["drive_state"]["latitude"] = v["drive_state"]["longitude"].take();
            v["drive_state"]["longitude"] = lat;
        }),
        ("an odometer of 0", |v| v["vehicle_state"]["odometer"] = json!(0)),
        ("999 mph", |v| v["drive_state"]["speed"] = json!(999)),
        ("700 degrees inside", |v| v["climate_state"]["inside_temp"] = json!(700)),
    ];
    rt().block_on(async {
        let mut s = Scene::new(1_000).await;
        let mut api = Api::new(&s.k, &s.day, s.i, tesla::Location::default(), false);
        let mut kinds = wrong.iter();
        while s.i < s.day.len() {
            // (one answer every 10 s; each wrong one is followed by two right ones)
            let bad = if s.i >= BAD_BEGINS && s.i % 30 == 0 { kinds.next() } else { None };
            if let Some((_, how)) = bad {
                api.spoil_next(*how);
            }
            api.run(s.i).await;
            assert!(api.spoilt(), "an answer came by second {}", s.i);
            s.k.settle().await;
            s.eyes.look(s.i, bad.map_or("a right answer", |b| b.0));
            s.i += 10;
        }
        assert!(kinds.next().is_none(), "every kind was played");
        s.end(10).await;
    });
}

const WRONG_READINGS: [OddReading; 9] = [
    ("the incident: 3 %, -91 km, the latitude as the longitude", |s| {
        (s.soc, s.range_km) = (Some(3.0), Some(-91.0));
        (s.lat, s.lon) = (Some(88.0), s.lat);
    }),
    ("3 % and 8 km", |s| (s.soc, s.range_km) = (Some(3.0), Some(8.0))),
    ("0 % and 0 km", |s| (s.soc, s.range_km) = (Some(0.0), Some(0.0))),
    ("the heading as the latitude", |s| (s.lat, s.lon) = (Some(88.0), s.lat)),
    ("latitude and longitude swapped", |s| (s.lat, s.lon) = (s.lon, s.lat)),
    ("an odometer of 0", |s| s.odometer_km = Some(0.0)),
    ("999 km/h", |s| s.speed_kmh = Some(999.0)),
    ("99,999 kW", |s| s.battery_power_kw = Some(99_999.0)),
    ("700 degrees inside", |s| s.inside_temp_c = Some(700.0)),
];

/// Wrong readings of an input that names its values, each between right ones 20 s apart.
async fn wrong_readings(input: Input, wrong: &[OddReading]) {
    let mut s = Scene::new(1_100).await;
    let mut kinds = wrong.iter();
    while s.i < s.day.len() {
        let mut sample = s.day.sample(s.i);
        let bad = if s.i >= BAD_BEGINS && s.i % 40 == 0 { kinds.next() } else { None };
        if let Some((_, how)) = bad {
            how(&mut sample);
        }
        let online = ApiSpan {
            start_ms: s.day.t(s.i - 20),
            end_ms: s.day.t(s.i) + 1000,
            state: ApiState::Online,
            data: false,
            inputs: model::Inputs::NONE,
        };
        s.k.engine.feed_points(input, s.eyes.car, vec![sample], vec![online]);
        s.k.settle().await;
        s.eyes.look(s.i, bad.map_or("a right reading", |b| b.0));
        s.i += 20;
    }
    assert!(kinds.next().is_none(), "every kind was played");
    s.end(20).await;
}

#[test]
fn one_wrong_teslafi_reading_is_never_shown() {
    rt().block_on(wrong_readings(Input::TeslafiApi, &WRONG_READINGS));
}

#[test]
fn one_wrong_teslamate_reading_is_never_shown() {
    rt().block_on(wrong_readings(Input::TeslamateLocal, &WRONG_READINGS));
}

/// Figures some car has at some time, never one that crept along 20 s before and 20 s after.
#[test]
fn a_speed_or_power_out_of_all_proportion_is_never_shown() {
    let wrong: [OddReading; 2] =
        [("320 km/h", |s| s.speed_kmh = Some(320.0)), ("900 kW", |s| s.battery_power_kw = Some(900.0))];
    rt().block_on(wrong_readings(Input::TeslafiApi, &wrong));
}

/// While SMO sends the car's place, one wrong place of Tesla's API moves nothing.
#[test]
fn one_wrong_place_of_an_api_does_not_move_a_car_smo_shows() {
    rt().block_on(async {
        let day = creep(500);
        let k = kit(15_000);
        let logs = day.logs(&as_sent);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        eyes.lag_s = 70;
        for (n, l) in logs.iter().enumerate().skip(1) {
            k.send(l).await;
            k.settle().await;
            eyes.look(l.to - 1, "SMO's log came");
            if l.to + 5 >= day.len() {
                break;
            }
            let mut s = day.sample(l.to + 5);
            let what = match n {
                4 | 8 => {
                    (s.lat, s.lon) = (Some(88.0), s.lat);
                    "the API has the heading as the latitude"
                }
                6 => {
                    (s.lat, s.lon) = (s.lon, s.lat);
                    "the API has latitude and longitude swapped"
                }
                _ => "the API is right",
            };
            k.engine.api_points(eyes.car, vec![s], Vec::new());
            k.settle().await;
            eyes.look(l.to + 5, what);
        }
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// Every byte of message `id` the same.
fn fill(frames: &mut [Frame], id: u32, byte: u8) {
    for f in frames.iter_mut().filter(|f| f.id == id) {
        let len = usize::from(f.len);
        f.data[..len].fill(byte);
    }
}

fn place(frames: &mut [Frame], lat: f64, lon: f64) {
    let fix = [("GPSLatitude04F", lat), ("GPSLongitude04F", lon), ("GPSAccuracy04F", 3.0)];
    put(frames, 0x04F, &encoded(0x04F, &fix));
}

/// What the frames of one second can have wrong: values other bits stand for, messages sent empty as the car's
/// computers start, a frame of all ones.
type Wrong = (&'static str, fn(&mut [Frame], &CarState));
static WRONG: [Wrong; 10] = [
    ("the incident: 3 %, 3 miles, the latitude as the longitude", |f, s| {
        let v = [("UI_Range", 3.0), ("UI_idealRange", 3.0), ("UI_SOC", 3.0), ("UI_uSOE", 3.0)];
        put(f, 0x33A, &encoded(0x33A, &v));
        place(f, 88.0, s.pos.lat);
    }),
    ("3 % and 3 miles", |f, _| {
        let v = [("UI_Range", 3.0), ("UI_idealRange", 3.0), ("UI_SOC", 3.0), ("UI_uSOE", 3.0)];
        put(f, 0x33A, &encoded(0x33A, &v));
    }),
    ("0 % and no range", |f, _| {
        fill(f, 0x33A, 0);
        fill(f, 0x292, 0);
    }),
    ("an odometer of 0", |f, _| {
        fill(f, 0x3F3, 0);
        fill(f, 0x3B6, 0);
    }),
    ("an empty speed, -40 km/h", |f, _| fill(f, 0x257, 0)),
    ("latitude and longitude swapped", |f, s| place(f, s.pos.lon, s.pos.lat)),
    ("a longitude of 0", |f, s| place(f, s.pos.lat, 0.0)),
    ("655 V", |f, _| fill(f, 0x132, 0xFF)),
    ("an empty battery temperature, -40 degrees", |f, _| fill(f, 0x332, 0)),
    ("energy counters of 0", |f, _| fill(f, 0x3D2, 0)),
];

/// SMO's logs with a wrong second in the middle and as the last one (the car's Now) of a minute, a kind a minute.
#[test]
fn a_wrong_second_in_smos_logs_is_never_shown() {
    rt().block_on(async {
        let day = creep(700);
        let truth = day.clone();
        let edit = move |i: usize, f: &mut [Frame]| {
            if let Some((_, how)) = (i / 60).checked_sub(3).and_then(|n| WRONG.get(n))
                && matches!(i % 60, 30 | 59)
            {
                how(f, &truth.secs[i].s);
            }
        };
        let k = kit(15_000);
        let logs = day.logs(&edit);
        k.send(&logs[0]).await;
        k.settle().await;
        let mut eyes = Eyes::new(&k, &day);
        for (n, l) in logs.iter().enumerate().skip(1) {
            k.send(l).await;
            k.settle().await;
            let what = n.checked_sub(3).and_then(|n| WRONG.get(n)).map_or("a right log", |w| w.0);
            eyes.look(l.to - 1, what);
        }
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}

/// The seconds of [`a_wrong_second_in_smos_live_stream_is_never_shown`] with a wrong value: one every ten.
fn every_tenth(i: usize) -> bool {
    (200..600).contains(&i) && i % 10 == 5
}

/// The same in the live stream, looked at every second, and in the logs of the same seconds.
#[test]
fn a_wrong_second_in_smos_live_stream_is_never_shown() {
    rt().block_on(async {
        let day = creep(490);
        let truth = day.clone();
        // (each kind four times)
        let edit = move |i: usize, f: &mut [Frame]| {
            if every_tenth(i) {
                (WRONG[i / 10 % WRONG.len()].1)(f, &truth.secs[i].s);
            }
        };
        let k = kit(600_000);
        let mut eyes = play(&k, &day, &edit, 1, every_tenth).await;
        eyes.add(day.history(&k, eyes.car, 12, true));
        eyes.done();
    });
}
