//! The live CAN view: a car's newest values from the CAN Bridge's live stream (`POST /api/can/live`, opened with the
//! car's own upload token while its live stream is on: `web::resources::live_link`), the moment each frame was sent,
//! for the Stream Deck.
//!
//! Kept in memory only, never written anywhere: no sample, no Now, no log, no record is made of it (the car's logs,
//! uploaded as before, are its history). A server restart forgets it, and a value no frame repeated for
//! [`timeline::SampleParams::hold_ms`] is gone from it, as from a log's second. A car whose live stream is turned off
//! is let go at once ([`Engine::live_can_close`]). When it last drove and its last word on an update that installs are
//! kept past that: they tell whether one does ([`crate::query::now::off_can_now`]).
//!
//! The values are made by the same table and rules a log's samples are ([`timeline::SampleBuilder`]); the bridge is
//! asked only for the messages the live values are read from ([`timeline::live_message_ids`]: none carries a
//! position), and a frame of any other message, or of the Screenmate's own bus, is dropped here unread.

use crate::{Engine, lock};
use model::{CarId, Sample};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

/// One CAN signal as the live stream gave it last ([`Engine::live_can_named`]): by its DBC name, as the CAN Bridge
/// publishes signals.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedNow {
    pub name: &'static str,
    /// Its message's DBC name.
    pub message: &'static str,
    pub unit: &'static str,
    /// The bus it came on (the interface number).
    pub bus: u8,
    pub value: f64,
    /// The DBC's name of the value (`VAL_`), if it has one.
    pub label: Option<&'static str>,
    /// Its frame's time (ms).
    pub ts_ms: u64,
}

/// A car's named live signals ([`Engine::live_can_named`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveCanNamed {
    /// Frames read since the car's live view began (it begins again after [`IDLE_MS`] without one).
    pub frames: u64,
    /// When the newest frame arrived here (the server's clock, ms) and how long ago that was.
    pub arrived_ms: u64,
    pub age_ms: u64,
    /// The newest frame's own time (ms).
    pub newest_frame_ms: u64,
    /// When the car's live view began (the server's clock, ms).
    pub began_ms: u64,
    /// The messages and signals of the car's DBC set.
    pub dbc_messages: usize,
    pub dbc_signals: usize,
    /// Every signal of the messages read, sorted by name.
    pub signals: Vec<NamedNow>,
}

/// The watched signals that show something only while it happens ([`Engine::live_can_moment`]).
pub const MOMENTARY: [&str; 2] = ["VCFRONT_hornOn", "VCFRONT_hazardLightRequest"];

/// A car's live values are let go this long after its last frame (ms).
pub const IDLE_MS: u64 = 10 * 60_000;
/// The last word of a stream that stopped is kept this long after its last frame (ms), for the Overview alone
/// ([`Engine::live_can_last`]): a log uploaded late must not put older values back over it.
pub const KEEP_MS: u64 = 24 * 3_600_000;
/// Cars idle for [`KEEP_MS`] are let go at most this often (ms), not at each batch of frames.
const SWEEP_MS: u64 = 60_000;
/// A car's profile is looked up again after this (ms): a changed setting follows.
const OPEN_TTL_MS: u64 = 60_000;
/// A log of the car's Screenmate that has just come and names another car's VIN: the Screenmate sits in that car, so
/// its live stream is not read for this long (ms). It sends a log a minute, each of which says so again.
pub(crate) const OTHER_CAR_MS: u64 = 10 * 60_000;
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
/// This many frames in a row, each this much (µs) older than the newest one read, are a sender whose clock was set
/// back: its view begins anew, as it would stand still until that clock got there again.
const SET_BACK_FRAMES: u32 = 200;
const SET_BACK_US: u64 = 60_000_000;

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
    /// ([`crate::query::now::with_live`]). Its highest bit: the stream itself saw the change `doing_since_ms` tells.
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
    /// The odometer then (km): where a drive began that the stream saw begin.
    pub doing_odometer_km: Option<f64>,
    /// The 12 V battery's cells as the stream has them ([`timeline::lv_cells::LV_NAMES`]).
    pub lv: model::Thermal,
}

/// A car's live thermal readings as they stand ([`Engine::live_can_thermal`]).
#[derive(Debug, Clone, PartialEq)]
pub struct LiveThermal {
    /// One the stream gave and no longer gives is there as none.
    pub thermal: model::Thermal,
    /// The newest frame's own time (ms).
    pub newest_frame_ms: u64,
    /// How long ago the newest frame arrived here.
    pub age_ms: u64,
    /// The readings of a computer bus that sends nothing though the stream has been up long enough to know, each with
    /// whether the stream ever had it.
    pub quiet: Vec<(&'static str, bool)>,
}

/// A watched signal as it stands ([`Engine::live_can_watched`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WatchedNow {
    pub value: f64,
    /// The frame's own time (ms).
    pub ts_ms: u64,
    /// How long ago the frame arrived here.
    pub age_ms: u64,
    /// How long after its own time the frame arrived (negative: the sender's clock is ahead).
    pub lag_ms: i64,
}

struct CarLive {
    builder: timeline::SampleBuilder,
    decoder: dbc::Decoder,
    ids: HashSet<u32>,
    /// Those of them with pages.
    paged: HashSet<u32>,
    now: Option<Sample>,
    seen: u128,
    gear_held: Option<model::Gear>,
    charging_held: Option<bool>,
    /// The car's own time to full and when it changed to it (frame time, ms).
    time_to_full: Option<(f64, u64)>,
    /// What the stream says the car does and when it changed to it (frame time, ms).
    doing: Option<(u8, u64)>,
    /// The odometer as it did, or the first one after it (km).
    doing_odometer_km: Option<f64>,
    newest_us: u64,
    /// The newest frame's time when the stream last came again after a pause ([`RESUME_GAP_MS`], µs).
    resumed_us: u64,
    /// The newest frame's time when the stream began, or came again after a pause that made the Overview show it as
    /// stopped (µs).
    began_us: u64,
    arrived_ms: u64,
    frames: u64,
    /// Frames in a row far older than the newest one ([`SET_BACK_FRAMES`]).
    old_frames: u32,
    /// Every signal of the frames read, by name, while named signals are kept ([`Engine::set_live_can_named`]).
    named: HashMap<&'static str, NamedNow>,
    /// The newest frame of each message and page, by bus ([`CarLive::newer`]): its time (µs) and its first 8 bytes.
    sent: HashMap<(u8, u32, u64), (u64, u64)>,
    /// The watched signals ([`Engine::watch_live_can`]): value, frame time and arrival (ms).
    watched: HashMap<&'static str, (f64, u64, u64)>,
    /// Of those in [`MOMENTARY`], the same of each value they had.
    moments: HashMap<(&'static str, i64), (u64, u64)>,
    began_ms: u64,
    profile: dbc::Profile,
}

/// The DBC name of a signal's value, if it has one.
fn label_of(sig: &'static dbc::Signal, value: f64) -> Option<&'static str> {
    let values = sig.values.as_ref()?;
    if sig.factor == 0.0 || !value.is_finite() {
        return None;
    }
    let raw = ((value - sig.offset) / sig.factor).round();
    values.get(&(raw as i64)).map(String::as_str)
}

impl CarLive {
    fn new(profile: dbc::Profile, now: u64) -> CarLive {
        let ids = timeline::live_message_ids(profile);
        CarLive {
            named: HashMap::new(),
            sent: HashMap::new(),
            watched: HashMap::new(),
            moments: HashMap::new(),
            began_ms: now,
            profile,
            builder: timeline::SampleBuilder::new(profile, timeline::SampleParams::default()),
            decoder: dbc::Decoder::new(profile, &serde_json::Value::Null),
            paged: ids.iter().filter(|(_, paged)| *paged).map(|(id, _)| *id).collect(),
            ids: ids.into_iter().map(|(id, _)| id).collect(),
            now: None,
            seen: 0,
            gear_held: None,
            charging_held: None,
            time_to_full: None,
            doing: None,
            doing_odometer_km: None,
            newest_us: 0,
            resumed_us: 0,
            began_us: 0,
            arrived_ms: now,
            frames: 0,
            old_frames: 0,
        }
    }

    /// Whether a frame is newer than the newest one read of its message and page on its bus, and notes it when it is.
    /// A bridge may begin a stream with the newest frame of each again, up to 10 s old with its own time, or send one
    /// late over another connection: such a frame changes nothing.
    fn newer(&mut self, f: &logfmt::Frame) -> bool {
        let data = f.payload();
        let page = match self.profile.dbc().messages.get(&f.id) {
            // (the page as the set reads it: the rest of the byte can differ)
            Some(m) if m.mux.is_some() => m.mux_value(data).unwrap_or(0.0) as u64,
            _ if self.paged.contains(&f.id) => data.first().map_or(0, |b| u64::from(*b)),
            _ => 0,
        };
        let bytes = f.data.first_chunk::<8>().map_or(0, |b| u64::from_le_bytes(*b));
        let sent = self.sent.entry((f.bus, f.id, page)).or_default();
        // (two of one time that say different things are two frames: a clock can be no finer than that)
        let newer = f.time_us > sent.0 || (f.time_us == sent.0 && bytes != sent.1);
        if newer {
            *sent = (f.time_us, bytes);
        }
        newer
    }
}

/// Lets go the cars idle for [`KEEP_MS`] at `now`, but not one being read or about to be (held elsewhere: a batch of
/// its frames took it and will lock it next), whose frames would go into a view no longer in the map.
fn sweep(cars: &mut HashMap<CarId, Arc<Mutex<CarLive>>>, now: u64) {
    cars.retain(|_, c| {
        Arc::strong_count(c) > 1 || c.try_lock().map_or(true, |c| now.saturating_sub(c.arrived_ms) <= KEEP_MS)
    });
}

#[derive(Default)]
struct State {
    /// The cars opened for a live stream: (their DBC set, when looked up).
    open: HashMap<CarId, (dbc::Profile, u64)>,
    /// Each car's live view, behind a lock of its own: a car's frames are read without holding up the others'.
    cars: HashMap<CarId, Arc<Mutex<CarLive>>>,
    /// The cars whose Screenmate is in another car, and when a log last said so ([`Engine::live_can_other_car`]).
    other: HashMap<CarId, u64>,
    /// When idle cars were last let go.
    swept_ms: u64,
    /// The cars whose every signal is kept by name too ([`Engine::set_live_can_named`]): only these pay for it.
    named: HashSet<CarId>,
    /// The cars some signals are watched of, and which ([`Engine::watch_live_can`]).
    watched: HashSet<CarId>,
    watch: &'static [&'static str],
}

/// The last word a car's stream gave of whether an update installs (its OTA bit; frame times, ms).
#[derive(Debug, Clone, Copy)]
pub(crate) struct LiveOta {
    pub on: bool,
    pub at_ms: u64,
    /// When it last was on.
    pub on_ms: Option<u64>,
}

/// The engine's live CAN view ([`crate::Inner::live_can`]).
pub(crate) struct LiveCan {
    state: Mutex<State>,
    /// When (the server's clock, ms) each car's stream last showed it driving: kept when its view is let go
    /// ([`Engine::live_drove_ms`]).
    drove: Mutex<HashMap<CarId, u64>>,
    /// Each car's stream's last word on an update that installs, kept as `drove` ([`Engine::live_ota`]).
    ota: Mutex<HashMap<CarId, LiveOta>>,
    /// The cars whose Now says that an update installs, and since when ([`Engine::live_note_install`]).
    installs: Mutex<HashMap<CarId, u64>>,
    tx: broadcast::Sender<CarId>,
}

impl Default for LiveCan {
    fn default() -> Self {
        LiveCan {
            state: Mutex::new(State::default()),
            drove: Mutex::default(),
            ota: Mutex::default(),
            installs: Mutex::default(),
            tx: broadcast::channel(256).0,
        }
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
        // (what is known of the car, read here: the frames' way reads no db)
        if let Err(e) = self.guard_begun(car) {
            tracing::debug!(car, "the car's gate not begun: {e}");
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
        let (car_live, named, watch) = {
            let mut st = lock(&self.inner.live_can.state);
            let Some(&(profile, at)) = st.open.get(&car) else { return false };
            if now.saturating_sub(at) > OPEN_TTL_MS {
                st.open.remove(&car);
                return false;
            }
            // (the stream stays open: it is read again once the logs are this car's)
            if st.other.get(&car).is_some_and(|at| now.saturating_sub(*at) < OTHER_CAR_MS) {
                return true;
            }
            // (cars idle for long let go now and then, so the map holds only cars that stream; one being read is not)
            if now.saturating_sub(st.swept_ms) >= SWEEP_MS {
                st.swept_ms = now;
                sweep(&mut st.cars, now);
            }
            let named = st.named.contains(&car);
            let watch: &[&str] = if st.watched.contains(&car) { st.watch } else { &[] };
            // (a stream that comes again after [`IDLE_MS`] begins a new view: the last word kept is for the Overview)
            let over = |c: &Arc<Mutex<CarLive>>| {
                Arc::strong_count(c) == 1 && c.try_lock().is_ok_and(|c| now.saturating_sub(c.arrived_ms) > IDLE_MS)
            };
            if st.cars.get(&car).is_some_and(over) {
                st.cars.remove(&car);
            }
            let live = st.cars.entry(car).or_insert_with(|| Arc::new(Mutex::new(CarLive::new(profile, now)))).clone();
            (live, named, watch)
        };
        let guard = self.guard(car);
        let (drives, ota) = {
            // (the car's own lock alone, never with the view's: the frames of other cars go on meanwhile)
            let mut c = lock(&car_live);
            let c = &mut *c;
            let limit_us = now.saturating_add(AHEAD_MS).saturating_mul(1000);
            let before_us = c.newest_us;
            let mut read = 0u64;
            if !named && !c.named.is_empty() {
                c.named.clear();
            }
            if watch.is_empty() && !c.watched.is_empty() {
                c.watched.clear();
                c.moments.clear();
            }
            for f in frames {
                if !CAR_BUSES.contains(&f.bus) || !c.ids.contains(&f.id) || f.time_us > limit_us {
                    continue;
                }
                // (one read already, or older than its message's newest, is as if it had not come; frames of other
                // messages and buses can come a little out of order: the view's time stays the newest frame's)
                if !c.newer(f) {
                    let set_back = f.time_us.saturating_add(SET_BACK_US) < c.newest_us;
                    c.old_frames = if set_back { c.old_frames + 1 } else { 0 };
                    if c.old_frames >= SET_BACK_FRAMES {
                        *c = CarLive { frames: c.frames, ..CarLive::new(c.profile, now) };
                    }
                    continue;
                }
                c.old_frames = 0;
                c.builder.feed(&mut c.decoder, f);
                if !watch.is_empty() {
                    let ts_ms = f.time_us / 1000;
                    for (sig, value) in c.decoder.decode(f) {
                        let name = sig.name.as_str();
                        if watch.contains(&name) && c.watched.get(name).is_none_or(|w| w.1 <= ts_ms) {
                            c.watched.insert(name, (value, ts_ms, now));
                        }
                        if watch.contains(&name) && MOMENTARY.contains(&name) {
                            c.moments.insert((name, value as i64), (ts_ms, now));
                        }
                    }
                }
                if named {
                    // (asking the decoder again about a frame gives the same answer: SampleBuilder::feed)
                    let ts_ms = f.time_us / 1000;
                    for (sig, value) in c.decoder.decode(f) {
                        if c.named.get(sig.name.as_str()).is_some_and(|n| n.ts_ms > ts_ms) {
                            continue;
                        }
                        let n = NamedNow {
                            name: sig.name.as_str(),
                            message: sig.message.as_str(),
                            unit: sig.unit.as_str(),
                            bus: f.bus,
                            value,
                            label: label_of(sig, value),
                            ts_ms,
                        };
                        c.named.insert(n.name, n);
                    }
                }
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
            let mut sample = c.builder.sample_now(c.newest_us);
            // (a value that can't be right is as if the stream had not given it: the Now's own stands, with its time.
            // A speed held back is one frame's: the one before it stands)
            let mut held_back = 0;
            let judged = lock(&guard).live(&sample);
            if !judged.clean() {
                let (said, speed) = (crate::query::now::live_seen(&sample), sample.speed_kmh);
                judged.strip(&mut sample);
                if speed.is_some() && sample.speed_kmh.is_none() {
                    sample.speed_kmh = c.now.as_ref().and_then(|n| n.speed_kmh);
                }
                held_back = said & !crate::query::now::live_seen(&sample);
            }
            let gap_us = if before_us > 0 { c.newest_us.saturating_sub(before_us) } else { 0 };
            let resumed = gap_us > RESUME_GAP_MS.saturating_mul(1000);
            if resumed {
                c.seen = 0;
                c.builder.thermal_paused(before_us, c.resumed_us);
                c.resumed_us = c.newest_us;
            }
            if before_us == 0 {
                c.began_us = c.newest_us;
            }
            if gap_us > fresh_ms.saturating_mul(1000) {
                c.began_us = c.newest_us;
                // (what the stream said before a pause the Overview showed as stopped is no word on now: the car may
                // have driven or charged in it, so what it does, and since when, start at the first frames after it.
                // The gear and charging held go with it, never apart: a held gear let go under a kept "since" would
                // judge the first frames without a gear as parked and start the "since" again all the same)
                c.gear_held = None;
                c.charging_held = None;
                c.doing = None;
                c.builder.forget_thermal(before_us);
            }
            // (the Overview's first Now of a stream that starts or comes again goes at once, and its next as the gap
            // after the one before ends: the tick is woken by each batch of frames of a car it shows, crate::live_tick)
            c.seen = (c.seen | crate::query::now::live_seen(&sample)) & !held_back;
            c.gear_held = sample.gear.or(c.gear_held);
            c.charging_held = sample.charging.or(c.charging_held);
            c.time_to_full = match (sample.extra.time_to_full_min, c.time_to_full) {
                (None, _) => None,
                (Some(m), Some((held, since))) if held == m => Some((held, since)),
                (Some(m), _) => Some((m, sample.t_ms)),
            };
            let doing = crate::query::now::live_doing(&sample, c.gear_held, c.charging_held);
            if c.doing.is_none_or(|(held, _)| held != doing) {
                c.doing = Some((doing, sample.t_ms));
                c.doing_odometer_km = None;
            }
            c.doing_odometer_km = c.doing_odometer_km.or(sample.odometer_km);
            let ota = sample.extra.update_installing.map(|on| (on, sample.t_ms));
            c.now = Some(sample);
            (doing == 1, ota)
        };
        if drives {
            self.note_live_drive(car, now);
        }
        if let Some((on, at_ms)) = ota {
            self.live_says_ota(car, on, at_ms);
        }
        let _ = self.inner.live_can.tx.send(car);
        if self.live_now_on(car) {
            self.live_tick_wake();
        } else if self.live_tick_hidden_new(car) {
            // (a car whose switch is off: its first frame after a gap has the tick send its Now as `hidden` at once)
            self.live_tick_hidden_wake();
        }
        true
    }

    /// The car's stream shows it driving at `now`: an install its Now told of since before that is over, so the list
    /// of cars reads it again and its Now is sent again, once (MQTT has nothing else of the stream).
    fn note_live_drive(&self, car: CarId, now: u64) {
        lock(&self.inner.live_can.drove).insert(car, now);
        let over = {
            let mut m = lock(&self.inner.live_can.installs);
            m.get(&car).is_some_and(|since| *since < now) && m.remove(&car).is_some()
        };
        if over {
            crate::query::now::listed_forget(self, car);
            self.live_send_ask(car);
        }
    }

    /// The car's stream says at `at_ms` whether an update installs: once that changes the list of cars reads the car
    /// again and its Now is sent again, as [`Engine::note_live_drive`] does.
    fn live_says_ota(&self, car: CarId, on: bool, at_ms: u64) {
        let changed = {
            let mut m = lock(&self.inner.live_can.ota);
            let was = m.get(&car).copied();
            let on_ms = if on { Some(at_ms) } else { was.and_then(|w| w.on_ms) };
            m.insert(car, LiveOta { on, at_ms, on_ms });
            was.is_none_or(|w| w.on != on)
        };
        if changed {
            crate::query::now::listed_forget(self, car);
            self.live_send_ask(car);
        }
    }

    /// The last word of the car's stream on an update that installs, since the server started: its logs have it later.
    pub(crate) fn live_ota(&self, car: CarId) -> Option<LiveOta> {
        lock(&self.inner.live_can.ota).get(&car).copied()
    }

    /// When the car's stream last showed it driving (the server's clock, ms), since the server started: its logs may
    /// not have the drive yet.
    pub(crate) fn live_drove_ms(&self, car: CarId) -> Option<u64> {
        lock(&self.inner.live_can.drove).get(&car).copied()
    }

    /// A Now of the car says that an update installs, since `since_ms`: a drive its stream shows ends that at once.
    pub(crate) fn live_note_install(&self, car: CarId, since_ms: u64) {
        lock(&self.inner.live_can.installs).insert(car, since_ms);
    }

    /// The cars with a live view (frames came, or a stream opened them), opted in to the Overview or not.
    pub(crate) fn live_can_cars(&self) -> Vec<CarId> {
        lock(&self.inner.live_can.state).cars.keys().copied().collect()
    }

    /// When a car's newest frame arrived and how long ago (ms, the server's clock), while frames came in the last
    /// [`IDLE_MS`]: [`Engine::live_can_now`]'s `arrived_ms` and `age_ms`, without its values (the Overview's tick looks
    /// at every car opted in each time frames wake it).
    pub fn live_can_arrival(&self, car: CarId) -> Option<(u64, u64)> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        c.now.as_ref()?;
        let age_ms = crate::now_ms().saturating_sub(c.arrived_ms);
        (age_ms <= IDLE_MS).then_some((c.arrived_ms, age_ms))
    }

    /// A car's live values as they stand, while frames came in the last [`IDLE_MS`].
    pub fn live_can_now(&self, car: CarId) -> Option<LiveCanNow> {
        self.live_can_within(car, IDLE_MS)
    }

    /// The last word of a car's live stream, however long ago it stopped (up to [`KEEP_MS`]): each value is shown with
    /// its own age, where nothing newer came since ([`crate::query::now::last_live_over`]).
    pub(crate) fn live_can_last(&self, car: CarId) -> Option<LiveCanNow> {
        self.live_can_within(car, KEEP_MS)
    }

    fn live_can_within(&self, car: CarId, max_age_ms: u64) -> Option<LiveCanNow> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        let sample = c.now.clone()?;
        let age_ms = crate::now_ms().saturating_sub(c.arrived_ms);
        // (what the first frames say the car does is no change the stream saw: each message comes at least once a
        // second, so within RESUME_GAP_MS of them the gear or the charge's word may only just have come)
        let from_us = c.began_us.saturating_add(RESUME_GAP_MS.saturating_mul(1000));
        let changed = c.doing.is_some_and(|(_, since)| since.saturating_mul(1000) >= from_us);
        (age_ms <= max_age_ms).then_some(LiveCanNow {
            sample,
            arrived_ms: c.arrived_ms,
            age_ms,
            frames: c.frames,
            seen: if changed { c.seen | crate::query::now::SEEN_DOING_CHANGED } else { c.seen },
            gear_held: c.gear_held,
            charging_held: c.charging_held,
            time_to_full_since_ms: c.time_to_full.map(|(_, since)| since),
            doing_since_ms: c.doing.map(|(_, since)| since),
            doing_odometer_km: c.doing_odometer_km,
            lv: c.builder.lv_live(c.newest_us, c.resumed_us),
        })
    }

    /// A car's live thermal readings ([`timeline::thermal`]), while frames came in the last [`IDLE_MS`].
    pub fn live_can_thermal(&self, car: CarId) -> Option<LiveThermal> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        c.now.as_ref()?;
        let age_ms = crate::now_ms().saturating_sub(c.arrived_ms);
        (age_ms <= IDLE_MS).then(|| LiveThermal {
            thermal: c.builder.thermal_live(c.newest_us, c.resumed_us),
            newest_frame_ms: c.newest_us / 1000,
            age_ms,
            quiet: c.builder.thermal_quiet(c.newest_us, c.began_us),
        })
    }

    /// The cars whose live views keep every signal by name too ([`Engine::live_can_named`]): those Sentry Mate
    /// publishes CAN topics of on its built-in MQTT broker (none: nobody pays for it). Memory only; a car taken out
    /// forgets them at its next frames.
    pub fn set_live_can_named(&self, cars: impl IntoIterator<Item = CarId>) {
        lock(&self.inner.live_can.state).named = cars.into_iter().collect();
    }

    /// A car's live signals by name (while [`Engine::set_live_can_named`] is on and frames came in the last
    /// [`IDLE_MS`]): every signal of the messages its live stream carries, as the CAN Bridge publishes them.
    pub fn live_can_named(&self, car: CarId) -> Option<LiveCanNamed> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        c.now.as_ref()?;
        let age_ms = crate::now_ms().saturating_sub(c.arrived_ms);
        if age_ms > IDLE_MS {
            return None;
        }
        let dbc = c.profile.dbc();
        let mut signals: Vec<NamedNow> = c.named.values().cloned().collect();
        signals.sort_by(|a, b| a.name.cmp(b.name));
        Some(LiveCanNamed {
            frames: c.frames,
            arrived_ms: c.arrived_ms,
            age_ms,
            newest_frame_ms: c.newest_us / 1000,
            began_ms: c.began_ms,
            dbc_messages: dbc.messages.len(),
            dbc_signals: dbc.messages.values().map(|m| m.signals.len()).sum(),
            signals,
        })
    }

    /// The cars whose live views keep the signals `names` beside their values, with when each arrived
    /// ([`Engine::live_can_watched`]): what car control confirms its commands with. Apart from
    /// [`Engine::set_live_can_named`], whose cars the MQTT topics choose. Memory only; a car taken out forgets them at
    /// its next frames.
    pub fn watch_live_can(&self, cars: impl IntoIterator<Item = CarId>, names: &'static [&'static str]) {
        let mut st = lock(&self.inner.live_can.state);
        st.watched = cars.into_iter().collect();
        st.watch = names;
    }

    /// The newest value of a watched signal ([`Engine::watch_live_can`]) that a car's live stream carried, while
    /// frames came in the last [`IDLE_MS`].
    pub fn live_can_watched(&self, car: CarId, name: &str) -> Option<WatchedNow> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        let now = crate::now_ms();
        let &(value, ts_ms, arrived) = c.watched.get(name)?;
        let age_ms = now.saturating_sub(arrived);
        let lag_ms = arrived as i64 - ts_ms as i64;
        (now.saturating_sub(c.arrived_ms) <= IDLE_MS).then_some(WatchedNow { value, ts_ms, age_ms, lag_ms })
    }

    /// The newest of the `values` that a watched signal of [`MOMENTARY`] had, though it may be at rest again: the
    /// horn sounds for less than the time between two looks.
    pub fn live_can_moment(&self, car: CarId, name: &'static str, values: &[i64]) -> Option<WatchedNow> {
        let car_live = lock(&self.inner.live_can.state).cars.get(&car)?.clone();
        let c = lock(&car_live);
        let now = crate::now_ms();
        let of = |v: &i64| c.moments.get(&(name, *v)).map(|(ts_ms, arrived)| (*arrived, *ts_ms, *v));
        let (arrived, ts_ms, v) = values.iter().filter_map(of).max()?;
        let (age_ms, lag_ms) = (now.saturating_sub(arrived), arrived as i64 - ts_ms as i64);
        (age_ms <= IDLE_MS).then_some(WatchedNow { value: v as f64, ts_ms, age_ms, lag_ms })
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
        self.live_can_gone(car, had);
    }

    /// A car's live view was let go (`had`: there was one): its listeners are told.
    fn live_can_gone(&self, car: CarId, had: bool) {
        if had {
            let _ = self.inner.live_can.tx.send(car);
            // (the Overview shows the stored Now again at once, not at the next tick)
            self.live_tick_wake();
        }
    }

    /// A log just come from the car's Screenmate names another car's VIN (it was moved there with this car's upload
    /// token): what its live stream says is that car's too, though the stream itself names no car. The view is let go and the
    /// stream not read for [`OTHER_CAR_MS`]. Memory only; quick.
    pub(crate) fn live_can_other_car(&self, car: CarId) {
        let had = {
            let mut st = lock(&self.inner.live_can.state);
            st.other.insert(car, crate::now_ms());
            st.cars.remove(&car).is_some()
        };
        lock(&self.inner.live_can.drove).remove(&car);
        lock(&self.inner.live_can.ota).remove(&car);
        self.live_can_gone(car, had);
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
        kit_with(crate::Options::default())
    }

    pub(crate) fn kit_with(opts: crate::Options) -> (tempfile::TempDir, Engine, CarId) {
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
        let e = Engine::new(db, ingest::Store::new(data.join("can"), v), opts);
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
    fn a_watched_signal_is_kept_with_its_arrival() {
        let (_dir, e, car) = kit();
        assert!(e.live_can_open(car).is_some());
        let t = crate::now_ms() * 1000;
        let mut d = dbc::Decoder::new(dbc::Profile::Tesla3Y, &serde_json::Value::Null);
        let name = d.decode(&inlet(t, 0, 20.0))[0].0.name.as_str();
        let names: &'static [&'static str] = Box::leak(Box::new([name]));
        assert!(e.live_can_frames(car, &[inlet(t, 0, 20.0)]));
        assert_eq!(e.live_can_watched(car, name), None, "not watched");
        e.watch_live_can([car], names);
        assert!(e.live_can_frames(car, &[inlet(t + 1000, 0, 25.0), inlet(t, 0, 20.0)]));
        let w = e.live_can_watched(car, name).unwrap();
        assert!(w.age_ms < 5_000 && w.ts_ms == t / 1000 + 1, "the newest frame's: {w:?}");
        assert_eq!(e.live_can_watched(car, "no such signal"), None);
        e.watch_live_can([], names);
        assert!(e.live_can_frames(car, &[inlet(t + 2000, 0, 25.0)]));
        assert_eq!(e.live_can_watched(car, name), None);
    }

    #[test]
    fn a_horn_that_is_silent_again_was_heard() {
        let (_dir, e, car) = kit();
        assert!(e.live_can_open(car).is_some());
        let horn = MOMENTARY[0];
        let dbc = dbc::Profile::Tesla3Y.dbc();
        let (id, start) = dbc
            .messages
            .iter()
            .find_map(|(id, m)| m.signals.iter().find(|s| s.name == horn).map(|s| (*id, s.start as usize)))
            .unwrap();
        let sounds = |t: u64, on: bool| {
            let mut data = [0u8; 8];
            data[start / 8] = u8::from(on) << (start % 8);
            frame(t, 0, id, &data)
        };
        let t = crate::now_ms() * 1000;
        e.watch_live_can([car], &MOMENTARY);
        assert!(e.live_can_frames(car, &[sounds(t, false)]));
        assert_eq!(e.live_can_moment(car, horn, &[1]), None);
        assert!(e.live_can_frames(car, &[sounds(t + 100_000, true), sounds(t + 200_000, false)]));
        assert_eq!(e.live_can_watched(car, horn).unwrap().value, 0.0, "silent again");
        assert_eq!(e.live_can_moment(car, horn, &[1]).unwrap().ts_ms, t / 1000 + 100);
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

    /// A cold pack's pages of 0x352 as the stream sends them, in turn: the usable % follows page 1 at once, on the
    /// Overview too; a page that stops leaves the stream with none, and the Overview with the stored Now's.
    #[test]
    fn the_usable_percent_follows_the_live_stream() {
        let (_dir, e, car) = kit();
        // (half a minute ago: none of the frames is ahead of the clock)
        let t = (crate::now_ms() - 30_000) * 1000;
        let ids = e.live_can_open(car).unwrap();
        assert!(ids.contains(&(0x352, true)), "{ids:x?}");
        // 0x292's SOCUI292 of 80 %; page 0: 75 kWh full, 60 stored; page 1: `usable` kWh
        let soc = |at: u64| frame(at, 0, 0x292, &[0, 0x80, 0x0C, 0, 0, 0, 0, 0]);
        let kwh = |v: f64| ((v / 0.02).round() as u16).to_le_bytes();
        let stored = |at: u64| {
            let (f, n) = (kwh(75.0), kwh(60.0));
            frame(at, 0, 0x352, &[0, 0, f[0], f[1], n[0], n[1], 0, 0])
        };
        let usable = |at: u64, v: f64| frame(at, 0, 0x352, &[1, 0, 0x2C, 0x01, kwh(v)[0], kwh(v)[1], 0, 0]);
        let at = |s: f64| t + (s * 1_000_000.0) as u64;
        let shown = || {
            let mut n = crate::query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
            let view = e.live_can_now(car).unwrap();
            let now = view.arrived_ms;
            crate::query::now::shown_over(&mut n, &view, None, now, 15_000, 250);
            (n.soc_pct.map(|v| v.value), n.usable_soc_pct.map(|v| (v.value, v.origin)))
        };
        assert!(e.live_can_frames(car, &[soc(at(0.0)), stored(at(0.1))]));
        assert_eq!(shown(), (Some(80.0), None), "no page 1 yet: the stored % alone");
        assert!(e.live_can_frames(car, &[usable(at(0.6), 58.86)]));
        assert_eq!(shown(), (Some(80.0), Some((78.48, model::Origin::SmoLive))));
        assert!(e.live_can_frames(car, &[soc(at(2.0)), stored(at(2.1)), usable(at(2.6), 58.80)]));
        assert_eq!(shown().1, Some((78.4, model::Origin::SmoLive)));
        // page 1 stops, page 0 goes on
        assert!(e.live_can_frames(car, &[soc(at(20.0)), stored(at(20.1))]));
        assert_eq!(shown(), (Some(80.0), None));
    }

    /// The stream of a car whose CAN gives no usable %, over a Now with the Tesla API's two figures of a minute ago:
    /// the stream's battery % stands alone, never under the API's older usable one.
    #[test]
    fn an_apis_usable_percent_does_not_stand_beside_the_live_streams_battery_percent() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() - 30_000;
        let mut read = model::Sample { t_ms: t - 60_000, soc: Some(76.0), ..model::Sample::default() };
        read.extra.usable_soc = Some(75.0);
        e.note_now_live(car, &[read], model::Input::TeslaApi).unwrap();
        let shown = || {
            let mut n = crate::query::now::now_view(&e, car, crate::query::vehicle::BuildRead::Kept).unwrap();
            if let Some(view) = e.live_can_now(car) {
                let now = view.arrived_ms;
                crate::query::now::shown_over(&mut n, &view, None, now, 15_000, 250);
            }
            (n.soc_pct.map(|v| v.value), n.usable_soc_pct.map(|v| v.value))
        };
        assert_eq!(shown(), (Some(76.0), Some(75.0)));
        e.live_can_open(car).unwrap();
        assert!(e.live_can_frames(car, &[frame(t * 1000, 0, 0x292, &[0, 0x80, 0x0C, 0, 0, 0, 0, 0])]));
        assert_eq!(shown(), (Some(80.0), None));
    }

    /// The battery % of a frame whose bits moved: the Overview keeps the % it had, never the wrong one for a moment.
    #[test]
    fn a_percent_the_car_can_t_have_come_to_never_shows() {
        let (_dir, e, car) = kit();
        let t = (crate::now_ms() - 30_000) * 1000;
        e.live_can_open(car).unwrap();
        // 0x292's SOCUI292: 80 %, and 3 % (the raw value in tenths from bit 10 on)
        let soc = |at: u64, tenths: u16| {
            let b = (tenths << 2).to_le_bytes();
            frame(at, 0, 0x292, &[0, b[0], b[1], 0, 0, 0, 0, 0])
        };
        let shown = |at: u64, tenths: u16| {
            assert!(e.live_can_frames(car, &[soc(at, tenths)]));
            e.live_can_now(car).unwrap().sample.soc
        };
        assert_eq!(shown(t, 800), Some(80.0));
        assert_eq!(shown(t + 1_000_000, 30), None, "held back");
        assert_eq!(shown(t + 2_000_000, 800), Some(80.0));
        // the same said again and again is the car's (its pack worked out again)
        for s in 3..13 {
            shown(t + s * 1_000_000, 400);
        }
        assert_eq!(shown(t + 14_000_000, 400), Some(40.0));
    }

    /// A sender whose clock was set back an hour: its view goes on by the new clock.
    #[test]
    fn a_clock_set_back_does_not_stop_the_view() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() * 1000;
        e.live_can_open(car).unwrap();
        assert!(e.live_can_frames(car, &[inlet(t, 0, 20.0)]));
        let back = t - 3_600_000_000;
        let late: Vec<logfmt::Frame> = (0..250u64).map(|i| inlet(back + i * 100_000, 0, 25.0)).collect();
        assert!(e.live_can_frames(car, &late));
        assert_eq!(e.live_can_now(car).unwrap().sample.extra.battery_inlet_c, Some(25.0));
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
    fn a_stream_whose_logs_name_another_car_is_not_read() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() * 1000;
        assert!(e.live_can_open(car).is_some());
        assert!(e.live_can_frames(car, &[inlet(t, 0, 20.0)]));
        e.live_can_other_car(car);
        assert!(e.live_can_now(car).is_none(), "the other car's values gone");
        assert!(e.live_can_frames(car, &[inlet(t + 1_000, 0, 21.0)]), "the stream stays open");
        assert!(e.live_can_now(car).is_none());
        // back in its own car: read again once no log said so for a while
        lock(&e.inner.live_can.state).other.insert(car, crate::now_ms() - OTHER_CAR_MS);
        assert!(e.live_can_frames(car, &[inlet(t + 2_000, 0, 21.0)]));
        assert_eq!(e.live_can_now(car).unwrap().sample.extra.battery_inlet_c, Some(21.0));
    }

    /// 0x332 page 0 with made-up coolest and warmest pack temperatures (Sentry Mate's DBC reads the pack's
    /// temperatures there: its 0x312 has no signals, the layout unknown on newer firmware).
    fn bricks(time_us: u64, min_c: f64, max_c: f64) -> logfmt::Frame {
        let msg = dbc::Profile::Tesla3Y.dbc().messages.get(&0x332).unwrap();
        let (bytes, _) =
            dbc::encode_message(msg, &[("BattBrickTempMin332", min_c), ("BattBrickTempMax332", max_c)]).unwrap();
        frame(time_us, 0, 0x332, &bytes)
    }

    #[test]
    fn named_signals_are_kept_only_while_asked_for_and_in_memory_only() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() * 1000;
        let ids = e.live_can_open(car).unwrap();
        assert!(ids.iter().any(|(id, _)| *id == 0x332), "the pack's temperatures are asked for");
        assert!(e.live_can_frames(car, &[bricks(t, 12.5, 18.0)]));
        assert_eq!(e.live_can_named(car).unwrap().signals, Vec::new(), "not kept while nobody asks");
        // (another car asked for: not this one)
        e.set_live_can_named([car + 1]);
        assert!(e.live_can_frames(car, &[bricks(t + 500, 12.5, 18.0)]));
        assert_eq!(e.live_can_named(car).unwrap().signals, Vec::new(), "only the cars asked for pay for it");
        e.set_live_can_named([car]);
        assert!(e.live_can_frames(car, &[bricks(t + 1_000, 12.5, 18.0), inlet(t + 1_000, 0, 20.0)]));
        let n = e.live_can_named(car).unwrap();
        let min = n.signals.iter().find(|s| s.name == "BattBrickTempMin332").unwrap();
        assert_eq!(
            (min.message, min.unit, min.bus, min.value, min.ts_ms),
            ("ID332BattBrickMinMax", "C", 0, 12.5, (t + 1_000) / 1000)
        );
        assert_eq!(n.signals.iter().find(|s| s.name == "BattBrickTempMax332").unwrap().value, 18.0);
        assert!(
            n.signals.len() > 4,
            "the inlet's signals too: {:?}",
            n.signals.iter().map(|s| s.name).collect::<Vec<_>>()
        );
        assert!(n.signals.windows(2).all(|w| w[0].name < w[1].name), "sorted by name");
        assert_eq!(n.frames, 4);
        assert!(n.dbc_messages > 100 && n.dbc_signals > n.dbc_messages);
        // an older frame does not take a newer value's place
        assert!(e.live_can_frames(car, &[bricks(t + 500, 1.0, 2.0)]));
        let min = e.live_can_named(car).unwrap().signals.into_iter().find(|s| s.name == "BattBrickTempMin332");
        assert_eq!(min.unwrap().value, 12.5);
        // turned off: forgotten at the next frames
        e.set_live_can_named([]);
        assert!(e.live_can_frames(car, &[inlet(t + 2_000, 0, 20.0)]));
        assert!(e.live_can_named(car).unwrap().signals.is_empty());
    }

    /// What Sentry USB stops heating on, by name with the DBC's value names: the gear (0x118 `DI_gear`) and the charge
    /// cable (0x25D `CP_chargeCablePresent`, `CP_chargeCableState`), made up.
    #[test]
    fn the_gear_and_the_charge_cable_are_named_with_their_value_names() {
        let (_dir, e, car) = kit();
        let t = crate::now_ms() * 1000;
        let ids = e.live_can_open(car).unwrap();
        assert!(ids.iter().any(|(id, _)| *id == 0x118) && ids.iter().any(|(id, _)| *id == 0x25D), "{ids:x?}");
        e.set_live_can_named([car]);
        let dbc = dbc::Profile::Tesla3Y.dbc();
        let enc = |id: u32, time_us: u64, values: &[(&str, f64)]| {
            frame(time_us, 0, id, &dbc::encode_message(&dbc.messages[&id], values).unwrap().0)
        };
        let named = |e: &Engine, name: &str| {
            let s = e.live_can_named(car).unwrap().signals.into_iter().find(|s| s.name == name).unwrap();
            (s.value, s.label)
        };
        assert!(e.live_can_frames(
            car,
            &[
                enc(0x118, t, &[("DI_gear", 1.0)]),
                enc(0x25D, t, &[("CP_chargeCablePresent", 1.0), ("CP_chargeCableState", 2.0)])
            ]
        ));
        assert_eq!(named(&e, "DI_gear"), (1.0, Some("DI_GEAR_P")));
        assert_eq!(named(&e, "CP_chargeCablePresent"), (1.0, Some("CABLE_PRESENT")));
        assert_eq!(named(&e, "CP_chargeCableState"), (2.0, Some("CHARGE_CABLE_CONNECTED")));
        // out of Park, unplugged
        assert!(e.live_can_frames(
            car,
            &[
                enc(0x118, t + 100_000, &[("DI_gear", 4.0)]),
                enc(0x25D, t + 100_000, &[("CP_chargeCablePresent", 0.0), ("CP_chargeCableState", 1.0)])
            ]
        ));
        assert_eq!(named(&e, "DI_gear"), (4.0, Some("DI_GEAR_D")));
        assert_eq!(named(&e, "CP_chargeCablePresent"), (0.0, Some("CABLE_NOT_PRESENT")));
        assert_eq!(named(&e, "CP_chargeCableState"), (1.0, Some("CHARGE_CABLE_NOT_CONNECTED")));
    }

    #[test]
    fn the_sweep_lets_go_an_idle_car_but_not_one_a_batch_of_frames_holds() {
        let p = dbc::Profile::Tesla3Y;
        let held = Arc::new(Mutex::new(CarLive::new(p, 0)));
        let mut cars = HashMap::from([(1, held.clone()), (2, Arc::new(Mutex::new(CarLive::new(p, 0))))]);
        sweep(&mut cars, KEEP_MS + 1);
        assert!(cars.contains_key(&1), "a batch of its frames took it and has not locked it yet");
        assert!(!cars.contains_key(&2));
        drop(held);
        sweep(&mut cars, KEEP_MS + 1);
        assert!(cars.is_empty());
    }
}
