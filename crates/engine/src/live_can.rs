//! The live CAN view: a car's newest values from the CAN Bridge's live stream (`POST /api/can/live`, opened with the
//! car's own upload token while its live stream is on: `web::resources::live_link`), the moment each frame was sent,
//! for the Stream Deck.
//!
//! Kept in memory only, never written anywhere: no sample, no Now, no log, no record is made of it (the car's logs,
//! uploaded as before, are its history). A server restart forgets it, and a value no frame repeated for
//! [`timeline::SampleParams::hold_ms`] is gone from it, as from a log's second. A car whose live stream is turned off
//! is let go at once ([`Engine::live_can_close`]).
//!
//! The values are made by the same table and rules a log's samples are ([`timeline::SampleBuilder`]); the bridge is
//! asked only for the messages the live values are read from ([`timeline::live_message_ids`]: none carries a
//! position), and a frame of any other message, or of the Screenmate's own bus, is dropped here unread.

use crate::{Engine, lock};
use model::{CarId, Sample};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// A car's live values are let go this long after its last frame (ms).
pub const IDLE_MS: u64 = 10 * 60_000;
/// Cars idle for [`IDLE_MS`] are let go at most this often (ms), not at each batch of frames.
const SWEEP_MS: u64 = 60_000;
/// A car's profile is looked up again after this (ms): a changed setting follows.
const OPEN_TTL_MS: u64 = 60_000;
/// The buses whose frames are read: the vehicle bus and the chassis bus (not the Screenmate's own).
const CAR_BUSES: [u8; 2] = [0, 1];
/// A frame this far ahead of the server's clock is not read (ms): its values would stay "newest" for that long.
const AHEAD_MS: u64 = 5_000;
/// Frames that come again after a pause this long (by their own times, ms) start what the stream "has carried" anew:
/// the values held from before the pause ran out, and one not sent again yet is not one the stream stopped giving.
/// (The bridge sends each message at least once a second.) What the car does, and since when, and the gear and
/// charging held for it, start anew only after a pause longer than the Overview's fresh window
/// ([`crate::Options::live_now_fresh_ms`]): through a shorter one (a tunnel) the Overview kept showing the stream, so
/// its "Driving since" stays.
const RESUME_GAP_MS: u64 = 3_000;

/// One car's live values as they stand ([`Engine::live_can_now`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveCanNow {
    /// The values as of the newest frame (`t_ms`: that frame's time).
    pub sample: Sample,
    /// When the newest frame arrived here (the server's clock, ms), and how long ago that was when this was read (by
    /// the same clock: compare freshness with this, not with another clock).
    pub arrived_ms: u64,
    pub age_ms: u64,
    /// Frames read since the server started, of this car.
    pub frames: u64,
    /// Which live values the stream has carried since it last came again after a pause
    /// ([`crate::query::now::live_seen`]): one it no longer gives is shown as none, not as an older value
    /// ([`crate::query::now::with_live`]).
    pub seen: u128,
    /// The last gear and charging-or-not the stream gave, however long ago (what the car does is judged by them when
    /// the newest values have none, as the Now keeps its last value).
    pub gear_held: Option<model::Gear>,
    pub charging_held: Option<bool>,
    /// When (frame time, ms) the car's own time to full last changed to its value now: the car gives whole minutes,
    /// so the minutes count down from there, not from each newer frame.
    pub time_to_full_since_ms: Option<u64>,
    /// When (frame time, ms) what the stream says the car does (driving, charging or neither:
    /// [`crate::query::now::live_doing`]) last changed: the Overview's "since" while the stored Now has not caught up.
    pub doing_since_ms: Option<u64>,
}

struct CarLive {
    builder: timeline::SampleBuilder,
    decoder: dbc::Decoder,
    ids: HashSet<u32>,
    now: Option<Sample>,
    seen: u128,
    gear_held: Option<model::Gear>,
    charging_held: Option<bool>,
    /// The car's own time to full and when it changed to it (frame time, ms).
    time_to_full: Option<(f64, u64)>,
    /// What the stream says the car does and when it changed to it (frame time, ms).
    doing: Option<(u8, u64)>,
    newest_us: u64,
    arrived_ms: u64,
    frames: u64,
}

impl CarLive {
    fn new(profile: dbc::Profile, now: u64) -> CarLive {
        CarLive {
            builder: timeline::SampleBuilder::new(profile, timeline::SampleParams::default()),
            decoder: dbc::Decoder::new(profile, &serde_json::Value::Null),
            ids: timeline::live_message_ids(profile).into_iter().map(|(id, _)| id).collect(),
            now: None,
            seen: 0,
            gear_held: None,
            charging_held: None,
            time_to_full: None,
            doing: None,
            newest_us: 0,
            arrived_ms: now,
            frames: 0,
        }
    }
}

/// Lets go the cars idle for [`IDLE_MS`] at `now`, but not one being read or about to be (held elsewhere: a batch of
/// its frames took it and will lock it next), whose frames would go into a view no longer in the map.
fn sweep(cars: &mut HashMap<CarId, Arc<Mutex<CarLive>>>, now: u64) {
    cars.retain(|_, c| {
        Arc::strong_count(c) > 1 || c.try_lock().map_or(true, |c| now.saturating_sub(c.arrived_ms) <= IDLE_MS)
    });
}

#[derive(Default)]
struct State {
    /// The cars opened for a live stream: (their DBC set, when looked up).
    open: HashMap<CarId, (dbc::Profile, u64)>,
    /// Each car's live view, behind a lock of its own: a car's frames are read without holding up the others'.
    cars: HashMap<CarId, Arc<Mutex<CarLive>>>,
    /// When idle cars were last let go.
    swept_ms: u64,
}

/// The engine's live CAN view ([`crate::Inner::live_can`]).
pub(crate) struct LiveCan {
    state: Mutex<State>,
    tx: broadcast::Sender<CarId>,
}

impl Default for LiveCan {
    fn default() -> Self {
        LiveCan { state: Mutex::new(State::default()), tx: broadcast::channel(256).0 }
    }
}

impl Engine {
    /// The messages a car's live view reads (`None`: no such car, or it is sold). Reads the db: call it once when
    /// a live stream opens, before [`Engine::live_can_frames`].
    pub fn live_can_open(&self, car: CarId) -> Option<Vec<(u32, bool)>> {
        let db = &self.inner.db;
        let c = db.car(car).ok().flatten()?;
        if crate::query::fleet::is_sold(self, car) {
            return None;
        }
        let profile = dbc::Profile::from_name(c.profile().dbc_name());
        let now = crate::now_ms();
        let mut st = lock(&self.inner.live_can.state);
        if st.open.get(&car).is_some_and(|(p, _)| *p != profile) {
            st.cars.remove(&car);
        }
        st.open.insert(car, (profile, now));
        Some(timeline::live_message_ids(profile))
    }

    /// Frames of a car's live stream, opened with [`Engine::live_can_open`]: read into its live values, and the car
    /// told to the live view's listeners. Memory only, never the db; quick. `false`: the car is not open (or its time
    /// ran out: open it again).
    pub fn live_can_frames(&self, car: CarId, frames: &[logfmt::Frame]) -> bool {
        let now = crate::now_ms();
        let fresh_ms = self.inner.opts.live_now_fresh_ms;
        let car_live = {
            let mut st = lock(&self.inner.live_can.state);
            let Some(&(profile, at)) = st.open.get(&car) else { return false };
            if now.saturating_sub(at) > OPEN_TTL_MS {
                st.open.remove(&car);
                return false;
            }
            // (cars idle for long let go now and then, so the map holds only cars that stream; one being read is not)
            if now.saturating_sub(st.swept_ms) >= SWEEP_MS {
                st.swept_ms = now;
                sweep(&mut st.cars, now);
            }
            st.cars.entry(car).or_insert_with(|| Arc::new(Mutex::new(CarLive::new(profile, now)))).clone()
        };
        {
            // (the car's own lock alone, never with the view's: the frames of other cars go on meanwhile)
            let mut c = lock(&car_live);
            let c = &mut *c;
            let limit_us = now.saturating_add(AHEAD_MS).saturating_mul(1000);
            let before_us = c.newest_us;
            let mut read = 0u64;
            for f in frames {
                if !CAR_BUSES.contains(&f.bus) || !c.ids.contains(&f.id) || f.time_us > limit_us {
                    continue;
                }
                // (frames of two buses can come a little out of order: an older one still sets its signal, but
                // the view's time stays the newest frame's)
                c.builder.feed(&mut c.decoder, f);
                c.newest_us = c.newest_us.max(f.time_us);
                read += 1;
            }
            // the finished seconds are a log's business: not kept here
            drop(c.builder.take());
            if read == 0 {
                return true;
            }
            c.frames += read;
            c.arrived_ms = now;
            let sample = c.builder.sample_now(c.newest_us);
            let gap_us = if before_us > 0 { c.newest_us.saturating_sub(before_us) } else { 0 };
            let resumed = gap_us > RESUME_GAP_MS.saturating_mul(1000);
            if resumed {
                c.seen = 0;
            }
            if gap_us > fresh_ms.saturating_mul(1000) {
                // (what the stream said before a pause the Overview showed as stopped is no word on now: the car may
                // have driven or charged in it, so what it does, and since when, start at the first frames after it.
                // The gear and charging held go with it, never apart: a held gear let go under a kept "since" would
                // judge the first frames without a gear as parked and start the "since" again all the same)
                c.gear_held = None;
                c.charging_held = None;
                c.doing = None;
            }
            // (the Overview's first Now of a stream that starts or comes again goes at once, and its next as the gap
            // after the one before ends: the tick is woken by each batch of frames of a car it shows, crate::live_tick)
            c.seen |= crate::query::now::live_seen(&sample);
            c.gear_held = sample.gear.or(c.gear_held);
            c.charging_held = sample.charging.or(c.charging_held);
            c.time_to_full = match (sample.extra.time_to_full_min, c.time_to_full) {
                (None, _) => None,
                (Some(m), Some((held, since))) if held == m => Some((held, since)),
                (Some(m), _) => Some((m, sample.t_ms)),
            };
            let doing = crate::query::now::live_doing(&sample, c.gear_held, c.charging_held);
            c.doing = match c.doing {
                Some((held, since)) if held == doing => Some((held, since)),
                _ => Some((doing, sample.t_ms)),
            };
            c.now = Some(sample);
        }
        let _ = self.inner.live_can.tx.send(car);
        if self.live_now_on(car) {
            self.live_tick_wake();
        }
        true
    }

    /// When a car's newest frame arrived and how long ago (ms, the server's clock), while frames came in the last
    /// [`IDLE_MS`]: [`Engine::live_can_now`]'s `arrived_ms` and `age_ms`, without its values (the Overview's tick looks
    /// at every car opted in each time frames wake it).
    pub(crate) fn live_can_arrival(&self, car: CarId) -> Option<(u64, u64)> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        c.now.as_ref()?;
        let age_ms = crate::now_ms().saturating_sub(c.arrived_ms);
        (age_ms <= IDLE_MS).then_some((c.arrived_ms, age_ms))
    }

    /// A car's live values as they stand, while frames came in the last [`IDLE_MS`].
    pub fn live_can_now(&self, car: CarId) -> Option<LiveCanNow> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        let sample = c.now.clone()?;
        let age_ms = crate::now_ms().saturating_sub(c.arrived_ms);
        (age_ms <= IDLE_MS).then_some(LiveCanNow {
            sample,
            arrived_ms: c.arrived_ms,
            age_ms,
            frames: c.frames,
            seen: c.seen,
            gear_held: c.gear_held,
            charging_held: c.charging_held,
            time_to_full_since_ms: c.time_to_full.map(|(_, since)| since),
            doing_since_ms: c.doing.map(|(_, since)| since),
        })
    }

    /// A car's live stream was turned off:
    /// its live view is let go now, not once its newest frame is old, and the view's listeners are told the car, so
    /// the Stream Deck shows the Now again at once. Its frames are not read until a stream opens it again
    /// ([`Engine::live_can_open`]). Memory only; quick.
    pub fn live_can_close(&self, car: CarId) {
        let had = {
            let mut st = lock(&self.inner.live_can.state);
            st.open.remove(&car);
            st.cars.remove(&car).is_some()
        };
        if had {
            let _ = self.inner.live_can.tx.send(car);
            // (the Overview shows the stored Now again at once, not at the next tick)
            self.live_tick_wake();
        }
    }

    /// Told the car each time its live values change (or its view is let go: [`Engine::live_can_close`]).
    pub fn live_can_subscribe(&self) -> broadcast::Receiver<CarId> {
        self.inner.live_can.tx.subscribe()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;

    pub(crate) fn kit() -> (tempfile::TempDir, Engine, CarId) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS).unwrap();
        let v = Arc::new(v);
        let db = db::Db::open(&data, v.clone(), db::Options::default()).unwrap();
        let car = db
            .create_car(model::Car {
                id: 0,
                name: "Live".into(),
                vehicle_keys: Vec::new(),
                preferred_key: None,
                vin: None,
                profile_setting: None,
                time_zone: "UTC".into(),
                time_zone_typed: Some(true),
                efficiency_wh_km: None,
                created_ms: 0,
                inputs: Default::default(),
            })
            .unwrap()
            .id;
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), crate::Options::default());
        (dir, e, car)
    }

    fn frame(time_us: u64, bus: u8, id: u32, bytes: &[u8]) -> logfmt::Frame {
        let mut data = [0u8; 64];
        data[..bytes.len()].copy_from_slice(bytes);
        logfmt::Frame { time_us, bus, id, extended: false, len: bytes.len() as u8, data }
    }

    /// 0x321 with the battery inlet at `c` °C (0..10 bits, 0.125 °C, -40).
    fn inlet(time_us: u64, bus: u8, c: f64) -> logfmt::Frame {
        let raw = ((c + 40.0) / 0.125) as u16;
        frame(time_us, bus, 0x321, &[raw as u8, (raw >> 8) as u8 & 0x03, 0, 0, 0, 0, 0, 0])
    }

    #[test]
    fn a_cars_frames_are_read_while_another_cars_are() {
        let (_dir, e, red) = kit();
        let mut blue = e.db().car(red).unwrap().unwrap();
        blue.name = "Blue".into();
        let blue = e.db().create_car(blue).unwrap().id;
        let t = crate::now_ms() * 1000;
        assert!(e.live_can_open(red).is_some() && e.live_can_open(blue).is_some());
        assert!(e.live_can_frames(red, &[inlet(t, 0, 20.0)]));
        // Red's frames being read (its view held): Blue's are read and its values given all the same
        let red_live = lock(&e.inner.live_can.state).cars.get(&red).unwrap().clone();
        let held = lock(&red_live);
        let (tx, rx) = std::sync::mpsc::channel();
        let e2 = e.clone();
        std::thread::spawn(move || {
            let read = e2.live_can_frames(blue, &[inlet(t + 1_000, 0, 25.0)]);
            tx.send((read, e2.live_can_now(blue).map(|n| n.sample.extra.battery_inlet_c))).unwrap();
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(held);
        assert_eq!(got.unwrap(), (true, Some(Some(25.0))));
        assert_eq!(e.live_can_now(red).unwrap().sample.extra.battery_inlet_c, Some(20.0));
    }

    #[test]
    fn frames_of_an_open_key_make_its_cars_live_values_in_memory_only() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() * 1000;
        assert!(!e.live_can_frames(car, &[inlet(t, 0, 20.0)]), "not open yet");
        assert!(e.live_can_open(car + 100).is_none());
        let ids = e.live_can_open(car).unwrap();
        assert!(ids.iter().any(|(id, _)| *id == 0x321));
        let mut rx = e.live_can_subscribe();
        let before = e.db().entry(car).unwrap().and_then(|x| x.summary.now);
        assert!(e.live_can_frames(car, &[inlet(t, 0, 20.0), inlet(t + 15_000, 0, 21.5)]));
        assert_eq!(rx.try_recv().unwrap(), car);
        let now = e.live_can_now(car).unwrap();
        assert_eq!(now.sample.t_ms, (t + 15_000) / 1000);
        assert_eq!(now.sample.extra.battery_inlet_c, Some(21.5));
        assert_eq!(now.frames, 2);
        // the Screenmate's own bus and messages not asked for are not read
        assert!(e.live_can_frames(car, &[inlet(t + 20_000, 3, 30.0), frame(t + 20_000, 0, 0x04F, &[1; 8])]));
        assert!(rx.try_recv().is_err());
        assert_eq!(e.live_can_now(car).unwrap().sample.extra.battery_inlet_c, Some(21.5));
        // nothing of it in the car's Now
        assert_eq!(e.db().entry(car).unwrap().and_then(|x| x.summary.now), before);
    }

    #[test]
    fn a_closed_cars_view_is_let_go_at_once_its_listeners_told_and_its_frames_not_read_until_opened_again() {
        let (_dir, e, car) = kit();
        let mut other = e.db().car(car).unwrap().unwrap();
        other.name = "Other".into();
        let other = e.db().create_car(other).unwrap().id;
        let t = crate::now_ms() * 1000;
        assert!(e.live_can_open(car).is_some() && e.live_can_open(other).is_some());
        assert!(e.live_can_frames(car, &[inlet(t, 0, 20.0)]) && e.live_can_frames(other, &[inlet(t, 0, 22.0)]));
        let mut rx = e.live_can_subscribe();
        e.live_can_close(car);
        assert_eq!(rx.try_recv().unwrap(), car, "its listeners told");
        assert!(e.live_can_now(car).is_none());
        assert_eq!(e.live_can_now(other).unwrap().sample.extra.battery_inlet_c, Some(22.0), "the other car's kept");
        // nothing to let go: nobody told
        e.live_can_close(car);
        assert!(rx.try_recv().is_err());
        assert!(!e.live_can_frames(car, &[inlet(t + 1_000, 0, 21.0)]), "open it again first");
        assert!(e.live_can_now(car).is_none());
        assert!(e.live_can_open(car).is_some());
        assert!(e.live_can_frames(car, &[inlet(t + 2_000, 0, 21.0)]));
        assert_eq!(e.live_can_now(car).unwrap().frames, 1, "a view of its own again");
    }

    #[test]
    fn the_sweep_lets_go_an_idle_car_but_not_one_a_batch_of_frames_holds() {
        let p = dbc::Profile::Tesla3Y;
        let held = Arc::new(Mutex::new(CarLive::new(p, 0)));
        let mut cars = HashMap::from([(1, held.clone()), (2, Arc::new(Mutex::new(CarLive::new(p, 0))))]);
        sweep(&mut cars, IDLE_MS + 1);
        assert!(cars.contains_key(&1), "a batch of its frames took it and has not locked it yet");
        assert!(!cars.contains_key(&2));
        drop(held);
        sweep(&mut cars, IDLE_MS + 1);
        assert!(cars.is_empty());
    }
}
