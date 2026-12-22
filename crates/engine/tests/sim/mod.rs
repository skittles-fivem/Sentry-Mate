//! A made-up car driven second by second, so every second's truth is known, and the server it is played to: its
//! signed minute logs as the CAN Bridge uploads them, its live CAN frames, and Tesla's API (answers and the driving
//! stream) read by the real poller on a clock of the test's own. [`Eyes`] holds what the Overview shows against that
//! truth at every look, and every Now sent between the looks too, so a value that is wrong for a moment is found.
//!
//! The car, its VIN and its key are made up, and it drives on the open sea.
#![allow(dead_code)]

use engine::query::now::{self, NowView, V};
use engine::query::{Paging, Period, drives, timeline as states};
use engine::{Engine, Event, Options, TeslaSink};
use ingest::{Judge, Store};
use logfmt::Frame;
use model::{CarId, Gear, Sample};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use synth::{CarModel, CarState, LatLon, Signer};
use tesla::stream::{BAD_IN_A_ROW, BAD_RECORDS, StreamEvent, StreamHandle, Streamer, parse_record};
use tesla::{ApiError, AuthError, CarState as TeslaState, FullVin, Poller, Secret, Tesla, Tokens, Vehicle};
use tokio::sync::{broadcast, mpsc};

pub const KEY: &str = "51de51de51de";
pub const VIN: &str = "5YJYGDEE0PF000042";
/// The most the car's speed changes in a second, km/h (2 m/s²).
const STEP_KMH: f64 = 7.2;
const KM_PER_MILE: f64 = 1.609_344;

/// One second of the car's day.
#[derive(Clone)]
pub struct Sec {
    pub s: CarState,
    /// Its buses are awake: frames are sent.
    pub awake: bool,
    /// The GPS has a fix.
    pub fix: bool,
    pub door: bool,
    /// Which way it faces, degrees.
    pub heading: f64,
}

/// A drive the car really made: its first and last second out of P.
#[derive(Debug, Clone, Copy)]
pub struct TrueDrive {
    pub from: usize,
    pub to: usize,
}

/// The car's day, written as a script (`go`, `stop`, `park` ...), then read as the truth.
pub struct Day {
    pub t0: u64,
    pub secs: Vec<Sec>,
    at: Sec,
}

impl Day {
    pub fn new(t0: u64, soc: f64, odometer_km: f64) -> Day {
        let s = CarState::new(CarModel::Y, t0, LatLon::new(40.0, -20.0), soc, odometer_km);
        Day { t0, secs: Vec::new(), at: Sec { s, awake: true, fix: true, door: false, heading: 88.0 } }
    }

    fn push(&mut self) {
        self.secs.push(self.at.clone());
        self.at.s.t_ms += 1000;
    }

    /// The car's place moved `km` the way it faces.
    fn glide(&mut self, km: f64) {
        let h = self.at.heading.to_radians();
        self.at.s.pos = self.at.s.pos.offset(km * h.cos(), km * h.sin());
    }

    /// `secs` seconds in `gear`, the speed brought to `kmh` and held.
    pub fn roll(&mut self, gear: Gear, kmh: f64, secs: usize) {
        self.at.s.gear = gear;
        for _ in 0..secs {
            let from = self.at.s.speed_kmh;
            let to = from + (kmh - from).clamp(-STEP_KMH, STEP_KMH);
            self.at.s.drive(CarModel::Y, to, (to - from) / 3.6, 0.5, 1.0);
            let ahead = if gear == Gear::R { -to } else { to };
            self.glide(ahead / 3600.0);
            self.at.s.temps(1.0, Some(21.0));
            self.push();
        }
    }

    pub fn go(&mut self, kmh: f64, secs: usize) {
        self.roll(Gear::D, kmh, secs);
    }

    /// Brakes and stands in D: a red light, a queue.
    pub fn stop(&mut self, secs: usize) {
        self.roll(Gear::D, 0.0, secs);
    }

    pub fn turn(&mut self, degrees: f64) {
        self.at.heading = (self.at.heading + degrees).rem_euclid(360.0);
    }

    pub fn door(&mut self, open: bool) {
        self.at.door = open;
    }

    /// Through a tunnel: no GPS, the way straight on.
    pub fn tunnel(&mut self, kmh: f64, secs: usize) {
        self.at.fix = false;
        self.go(kmh, secs);
        self.at.fix = true;
    }

    /// In P with the systems on (braking to a stand first).
    pub fn park(&mut self, secs: usize) {
        while self.at.s.speed_kmh > 0.0 {
            self.roll(self.at.s.gear, 0.0, 1);
        }
        self.at.s.gear = Gear::P;
        for _ in 0..secs {
            self.at.s.idle(0.5, 1.0);
            self.at.s.temps(1.0, Some(21.0));
            self.push();
        }
    }

    /// In P on a ferry that moves: another place every second, the odometer as it was.
    pub fn ferry(&mut self, kmh: f64, secs: usize) {
        self.at.s.gear = Gear::P;
        for _ in 0..secs {
            self.at.s.idle(0.5, 1.0);
            self.glide(kmh / 3600.0);
            self.push();
        }
    }

    /// Asleep: no frames.
    pub fn sleep(&mut self, secs: usize) {
        self.at.awake = false;
        for _ in 0..secs {
            self.at.s.sleep(1.0);
            self.push();
        }
        self.at.awake = true;
    }

    pub fn len(&self) -> usize {
        self.secs.len()
    }

    /// When second `i` begins, ms.
    pub fn t(&self, i: usize) -> u64 {
        self.t0 + i as u64 * 1000
    }

    pub fn at(&self, ms: u64) -> usize {
        ((ms.saturating_sub(self.t0) / 1000) as usize).min(self.secs.len() - 1)
    }

    /// The seconds from `back` before the one of `ms` to `on` after it.
    fn span(&self, ms: u64, back: usize, on: usize) -> &[Sec] {
        let i = self.at(ms);
        &self.secs[i.saturating_sub(back)..=(i + on).min(self.secs.len() - 1)]
    }

    pub fn drives(&self) -> Vec<TrueDrive> {
        let mut out = Vec::new();
        let mut open: Option<TrueDrive> = None;
        for (i, x) in self.secs.iter().enumerate() {
            if x.s.gear != Gear::P {
                open = Some(TrueDrive { from: open.map_or(i, |d| d.from), to: i });
            } else if let Some(d) = open
                && (i - d.to > 60 || !x.awake)
            {
                out.push(d);
                open = None;
            }
        }
        out.extend(open);
        out
    }

    /// The odometer when second `i` began, km.
    fn odometer_before(&self, i: usize) -> f64 {
        self.secs[i.saturating_sub(1)].s.odometer_km
    }

    /// The seconds a "since" may name for the state at `ms`: where the run of seconds out of P (or in it) began, the
    /// drive's own start (a stop too short to end it does not start another), and where the car woke in it.
    fn since(&self, ms: u64, driving: bool) -> Vec<usize> {
        let out_of_p = |j: usize| self.secs[j].s.gear != Gear::P;
        let mut j = (self.at(ms) + 2).min(self.secs.len() - 1);
        while out_of_p(j) != driving {
            if j == 0 {
                return Vec::new();
            }
            j -= 1;
        }
        let mut found = Vec::new();
        if driving {
            found.extend(self.drives().iter().find(|d| (d.from..=d.to).contains(&j)).map(|d| d.from));
        }
        loop {
            if j == 0 || out_of_p(j - 1) != driving {
                found.push(j);
                return found;
            }
            if self.secs[j].awake != self.secs[j - 1].awake {
                found.push(j);
            }
            j -= 1;
        }
    }

    /// The frames of second `i`, as the bridge reads them off the car's buses.
    pub fn frames(&self, i: usize) -> Vec<Frame> {
        let x = &self.secs[i];
        let mut out = Vec::new();
        if !x.awake {
            return out;
        }
        let from_us = self.t(i) * 1000 + 100_000;
        let mut put = |bus: u8, id: u32, bytes: &[u8]| {
            let mut data = [0u8; 64];
            data[..bytes.len()].copy_from_slice(bytes);
            let time_us = from_us + out.len() as u64 * 10_000;
            out.push(Frame { time_us, bus, id, extended: false, len: bytes.len() as u8, data });
        };
        for e in synth::frames_for(&x.s) {
            // (bus 3 has the Screenmate's own GPS alone)
            if e.bus != 3 || x.fix {
                put(e.bus, e.id, &e.data);
            }
        }
        put(0, 0x405, &synth::vin_pages(VIN)[i % 3]);
        put(0, 0x102, &encoded(0x102, &[("VCLEFT_frontLatchStatus", if x.door { 1.0 } else { 2.0 })]));
        out
    }

    /// The day's logs, a minute each and signed one after the other, `edit` having had its way with each second's
    /// frames. One before a sleep closes quiet.
    pub fn logs(&self, edit: Edit) -> Vec<Log> {
        let mut signer = Signer::from_seed(b"drive simulator");
        let mut out: Vec<Log> = Vec::new();
        let mut from = 0;
        while from < self.len() {
            if !self.secs[from].awake {
                from += 1;
                continue;
            }
            let most = (from + 60).min(self.len());
            let to = (from..most).find(|j| !self.secs[*j].awake).unwrap_or(most);
            let quiet = self.secs.get(to).is_some_and(|x| !x.awake);
            let mut text = String::from("# canbridge v1 app=test\n");
            for i in from..to {
                let mut frames = self.frames(i);
                edit(i, &mut frames);
                for f in &frames {
                    let hex = hex::encode_upper(&f.data[..usize::from(f.len)]);
                    let (s, us) = (f.time_us / 1_000_000, f.time_us % 1_000_000);
                    writeln!(text, "({s}.{us:06}) can{} {:03X}#{hex}", f.bus, f.id).unwrap();
                }
            }
            let name = format!("{KEY}_{}_{}.log.xz", synth::utc_stamp(self.t(from)), out.len() + 1);
            let xz = logfmt::pack(text.as_bytes(), 0).unwrap();
            let side = json!({
                "format": "canbridge-candump-xz/1",
                "start_wall_ms": self.t(from),
                "end_wall_ms": self.t(to) + if quiet { 60_000 } else { 0 },
                "closed_because": if quiet { "quiet" } else { "rotate" },
                "bus": { "can0": "vehicle", "can1": "chassis", "can3": "screenmate-internal" },
                "integrity": signer.sign(KEY, &name, &xz),
            });
            // (a log arrives some seconds after it closed, a quiet one once its minute without frames is over)
            let arrives = to + if quiet { 63 } else { 3 };
            out.push(Log { name, xz, side: serde_json::to_vec(&side).unwrap(), to, arrives });
            from = to;
        }
        out
    }

    /// The record of Tesla's driving stream for second `i`: its twelve items, laid out as asked for.
    pub fn record(&self, i: usize) -> Vec<String> {
        let x = &self.secs[i];
        let miles = |km: f64| km / KM_PER_MILE;
        let range = miles(x.s.range_km()).round();
        vec![
            format!("{:.0}", miles(x.s.speed_kmh)),
            format!("{:.1}", miles(x.s.odometer_km)),
            format!("{:.0}", x.s.soc()),
            format!("{:.0}", x.s.elevation_m),
            format!("{:.0}", x.heading),
            format!("{:.6}", x.s.pos.lat),
            format!("{:.6}", x.s.pos.lon),
            format!("{:.0}", x.s.power_kw()),
            word(x.s.gear).to_string(),
            format!("{range:.0}"),
            format!("{:.0}", range - 1.0),
            format!("{:.0}", x.heading),
        ]
    }

    /// That record as Tesla sends it, its time first.
    pub fn line(&self, i: usize, items: &[String]) -> String {
        format!("{},{}", self.t(i) + 400, items.join(","))
    }

    /// Tesla's `vehicle_data` answer at `ms`.
    fn vehicle_data(&self, ms: u64) -> Value {
        let x = &self.secs[self.at(ms)];
        let miles = |km: f64| km / KM_PER_MILE;
        // (a parked car has neither gear nor speed in its answers)
        let parked = x.s.gear == Gear::P;
        json!({
            "id_s": "1001", "state": "online", "display_name": "Made-up why",
            "drive_state": {
                "timestamp": ms,
                "shift_state": if parked { Value::Null } else { word(x.s.gear).into() },
                "speed": if parked { Value::Null } else { miles(x.s.speed_kmh).round().into() },
                "power": x.s.power_kw().round(),
                "latitude": x.s.pos.lat, "longitude": x.s.pos.lon, "heading": x.heading,
            },
            "charge_state": {
                "battery_level": x.s.soc().round(), "battery_range": miles(x.s.range_km()),
                "charging_state": "Disconnected",
            },
            "climate_state": {
                "inside_temp": x.s.cabin_c, "outside_temp": x.s.outside_c, "is_climate_on": false,
            },
            "vehicle_state": {
                "odometer": miles(x.s.odometer_km), "car_version": "2026.32.5 0123456789ab", "sentry_mode": false,
            },
            "vehicle_config": { "car_type": "modely" },
        })
    }

    /// Second `i` as an API input that names its values gives it (TeslaFi's feed, a local TeslaMate).
    pub fn sample(&self, i: usize) -> Sample {
        let s = &self.secs[i].s;
        Sample {
            t_ms: self.t(i),
            lat: Some(s.pos.lat),
            lon: Some(s.pos.lon),
            speed_kmh: Some(s.speed_kmh.round()),
            gear: Some(s.gear),
            odometer_km: Some(s.odometer_km),
            soc: Some(s.soc().round()),
            range_km: Some(s.range_km()),
            battery_power_kw: Some(s.power_kw().round()),
            outside_temp_c: Some(s.outside_c),
            inside_temp_c: Some(s.cabin_c),
            charging: Some(false),
            ..Sample::default()
        }
    }

    /// Holds the car's history against the truth: its drives one by one (when, where, how far, battery, range, top
    /// speed, energy with `energy`), their tracks, and how long it slept. `slack_s`: how far a drive's ends may be off.
    pub fn history(&self, k: &Kit, car: CarId, slack_s: u64, energy: bool) -> Vec<String> {
        let mut bad = Vec::new();
        let page = Paging::first(100);
        let mut found = drives::drives(&k.engine, car, &Default::default(), &page).unwrap().body.items;
        found.sort_by_key(|d| d.start_ms);
        let truth = self.drives();
        if found.len() != truth.len() {
            let of = |ms: u64| ms.saturating_sub(self.t0) / 1000;
            let spans: Vec<_> = found.iter().map(|d| (of(d.start_ms), d.end_ms.map(of))).collect();
            return vec![format!("history: drives {spans:?} (seconds), really {truth:?}")];
        }
        for (n, (d, x)) in found.iter().zip(&truth).enumerate() {
            let mut say = |what: &str, got: Option<f64>, want: f64, off: f64| {
                if !got.is_some_and(|g| (g - want).abs() <= off) {
                    bad.push(format!("history: drive {n}: {what} {got:?}, really {want:.3} (within {off:.3})"));
                }
            };
            let (first, last) = (&self.secs[x.from.saturating_sub(1)].s, &self.secs[x.to].s);
            let secs = |ms: Option<u64>| ms.map(|ms| (ms as f64 - self.t0 as f64) / 1000.0);
            let slack = slack_s as f64;
            say("start (s)", secs(Some(d.start_ms)), x.from as f64, slack);
            say("end (s)", secs(d.end_ms), x.to as f64 + 1.0, slack);
            say("length (s)", Some(d.duration_ms as f64 / 1000.0), (x.to + 1 - x.from) as f64, 2.0 * slack);
            let km = last.odometer_km - first.odometer_km;
            say("km", d.distance_km, km, 0.3 + km * 0.02);
            say("start odometer", d.start_odometer_km, first.odometer_km, 0.3);
            say("end odometer", d.end_odometer_km, last.odometer_km, 0.3);
            say("start %", d.start_soc_pct, first.soc(), 1.1);
            say("end %", d.end_soc_pct, last.soc(), 1.1);
            say("start range", d.start_range_km, first.range_km(), 2.5);
            say("end range", d.end_range_km, last.range_km(), 2.5);
            let top = self.secs[x.from..=x.to].iter().map(|x| x.s.speed_kmh).fold(0.0, f64::max);
            say("top speed", d.speed_max_kph, top, 3.0);
            if energy {
                let kwh = first.energy_kwh - last.energy_kwh;
                say("kWh", d.energy_kwh, kwh, 0.3 + kwh.abs() * 0.15);
            }
            let from = d.start.lat.zip(d.start.lon).map(|(a, b)| LatLon::new(a, b).km_to(first.pos));
            let to = d.end.lat.zip(d.end.lon).map(|(a, b)| LatLon::new(a, b).km_to(last.pos));
            say("km from the true start to its start", from, 0.0, 0.3);
            say("km from the true end to its end", to, 0.0, 0.3);
            let track = drives::track(&k.engine, car, d.id.parse().unwrap()).unwrap();
            let points: Vec<_> = track.stretches.iter().flatten().collect();
            let place = |i: usize| LatLon::new(points[i].lat, points[i].lon);
            let long: f64 = (1..points.len()).map(|i| place(i - 1).km_to(place(i))).sum();
            say("track km", Some(long), km, 0.3 + km * 0.04);
            for (i, p) in points.iter().enumerate() {
                let off = self.span(p.t_ms, 4, 4).iter().map(|x| x.s.pos.km_to(place(i))).fold(f64::MAX, f64::min);
                if off > 0.25 {
                    let s = self.at(p.t_ms);
                    bad.push(format!("history: drive {n}: a point of second {s} is {off:.1} km off the way"));
                }
            }
        }
        let spans = states::states(&k.engine, car, &Period::all(), &Paging::first(500)).unwrap().body.items;
        let end = self.t(self.len());
        let slept: u64 = spans
            .iter()
            .filter(|s| s.state == "asleep")
            .map(|s| s.end_ms.unwrap_or(end).min(end).saturating_sub(s.start_ms) / 1000)
            .sum();
        let really = self.secs.iter().filter(|x| !x.awake).count() as u64;
        let naps = self.secs.windows(2).filter(|w| w[0].awake && !w[1].awake).count() as u64;
        if slept.abs_diff(really) > 70 * naps {
            bad.push(format!("history: asleep for {slept} s, really {really} s"));
        }
        bad
    }
}

fn word(g: Gear) -> &'static str {
    match g {
        Gear::P => "P",
        Gear::R => "R",
        Gear::N => "N",
        Gear::D => "D",
    }
}

/// What a test does to the frames of a second before they are sent.
pub type Edit<'a> = &'a dyn Fn(usize, &mut [Frame]);

/// Nothing: the frames as the car sent them.
pub fn as_sent(_: usize, _: &mut [Frame]) {}

/// The bytes of message `id` with these values (the message's other bits 0).
pub fn encoded(id: u32, values: &[(&str, f64)]) -> Vec<u8> {
    dbc::encode_message(&dbc::Profile::Tesla3Y.dbc().messages[&id], values).unwrap().0
}

/// Other bytes in message `id`'s frames.
pub fn put(frames: &mut [Frame], id: u32, bytes: &[u8]) {
    for f in frames.iter_mut().filter(|f| f.id == id) {
        f.data = [0; 64];
        f.data[..bytes.len()].copy_from_slice(bytes);
        f.len = bytes.len() as u8;
    }
}

/// A log as the bridge uploads it.
pub struct Log {
    pub name: String,
    xz: Vec<u8>,
    side: Vec<u8>,
    /// The second after its last one, and the one it is here by.
    pub to: usize,
    pub arrives: usize,
}

/// A server with an empty data folder.
pub struct Kit {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    vault: Arc<vault::Vault>,
    pub engine: Engine,
    pub db: db::Db,
    store: Store,
    judge: Judge,
}

/// `fresh_ms`: how long after its last frame a live stream still counts as live (the machine's own time).
pub fn kit(fresh_ms: u64) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
    std::fs::create_dir_all(&data).unwrap();
    let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
    let vault = Arc::new(v);
    let store = Store::with_limits(data.join("can"), vault.clone(), 0, 200_000, |_| u64::MAX);
    let db = db::Db::open(&data, vault.clone(), db::Options::default()).unwrap();
    let opts = Options {
        workers: 2,
        api_rebuild_ms: 0,
        rebuild_settle_ms: 200,
        live_now_fresh_ms: fresh_ms,
        ..Options::default()
    };
    let engine = Engine::new(db.clone(), store.clone(), opts);
    let judge = Judge::new(store.clone()).on_judged(engine.listener());
    engine.start().unwrap();
    Kit { _dir: dir, data, vault, engine, db, store, judge }
}

pub fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

impl Kit {
    async fn upload(&self, name: &str, bytes: &[u8]) {
        let sha = hex::encode(Sha256::digest(bytes));
        let r = self.store.receive(name, bytes.to_vec().into(), 0, bytes.len() as u64, &sha).await.unwrap();
        assert!(r.complete || r.already, "{name}");
        self.judge.arrived(name).await.unwrap();
    }

    /// A log and its sidecar, as the bridge sends them.
    pub async fn send(&self, l: &Log) {
        self.upload(&l.name, &l.xz).await;
        self.upload(&format!("{}.json", l.name), &l.side).await;
    }

    /// Until everything handed over is worked on.
    pub async fn settle(&self) {
        let began = Instant::now();
        loop {
            self.engine.idle().await;
            let s = self.engine.live_stats();
            if s.waiting == 0 && s.busy.is_none() {
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(60), "the engine never came to rest: {s:?}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let s = self.engine.stats();
        assert_eq!(s.failures, 0, "{:?}", s.last_error);
    }

    pub fn car(&self) -> CarId {
        self.db.car_for_key(KEY).unwrap().unwrap()
    }
}

/// Watches what the server shows of the car and notes all that is not the truth.
///
/// Each value is held against the car at the value's own time (within a few seconds, as a signal is held 5 s):
/// battery 1.1 points, range 2 km, odometer 0.25 km, place 0.25 km, speed 3 km/h, power 3 kW, pack voltage 5 V,
/// temperatures 4 °C, "since" 15 s. So an old value is no fault, a wrong one always is.
pub struct Eyes {
    engine: Engine,
    day: Arc<Day>,
    pub car: CarId,
    rx: broadcast::Receiver<Event>,
    /// The state word may be this many seconds behind: more where a slower input takes over from SMO, whose gear and
    /// speed count for a minute more.
    pub lag_s: usize,
    /// The battery %, range, odometer and (while it drives) speed shown are at most this old (s): while the live
    /// stream runs.
    pub fresh_s: Option<u64>,
    /// The seconds whose log is not with the server (lost, or late): what the car began to do in them is known only
    /// from the first second after them.
    pub missing: Vec<Range<usize>>,
    seen: [bool; 4],
    newest_ms: u64,
    odometer_km: f64,
    problems: Vec<String>,
}

impl Eyes {
    pub fn new(k: &Kit, day: &Arc<Day>) -> Eyes {
        Eyes {
            engine: k.engine.clone(),
            day: day.clone(),
            car: k.car(),
            rx: k.engine.subscribe(),
            lag_s: 8,
            fresh_s: None,
            missing: Vec::new(),
            seen: [false; 4],
            newest_ms: 0,
            odometer_km: 0.0,
            problems: Vec::new(),
        }
    }

    /// The Overview at second `i`, after every Now sent since the last look.
    pub fn look(&mut self, i: usize, what: &str) -> NowView {
        let mut sent = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(Event::Now { car, now, .. }) if car == self.car => sent.push(now),
                Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        for n in &sent {
            let bad = self.wrong(n, i);
            self.note(i, &format!("{what}, a Now sent"), bad);
        }
        let n = tokio::task::block_in_place(|| now::shown_view(&self.engine, self.car)).unwrap();
        let mut bad = self.wrong(&n, i);
        self.wrong_since(&n, &mut bad);
        self.gone_back(&n, i, &mut bad);
        self.note(i, what, bad);
        n
    }

    fn note(&mut self, i: usize, what: &str, bad: Vec<String>) {
        self.problems.extend(bad.into_iter().map(|b| format!("second {i} ({what}): {b}")));
    }

    pub fn add(&mut self, bad: Vec<String>) {
        self.problems.extend(bad);
    }

    /// All that was wrong, none hoped for.
    pub fn done(self) {
        let n = self.problems.len();
        assert!(n == 0, "{n} wrong, the first of them:\n{}", self.problems[..n.min(40)].join("\n"));
    }

    /// What of `n` was never true of the car, looked at in second `i`.
    fn wrong(&self, n: &NowView, i: usize) -> Vec<String> {
        let d = &self.day;
        let mut bad = Vec::new();
        let mut near = |name: &str, v: Option<V<f64>>, off: f64, of: fn(&CarState) -> f64| {
            let Some(v) = v else { return };
            let (mut lo, mut hi) = (f64::MAX, f64::MIN);
            for x in d.span(v.at_ms, 7, 2) {
                (lo, hi) = (lo.min(of(&x.s)), hi.max(of(&x.s)));
            }
            if !(lo - off..=hi + off).contains(&v.value) {
                let s = d.at(v.at_ms);
                bad.push(format!("{name} {} of second {s} from {:?}, really {lo:.2} to {hi:.2}", v.value, v.origin));
            }
            if v.at_ms > d.t(i) + 1_500 {
                bad.push(format!("{name} has a time still to come"));
            }
        };
        near("battery %", n.soc_pct, 1.1, CarState::soc);
        near("range", n.range_km, 2.0, CarState::range_km);
        near("odometer", n.odometer_km, 0.25, |s| s.odometer_km);
        near("speed", n.speed_kph, 3.0, |s| s.speed_kmh);
        near("power", n.power_kw, 3.0, CarState::power_kw);
        near("pack voltage", n.pack_v, 5.0, |s| s.pack_v);
        near("outside", n.outside_c, 4.0, |s| s.outside_c);
        near("cabin", n.cabin_c, 4.0, |s| s.cabin_c);
        near("battery temperature", n.battery_c, 4.0, |s| s.batt_temp_c);
        near("elevation", n.location.as_ref().and_then(|l| l.elevation_m), 3.0, |s| s.elevation_m);
        if let Some((lat, lon)) = n.location.as_ref().and_then(|l| l.lat.zip(l.lon)) {
            let p = LatLon::new(lat.value, lon.value);
            let off = d.span(lat.at_ms, 7, 2).iter().map(|x| x.s.pos.km_to(p)).fold(f64::MAX, f64::min);
            if off > 0.25 {
                bad.push(format!("the place {}, {} from {:?} is {off:.1} km off", lat.value, lon.value, lat.origin));
            }
        }
        if let Some(g) = n.gear
            && !d.span(g.at_ms, 7, 2).iter().any(|x| word(x.s.gear) == g.value.to_ascii_uppercase())
        {
            bad.push(format!("gear {} from {:?}", g.value, g.origin));
        }
        let at = n.at_ms.unwrap_or_else(|| d.t(i));
        let in_p = |x: &Sec| x.s.gear == Gear::P;
        let right = match n.state {
            "driving" => d.span(at, self.lag_s, 2).iter().any(|x| !in_p(x)),
            "parked" | "asleep" => d.span(at, self.lag_s, 2).iter().any(in_p),
            _ => false,
        };
        if !right || n.driving != (n.state == "driving") {
            bad.push(format!("the state is {} (driving: {})", n.state, n.driving));
        }
        bad
    }

    /// Since when the state is, and how far the drive under way has come.
    fn wrong_since(&self, n: &NowView, bad: &mut Vec<String>) {
        let d = &self.day;
        // (since when it sleeps is the history's word: `Day::history`)
        if n.state == "asleep" {
            return;
        }
        let begins = d.since(n.at_ms.unwrap_or(d.t0), n.state == "driving");
        if begins.is_empty() {
            return;
        }
        let known = |b: usize| self.missing.iter().find(|m| m.contains(&b)).map_or(b, |m| m.end);
        let near = |b: usize, s: u64| d.t(b).abs_diff(s) <= 15_000;
        if !n.since_ms.is_some_and(|s| begins.iter().any(|b| near(*b, s) || near(known(*b), s))) {
            let s = n.since_ms.map(|s| d.at(s));
            bad.push(format!("{} since second {s:?}, really {begins:?}", n.state));
        }
        let far = n.drive.as_ref().filter(|_| n.driving).and_then(|x| x.distance_km);
        if let Some((km, odo)) = far.zip(n.odometer_km) {
            let now = d.secs[d.at(odo.at_ms)].s.odometer_km;
            if !begins.iter().any(|b| (now - d.odometer_before(*b) - km).abs() <= 0.8) {
                bad.push(format!("the drive under way has come {km} km"));
            }
        }
    }

    /// Values that went away, went back in time, or are older than the live stream's.
    fn gone_back(&mut self, n: &NowView, i: usize, bad: &mut Vec<String>) {
        let lat = n.location.as_ref().and_then(|l| l.lat);
        let values = [("battery %", n.soc_pct), ("range", n.range_km), ("odometer", n.odometer_km), ("place", lat)];
        for (seen, (name, v)) in self.seen.iter_mut().zip(values) {
            if *seen && v.is_none() {
                bad.push(format!("the {name} is gone"));
            }
            *seen |= v.is_some();
        }
        if let Some(fresh) = self.fresh_s.filter(|_| self.day.secs[i].awake) {
            let speed = n.speed_kph.filter(|_| n.driving);
            if n.driving && speed.is_none() {
                bad.push("the speed is gone".into());
            }
            let speed = speed.map(|v| ("speed", Some(v)));
            for (name, v) in values[..3].iter().copied().chain(speed) {
                if v.is_none_or(|v| v.at_ms + fresh * 1000 < self.day.t(i)) {
                    let s = v.map(|v| self.day.at(v.at_ms));
                    bad.push(format!("the {name} shown is of second {s:?}, the stream runs"));
                }
            }
        }
        let at = n.at_ms.unwrap_or(0);
        if at + 5_000 < self.newest_ms {
            bad.push(format!("the newest value went from second {} back", self.day.at(self.newest_ms)));
        }
        self.newest_ms = self.newest_ms.max(at);
        let odo = n.odometer_km.map_or(self.odometer_km, |v| v.value);
        if odo < self.odometer_km - 0.25 {
            bad.push(format!("the odometer went back from {} to {odo}", self.odometer_km));
        }
        self.odometer_km = self.odometer_km.max(odo);
    }
}

/// Plays the whole day as it is: from the first log's end on the live stream sends every second's frames (`edit`
/// having had its way with them, in the logs too), each log arrives some seconds after its last frame, and the
/// Overview is looked at every `every` seconds. `odd`: the seconds with a wrong value, which may show the value of the
/// last log in its place instead of the live stream's.
pub async fn play(k: &Kit, day: &Arc<Day>, edit: Edit<'_>, every: usize, odd: fn(usize) -> bool) -> Eyes {
    let logs = day.logs(edit);
    k.send(&logs[0]).await;
    k.settle().await;
    let mut eyes = Eyes::new(k, day);
    let car = eyes.car;
    k.engine.set_live_now_cars([car]);
    assert!(k.engine.live_can_open(car).is_some());
    let mut next = 1;
    for i in logs[0].to..day.len() {
        while next < logs.len() && logs[next].arrives <= i {
            k.send(&logs[next]).await;
            k.settle().await;
            next += 1;
        }
        live(k, day, car, i, edit);
        // (a log is of the minute before, and some seconds on its way)
        eyes.fresh_s = Some(if odd(i) { 75 } else { 8 });
        if day.secs[i].awake && i % every == 0 {
            eyes.look(i, "live");
        }
    }
    for l in &logs[next..] {
        k.send(l).await;
    }
    k.settle().await;
    eyes.fresh_s = Some(8);
    eyes.look(day.len() - 1, "the end");
    eyes
}

/// No second of the day has a wrong value.
pub fn none_odd(_: usize) -> bool {
    false
}

/// The live stream's frames of second `i`.
pub fn live(k: &Kit, day: &Day, car: CarId, i: usize, edit: Edit) {
    // (a stream is opened again every so often, as the web side does)
    if i.is_multiple_of(20) {
        assert!(k.engine.live_can_open(car).is_some());
    }
    let mut frames = day.frames(i);
    if !frames.is_empty() {
        edit(i, &mut frames);
        assert!(k.engine.live_can_frames(car, &frames), "the live stream is not open");
    }
}

/// Tesla, answering with the truth of the day at the clock's time.
struct World {
    day: Arc<Day>,
    now: u64,
    limited: bool,
    /// Has its way with the next answer.
    spoil: Option<fn(&mut Value)>,
}

#[derive(Clone)]
struct MadeUpTesla(Arc<Mutex<World>>);

impl Tesla for MadeUpTesla {
    async fn products(&self, _access: &Secret) -> Result<Vec<Vehicle>, ApiError> {
        Ok(vec![Vehicle {
            id: "1001".into(),
            vehicle_id: Some("501".into()),
            vin: Some(FullVin::new(VIN)),
            display_name: Some("Made-up why".into()),
            state: TeslaState::Online,
        }])
    }

    async fn vehicle_data(&self, _access: &Secret, _id: &str, location: bool) -> Result<Value, ApiError> {
        let mut w = self.0.lock().unwrap();
        if w.limited {
            return Err(ApiError::RateLimited { retry_after_s: Some(200) });
        }
        let mut v = w.day.vehicle_data(w.now);
        if let Some(spoil) = w.spoil.take() {
            spoil(&mut v);
        }
        if !location {
            let d = v["drive_state"].as_object_mut().unwrap();
            d.remove("latitude");
            d.remove("longitude");
        }
        Ok(v)
    }

    async fn refresh(&self, _refresh: &Secret) -> Result<Tokens, AuthError> {
        Err(AuthError::Refused)
    }
}

/// The driving streams the poller opened, fed by the test; none while switched off.
#[derive(Clone)]
struct Streams(Arc<Mutex<Vec<mpsc::UnboundedSender<StreamEvent>>>>, Arc<AtomicBool>);

impl Streamer for Streams {
    fn open(&self, _tag: &str, _access: &Secret) -> Option<StreamHandle> {
        if !self.1.load(Ordering::SeqCst) {
            return None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        self.0.lock().unwrap().push(tx);
        Some(StreamHandle::new(rx, None))
    }
}

/// The car's Tesla account, read by the real poller into the engine.
pub struct Api {
    day: Arc<Day>,
    world: Arc<Mutex<World>>,
    streams: Streams,
    poller: Poller<MadeUpTesla, TeslaSink, Streams>,
    /// When the poller wants to run next, ms.
    due: u64,
    /// Records in a row that were not laid out as asked for, and the stream they came in.
    bad_run: (usize, u32),
}

impl Api {
    /// `stream`: Tesla's driving stream is there too. An answer comes every 10 s while the car drives.
    pub fn new(k: &Kit, day: &Arc<Day>, from: usize, location: tesla::Location, stream: bool) -> Api {
        let store = tesla::Store::new(&k.data, k.vault.clone());
        let account = tesla::Account {
            id: String::new(),
            label: "Test".into(),
            region: tesla::Region::Global,
            redirect: tesla::Redirect::App,
            added_ms: day.t0,
            version: 0,
            paused: false,
            location,
            state: tesla::AccountState::Ok,
            last_ok_ms: None,
            last_error: None,
            cars: vec![tesla::AccountCar {
                vehicle: "tv1".into(),
                tesla_id: "1001".into(),
                tesla_vehicle_id: Some("501".into()),
                vin_prefix: Some(VIN[..11].to_string()),
                vin_tag: None,
                model: Some('Y'),
                year: Some(2023),
                display_name: Some("Made-up why".into()),
                matched: Some(tesla::Match::Car { car: k.car() }),
            }],
        };
        let creds = tesla::Credentials {
            refresh: Secret::new("rt-0"),
            access: Some(Secret::new("at-0")),
            access_expires_ms: day.t0 + 30 * 86_400_000,
        };
        let id = store.add(account, &creds).unwrap().id;
        let world = Arc::new(Mutex::new(World { day: day.clone(), now: 0, limited: false, spoil: None }));
        let streams = Streams(Arc::default(), Arc::new(AtomicBool::new(stream)));
        let cadence = tesla::Cadence { driving_ms: 10_000, ..tesla::Cadence::default() };
        let sink = Arc::new(TeslaSink::new(k.engine.clone()));
        let poller = Poller::new(store, &id, MadeUpTesla(world.clone()), sink, streams.clone(), cadence).unwrap();
        Api { day: day.clone(), world, streams, poller, due: day.t(from), bad_run: (0, 0) }
    }

    /// Tesla answers 429 from now on (or no longer).
    pub fn limit(&self, on: bool) {
        self.world.lock().unwrap().limited = on;
    }

    pub fn spoil_next(&self, how: fn(&mut Value)) {
        self.world.lock().unwrap().spoil = Some(how);
    }

    /// Whether the answer to be spoilt was given.
    pub fn spoilt(&self) -> bool {
        self.world.lock().unwrap().spoil.is_none()
    }

    /// Whether the driving stream is open.
    pub fn streaming(&self) -> bool {
        self.streams.0.lock().unwrap().last().is_some_and(|tx| !tx.is_closed())
    }

    /// Runs the poller up to within second `i`, at each time it asks for.
    pub async fn run(&mut self, i: usize) {
        let end = self.day.t(i) + 700;
        loop {
            let at = self.due.min(end);
            self.world.lock().unwrap().now = at;
            self.due = self.poller.tick(at).await.expect("the account is there");
            assert!(self.due > at, "the poller moves on");
            if at == end {
                return;
            }
        }
    }

    /// Second `i` with this record in Tesla's stream, if the stream is open. As the stream's own reader does: a
    /// record not laid out as asked for is left out, and five in a row end the stream.
    pub async fn second(&mut self, i: usize, items: &[String]) {
        let (n, tx) = {
            let open = self.streams.0.lock().unwrap();
            (open.len(), open.last().filter(|tx| !tx.is_closed()).cloned())
        };
        if self.bad_run.0 != n {
            self.bad_run = (n, 0);
        }
        if let Some(tx) = tx {
            match parse_record(&self.day.line(i, items)) {
                Ok(s) => {
                    self.bad_run.1 = 0;
                    tx.send(StreamEvent::Samples(vec![s])).unwrap();
                }
                Err(_) => {
                    self.bad_run.1 += 1;
                    if self.bad_run.1 == BAD_IN_A_ROW {
                        tx.send(StreamEvent::Ended(BAD_RECORDS)).unwrap();
                    }
                }
            }
        }
        self.run(i).await;
    }
}
