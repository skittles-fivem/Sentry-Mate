//! One log's decoded values → [`model::Sample`] once a second.
//!
//! Each value of a sample is the last value of its signal up to the end of that second; a signal's value is held for
//! [`SampleParams::hold_ms`] after it was sent (most are sent at 1 to 100 Hz; a missed frame or two doesn't blank the
//! value, a signal that stopped does). Where several signals can give a value, the best one with a value wins, and a
//! value the car marks "not available" clears what was held. A second with no frames gives no sample.
//!
//! The second the log's first frame falls in gives no sample either: it is cut (the log started inside it, so a
//! signal sent once a second may not have come yet, and "the first signal with a value decides" could pick a worse
//! one), and the previous log already gave that second, with the whole context of its own minute.

use crate::signals::{
    BRICK_EXTREMES_MESSAGE, BRICK_VOLTAGES_MESSAGE, BrickSignals, CHARGE_STATUS, Field, KEEP_CLIMATE, Kind,
    POWER_STATE, TRAILER, Table, Wanted, charger_of, gear_of, table, wanted_by_low_id,
};
use crate::vin::VinCollector;
use model::{ChargeKind, Sample, SampleExtra, SocBasis, VinInfo};
use std::collections::BTreeMap;

/// How long values are held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SampleParams {
    /// A value is used this long after its signal was last sent (ms).
    pub hold_ms: u64,
    /// The same for a GPS position: a fix older than this isn't where the car is now.
    pub gps_hold_ms: u64,
    /// The same for the car's configuration (paint, wheels ...: 0x7FF), which is sent rarely and doesn't change.
    pub config_hold_ms: u64,
}

impl Default for SampleParams {
    fn default() -> Self {
        SampleParams { hold_ms: 5_000, gps_hold_ms: 2_000, config_hold_ms: 600_000 }
    }
}

/// A charge is "charging" by its power alone (the legacy set has no charge status) above this, kW.
const LEGACY_CHARGING_KW: f64 = 0.1;
/// An AC line current above this, while charging, says AC when no signal names the charger (A).
const AC_CURRENT_A: f64 = 0.5;
/// An AC line under this is no supply, only the onboard charger's offset (V).
const AC_MIN_V: f64 = 10.0;

/// The pack's full energy and its buffer are held this long (ms): they change over weeks, and 0x352 sends them on
/// pages of their own, so one may be a while behind the other.
const PACK_HOLD_MS: u64 = 120_000;
/// A brick's voltage is a reading between these (V): the band the battery page's brick figures use. The raw 0 and
/// 65535 the car sends where it has none are outside.
const BRICK_MIN_V: f64 = 1.0;
const BRICK_MAX_V: f64 = 5.0;
/// The last page of 0x401 (37 pages of 3 bricks).
const MAX_PAGE: f64 = 36.0;
/// A range this short (km) is too little to scale a % from.
const MIN_RANGE_KM: f64 = 10.0;

/// The battery % from the pack's energy, as the screen's figure is worked out: (energy remaining less the buffer)
/// over (full pack less the buffer). `None` when a value is missing or the three don't fit together, and for a
/// remaining energy of 0 (no reading: a frame of 0x352 whose page left it empty, not an empty pack, which still holds
/// its buffer).
pub(crate) fn soc_from_energy(remaining: Option<f64>, full: Option<f64>, buffer: Option<f64>) -> Option<f64> {
    let (rem, full, buf) = (remaining?, full?, buffer?);
    let usable = full - buf;
    if !(buf >= 0.0 && usable > 10.0 && rem > 0.0 && rem <= full * 1.05) {
        return None;
    }
    Some(((rem - buf) / usable * 100.0).clamp(0.0, 100.0))
}

/// The stored energy and the energy usable now (0x352 pages 0 and 1) are held this long (ms) for the usable %: the
/// pages come in turn, each every second or two and at times some ten seconds apart, so a page older than this has
/// stopped and is not put against the other.
const USABLE_HOLD_MS: u64 = 15_000;
/// The energy usable now may read this much (kWh) above the stored energy: rounding, and a pack that charged between
/// the two pages.
const USABLE_SLACK_KWH: f64 = 0.5;
/// The stored energy over the full pack is the car's own battery % (SOCUI292) within this (points); where it is not,
/// the car works its % out another way and the energies say nothing of a usable one.
const STORED_PCT_SLACK: f64 = 2.0;

/// The usable battery % where the car sends none of its own (`UI_uSOE`): the energy usable now
/// (`BMS_expectedEnergyRemaining`) over the full pack, which a cold pack holds below the battery % (`soc`, the stored
/// energy over the same full pack). Never above `soc`. `None` when a value is missing or 0 (no reading), or when they
/// don't fit together.
pub(crate) fn usable_from_energy(
    usable: Option<f64>,
    stored: Option<f64>,
    full: Option<f64>,
    soc: Option<f64>,
) -> Option<f64> {
    let (usable, stored, full, soc) = (usable?, stored?, full?, soc?);
    if !(full > 10.0 && usable > 0.0 && stored > 0.0 && usable <= stored + USABLE_SLACK_KWH) {
        return None;
    }
    ((stored / full * 100.0 - soc).abs() <= STORED_PCT_SLACK)
        .then(|| (usable / full * 100.0).min(soc).clamp(0.0, 100.0))
}

/// What the battery % has been so far in the log.
#[derive(Debug, Clone, Copy, Default)]
struct SocCheck {
    /// The % shown and the rated range (km) at that second: the range scales it while neither the screen's % nor the
    /// energy is there.
    anchor: Option<(f64, f64)>,
}

/// Builds the samples of one log (or of several logs of one car, fed in order). Its memory is fixed: one value per
/// wanted signal, plus the samples not taken yet.
#[derive(Debug)]
pub struct SampleBuilder {
    table: &'static Table,
    /// The table's wanted signals by 11-bit id ([`wanted_by_low_id`]).
    low: &'static [Option<&'static [Wanted]>],
    /// The DBC set the table was made from.
    dbc: &'static dbc::Dbc,
    params: SampleParams,
    /// Per wanted signal: its value as kept, and when (µs).
    slots: Vec<Option<(f64, u64)>>,
    /// Per wanted signal: when it was last sent saying it has no reading (its value not available or out of range),
    /// while that is its newest word (µs).
    no_reading: Vec<Option<u64>>,
    /// The second being filled (s since 1970), and whether it is the first one (cut, so not given).
    second: Option<u64>,
    first: bool,
    out: Vec<Sample>,
    vin: VinCollector,
    soc_check: SocCheck,
    /// The car's own layout of the Screenmate's GPS frame (0x04F on its internal bus), when one is set: read with it
    /// instead of the DBC's.
    internal_gps: Option<model::gps::GpsLayout>,
    /// Frames of the Screenmate's own GPS (0x04F on its internal bus) taken as the car's position: a log without
    /// any reads the same whatever the car's layout of that frame.
    internal_frames: u64,
    /// The pack's bricks as the log sent them: the newest voltage of each brick (0x401) and the coolest and warmest
    /// sensor (0x332), with when each was sent. Fixed memory (at most 111 bricks); the log's last sample takes it.
    bricks: model::PackBricks,
    /// The newest thermal readings ([`crate::thermal`]); the log's last sample takes them. `None` for a set without
    /// any (the legacy S/X one).
    thermal: Option<Box<crate::thermal::ThermalSlots>>,
    /// When the GPS heading last read anything but raw 0 or 1 ([`model::heading_near_north`], µs): a raw 0 or 1 is
    /// the car's heading only while it does ([`HEADING_TRUST_MS`]).
    heading_seen: Option<u64>,
    /// Since when (µs) both turn signals blink: a moment of it is the car's answer to locking, not the hazard lights
    /// ([`HAZARD_MIN_US`]).
    both_turns: Option<u64>,
}

impl SampleBuilder {
    pub fn new(profile: dbc::Profile, params: SampleParams) -> SampleBuilder {
        let table = table(profile);
        SampleBuilder {
            table,
            low: wanted_by_low_id(profile),
            dbc: profile.dbc(),
            params,
            slots: vec![None; table.cands.len()],
            no_reading: vec![None; table.cands.len()],
            second: None,
            first: true,
            out: Vec::new(),
            vin: VinCollector::new(),
            soc_check: SocCheck::default(),
            internal_gps: None,
            internal_frames: 0,
            bricks: model::PackBricks::default(),
            thermal: (profile == dbc::Profile::Tesla3Y).then(Box::default),
            heading_seen: None,
            both_turns: None,
        }
    }

    /// Whether any of the Screenmate's own GPS frames were taken as the car's position (see
    /// [`SampleBuilder::set_internal_gps`]).
    pub fn used_internal_gps(&self) -> bool {
        self.internal_frames > 0
    }

    /// Reads the Screenmate's own GPS frames (0x04F on its internal bus) with `layout` instead of the DBC's.
    pub fn set_internal_gps(&mut self, layout: Option<model::gps::GpsLayout>) {
        self.internal_gps = layout;
    }

    /// An internal-bus GPS frame read with the car's own layout: its latitude, longitude and accuracy (the DBC's
    /// accuracy field when the layout has none). Values off the globe say "no fix" (they clear what was held).
    fn internal_fix(&mut self, layout: model::gps::GpsLayout, frame: &logfmt::Frame) {
        let bytes = frame.payload();
        let lat = layout.lat.value(bytes);
        let lon = layout.lon.value(bytes);
        let whole = (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon);
        let acc = match layout.accuracy {
            Some(a) => Some(a.value(bytes)),
            None => self
                .dbc
                .messages
                .get(&frame.id)
                .and_then(|m| m.signals.iter().find(|s| s.series == "GPSAccuracy04F"))
                .and_then(|s| dbc::signal_value(bytes, s)),
        };
        let t = frame.time_us;
        for (series, v) in [
            ("GPSLatitude04F", whole.then_some(lat)),
            ("GPSLongitude04F", whole.then_some(lon)),
            ("GPSAccuracy04F", acc),
        ] {
            if let Some(cands) = self.table.by_series.get(series) {
                for &i in cands {
                    let read = v.and_then(|v| self.table.cands[i].read_unbounded(v));
                    self.put(i, read, t);
                }
            }
        }
    }

    /// A raw frame: its time counts as a second with frames, and 0x405 / 0x508 are read for the VIN.
    pub fn frame(&mut self, frame: &logfmt::Frame) {
        self.tick(frame.time_us);
        self.vin.add_frame(frame);
    }

    /// A frame nothing reads: only its second counts, as one with frames.
    pub fn second(&mut self, time_us: u64) {
        self.tick(time_us);
    }

    /// One decoded value (frame time in µs).
    pub fn signal(&mut self, time_us: u64, signal: &dbc::Signal, value: f64) {
        self.value(time_us, &signal.series, value);
    }

    /// One decoded value by series name (`dbc::Signal::series`).
    pub fn value(&mut self, time_us: u64, series: &str, value: f64) {
        self.tick(time_us);
        if let Some(cands) = self.table.by_series.get(series) {
            for &i in cands {
                let read = self.table.cands[i].read(value);
                self.put(i, read, time_us);
            }
        }
    }

    /// A frame and every value the decoder gets from it.
    pub fn feed(&mut self, decoder: &mut dbc::Decoder, frame: &logfmt::Frame) {
        self.frame(frame);
        // (asking the decoder twice about one frame gives the same answer: it only notes the frame's time)
        if frame.id == dbc::INTERNAL_MESSAGE && decoder.message(frame).is_some_and(|(_, internal)| internal) {
            self.internal_frames += 1;
            if let Some(layout) = self.internal_gps {
                self.internal_fix(layout, frame);
                return;
            }
        }
        // (read from the bytes by a table of their own: the DBC set does not name all of their messages)
        if let Some(thermal) = &mut self.thermal
            && crate::thermal::has_thermal(frame.id)
            && !frame.extended
        {
            thermal.feed(|bus| decoder.is_bus(frame.bus, bus), frame.id, frame.payload(), frame.time_us);
        }
        if !std::ptr::eq(decoder.dbc(), self.dbc) {
            // a decoder of another DBC set: by the series' names
            for (sig, v) in decoder.decode(frame) {
                self.value(frame.time_us, &sig.series, v);
            }
            return;
        }
        // only the signals a sample is made of are taken out of the frame (most messages have none)
        let Some((msg, only_internal)) = decoder.message(frame) else { return };
        // the pack's bricks: 0x401 is theirs alone, 0x332 also has wanted signals (read below)
        if !only_internal && let Some(bricks) = &self.table.bricks {
            match msg.id {
                BRICK_VOLTAGES_MESSAGE => {
                    self.brick_page(msg, bricks, frame);
                    return;
                }
                BRICK_EXTREMES_MESSAGE => self.brick_temps(msg, bricks, frame),
                _ => {}
            }
        }
        let wanted = match self.low.get(msg.id as usize) {
            Some(w) => *w,
            None => self.table.by_message.get(&msg.id).map(Vec::as_slice),
        };
        let Some(wanted) = wanted else { return };
        let bytes = frame.payload();
        let mux_value = msg.mux_value(bytes);
        let no_speed = frame.id == GPS_SPEED_MESSAGE && !is_gps_speed(bytes);
        for w in wanted {
            if (only_internal && !w.internal) || (no_speed && msg.signals[w.signal].name == GPS_SPEED) {
                continue;
            }
            if let Some(value) = msg.signals[w.signal].value_in(bytes, mux_value) {
                for &i in &w.cands {
                    let read = self.table.cands[i].read(value);
                    self.put(i, read, frame.time_us);
                }
            }
        }
    }

    /// One page of 0x401: the voltages of bricks `3 * page + 1` to `3 * page + 3`. A voltage outside what a cell can
    /// have ([`BRICK_MIN_V`] to [`BRICK_MAX_V`], which leaves out the raw 0 and 65535 the car sends for "no reading")
    /// is no reading, noted as 0 at its time (it clears what was kept, and a reading of an older log can not bring
    /// it back).
    fn brick_page(&mut self, msg: &dbc::Message, bricks: &BrickSignals, frame: &logfmt::Frame) {
        let bytes = frame.payload();
        let mux = msg.mux_value(bytes);
        let Some(page) = mux.filter(|m| m.fract() == 0.0 && (0.0..=MAX_PAGE).contains(m)) else { return };
        let t_ms = frame.time_us / 1000;
        for n in 3 * page as usize..3 * page as usize + 3 {
            let Some(signal) = bricks.by_brick.get(n).copied().flatten() else { continue };
            let Some(v) = msg.signals[signal].value_in(bytes, mux) else { continue };
            let raw = if (BRICK_MIN_V..=BRICK_MAX_V).contains(&v) { (v * 10_000.0).round() as u16 } else { 0 };
            self.bricks.set(n + 1, raw, t_ms);
        }
    }

    /// The coolest and warmest temperature sensor of the pack (0x332 page 0), with the sensors' numbers.
    fn brick_temps(&mut self, msg: &dbc::Message, bricks: &BrickSignals, frame: &logfmt::Frame) {
        let bytes = frame.payload();
        let mux = msg.mux_value(bytes);
        if mux != Some(0.0) {
            return;
        }
        let at_ms = frame.time_us / 1000;
        let read = |k: usize| {
            let raw = msg.signals[bricks.temp_signal[k]?].value_in(bytes, mux)?;
            let c = bricks.temp_cand[k].and_then(|i| self.table.cands[i].read(raw));
            let sensor = bricks.temp_signal[2 + k]
                .and_then(|i| msg.signals[i].value_in(bytes, mux))
                .filter(|n| n.fract() == 0.0 && (0.0..=15.0).contains(n))
                .map(|n| n as u8);
            Some(model::BrickTemp { c, sensor: c.and(sensor), at_ms })
        };
        let (min, max) = (read(0), read(1));
        for (kept, new) in [(&mut self.bricks.temp_min, min), (&mut self.bricks.temp_max, max)] {
            if new.is_some() && kept.is_none_or(|k| k.at_ms <= at_ms) {
                *kept = new;
            }
        }
    }

    /// The VIN, once 0x405 or 0x508 gave all of it.
    pub fn vin(&self) -> Option<&VinInfo> {
        self.vin.vin()
    }

    /// The samples of the seconds finished so far.
    pub fn take(&mut self) -> Vec<Sample> {
        std::mem::take(&mut self.out)
    }

    /// How many samples wait to be taken. (A sample is made at every change of second, so frames whose times go back
    /// and forth make one each: a caller reading untrusted input bounds this, as [`crate::read_log`] does.)
    pub fn pending(&self) -> usize {
        self.out.len()
    }

    /// Ends the log: its last second is given too.
    pub fn finish(mut self) -> (Vec<Sample>, Option<VinInfo>) {
        if let (Some(s), false) = (self.second, self.first) {
            let sample = self.sample(s);
            self.out.push(sample);
        }
        // the log's newest bricks ride on its last sample (the car's Now takes them from there)
        if !self.bricks.is_empty()
            && let Some(last) = self.out.last_mut()
        {
            last.extra.bricks = Some(Box::new(std::mem::take(&mut self.bricks)));
        }
        // and so do its newest thermal readings
        if let Some(thermal) = self.thermal.as_ref().map(|t| t.newest()).filter(|t| !t.is_empty())
            && let Some(last) = self.out.last_mut()
        {
            last.extra.thermal = Some(Box::new(thermal));
        }
        (self.out, self.vin.vin().cloned())
    }

    fn tick(&mut self, time_us: u64) {
        let sec = time_us / 1_000_000;
        match self.second {
            None => self.second = Some(sec),
            Some(s) if s != sec => {
                if !self.first {
                    let sample = self.sample(s);
                    self.out.push(sample);
                }
                self.first = false;
                self.second = Some(sec);
            }
            Some(_) => {}
        }
    }

    /// A signal's newest word, sent at `t` (µs): its value as kept, or `None` for "no reading", which clears what was
    /// held.
    fn put(&mut self, i: usize, read: Option<f64>, t: u64) {
        if read.is_some_and(|v| !model::heading_near_north(v))
            && self.table.fields[Field::Heading as usize].contains(&i)
        {
            self.heading_seen = Some(self.heading_seen.map_or(t, |s| s.max(t)));
        }
        self.slots[i] = read.map(|v| (v, t));
        self.no_reading[i] = read.is_none().then_some(t);
        let turns = [Field::TurnLeft, Field::TurnRight].map(|f| &self.table.fields[f as usize]);
        if turns.iter().any(|c| c.contains(&i)) {
            let on = |c: &Vec<usize>| c.iter().any(|&k| self.slots[k].is_some_and(|(v, _)| v >= 0.5));
            self.both_turns = turns.iter().all(|c| on(c)).then(|| self.both_turns.unwrap_or(t));
        }
    }

    /// When the [`model::CAN_READINGS`] were last sent within their hold before `end_us` (ms, by name): for a field
    /// with a value (`value`), when its best signal with one sent it; for one without, when one of its signals last
    /// said it has no reading (SNA). A field neither sent is left out.
    fn signal_times(&self, end_us: u64, readings: &[(&str, Field, Option<f64>)]) -> BTreeMap<String, u64> {
        let hold = self.params.hold_ms.saturating_mul(1000);
        let mut out = BTreeMap::new();
        for &(name, field, value) in readings {
            let t = match value {
                Some(_) => self.best_cand(field, end_us).and_then(|(_, _, i)| self.slots[i]).map(|(_, t)| t),
                None => self.table.fields[field as usize]
                    .iter()
                    .filter_map(|&i| self.no_reading[i])
                    .filter(|t| end_us.saturating_sub(*t) <= hold)
                    .max(),
            };
            if let Some(t) = t {
                out.insert(name.to_string(), t / 1000);
            }
        }
        out
    }

    /// Whether a GPS heading of raw 0 or 1 ([`model::heading_near_north`]) is a heading at `end_us`: the car sent
    /// another heading within [`HEADING_TRUST_MS`] before (it does send headings, and due north is one of them).
    fn heading_trusted(&self, end_us: u64) -> bool {
        self.heading_seen.is_some_and(|t| end_us.saturating_sub(t) <= HEADING_TRUST_MS.saturating_mul(1000))
    }

    /// A slot's value if it was sent within `hold` before `end_us`.
    fn fresh(&self, i: usize, end_us: u64, hold_us: u64) -> Option<f64> {
        let (v, t) = self.slots[i]?;
        (end_us.saturating_sub(t) <= hold_us).then_some(v)
    }

    /// The best signal of a field with a fresh value: (its value, its kind, its candidate).
    fn best_cand(&self, field: Field, end_us: u64) -> Option<(f64, Kind, usize)> {
        let hold = self.params.hold_ms.saturating_mul(1000);
        let config_hold = self.params.config_hold_ms.saturating_mul(1000);
        self.table.fields[field as usize].iter().find_map(|&i| {
            let kind = self.table.cands[i].kind;
            let hold = if kind.is_config() { config_hold } else { hold };
            self.fresh(i, end_us, hold).map(|v| (v, kind, i))
        })
    }

    /// The best signal of a field with a fresh value: (its value, its kind).
    fn best(&self, field: Field, end_us: u64) -> Option<(f64, Kind)> {
        self.best_cand(field, end_us).map(|(v, k, _)| (v, k))
    }

    /// The thermal readings as the live stream has them at `now_us`, after a pause it came again from at `resumed_us`:
    /// one it no longer sends is none ([`crate::thermal::THERMAL_HOLD_MS`]).
    pub fn thermal_live(&self, now_us: u64, resumed_us: u64) -> model::Thermal {
        self.thermal.as_ref().map(|t| t.live(now_us, resumed_us)).unwrap_or_default()
    }

    /// The 12 V battery's cells of [`SampleBuilder::thermal_live`] alone ([`crate::lv_cells::LV_NAMES`]).
    pub fn lv_live(&self, now_us: u64, resumed_us: u64) -> model::Thermal {
        let mut out = model::Thermal::default();
        if let Some(t) = &self.thermal {
            t.lv_live(now_us, resumed_us, &mut out);
        }
        out
    }

    /// The live stream came again after a pause that began at `before_us`, having last come again at `resumed_us`: a
    /// thermal reading or cell whose hold had run out by then stays none until it is sent again.
    pub fn thermal_paused(&mut self, before_us: u64, resumed_us: u64) {
        if let Some(t) = &mut self.thermal {
            t.paused(before_us, resumed_us);
        }
    }

    /// The thermal readings whose computer bus sends nothing at `now_us` on a stream that began at `began_us`, each
    /// with whether the stream ever had it.
    pub fn thermal_quiet(&self, now_us: u64, began_us: u64) -> Vec<(&'static str, bool)> {
        self.thermal.as_ref().map(|t| t.quiet(now_us, began_us)).unwrap_or_default()
    }

    /// Forgets the thermal readings sent up to `t_us`.
    pub fn forget_thermal(&mut self, t_us: u64) {
        if let Some(t) = &mut self.thermal {
            t.forget(t_us);
        }
    }

    /// The values as they stand at `time_us` (each signal's last value up to then, held as a second's sample holds
    /// it), timed to the millisecond: the live view's ([`live_message_ids`]), not a second of the log. The seconds
    /// finished so far are still made and wait in [`SampleBuilder::take`].
    pub fn sample_now(&mut self, time_us: u64) -> Sample {
        self.sample_until(time_us.saturating_add(1), time_us / 1000)
    }

    fn sample(&mut self, sec: u64) -> Sample {
        // (saturating: a frame time near the end of u64 must not overflow)
        self.sample_until(sec.saturating_add(1).saturating_mul(1_000_000), sec.saturating_mul(1000))
    }

    fn sample_until(&mut self, end_us: u64, t_ms: u64) -> Sample {
        let range_km = self.best(Field::Range, end_us).map(|(v, _)| v);
        let (soc, soc_basis) = self.soc(end_us, range_km);
        let num = |f: Field| self.best(f, end_us).map(|(v, _)| v);

        let battery_voltage_v = num(Field::BattVolts);
        let battery_current_a = num(Field::BattAmps);
        let battery_power_kw = battery_voltage_v.zip(battery_current_a).map(|(v, i)| v * i / 1000.0);

        let charger_kw = num(Field::ChargerPower);
        let charging = match self.best(Field::Charging, end_us) {
            Some((v, Kind::ChargingWhen(on))) => Some(v.round() == on),
            _ => charger_kw.map(|kw| kw > LEGACY_CHARGING_KW),
        };
        // carCalc's charging power: the pack's power, turned round, while the car says it is charging; else the
        // legacy charger's own figure
        let charge_power_kw = match charging {
            Some(false) => None,
            Some(true) if battery_power_kw.is_some() => battery_power_kw.map(|p| -p),
            _ => charger_kw,
        };

        let dc = match (num(Field::DcVolts), num(Field::DcAmps), num(Field::DcStale)) {
            (Some(v), Some(a), stale) if v > 0.0 && a > 0.0 && stale != Some(1.0) => Some((v, a)),
            _ => None,
        };
        // the AC line's figures only while something can be on it: 0 while the cable is out (the onboard charger,
        // kept awake, sends a couple of volts of offset with no supply, as with keep accessory power on), and 0 for a
        // line under 10 V (a real one is about 100-277 V). 0, not nothing, so the Now and MQTT drop to 0 rather than
        // keep the last plugged-in figure. A car plugged in with its charge complete still runs from the line: not
        // charging alone does not clear it.
        let cable_out = num(Field::Cable).is_some_and(|v| v < 0.5);
        let (ac_v, ac_a) = if cable_out {
            (Some(0.0), Some(0.0))
        } else {
            match num(Field::AcVolts) {
                Some(v) if v < AC_MIN_V => (Some(0.0), Some(0.0)),
                v => (v, num(Field::AcAmps)),
            }
        };
        let (charger_voltage_v, charger_current_a) = match dc {
            Some((v, a)) => (Some(v), Some(a)),
            None => (ac_v, ac_a),
        };
        let charge_kind = match num(Field::ChargerType) {
            Some(code) => charger_of(code),
            None if charging == Some(true) && dc.is_some() => Some(ChargeKind::Dc),
            None if charging == Some(true) && ac_a.is_some_and(|a| a > AC_CURRENT_A) => Some(ChargeKind::Ac),
            None => None,
        };

        let battery_temp_c = match (num(Field::BrickTempMax), num(Field::BrickTempMin)) {
            (Some(a), Some(b)) => Some((a + b) / 2.0),
            _ => num(Field::BattTemp),
        };

        let (lat, lon, gps_accuracy_m) = self.position(end_us);

        let tyres = self.tyres(end_us);
        let tpms_bar = tyres.bar;
        let ac_kw = ac_v.zip(ac_a).map(|(v, a)| v * a / 1000.0);
        let extra = self.extra(end_us, &tyres, (charging, battery_power_kw), ac_kw);

        let mut out = Sample {
            extra,
            t_ms,
            lat,
            lon,
            gps_accuracy_m,
            elevation_m: num(Field::Elevation),
            speed_kmh: self.speed(end_us),
            gear: num(Field::Gear).and_then(gear_of),
            odometer_km: num(Field::Odometer),
            soc,
            soc_basis,
            soc_bms: num(Field::SocBms),
            range_km,
            ideal_range_km: ideal_range(num(Field::IdealRange), range_km),
            energy_remaining_kwh: num(Field::EnergyRemaining),
            battery_voltage_v,
            battery_current_a,
            battery_power_kw,
            battery_temp_c,
            outside_temp_c: num(Field::OutsideTemp),
            inside_temp_c: num(Field::InsideTemp),
            charging,
            charge_kind,
            charge_power_kw,
            charger_voltage_v,
            charger_current_a,
            total_charge_kwh: num(Field::TotalCharge),
            total_discharge_kwh: num(Field::TotalDischarge),
            lv_voltage_v: num(Field::LvVolts),
            tpms_bar,
        };
        drop_false_zeros(&mut out);
        out
    }

    /// The car's speed, km/h. The GPS's, where the drive unit sends none, wanders by a km/h or two standing still: up to
    /// [`MOTOR_GPS_MOVING_KMH`] it is 0 unless the gear is out of P, and in P always.
    fn speed(&self, end_us: u64) -> Option<f64> {
        let (v, _, i) = self.best_cand(Field::Speed, end_us)?;
        let gps = self.table.by_series.get(GPS_SPEED).is_some_and(|g| g.contains(&i));
        let stands = match self.best(Field::Gear, end_us).and_then(|(g, _)| gear_of(g)) {
            Some(gear) => gear == model::Gear::P,
            None => !motor_moving((v, true)),
        };
        Some(if gps && stands { 0.0 } else { v })
    }

    /// The line phases an AC charge uses. The charger runs its own legs (`PCS_chgPHxEnable`) side by side on a
    /// single-phase line, so they are the line's phases only where the car says the line has three
    /// (`PCS_gridConfig`); where it says nothing, the line's own power tells, over the volts times amps of one phase
    /// (`one_kw`), and with that not known either, nothing does.
    fn phases(&self, end_us: u64, one_kw: Option<f64>) -> Option<f64> {
        let num = |f: Field| self.best(f, end_us).map(|(v, _)| v);
        let legs = [Field::PhaseA, Field::PhaseB, Field::PhaseC].map(|f| num(f).map(|v| v >= 0.5));
        if legs.iter().all(Option::is_none) {
            return None;
        }
        let on = legs.iter().filter(|p| **p == Some(true)).count() as f64;
        match num(Field::GridConfig) {
            _ if on == 0.0 => Some(0.0),
            Some(line) if line < 1.5 => Some(1.0),
            Some(_) => Some(on),
            None => crate::charges::phases_by_line(one_kw?, num(Field::AcPower)).filter(|n| (1.0..=3.0).contains(n)),
        }
    }

    /// The less frequent values. Codes are kept in the slots; the few words are made here. `ac_kw`: the AC line's
    /// volts times amps, one phase's.
    fn extra(
        &self,
        end_us: u64,
        tyres: &Tyres,
        (charging, pack_kw): (Option<bool>, Option<f64>),
        ac_kw: Option<f64>,
    ) -> SampleExtra {
        let num = |f: Field| self.best(f, end_us).map(|(v, _)| v);
        let flag = |f: Field| num(f).map(|v| v >= 0.5);
        let config = |f: Field| self.best_cand(f, end_us).map(|(v, _, i)| self.table.cands[i].label(v));
        let code = |f: Field| num(f).filter(|v| (0.0..=255.0).contains(v) && v.fract() == 0.0).map(|v| v as u8);
        let word = |f: Field, words: &[&str]| num(f).and_then(|c| words.get(c as usize)).map(|w| w.to_string());

        let hvac = num(Field::Hvac);
        let lock_flash = self.both_turns.is_some_and(|t| end_us.saturating_sub(t) < HAZARD_MIN_US);
        let (rec_front, rec_rear) = (num(Field::TireRecFront), num(Field::TireRecRear));
        let preconditioning_battery = match (flag(Field::PrecondBattery), flag(Field::BatteryHeating)) {
            (None, None) => None,
            (a, b) => Some(a == Some(true) || b == Some(true)),
        };
        let charger_phases = self.phases(end_us, ac_kw);
        // the lowest of the limits the car is told (a 0 is no limit given)
        let limit = [(Field::PilotLimit, "pilot"), (Field::CableLimit, "cable"), (Field::CarLimit, "car")]
            .into_iter()
            .filter_map(|(f, src)| num(f).filter(|a| *a > 0.0).map(|a| (a, src)))
            .min_by(|a, b| a.0.total_cmp(&b.0));

        // the CAN-only readings, with when each signal was last sent (or said it has no reading)
        let readings = [
            ("battery_inlet_c", Field::BattInletTemp),
            ("powertrain_inlet_c", Field::PtInletTemp),
            ("rear_motor_kw", Field::RearMotorPower),
            ("front_motor_kw", Field::FrontMotorPower),
            ("rear_motor_c", Field::RearMotorTemp),
            ("front_motor_c", Field::FrontMotorTemp),
            ("rear_magnet_c", Field::RearMagnetTemp),
            ("front_magnet_c", Field::FrontMagnetTemp),
            ("rear_inverter_c", Field::RearInverterTemp),
            ("front_inverter_c", Field::FrontInverterTemp),
            ("charge_pin1_c", Field::ChargePin1),
            ("charge_pin2_c", Field::ChargePin2),
            ("charge_pin3_c", Field::ChargePin3),
            ("setpoint_left_c", Field::SetpointLeft),
            ("setpoint_right_c", Field::SetpointRight),
            ("lv_dcdc_a", Field::LvDcdcAmps),
            ("lv_dcdc_v", Field::LvDcdcVolts),
            ("lv_battery_a", Field::LvBattAmps),
            ("set_speed_kph", Field::SetSpeed),
            ("speed_limit_kph", Field::SpeedLimit),
        ]
        .map(|(name, f)| (name, f, num(f)));
        let mut signal_ms = self.signal_times(end_us, &readings);
        let reading = |name: &str| readings.iter().find(|r| r.0 == name).and_then(|r| r.2);
        // the drive units' power only while the car can drive: parked, they send figures that are not the motors'
        // power ([`motor_power_reads`]); and only as far as the pack's power goes with it ([`motor_power_fits`]).
        // Their time stays: sent, saying no reading, which clears what a Now holds
        let gps_speed = self.table.by_series.get(GPS_SPEED);
        let speed: MotorSpeed =
            self.best_cand(Field::Speed, end_us).map(|(v, _, i)| (v, gps_speed.is_some_and(|g| g.contains(&i))));
        let drive_units = motor_power_reads(num(Field::Gear).and_then(gear_of), speed, charging)
            && motor_power_fits(reading("rear_motor_kw"), reading("front_motor_kw"), speed, pack_kw);
        let motor = |name: &str| reading(name).filter(|_| drive_units);
        // the speed limit in the car's own units: only once the car has said which (until then it is no reading,
        // and no SNA either)
        let speed_limit_kph = reading("speed_limit_kph")
            .and_then(|l| flag(Field::DistanceMiles).map(|mi| if mi { l * crate::units::KM_PER_MI } else { l }));
        if speed_limit_kph.is_none() && reading("speed_limit_kph").is_some() {
            signal_ms.remove("speed_limit_kph");
        }

        SampleExtra {
            signal_ms,
            paint: config(Field::Paint),
            wheels: config(Field::Wheels),
            spoiler: config(Field::Spoiler),
            roof: config(Field::Roof),
            right_hand_drive: flag(Field::RightHand),
            heading_deg: num(Field::Heading).filter(|h| !model::heading_near_north(*h) || self.heading_trusted(end_us)),
            sentry_mode: flag(Field::Sentry),
            service_mode: flag(Field::Service),
            // (of the same message: a frame too short for its bit gives none, and it counts only in service mode)
            service_mode_plus: flag(Field::ServicePlus).map(|on| on && flag(Field::Service) == Some(true)),
            display_on: flag(Field::Display),
            accessory_power: flag(Field::AccessoryPower),
            power_state: word(Field::PowerState, &POWER_STATE),
            parking_brake: flag(Field::ParkBrake),
            tow_mode: flag(Field::TowMode),
            trailer: word(Field::Trailer, &TRAILER),
            lights_on: flag(Field::TailLights),
            turn_left: flag(Field::TurnLeft).map(|on| on && !lock_flash),
            turn_right: flag(Field::TurnRight).map(|on| on && !lock_flash),
            battery_inlet_c: reading("battery_inlet_c"),
            powertrain_inlet_c: reading("powertrain_inlet_c"),
            rear_motor_kw: motor("rear_motor_kw"),
            front_motor_kw: motor("front_motor_kw"),
            rear_motor_c: reading("rear_motor_c"),
            front_motor_c: reading("front_motor_c"),
            rear_magnet_c: reading("rear_magnet_c"),
            front_magnet_c: reading("front_magnet_c"),
            rear_inverter_c: reading("rear_inverter_c"),
            front_inverter_c: reading("front_inverter_c"),
            charge_pin1_c: reading("charge_pin1_c"),
            charge_pin2_c: reading("charge_pin2_c"),
            charge_pin3_c: reading("charge_pin3_c"),
            setpoint_left_c: reading("setpoint_left_c"),
            setpoint_right_c: reading("setpoint_right_c"),
            tire_temp_c: tyres.temp_c,
            tire_battery_v: tyres.battery_v,
            lv_dcdc_a: reading("lv_dcdc_a"),
            lv_dcdc_v: reading("lv_dcdc_v"),
            lv_battery_a: reading("lv_battery_a"),
            set_speed_kph: reading("set_speed_kph"),
            speed_limit_kph,
            keep_climate: word(Field::KeepClimate, &KEEP_CLIMATE),
            door_fl: flag(Field::DoorFl),
            door_fr: flag(Field::DoorFr),
            door_rl: flag(Field::DoorRl),
            door_rr: flag(Field::DoorRr),
            trunk_open: flag(Field::Trunk),
            frunk_open: flag(Field::Frunk),
            user_present: flag(Field::UserPresent),
            // ON, PRECONDITION and the overheat protection (the fan runs) are climate on
            climate_on: hvac.map(|c| c >= 1.0),
            preconditioning_cabin: hvac.map(|c| c == 2.0),
            preconditioning_battery,
            usable_soc: self.usable_soc(end_us),
            // (the Now's own: the engine keeps a sample's estimated % there, apart from the car's figure)
            soc_estimate: None,
            plugged_in: flag(Field::Cable),
            charge_port_open: flag(Field::ChargeDoor),
            charge_status: word(Field::ChargeStatus, &CHARGE_STATUS),
            charge_limit_pct: num(Field::ChargeLimit),
            charge_current_request_a: num(Field::ChargeRequest),
            charge_current_limit_a: limit.map(|l| l.0),
            charge_limit_source: limit.map(|l| l.1.to_string()),
            charger_phases,
            charger_line_kw: num(Field::AcPower),
            time_to_full_min: num(Field::TimeToFull),
            tire_low: flag(Field::TpmsWarning)
                .or_else(|| tire_low(&tyres.bar, [rec_front, rec_rear], tyres.mapped == Some(true))),
            tire_recommended_front_bar: rec_front,
            tire_recommended_rear_bar: rec_rear,
            tires_mapped: tyres.mapped,
            energy_at_destination_kwh: num(Field::EnergyAtDest),
            navigating: flag(Field::Navigating),
            update_installing: flag(Field::Ota),
            // (0x352 comes in pages: held as the energy checks are)
            full_pack_kwh: self.series("BMS_nominalFullPackEnergy", end_us, PACK_HOLD_MS),
            buffer_kwh: self.series("BMS_energyBuffer", end_us, PACK_HOLD_MS),
            energy_to_charge_kwh: self.series("BMS_energyToChargeComplete", end_us, PACK_HOLD_MS),
            bms_state: code(Field::BmsState),
            bms_hv_state: code(Field::BmsHvState),
            bms_charge_status: code(Field::ChargeStatus),
            keep_warm: flag(Field::KeepWarm),
            battery_heating_active: flag(Field::HeatingActive),
            waste_heat_type: code(Field::WasteHeat),
            ptc_kw: match (num(Field::PtcLeft), num(Field::PtcRight), num(Field::PtcVolts)) {
                (Some(l), Some(r), Some(v)) => Some((l + r) * v / 1000.0),
                _ => None,
            },
            // (the log's last sample takes them in `finish`)
            bricks: None,
            thermal: None,
        }
    }

    /// The tyres: 0x219's four pressures when it sends any (page 5: always in wheel order), else 0x31F's, which name
    /// the wheels. Each group is read whole: a wheel of one is never filled from the other. 0x219's pages 0-3 are the
    /// four tyre sensors': their temperatures and batteries are put on the wheels by the sensors' locations
    /// ([`wheel_of_sensors`]), and are none while those do not say. 0x31F has neither.
    fn tyres(&self, end_us: u64) -> Tyres {
        let hold = self.params.hold_ms;
        // (all four at 0: the page sent empty; one flat tyre is a reading)
        let read = |bar: [Option<f64>; 4]| if bar == [Some(0.0); 4] { [None; 4] } else { bar };
        let wheels = read(WHEEL_PRESSURES.map(|n| self.series(n, end_us, hold)));
        if wheels.iter().any(Option::is_some) {
            let mut out = Tyres { bar: wheels, mapped: Some(true), ..Tyres::default() };
            // a sensor's wheel changes only when the tyres are moved: held as the car's configuration is
            let locs = SENSOR_LOCATIONS.map(|n| self.series(n, end_us, self.params.config_hold_ms));
            if let Some(wheel) = wheel_of_sensors(locs) {
                let temps = SENSOR_TEMPERATURES.map(|n| self.series(n, end_us, hold));
                let volts = SENSOR_VOLTAGES.map(|n| self.series(n, end_us, hold));
                for (sensor, w) in wheel.into_iter().enumerate() {
                    out.temp_c[w] = temps[sensor];
                    out.battery_v[w] = volts[sensor];
                }
            }
            return out;
        }
        let named = read(NAMED_PRESSURES.map(|n| self.series(n, end_us, hold)));
        Tyres { bar: named, mapped: named.iter().any(Option::is_some).then_some(true), ..Tyres::default() }
    }

    /// A slot's value by series name, if it was sent within `hold_ms` before `end_us`.
    fn series(&self, name: &str, end_us: u64, hold_ms: u64) -> Option<f64> {
        let &i = self.table.by_series.get(name)?.first()?;
        self.fresh(i, end_us, hold_ms.saturating_mul(1000))
    }

    /// The battery %, and what it rests on: the screen's figure while it is fresh, as the car's own screen shows it:
    /// the UI's own fine % (`UI_uSOE`, 0x33A, "UI fine SOC"), else the BMS's UI SOC (SOCUI292; SOCUI302 on a legacy
    /// S/X); else the % the pack's energy gives; else, where the energy is not there either, the rated range scales
    /// the last % shown. The last two are Sentry Mate's estimate ([`SocBasis::is_estimate`]), kept for what is worked
    /// out with a % (a charge's energy, the capacity, the health test): the battery % shown is never one of them (an
    /// API input's `battery_level` stands in for the screen's; see the engine's `overlay`). `UI_uSOE` goes first because it is what the screen showed where the two
    /// were checked against it: 99 on the screen after a charge to 100 % with `UI_uSOE` 99, and on a Model Y's logs
    /// SOCUI292 read about 100 % while the screen showed far less. The energy and the range never stand in for a
    /// screen figure that is there: the pack's energy is off while a battery health test measures the pack again.
    fn soc(&mut self, end_us: u64, range_km: Option<f64>) -> (Option<f64>, Option<SocBasis>) {
        let hold = self.params.hold_ms;
        let bms_ui = self.best(Field::Soc, end_us).map(|(v, _)| v);
        // (a UI_uSOE of 0 while SOCUI292 shows 5 % or more is no reading: some cars send 0x33A with it empty)
        let fine = self
            .best(Field::UsableSoc, end_us)
            .map(|(v, _)| v)
            .filter(|f| !(*f < 1.0 && bms_ui.is_some_and(|b| b >= 5.0)));
        let ui = fine.or(bms_ui);
        // the nominal energy remaining only: the expected one is what a cold pack can give, not the screen's
        let energy = soc_from_energy(
            self.series("BMS_nominalEnergyRemaining", end_us, hold),
            self.series("BMS_nominalFullPackEnergy", end_us, PACK_HOLD_MS),
            self.series("BMS_energyBuffer", end_us, PACK_HOLD_MS),
        );
        let range = range_km.filter(|r| *r >= MIN_RANGE_KM);
        let check = &mut self.soc_check;
        let (soc, basis) = match (ui, energy) {
            (Some(u), _) => (u, SocBasis::Screen),
            (None, Some(e)) => (e, SocBasis::BmsEnergy),
            (None, None) => match check.anchor.zip(range) {
                Some(((s0, r0), r)) => return (Some((s0 * r / r0).clamp(0.0, 100.0)), Some(SocBasis::RatedRange)),
                None => return (None, None),
            },
        };
        if let Some(r) = range {
            check.anchor = Some((soc, r));
        }
        (Some(soc), Some(basis))
    }

    /// The usable battery %: the car's own (`UI_uSOE`), else worked out from the pack's energies
    /// ([`usable_from_energy`]). It is never the battery % itself ([`SampleBuilder::soc`]), nor kept in the stored
    /// points: the Now's alone.
    fn usable_soc(&self, end_us: u64) -> Option<f64> {
        let soc = self.best(Field::Soc, end_us).map(|(v, _)| v);
        let own = self.best(Field::UsableSoc, end_us).map(|(v, _)| v);
        // (a UI_uSOE of 0 while the battery % is 5 or more is no reading, as in `soc`)
        own.filter(|u| !(*u < 1.0 && soc.is_some_and(|s| s >= 5.0)))
            .or_else(|| {
                usable_from_energy(
                    self.series("BMS_expectedEnergyRemaining", end_us, USABLE_HOLD_MS),
                    self.series("BMS_nominalEnergyRemaining", end_us, USABLE_HOLD_MS),
                    self.series("BMS_nominalFullPackEnergy", end_us, PACK_HOLD_MS),
                    soc,
                )
            })
            .or(own)
    }

    /// Latitude, longitude and accuracy of one message, the best with all three fresh. A position is kept only when
    /// it is plausible: on the globe, not 0,0 or a placeholder ([`crate::real_fix`]), with a known accuracy, and
    /// its latitude and longitude from the same frame (a frame cut short before the longitude leaves the one held
    /// from an earlier frame, which is not where the car is now).
    fn position(&self, end_us: u64) -> (Option<f64>, Option<f64>, Option<f64>) {
        let hold = self.params.gps_hold_ms.saturating_mul(1000);
        for &[la, lo, ac] in &self.table.gps {
            let (lat, lon, acc) =
                (self.fresh(la, end_us, hold), self.fresh(lo, end_us, hold), self.fresh(ac, end_us, hold));
            let one_frame = matches!((self.slots[la], self.slots[lo]), (Some((_, a)), Some((_, b))) if a == b);
            match (lat, lon, acc) {
                (Some(lat), Some(lon), Some(acc)) if one_frame && crate::real_fix(lat, lon) => {
                    return (Some(lat), Some(lon), Some(acc));
                }
                (_, _, Some(acc)) => return (None, None, Some(acc)),
                _ => {}
            }
        }
        (None, None, None)
    }
}

/// What a sample says of the tyres, by wheel: front left, front right, rear left, rear right.
#[derive(Debug, Default, Clone, Copy)]
struct Tyres {
    bar: [Option<f64>; 4],
    /// The pressures are the wheels' (every CAN layout read says so); `None` with no pressure.
    mapped: Option<bool>,
    temp_c: [Option<f64>; 4],
    /// The tyre sensors' own batteries, V.
    battery_v: [Option<f64>; 4],
}

/// 0x219's pressures (page 5), by wheel: front left, front right, rear left, rear right.
const WHEEL_PRESSURES: [&str; 4] =
    ["VCSEC_TPMSPressure0", "VCSEC_TPMSPressure1", "VCSEC_TPMSPressure2", "VCSEC_TPMSPressure3"];
/// 0x219's four tyre sensors (pages 0-3): the wheel each is on, its temperature and its battery.
const SENSOR_LOCATIONS: [&str; 4] =
    ["VCSEC_TPMSLocation0", "VCSEC_TPMSLocation1", "VCSEC_TPMSLocation2", "VCSEC_TPMSLocation3"];
const SENSOR_TEMPERATURES: [&str; 4] =
    ["VCSEC_TPMSTemperature0", "VCSEC_TPMSTemperature1", "VCSEC_TPMSTemperature2", "VCSEC_TPMSTemperature3"];
const SENSOR_VOLTAGES: [&str; 4] =
    ["VCSEC_TPMSBatVoltage0", "VCSEC_TPMSBatVoltage1", "VCSEC_TPMSBatVoltage2", "VCSEC_TPMSBatVoltage3"];
/// 0x31F's pressures (chassis bus; the legacy set's too), by wheel: front left, front right, rear left, rear right.
const NAMED_PRESSURES: [&str; 4] = ["TPMSFLpressure31F", "TPMSFRpressure31F", "TPMSRLpressure31F", "TPMSRRpressure31F"];

/// [`SENSOR_LOCATIONS`]' word for a sensor whose wheel the car does not know (after the tyres were changed or moved,
/// until it has learned them).
const LOCATION_UNKNOWN: f64 = 4.0;

/// The wheel (0 front left, 1 front right, 2 rear left, 3 rear right) of each of 0x219's four tyre sensors: what
/// their locations say when they name each wheel once; the sensors' own order when the car says it knows none of the
/// four (it shows sensor 0's pressure as the front left's then, and so on); else `None`: a location not sent yet,
/// doubled, or unknown beside known ones says nothing sure of any.
fn wheel_of_sensors(locs: [Option<f64>; 4]) -> Option<[usize; 4]> {
    if locs == [Some(LOCATION_UNKNOWN); 4] {
        return Some([0, 1, 2, 3]);
    }
    let mut wheel = [0usize; 4];
    let mut seen = [false; 4];
    for (sensor, loc) in locs.into_iter().enumerate() {
        let l = loc?;
        if !(0.0..=3.0).contains(&l) || l.fract() != 0.0 {
            return None;
        }
        let w = l as usize;
        if seen[w] {
            return None;
        }
        seen[w] = true;
        wheel[sensor] = w;
    }
    Some(wheel)
}

/// How long a heading other than raw 0 or 1 ([`model::heading_near_north`]) vouches for one of those (ms).
/// Some cars send `UI_gpsVehicleHeading` (0x3D9) only as raw 0 or 1 (0° or 0.0078°: the field's low bits, never a
/// heading), or all bits set (past 360°, no reading), driving or parked: none of it is a heading, and a raw 1 must not
/// vouch for the 0s. A car that does send headings sends many (a real one changes with every bend, and the GPS's own
/// noise moves it while the car is slow), so a raw 0 or 1 among them is due north. Whether the car moves says
/// nothing here: the cars that send only 0 and 1 send them while driving too. A car standing pointed due north since
/// before this long reads no heading rather than a heading that may be no reading: a raw 0 or 1 its Now holds goes
/// at the car's next sample without a heading (any other heading, a few tenths of a degree either side of north too,
/// is a heading from the first and held as before).
pub(crate) const HEADING_TRUST_MS: u64 = 600_000;

/// A drive unit speed (`DI_vehicleSpeed`) above this (km/h) is the car moving, for the drive units' power.
const MOTOR_MOVING_KMH: f64 = 1.0;

/// The chassis bus's message with the GPS speed, and the signal.
const GPS_SPEED_MESSAGE: u32 = 0x3D9;
const GPS_SPEED: &str = "UI_gpsVehicleSpeed";

/// Whether a 0x3D9 is the message the DBC set describes, with the GPS speed in bytes 3 and 4. On newer software the car
/// sends two signed figures of 28 and 29 bits there: a few units standing still, so bytes 5 and 6 are both 0x00 or both
/// 0xFF (every one over weeks of one Model Y's logs, parked and driving), and bytes 3 and 4 read as any speed up to 255
/// km/h. The described message has the speed limit's offset in byte 5, 0 km/h of it 0x1E.
fn is_gps_speed(bytes: &[u8]) -> bool {
    !matches!(bytes, [_, _, _, _, _, 0x00, 0x00, ..] | [_, _, _, _, _, 0xFF, 0xFF, ..])
}

/// Both turn signals blinking for less than this (µs) are the car's flash as it locks or unlocks (0.2 to 1.2 s), not the
/// hazard lights: a stream that stops in the middle of one would leave them on.
const HAZARD_MIN_US: u64 = 2_000_000;

/// A GPS speed (`UI_gpsVehicleSpeed`) above this (km/h) is the car moving, for the drive units' power: the GPS reads a
/// km/h or so standing still.
const MOTOR_GPS_MOVING_KMH: f64 = 5.0;

/// Standing still, the drive units' power is a reading when the two together are within this (kW) of 0 (holding the
/// car, while the pack may give more to the heating or the air conditioning) or of the pack's power (the second of a
/// launch, the drive unit speed still 0 and the pack giving the motors their power).
const MOTOR_STANDING_SLACK_KW: f64 = 15.0;

/// Moving, or the speed not known, the drive units' power is a reading unless the two together are further than this
/// (kW) from the pack's power, or [`MOTOR_MOVING_SLACK_FRACTION`] of it if more: the pack's power is the motors' plus
/// the heating, the air conditioning and the 12 V system, and its frames are not sent at the same instant.
const MOTOR_MOVING_SLACK_KW: f64 = 25.0;

/// See [`MOTOR_MOVING_SLACK_KW`].
const MOTOR_MOVING_SLACK_FRACTION: f64 = 0.3;

/// The car's speed for the drive units' power: km/h, and whether it is the GPS's (no drive unit speed sent).
pub(crate) type MotorSpeed = Option<(f64, bool)>;

/// Whether the car moves by `speed`: past [`MOTOR_MOVING_KMH`] by the drive unit's speed, past
/// [`MOTOR_GPS_MOVING_KMH`] by the GPS's.
fn motor_moving(speed: (f64, bool)) -> bool {
    let (kmh, gps) = speed;
    kmh.abs() > if gps { MOTOR_GPS_MOVING_KMH } else { MOTOR_MOVING_KMH }
}

/// Whether the drive units' power (`RearPower266`, `FrontPower2E5`) is a reading: while the car can drive, in D, R or
/// N; with no gear known, while it moves (a GPS speed of a km/h or two alone is no moving) and no charge is going on
/// (the Now's own rule for driving: a car that charges and shows a km/h or two stands still). In P it is not: the
/// inverters stay awake for other work while the car is parked (heating the pack while it charges, the high voltage
/// up), and send figures that are not the motors' power. Driving, the power and the regeneration are kept as they are.
pub(crate) fn motor_power_reads(gear: Option<model::Gear>, speed: MotorSpeed, charging: Option<bool>) -> bool {
    match gear {
        Some(model::Gear::D | model::Gear::R | model::Gear::N) => true,
        Some(model::Gear::P) => false,
        None => charging != Some(true) && speed.is_some_and(motor_moving),
    }
}

/// Whether the drive units' power (`rear`, `front`, kW) can be the motors' by the pack's (`pack_kw`). The motors take
/// their power from the pack, so the two together are never far above what it gives. A figure that does not go with
/// it is not the motors' power: the hundreds of kW the drive units' frames read standing still under a wrong layout,
/// or, on a firmware that still sends the power at bit 0, the other fields bits 41-51 hold there (excess heat, power
/// limit), which no pack's power follows.
///
/// Standing still: within [`MOTOR_STANDING_SLACK_KW`] of 0, both drive units (holding the car, whatever the pack gives
/// the heating), or of the pack's power (the second of a launch, before the drive unit speed moves off 0). The pack's
/// not known, only near 0: a launch's second goes, rather than a wrong layout's figure shown standing in D.
///
/// Moving, or the speed not known: within [`MOTOR_MOVING_SLACK_KW`] of the pack's power, or
/// [`MOTOR_MOVING_SLACK_FRACTION`] of it if more. The pack's not known, it is a reading as before.
pub(crate) fn motor_power_fits(rear: Option<f64>, front: Option<f64>, speed: MotorSpeed, pack_kw: Option<f64>) -> bool {
    if rear.is_none() && front.is_none() {
        return true;
    }
    let (r, f) = (rear.unwrap_or(0.0), front.unwrap_or(0.0));
    let with_pack = |slack: f64| pack_kw.is_some_and(|p| (r + f - p).abs() <= slack);
    if speed.is_none_or(motor_moving) {
        pack_kw.is_none_or(|p| (r + f - p).abs() <= MOTOR_MOVING_SLACK_KW.max(MOTOR_MOVING_SLACK_FRACTION * p.abs()))
    } else {
        r.abs() + f.abs() <= MOTOR_STANDING_SLACK_KW || with_pack(MOTOR_STANDING_SLACK_KW)
    }
}

/// A tyre low, when the car's own warning isn't there: [`model::tyre_low`] against the recommended pressures
/// (front, rear), each tyre against its own axle's when the pressures are in wheel order, else against the lower of
/// the two (no false alarm while which wheel each slot is is not known).
fn tire_low(bar: &[Option<f64>; 4], recommended: [Option<f64>; 2], mapped: bool) -> Option<bool> {
    model::tyre_low(bar, recommended, mapped)
}

/// The local TeslaMate's samples (in time order) without the battery % it had sent before: TeslaMate sends a value
/// only when it changes, and before rules-8 every sample made for another value carried its last battery % (and
/// usable %) with the new time, so a figure hours old could stand over the car's newer one. A % the same as the one
/// before it in the stream is no new reading and is left out ([`crate::RULES_VERSION`] 8).
/// The values the live view reads: every value of the car's Overview and of the Stream Deck's keys that is read on the
/// CAN bus, never a position (no latitude, longitude, accuracy or elevation: [`live_message_ids`] leaves out every
/// message that carries one), and not the car's configuration (paint, wheels, ...), its bricks' voltages (0x401: the
/// battery's own page, not the Overview's) or its software (but whether an update installs).
const LIVE_FIELDS: &[Field] = &[
    // driving, the pack, the temperatures and the 12 V system
    Field::Speed,
    Field::Gear,
    Field::Odometer,
    Field::Soc,
    Field::SocBms,
    Field::UsableSoc,
    Field::Range,
    Field::IdealRange,
    Field::EnergyRemaining,
    Field::BattVolts,
    Field::BattAmps,
    Field::BrickTempMax,
    Field::BrickTempMin,
    Field::BattTemp,
    Field::OutsideTemp,
    Field::InsideTemp,
    Field::LvVolts,
    Field::BattInletTemp,
    Field::PtInletTemp,
    Field::RearMotorPower,
    Field::FrontMotorPower,
    Field::RearMotorTemp,
    Field::FrontMotorTemp,
    Field::RearMagnetTemp,
    Field::FrontMagnetTemp,
    Field::RearInverterTemp,
    Field::FrontInverterTemp,
    Field::LvDcdcAmps,
    Field::LvDcdcVolts,
    Field::LvBattAmps,
    Field::SetSpeed,
    Field::SpeedLimit,
    Field::DistanceMiles,
    // charging
    Field::Charging,
    Field::ChargerType,
    Field::ChargerPower,
    Field::AcVolts,
    Field::AcAmps,
    Field::DcVolts,
    Field::DcAmps,
    Field::DcStale,
    Field::ChargeStatus,
    Field::ChargeLimit,
    Field::TimeToFull,
    Field::EnergyToCharge,
    Field::Cable,
    Field::ChargeDoor,
    Field::PhaseA,
    Field::PhaseB,
    Field::PhaseC,
    Field::GridConfig,
    Field::PilotLimit,
    Field::CableLimit,
    Field::CarLimit,
    Field::ChargePin1,
    Field::ChargePin2,
    Field::ChargePin3,
    // the tyres (0x219's pages carry each slot's wheel and the recommended pressures too)
    Field::Tire0,
    Field::Tire1,
    Field::Tire2,
    Field::Tire3,
    Field::TireTemp0,
    Field::TireTemp1,
    Field::TireTemp2,
    Field::TireTemp3,
    Field::TireVolt0,
    Field::TireVolt1,
    Field::TireVolt2,
    Field::TireVolt3,
    Field::TireLoc0,
    Field::TireLoc1,
    Field::TireLoc2,
    Field::TireLoc3,
    Field::TireRecFront,
    Field::TireRecRear,
    Field::TpmsWarning,
    // doors, climate and modes
    Field::DoorFl,
    Field::DoorFr,
    Field::DoorRl,
    Field::DoorRr,
    Field::Trunk,
    Field::Frunk,
    Field::Sentry,
    Field::Service,
    Field::ServicePlus,
    Field::Display,
    Field::UserPresent,
    Field::KeepClimate,
    Field::Hvac,
    Field::SetpointLeft,
    Field::SetpointRight,
    Field::PrecondBattery,
    Field::BatteryHeating,
    Field::KeepWarm,
    Field::AccessoryPower,
    Field::PowerState,
    Field::ParkBrake,
    Field::TowMode,
    Field::Trailer,
    Field::TailLights,
    Field::TurnLeft,
    Field::TurnRight,
    Field::Ota,
];
/// The bridge is asked for at most this many messages ([`live_message_ids`]): it sends each one at least once a
/// second (and as its bytes change, at most every 100 ms), so the stream's load grows with their number.
pub const MAX_LIVE_MESSAGES: usize = 72;
/// Series the battery % and the usable % are worked out from besides their fields ([`SampleBuilder::soc`],
/// [`SampleBuilder::usable_soc`]): all of 0x352.
const LIVE_SERIES: &[&str] =
    &["BMS_nominalEnergyRemaining", "BMS_expectedEnergyRemaining", "BMS_nominalFullPackEnergy", "BMS_energyBuffer"];

/// The CAN messages the live view reads (the thermal readings', [`crate::thermal`], among them), by id, sorted, each
/// with whether it has pages (a multiplexer): what the CAN Bridge is asked to stream live, at most
/// [`MAX_LIVE_MESSAGES`]. None of them carries a position or an elevation (a message with one is left out whatever
/// else it carries).
pub fn live_message_ids(profile: dbc::Profile) -> Vec<(u32, bool)> {
    let t = table(profile);
    let mut wanted: std::collections::HashSet<usize> =
        LIVE_FIELDS.iter().flat_map(|f| t.fields[*f as usize].iter().copied()).collect();
    for s in LIVE_SERIES {
        wanted.extend(t.by_series.get(s).into_iter().flatten().copied());
    }
    // (a position: latitude, longitude and accuracy, and the elevation; the heading 0x3D9 carries beside the speed
    // and the speed limit is read into the live sample, never shown from it)
    let gps: std::collections::HashSet<usize> =
        t.gps.iter().flatten().copied().chain(t.fields[Field::Elevation as usize].iter().copied()).collect();
    let dbc = profile.dbc();
    let mut out: std::collections::BTreeMap<u32, bool> = t
        .by_message
        .iter()
        .filter(|(_, ws)| ws.iter().any(|w| !w.internal && w.cands.iter().any(|c| wanted.contains(c))))
        .filter(|(_, ws)| !ws.iter().any(|w| w.internal || w.cands.iter().any(|c| gps.contains(c))))
        .map(|(id, _)| (*id, dbc.messages.get(id).is_some_and(|m| m.mux.is_some())))
        .collect();
    if profile == dbc::Profile::Tesla3Y {
        for (id, paged) in crate::thermal::thermal_ids() {
            *out.entry(id).or_insert(false) |= paged;
        }
    }
    out.into_iter().collect()
}

pub fn drop_carried_soc(points: &mut [Sample]) {
    drop_carried_soc_after(points, None, None);
}

/// [`drop_carried_soc`] of points that follow a stored % (`soc`) and usable % (`usable`): the newest of each before
/// them in the stream, so the first of them is judged as in a longer read.
pub fn drop_carried_soc_after(points: &mut [Sample], soc: Option<f64>, usable: Option<f64>) {
    let (mut soc, mut usable) = (soc, usable);
    for p in points {
        if p.soc.is_some() {
            if p.soc == soc {
                p.soc = None;
            } else {
                soc = p.soc;
            }
        }
        if p.extra.usable_soc.is_some() {
            if p.extra.usable_soc == usable {
                p.extra.usable_soc = None;
            } else {
                usable = p.extra.usable_soc;
            }
        }
    }
}

/// The figures a local TeslaMate's samples repeat ([`drop_repeated`]), by the names of a [`Sample`]'s fields.
pub const REPEATED: [&str; 3] = ["odometer_km", "range_km", "ideal_range_km"];

/// Takes out of the local TeslaMate's `points` (by time) an odometer or range that is the last one it sent again.
/// TeslaMate sends a value only when it changes, and each sample made for another value has them all, so one with the
/// time of a sample may be hours old, and would stand over what another input read since. The samples of a car in use
/// (in gear, moving or charging) keep theirs: a drive and a charge start and end at them. `last`: the newest of each
/// ([`REPEATED`]) stored before the points, so the first of them is judged as in a longer read.
pub fn drop_repeated(points: &mut [Sample], mut last: [Option<f64>; 3]) {
    for p in points {
        let in_use = p.charging == Some(true)
            || p.gear.is_some_and(|g| g != model::Gear::P)
            || p.speed_kmh.is_some_and(|v| v > 0.0);
        for (v, last) in [&mut p.odometer_km, &mut p.range_km, &mut p.ideal_range_km].into_iter().zip(&mut last) {
            if v.is_none() {
                continue;
            }
            if v == last && !in_use {
                *v = None;
            } else {
                *last = *v;
            }
        }
    }
}

/// A battery %, a range or an energy of exactly 0 beside another figure that says the pack is far from empty is no
/// reading (a message sent before the screen or the pack has worked its figure out, at a wake-up or as the car goes
/// to sleep), so none of them is kept: a chart would draw the car empty, and carry that through the night. A %
/// of 0 beside a range of 10 km or more or an energy of 8 kWh or more; a range of 0 beside 3 % or more; an energy of 0.
pub fn drop_false_zeros(s: &mut Sample) {
    let range_says = s.range_km.is_some_and(|r| r >= 10.0) || s.energy_remaining_kwh.is_some_and(|e| e >= 8.0);
    if s.soc == Some(0.0) && range_says {
        s.soc = None;
        s.soc_basis = None;
    }
    if s.soc_bms == Some(0.0) && range_says {
        s.soc_bms = None;
    }
    let soc_says = s.soc.or(s.soc_bms).is_some_and(|p| p >= 3.0);
    if s.range_km == Some(0.0) && soc_says {
        s.range_km = None;
    }
    if s.ideal_range_km == Some(0.0) && soc_says {
        s.ideal_range_km = None;
    }
    if s.energy_remaining_kwh == Some(0.0) {
        s.energy_remaining_kwh = None;
    }
}

/// The ideal range over the rated range a car can have: the ideal range is the rated one or up to about half again
/// (most builds name the same figure for both). A frame's ideal range may not be one at all, so the ideal range is
/// kept only beside a rated range it can go with: [`ideal_range`]. (The Model 3/Y set's `UI_idealRange`, about two
/// and a half times the rated range on a Model Y and a wrapping counter on the cars checked, is not read at all.)
pub const IDEAL_OVER_RATED: std::ops::RangeInclusive<f64> = 0.8..=1.5;

/// The ideal range (km), when it can be one beside the rated range ([`IDEAL_OVER_RATED`]; within 15 km of it while
/// both are short, where the ratio means little). Without a rated range to hold it against, none.
pub fn ideal_range(ideal_km: Option<f64>, rated_km: Option<f64>) -> Option<f64> {
    let (ideal, rated) = (ideal_km?, rated_km?);
    let fits = if rated < 30.0 { (ideal - rated).abs() <= 15.0 } else { IDEAL_OVER_RATED.contains(&(ideal / rated)) };
    fits.then_some(ideal)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use model::Gear;

    const T0: u64 = 1_767_225_600_000_000; // 2026-01-01T00:00:00Z, µs

    fn at(s: f64) -> u64 {
        T0 + (s * 1e6) as u64
    }

    #[test]
    fn what_a_waking_car_sends_empty_is_no_reading() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        let all = |b: &mut SampleBuilder, s: f64, v: [f64; 3]| {
            b.value(at(s), "DI_vehicleSpeed", v[0]);
            b.value(at(s), "UI_odometer", v[1]);
            for n in WHEEL_PRESSURES {
                b.value(at(s), n, v[2]);
            }
        };
        b.value(at(0.5), "DI_vehicleSpeed", -40.0);
        all(&mut b, 1.1, [-40.0, 0.0, 0.0]);
        b.value(at(1.2), "Odometer3B6", 40_000.0);
        all(&mut b, 2.1, [-6.0, 40_000.0, 2.9]);
        b.value(at(2.2), WHEEL_PRESSURES[3], 0.0);
        b.value(at(3.1), "DI_vehicleSpeed", 0.0);
        let (v, _) = b.finish();
        assert_eq!((v[0].speed_kmh, v[0].odometer_km, v[0].tpms_bar), (None, Some(40_000.0), [None; 4]));
        assert_eq!(v[1].speed_kmh, Some(-6.0), "slowly backwards");
        assert_eq!(v[1].tpms_bar, [Some(2.9), Some(2.9), Some(2.9), Some(0.0)], "one flat tyre");
    }

    #[test]
    fn one_sample_a_second_with_the_last_values_and_the_first_cut_second_left_out() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.6), "DI_vehicleSpeed", 10.0);
        b.value(at(1.1), "DI_vehicleSpeed", 20.0);
        b.value(at(1.2), "DI_gear", 4.0);
        b.value(at(1.9), "DI_vehicleSpeed", 30.0);
        b.value(at(2.5), "DI_vehicleSpeed", 40.0);
        // nothing in second 3
        b.value(at(4.2), "DI_vehicleSpeed", 50.0);
        let (s, vin) = b.finish();
        assert!(vin.is_none());
        let t: Vec<u64> = s.iter().map(|x| (x.t_ms - T0 / 1000) / 1000).collect();
        assert_eq!(t, vec![1, 2, 4], "second 0 is cut, second 3 had no frames");
        assert_eq!(s[0].speed_kmh, Some(30.0));
        assert_eq!(s[0].gear, Some(Gear::D));
        assert_eq!(s[1].speed_kmh, Some(40.0));
        assert_eq!(s[2].speed_kmh, Some(50.0));
        assert_eq!(s[2].gear, Some(Gear::D), "held");
    }

    #[test]
    fn the_ac_lines_offset_with_the_cable_out_reads_0_volts() {
        // (cable: 2 connected, 1 not connected; volts, amps): the AC volts and amps the sample keeps
        let line = |cable: Option<f64>, v: f64, a: f64| {
            let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
            for t in [0.5, 1.5] {
                b.value(at(t), "BMS_uiChargeStatus", 0.0);
                b.value(at(t), "ChargeLineVoltage264", v);
                b.value(at(t), "ChargeLineCurrent264", a);
                if let Some(c) = cable {
                    b.value(at(t), "CP_chargeCableState", c);
                }
            }
            let (s, _) = b.finish();
            assert_eq!(s[0].charging, Some(false));
            (s[0].charger_voltage_v, s[0].charger_current_a)
        };
        // unplugged, the charger kept awake (keep accessory power on): its 2 V offset is no line, read as 0 so the
        // Now drops to 0 rather than keeping the last plugged-in figure
        assert_eq!(line(Some(1.0), 2.0, 0.0), (Some(0.0), Some(0.0)));
        // the cable not known: still no line under 10 V
        assert_eq!(line(None, 2.0, 0.3), (Some(0.0), Some(0.0)));
        // unplugged, whatever the figure
        assert_eq!(line(Some(1.0), 230.0, 0.4), (Some(0.0), Some(0.0)));
        // plugged in with the charge complete, or the cable not known: the car runs from the line
        assert_eq!(line(Some(2.0), 230.0, 0.4), (Some(230.0), Some(0.4)));
        assert_eq!(line(None, 240.0, 3.0), (Some(240.0), Some(3.0)));
    }

    #[test]
    fn the_screen_percent_is_the_uis_own_fine_figure_and_the_packs_energy_never_stands_in_for_it() {
        // after a battery health test's charge to 100 %: the screen shows 99 (UI_uSOE 99); SOCUI292 reads 100 and the
        // pack's energy over the full pack it is measuring again gives 93
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for s in 0..4 {
            let t = s as f64 + 0.5;
            b.value(at(t), "SOCUI292", 100.0);
            b.value(at(t), "UI_uSOE", 99.0);
            b.value(at(t), "BMS_nominalEnergyRemaining", 72.75);
            b.value(at(t), "BMS_nominalFullPackEnergy", 78.0);
            b.value(at(t), "BMS_energyBuffer", 3.0);
        }
        let (s, _) = b.finish();
        assert_eq!(soc_from_energy(Some(72.75), Some(78.0), Some(3.0)), Some(93.0));
        for x in &s {
            assert_eq!((x.soc, x.soc_basis), (Some(99.0), Some(SocBasis::Screen)));
            // the same figure as usable: no "usable" line under the gauge
            assert_eq!(x.extra.usable_soc, x.soc);
        }
        // a car that sends no UI_uSOE, or one of 0 under a SOCUI292 well above it: SOCUI292
        for fine in [None, Some(0.0)] {
            let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
            for t in [0.5, 1.5] {
                b.value(at(t), "SOCUI292", 71.0);
                if let Some(f) = fine {
                    b.value(at(t), "UI_uSOE", f);
                }
            }
            let (s, _) = b.finish();
            assert_eq!(s[0].soc, Some(71.0), "UI_uSOE {fine:?}");
        }
    }

    #[test]
    fn values_are_held_a_while_then_dropped_and_not_available_clears_them() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.5), "SOCUI292", 50.0);
        b.value(at(1.5), "SOCUI292", 71.0);
        b.value(at(1.5), "DI_gear", 1.0);
        for s in 2..10 {
            b.value(at(s as f64 + 0.5), "DI_vehicleSpeed", 0.0);
            if s == 3 {
                b.value(at(3.6), "DI_gear", 7.0); // DI_GEAR_SNA
            }
        }
        let (s, _) = b.finish();
        let soc: Vec<Option<f64>> = s.iter().map(|x| x.soc).collect();
        // sent at 1.5 s: held through the second that ends 5 s later (6.0 ≤ 1.5 + 5 is false at 7.0)
        assert_eq!(soc, vec![Some(71.0), Some(71.0), Some(71.0), Some(71.0), Some(71.0), None, None, None, None]);
        assert_eq!(s[1].gear, Some(Gear::P));
        assert_eq!(s[2].gear, None, "SNA clears the held gear");
    }

    #[test]
    fn the_first_signal_with_a_value_decides_charging() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.1), "PCS_hvChargeStatus", 2.0); // PCS_CHARGE_ENABLED
        b.value(at(1.1), "PCS_hvChargeStatus", 2.0);
        b.value(at(2.1), "BMS_uiChargeStatus", 4.0); // BMS_CHARGE_COMPLETE
        b.value(at(3.1), "BMS_uiChargeStatus", 3.0); // BMS_CHARGING
        b.value(at(3.1), "BattVoltage132", 400.0);
        b.value(at(3.1), "SmoothBattCurrent132", -25.0);
        let (s, _) = b.finish();
        assert_eq!(s[0].charging, Some(true), "only PCS says");
        assert_eq!(s[1].charging, Some(false), "BMS says complete: it decides");
        assert_eq!(s[2].charging, Some(true));
        assert_eq!(s[2].battery_power_kw, Some(-10.0), "into the pack");
        assert_eq!(s[2].charge_power_kw, Some(10.0));
    }

    #[test]
    fn positions_need_an_accuracy_and_are_not_zero_zero() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.2), "DI_gear", 1.0);
        let fix = |b: &mut SampleBuilder, s: f64, lat: f64, lon: f64, acc: Option<f64>| {
            b.value(at(s), "GPSLatitude04F", lat);
            b.value(at(s), "GPSLongitude04F", lon);
            if let Some(a) = acc {
                b.value(at(s), "GPSAccuracy04F", a);
            }
        };
        fix(&mut b, 1.2, 10.5, 20.25, Some(3.0));
        fix(&mut b, 2.2, 0.0, 0.0, Some(3.0));
        fix(&mut b, 3.2, 10.5, 20.25, Some(3.0));
        b.value(at(4.2), "DI_gear", 1.0);
        b.value(at(5.2), "DI_gear", 1.0);
        fix(&mut b, 6.2, 10.5, 20.25, Some(25.4)); // all bits set: no fix
        let (s, _) = b.finish();
        assert_eq!((s[0].lat, s[0].lon, s[0].gps_accuracy_m), (Some(10.5), Some(20.25), Some(3.0)));
        assert_eq!((s[1].lat, s[1].gps_accuracy_m), (None, Some(3.0)), "0,0 is no position");
        assert_eq!(s[3].lat, Some(10.5), "held for a missed frame");
        assert_eq!(s[4].lat, None, "a fix is held 2 s at most");
        assert_eq!((s[5].lat, s[5].gps_accuracy_m), (None, None));
    }

    #[test]
    fn the_screenmates_gps_frame_is_read_with_the_cars_own_layout_when_it_has_one() {
        // a made-up internal-bus 0x04F: latitude 10.5 where the DBC has it, longitude -20.25 as 29 bits at bit 27
        // (not where the DBC reads it), accuracy where the DBC has it
        let side = serde_json::json!({ "bus": { "can0": "chassis", "can3": "screenmate-internal" } });
        let enc = |v: f64, w: u32| ((v * 1e6).round() as i64).rem_euclid(1i64 << w) as u64;
        let word = enc(10.5, 27) | (enc(-20.25, 29) << 27) | (15u64 << 57);
        let mut data = [0u8; 64];
        data[..8].copy_from_slice(&word.to_le_bytes());
        let frame = |s: u64| logfmt::Frame {
            time_us: s * 1_000_000 + 200_000,
            bus: 3,
            id: 0x04F,
            extended: false,
            len: 8,
            data,
        };
        let run = |layout: Option<model::gps::GpsLayout>| {
            let mut d = dbc::Decoder::new(dbc::Profile::Tesla3Y, &side);
            let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
            b.set_internal_gps(layout);
            for s in 0..4 {
                b.feed(&mut d, &frame(s));
            }
            b.finish().0
        };
        let own: model::gps::GpsLayout = "lat 0|27@1- (1e-6,0); lon 27|29@1- (1e-6,0)".parse().unwrap();
        let s = run(Some(own));
        let x = s.iter().find(|x| x.lat.is_some()).expect("a fix");
        assert!((x.lat.unwrap() - 10.5).abs() < 1e-9 && (x.lon.unwrap() + 20.25).abs() < 1e-9, "{x:?}");
        assert_eq!(x.gps_accuracy_m, Some(3.0), "the DBC's accuracy field");
        // the DBC's layout reads another longitude from the same frame
        let s = run(None);
        assert!(s.iter().filter_map(|x| x.lon).all(|l| (l + 20.25).abs() > 1.0), "{s:?}");
        // any scale and offset (a line `sentry-mate gps-layout` fitted): the longitude 28 bits at bit 28, made up as
        // half a percent more degrees per step and an offset of no power of two of them
        let (scale, offset): (f64, f64) = (1.005e-6, 3.1234567);
        let lon = ((-20.25 - offset) / scale).round() as i64;
        let word = enc(10.5, 28) | ((lon.rem_euclid(1i64 << 28) as u64) << 28) | (15u64 << 57);
        let mut lined_data = data;
        lined_data[..8].copy_from_slice(&word.to_le_bytes());
        let frame = |s: u64| logfmt::Frame { data: lined_data, ..frame(s) };
        let lined: model::gps::GpsLayout = "lat 0|28@1- (1e-6,0); lon 28|28@1- (1.005e-6,3.1234567)".parse().unwrap();
        assert_eq!((lined.lon.scale, lined.lon.offset), (scale, offset));
        let mut d = dbc::Decoder::new(dbc::Profile::Tesla3Y, &side);
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.set_internal_gps(Some(lined));
        for s in 0..4 {
            b.feed(&mut d, &frame(s));
        }
        let s = b.finish().0;
        let x = s.iter().find(|x| x.lat.is_some()).expect("a fix");
        assert!((x.lat.unwrap() - 10.5).abs() < 1e-9 && (x.lon.unwrap() + 20.25).abs() < 1e-6, "{x:?}");
    }

    #[test]
    fn a_position_is_one_frames_latitude_and_longitude_and_never_a_placeholder() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.2), "DI_gear", 1.0);
        // a whole fix, then a frame that gave only a new latitude (its longitude cut off)
        b.value(at(1.2), "GPSLatitude04F", 10.5);
        b.value(at(1.2), "GPSLongitude04F", 20.25);
        b.value(at(1.2), "GPSAccuracy04F", 3.0);
        b.value(at(2.2), "GPSLatitude04F", 10.6);
        b.value(at(2.2), "GPSAccuracy04F", 3.0);
        // the 28-bit field's lowest value as the longitude: a placeholder
        b.value(at(3.2), "GPSLatitude04F", 10.6);
        b.value(at(3.2), "GPSLongitude04F", -134.217728);
        b.value(at(3.2), "GPSAccuracy04F", 3.0);
        b.value(at(4.2), "GPSLatitude04F", 10.7);
        b.value(at(4.2), "GPSLongitude04F", 20.3);
        b.value(at(4.2), "GPSAccuracy04F", 3.0);
        let (s, _) = b.finish();
        assert_eq!((s[0].lat, s[0].lon), (Some(10.5), Some(20.25)));
        assert_eq!((s[1].lat, s[1].lon), (None, None), "a new latitude is never paired with an old longitude");
        assert_eq!((s[2].lat, s[2].lon), (None, None), "a placeholder is no position");
        assert_eq!((s[3].lat, s[3].lon), (Some(10.7), Some(20.3)));
    }

    #[test]
    fn charger_kind_from_the_charge_port_or_from_what_flows() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.5), "BMS_uiChargeStatus", 3.0);
        b.value(at(1.5), "BMS_uiChargeStatus", 3.0);
        b.value(at(1.5), "CP_evseOutputDcVoltage", 380.0);
        b.value(at(1.5), "CP_evseOutputDcCurrent", 300.0);
        b.value(at(1.5), "CP_evseOutputDcCurrentStale", 0.0);
        b.value(at(2.5), "CP_evseChargeType", 2.0); // AC_CHARGER_PRESENT wins over the physical guess
        let (s, _) = b.finish();
        assert_eq!(s[0].charge_kind, Some(ChargeKind::Dc));
        assert_eq!((s[0].charger_voltage_v, s[0].charger_current_a), (Some(380.0), Some(300.0)));
        assert_eq!(s[1].charge_kind, Some(ChargeKind::Ac));
    }

    #[test]
    fn a_frame_time_at_the_end_of_u64_does_not_overflow() {
        // (a crafted line "(18446744073709.551615) can0 ..." parses to u64::MAX µs)
        let mut b = SampleBuilder::new(
            dbc::Profile::Tesla3Y,
            SampleParams { hold_ms: u64::MAX, gps_hold_ms: u64::MAX, config_hold_ms: u64::MAX },
        );
        b.value(5_000_000, "SOCUI292", 50.0);
        b.value(u64::MAX, "SOCUI292", 60.0);
        b.value(u64::MAX - 1, "GPSAccuracy04F", 3.0);
        b.value(7_000_000, "SOCUI292", 70.0);
        let (s, _) = b.finish();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].soc, Some(60.0));
    }

    /// A Model Y's pack on made-up figures: 78 kWh full, 3 kWh buffer (75 usable), `pct` % of it left.
    fn pack(b: &mut SampleBuilder, t: f64, pct: f64, pages: bool) {
        b.value(at(t), "BMS_nominalEnergyRemaining", 3.0 + 0.75 * pct);
        if pages {
            b.value(at(t), "BMS_nominalFullPackEnergy", 78.0);
            b.value(at(t), "BMS_energyBuffer", 3.0);
        }
    }

    #[test]
    fn the_values_the_battery_health_test_is_told_by_are_kept_in_the_sample() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.1), "DI_gear", 1.0); // (the first second is cut)
        b.value(at(1.1), "BMS_nominalFullPackEnergy", 78.2);
        b.value(at(1.1), "BMS_state", 8.0);
        b.value(at(1.1), "BMS_hvState", 6.0);
        b.value(at(1.1), "BMS_uiChargeStatus", 4.0);
        b.value(at(1.1), "BMS_keepWarmRequest", 1.0);
        b.value(at(1.1), "PTC_leftCurrentHV", 6.0);
        b.value(at(1.1), "PTC_rightCurrentHV", 4.0);
        b.value(at(1.1), "PTC_voltageHV", 400.0);
        b.value(at(2.1), "BMS_state", 9.0); // BMS_SNA: not available
        let (s, _) = b.finish();
        let x = &s[0].extra;
        assert_eq!(x.full_pack_kwh, Some(78.2));
        assert_eq!((x.bms_state, x.bms_hv_state, x.bms_charge_status), (Some(8), Some(6), Some(4)));
        assert_eq!(x.charge_status.as_deref(), Some("complete"));
        assert_eq!(x.keep_warm, Some(true));
        assert_eq!(x.ptc_kw, Some(4.0));
        assert_eq!(s.get(1).and_then(|y| y.extra.bms_state), None, "SNA clears it");
    }

    fn socs(s: &[Sample]) -> Vec<(Option<f64>, Option<SocBasis>)> {
        s.iter().map(|x| (x.soc.map(|v| (v * 10.0).round() / 10.0), x.soc_basis)).collect()
    }

    #[test]
    fn the_battery_percent_from_the_pack_energy() {
        assert_eq!(soc_from_energy(Some(56.25), Some(78.0), Some(3.0)), Some(71.0));
        assert_eq!(
            soc_from_energy(Some(2.0), Some(78.0), Some(3.0)),
            Some(0.0),
            "inside the buffer: 0 %, only ever the last fallback (the screen's % and an API's `battery_level` come first)"
        );
        assert_eq!(soc_from_energy(Some(0.0), Some(78.0), Some(3.0)), None, "0 left: no reading, not 0 %");
        assert_eq!(soc_from_energy(Some(56.25), Some(78.0), None), None, "no buffer: not worked out");
        assert_eq!(soc_from_energy(Some(90.0), Some(78.0), Some(3.0)), None, "more left than the pack holds");
        assert_eq!(soc_from_energy(Some(5.0), Some(12.0), Some(3.0)), None, "too small a pack to be one");
    }

    #[test]
    fn the_screen_percent_is_shown_even_where_the_computed_one_is_inside_the_buffer() {
        // the pack's energy is inside the buffer (computed 0 %), the screen's % (SOCUI292) reads 4.7
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for k in 0..3 {
            let t = k as f64 + 0.5;
            b.value(at(t), "SOCUI292", 4.7);
            b.value(at(t), "SOCave292", 1.0);
            b.value(at(t), "BMS_nominalEnergyRemaining", 2.0);
            b.value(at(t), "BMS_nominalFullPackEnergy", 78.0);
            b.value(at(t), "BMS_energyBuffer", 3.0);
        }
        let (s, _) = b.finish();
        assert_eq!(socs(&s)[0], (Some(4.7), Some(SocBasis::Screen)));
        assert_eq!(s[0].soc_bms, Some(1.0), "the BMS's own figure is kept as it is");
    }

    #[test]
    fn the_screen_percent_wins_over_the_pack_energy_and_the_stuck_ui_soc_is_not_read() {
        // 0x33A's UI_SOC stays at 71 % while the pack takes energy (a Model Y's logs): not used; SOCUI292 rises
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for k in 0..4 {
            let t = k as f64 + 0.5;
            b.value(at(t), "UI_SOC", 71.0);
            b.value(at(t), "SOCUI292", 71.0 + 2.0 * k as f64);
            pack(&mut b, t, 70.0, true);
        }
        let (s, _) = b.finish();
        let got: Vec<_> = socs(&s).into_iter().map(|(v, b)| (v.unwrap(), b.unwrap())).collect();
        assert_eq!(got, vec![(73.0, SocBasis::Screen), (75.0, SocBasis::Screen), (77.0, SocBasis::Screen)]);
    }

    #[test]
    fn without_the_screen_percent_the_pack_energy_gives_it_and_a_stuck_ui_soc_does_not() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for k in 0..3 {
            let t = k as f64 + 0.5;
            b.value(at(t), "UI_SOC", 71.0);
            pack(&mut b, t, 50.0, true);
        }
        let (s, _) = b.finish();
        assert!(socs(&s).iter().all(|x| *x == (Some(50.0), Some(SocBasis::BmsEnergy))), "{:?}", socs(&s));
    }

    #[test]
    fn the_local_teslamates_battery_level_sent_again_is_no_new_reading() {
        // stored before rules-8: TeslaMate sent 80 % once, and each sample made later for another value carried it
        // with its own time; the car's figure (CAN, another API) had gone on to 99 %
        let at = |t: u64, soc: Option<f64>, usable: Option<f64>, odo: f64| {
            let mut s = Sample { t_ms: t, soc, odometer_km: Some(odo), ..Sample::default() };
            s.extra.usable_soc = usable;
            s
        };
        let mut pts = vec![
            at(1_000, Some(80.0), Some(79.0), 100.0),
            at(3_600_000, Some(80.0), Some(79.0), 100.0),
            at(7_200_000, Some(80.0), Some(79.0), 101.0),
            at(7_201_000, Some(81.0), Some(79.0), 101.0),
            at(7_202_000, None, None, 101.0),
            at(7_203_000, Some(80.0), Some(78.0), 101.0),
        ];
        drop_carried_soc(&mut pts);
        let socs: Vec<Option<f64>> = pts.iter().map(|p| p.soc).collect();
        assert_eq!(socs, [Some(80.0), None, None, Some(81.0), None, Some(80.0)]);
        let usable: Vec<Option<f64>> = pts.iter().map(|p| p.extra.usable_soc).collect();
        assert_eq!(usable, [Some(79.0), None, None, None, None, Some(78.0)]);
        // the other values are kept
        assert!(pts.iter().all(|p| p.odometer_km.is_some()));
        // a read that starts after the % stored before it: its first sample is judged as in a longer read
        let mut day = vec![at(90_000_000, Some(81.0), Some(79.0), 102.0), at(90_001_000, Some(82.0), None, 102.0)];
        drop_carried_soc_after(&mut day, Some(81.0), Some(78.0));
        assert_eq!((day[0].soc, day[0].extra.usable_soc, day[1].soc), (None, Some(79.0), Some(82.0)));
    }

    #[test]
    fn an_odometer_or_a_range_the_local_teslamate_sent_again_is_no_new_reading() {
        let at = |t_ms: u64, range: f64, odo: f64| Sample {
            t_ms,
            range_km: Some(range),
            odometer_km: Some(odo),
            ..Sample::default()
        };
        let charging = |t_ms: u64, range: f64, odo: f64| Sample { charging: Some(true), ..at(t_ms, range, odo) };
        let mut pts = vec![
            at(1_000, 300.0, 100.0),
            // sent for another value, hours later
            at(3_600_000, 300.0, 100.0),
            at(7_200_000, 299.0, 100.0),
            // a charge starts at the range it was
            charging(7_300_000, 299.0, 100.0),
            charging(7_400_000, 310.0, 100.0),
            at(7_500_000, 310.0, 100.0),
        ];
        let figures = |p: &[Sample]| p.iter().map(|p| (p.range_km, p.odometer_km)).collect::<Vec<_>>();
        let whole = {
            let mut p = pts.clone();
            drop_repeated(&mut p, [None; 3]);
            figures(&p)
        };
        let odo = Some(100.0);
        let want = [
            (Some(300.0), odo),
            (None, None),
            (Some(299.0), None),
            (Some(299.0), odo),
            (Some(310.0), odo),
            (None, None),
        ];
        assert_eq!(whole, want);
        // a read that starts later, with the newest stored before it, is judged the same
        drop_repeated(&mut pts[1..], [odo, Some(300.0), None]);
        assert_eq!(figures(&pts[1..]), want[1..]);
    }

    #[test]
    fn a_zero_beside_a_figure_that_says_otherwise_is_no_reading() {
        // the car's 0 % (SOCUI292) in the first messages after a wake-up, beside a rated range of 200 mi: no %
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for t in [0.5, 1.5] {
            b.value(at(t), "SOCUI292", 0.0);
            b.value(at(t), "UI_Range", 200.0);
        }
        let (s, _) = b.finish();
        assert_eq!((s[0].soc, s[0].soc_basis), (None, None), "{:?}", s[0]);
        assert!(s[0].range_km.is_some());
        // a pack whose energy reads 0: no % from it, and no energy
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for t in [0.5, 1.5] {
            b.value(at(t), "SOCUI292", 64.0);
            b.value(at(t), "UI_Range", 200.0);
            b.value(at(t), "BMS_nominalEnergyRemaining", 0.0);
            b.value(at(t), "BMS_nominalFullPackEnergy", 70.0);
            b.value(at(t), "BMS_energyBuffer", 3.0);
        }
        let (s, _) = b.finish();
        assert_eq!((s[0].soc, s[0].soc_basis, s[0].energy_remaining_kwh), (Some(64.0), Some(SocBasis::Screen), None));
        // a range of 0 beside 64 %: no range; a car really at 0 % with no range keeps both
        let mut x = Sample { soc: Some(64.0), range_km: Some(0.0), ideal_range_km: Some(0.0), ..Sample::default() };
        drop_false_zeros(&mut x);
        assert_eq!((x.soc, x.range_km, x.ideal_range_km), (Some(64.0), None, None));
        let mut x = Sample { soc: Some(0.0), range_km: Some(0.0), ..Sample::default() };
        drop_false_zeros(&mut x);
        assert_eq!((x.soc, x.range_km), (Some(0.0), Some(0.0)));
    }

    #[test]
    fn an_ideal_range_that_cannot_go_with_the_rated_range_is_left_out() {
        // (the legacy Model S/X set's 0x338: the only CAN ideal range read)
        let ideal = |rated_mi: f64, ideal_mi: f64| {
            let mut b = SampleBuilder::new(dbc::Profile::TeslaSxLegacy, SampleParams::default());
            for t in [0.5, 1.5] {
                b.value(at(t), "RatedRange338", rated_mi);
                b.value(at(t), "IdealRange338", ideal_mi);
            }
            let (s, _) = b.finish();
            (s[0].range_km, s[0].ideal_range_km)
        };
        // an ideal range a little above the rated one: kept, in the same unit
        let (rated, kept) = ideal(200.0, 212.0);
        assert!((kept.unwrap() / rated.unwrap() - 1.06).abs() < 1e-9, "{rated:?} {kept:?}");
        // about two and a half times the rated range (a Model Y's frame): not an ideal range, left out
        assert_eq!(ideal(200.0, 492.0).1, None);
        // far below it: left out too
        assert_eq!(ideal(200.0, 120.0).1, None);
        // both short: kept while within 15 km
        assert!(ideal(6.0, 9.0).1.is_some());
        assert_eq!(ideal_range(Some(300.0), None), None, "nothing to hold it against");
    }

    /// A Model 3/Y's `UI_idealRange` (0x33A) is a counter that wraps round, not a range: read, it gave an ideal range
    /// that passed the guard against the rated range (244 mi beside 200 here, made-up figures) and the Overview
    /// showed it. It is not read: a Model 3/Y's CAN gives no ideal range, however it sits beside the rated one.
    #[test]
    fn the_model_3_y_ideal_range_counter_is_not_read() {
        for counter in [244.0, 212.0, 200.0, 1023.0, 0.0] {
            let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
            for t in [0.5, 1.5, 2.5] {
                b.value(at(t), "UI_Range", 200.0);
                b.value(at(t), "UI_idealRange", counter);
            }
            let (s, _) = b.finish();
            for x in &s {
                assert!(x.range_km.is_some(), "the rated range is read");
                assert_eq!(x.ideal_range_km, None, "UI_idealRange {counter}");
            }
        }
        // the live view does not ask for it either: 0x33A is streamed for the rated range and the screen's %
        assert!(live_message_ids(dbc::Profile::Tesla3Y).iter().any(|(id, _)| *id == 0x33A));
    }

    #[test]
    fn without_the_screen_percent_or_the_energy_the_rated_range_scales_the_last_percent_shown() {
        let mut b = SampleBuilder::new(
            dbc::Profile::Tesla3Y,
            SampleParams { hold_ms: 2_000, gps_hold_ms: 2_000, ..SampleParams::default() },
        );
        b.value(at(0.5), "SOCUI292", 72.0);
        b.value(at(0.5), "UI_Range", 230.0);
        b.value(at(1.5), "SOCUI292", 72.0);
        b.value(at(1.5), "UI_Range", 230.0);
        // the screen's % stops; the range goes on
        for k in 2..8 {
            b.value(at(k as f64 + 0.5), "UI_Range", 230.0 + 23.0 * (k - 1) as f64 / 6.0);
        }
        let (s, _) = b.finish();
        let got = socs(&s);
        assert_eq!(got[0], (Some(72.0), Some(SocBasis::Screen)));
        let late = got.last().unwrap();
        assert_eq!(late.1, Some(SocBasis::RatedRange));
        assert!(late.0.unwrap() > 72.0);
    }

    /// A 2-page 0x352 in the car's own battery % terms: a pack of 75 kWh holding 60 (80 %), `usable` kWh of it usable
    /// now; the full pack and `stored` on page 0, `usable` on page 1, half a second later.
    fn pages(b: &mut SampleBuilder, s: f64, stored: f64, usable: Option<f64>) {
        b.value(at(s), "SOCUI292", stored / 75.0 * 100.0);
        // (UI_uSOE's "no reading")
        b.value(at(s), "UI_uSOE", 102.0);
        b.value(at(s + 0.1), "BMS_nominalFullPackEnergy", 75.0);
        b.value(at(s + 0.1), "BMS_nominalEnergyRemaining", stored);
        if let Some(u) = usable {
            b.value(at(s + 0.6), "BMS_expectedEnergyRemaining", u);
        }
    }

    fn usable_at(b: SampleBuilder, i: usize) -> (Option<f64>, Option<f64>, Option<f64>) {
        let (s, _) = b.finish();
        let round = |v: Option<f64>| v.map(|v| (v * 100.0).round() / 100.0);
        (round(s[i].soc), round(s[i].extra.usable_soc), s[i].energy_remaining_kwh)
    }

    #[test]
    fn the_usable_percent_is_worked_out_from_the_packs_pages_where_the_car_sends_none() {
        let new = || SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        let run = |stored: f64, usable: Option<f64>| {
            let mut b = new();
            for s in 0..6 {
                pages(&mut b, f64::from(s), stored, usable);
            }
            usable_at(b, 3)
        };
        // a cold pack: 58.5 of 75 kWh usable; the battery % and the stored energy stay what they were
        assert_eq!(run(60.0, Some(58.5)), (Some(80.0), Some(78.0), Some(60.0)));
        // a warm one: the same
        assert_eq!(run(60.0, Some(60.0)), (Some(80.0), Some(80.0), Some(60.0)));
        // a little above the stored energy is rounding: never above the battery %. Well above it is no reading
        assert_eq!(run(60.0, Some(60.3)).1, Some(80.0));
        assert_eq!(run(60.0, Some(61.0)).1, None);
        // no page 1, or one that reads 0: none, never the stored one
        assert_eq!(run(60.0, None), (Some(80.0), None, Some(60.0)));
        assert_eq!(run(60.0, Some(0.0)).1, None);
    }

    #[test]
    fn a_page_that_stopped_or_a_percent_worked_out_another_way_gives_no_usable_percent() {
        let new = || SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        // page 1 stops after second 3: still held at second 12 (the pages come in turn), gone at 25
        for (i, want) in [(12, Some(78.0)), (25, None)] {
            let mut b = new();
            for s in 0..30 {
                pages(&mut b, f64::from(s), 60.0, (s < 4).then_some(58.5));
            }
            assert_eq!(usable_at(b, i).1, want, "second {i}");
        }
        // the stored energy stops (page 1 alone is not put against an old one)
        let mut b = new();
        pages(&mut b, 0.0, 60.0, Some(58.5));
        for s in 1..30 {
            b.value(at(f64::from(s)), "SOCUI292", 80.0);
            b.value(at(f64::from(s)), "BMS_expectedEnergyRemaining", 58.5);
        }
        assert_eq!(usable_at(b, 25).1, None);
        // a car whose battery % is not the stored energy over the full pack (72 % here): the energies say nothing
        assert_eq!(usable_from_energy(Some(58.5), Some(60.0), Some(75.0), Some(72.0)), None);
        // no battery % of the car's: nothing is worked out in its place
        assert_eq!(usable_from_energy(Some(58.5), Some(60.0), Some(75.0), None), None);
    }

    #[test]
    fn the_cars_own_usable_percent_comes_before_the_packs_pages() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for s in 0..6 {
            pages(&mut b, f64::from(s), 60.0, Some(58.5));
            b.value(at(f64::from(s) + 0.7), "UI_uSOE", 77.0);
        }
        assert_eq!(usable_at(b, 3).1, Some(77.0));
        // its 0 beside a battery % of 80 is no reading: the pages' stands
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        for s in 0..6 {
            pages(&mut b, f64::from(s), 60.0, Some(58.5));
            b.value(at(f64::from(s) + 0.7), "UI_uSOE", 0.0);
        }
        assert_eq!(usable_at(b, 3), (Some(80.0), Some(78.0), Some(60.0)));
    }

    #[test]
    fn with_nothing_to_go_on_there_is_no_percent_and_the_legacy_set_is_unchanged() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.5), "SOCUI292", 64.0);
        b.value(at(1.5), "SOCUI292", 64.0);
        b.value(at(1.5), "UI_Range", 200.0);
        let (s, _) = b.finish();
        assert_eq!(socs(&s), vec![(Some(64.0), Some(SocBasis::Screen))]);
        let mut b = SampleBuilder::new(
            dbc::Profile::Tesla3Y,
            SampleParams { hold_ms: 500, gps_hold_ms: 500, ..SampleParams::default() },
        );
        b.value(at(0.2), "SOCUI292", 64.0);
        pack(&mut b, 1.8, 50.0, true);
        b.value(at(2.2), "DI_gear", 1.0);
        let (s, _) = b.finish();
        // (the gear's second after it: nothing fresh, no % held over)
        assert_eq!(socs(&s), vec![(Some(50.0), Some(SocBasis::BmsEnergy)), (None, None)]);
        let mut b = SampleBuilder::new(dbc::Profile::TeslaSxLegacy, SampleParams::default());
        b.value(at(0.5), "SOCUI302", 55.0);
        b.value(at(1.5), "SOCUI302", 55.0);
        let (s, _) = b.finish();
        assert_eq!(socs(&s), vec![(Some(55.0), Some(SocBasis::Screen))]);
    }

    #[test]
    fn unknown_series_still_count_as_frames() {
        let mut b = SampleBuilder::new(dbc::Profile::Tesla3Y, SampleParams::default());
        b.value(at(0.5), "SomethingElse", 1.0);
        b.value(at(1.5), "SomethingElse", 1.0);
        b.value(at(2.5), "SomethingElse", 1.0);
        let (s, _) = b.finish();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], Sample { t_ms: T0 / 1000 + 1000, ..Sample::default() });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod live_tests {
    use super::*;

    #[test]
    fn the_live_messages_hold_the_packs_values_and_no_position() {
        let ids = live_message_ids(dbc::Profile::Tesla3Y);
        let has = |id: u32| ids.iter().any(|(i, _)| *i == id);
        assert!(has(0x132), "the pack's volts and amps: {ids:x?}");
        assert!(has(0x321), "the coolant inlets: {ids:x?}");
        // the Overview's other CAN values: the doors, the tyres (with pages), Sentry, the cable, the odometer
        for id in [0x102, 0x103, 0x219, 0x284, 0x25D, 0x3B6, 0x2F3, 0x293] {
            assert!(has(id), "{id:x}: {ids:x?}");
        }
        assert!(ids.contains(&(0x219, true)), "0x219 has pages");
        // what Sentry USB's winter preconditioning reads off Sentry Mate's MQTT topics: the pack's coolest and
        // warmest sensors (0x332), the gear (0x118 DI_gear) and the charge cable (0x25D CP_chargeCablePresent and
        // CP_chargeCableState)
        let dbc = dbc::Profile::Tesla3Y.dbc();
        for (id, sig) in [
            (0x332, "BattBrickTempMin332"),
            (0x332, "BattBrickTempMax332"),
            (0x118, "DI_gear"),
            (0x25D, "CP_chargeCablePresent"),
            (0x25D, "CP_chargeCableState"),
        ] {
            assert!(has(id), "{id:x} ({sig}): {ids:x?}");
            assert!(dbc.messages[&id].signals.iter().any(|s| s.name == sig), "{id:x} has no {sig}");
        }
        assert!(!has(0x3D8), "the elevation is never streamed");
        let t = table(dbc::Profile::Tesla3Y);
        for g in t.gps.iter().flatten() {
            for (id, ws) in &t.by_message {
                if ws.iter().any(|w| w.cands.contains(g)) {
                    assert!(!has(*id), "{id:x} carries a position");
                }
            }
        }
        for profile in [dbc::Profile::Tesla3Y, dbc::Profile::TeslaSxLegacy] {
            let ids = live_message_ids(profile);
            assert!(ids.len() <= MAX_LIVE_MESSAGES, "{profile:?}: {}", ids.len());
            let t = table(profile);
            let pos: Vec<usize> =
                t.gps.iter().flatten().copied().chain(t.fields[Field::Elevation as usize].iter().copied()).collect();
            for (id, ws) in &t.by_message {
                if ws.iter().any(|w| w.internal || w.cands.iter().any(|c| pos.contains(c))) {
                    assert!(
                        !ids.iter().any(|(i, _)| i == id),
                        "{profile:?}: {id:x} carries a position or an elevation"
                    );
                }
            }
        }
    }

    #[test]
    fn a_sample_now_is_timed_to_the_millisecond_and_reads_the_newest_values() {
        let profile = dbc::Profile::Tesla3Y;
        let mut b = SampleBuilder::new(profile, SampleParams::default());
        let mut d = dbc::Decoder::new(profile, &serde_json::Value::Null);
        let mut f =
            logfmt::Frame { time_us: 1_700_000_000_123_456, bus: 0, id: 0x321, extended: false, len: 8, data: [0; 64] };
        // VCFRONT_tempCoolantBatInlet: bits 0..10, 0.125 °C, -40
        let raw: u16 = ((25.0 + 40.0) / 0.125) as u16;
        f.data[0] = raw as u8;
        f.data[1] = (raw >> 8) as u8 & 0x03;
        b.feed(&mut d, &f);
        let s = b.sample_now(f.time_us);
        assert_eq!(s.t_ms, 1_700_000_000_123);
        assert_eq!(s.extra.battery_inlet_c, Some(25.0));
    }
}
