//! The car's build for `/cars/{car}` (`vehicle`): what its own CAN frames report of it, put together with its VIN,
//! the Tesla API's `vehicle_config`, an import's car row and what an admin typed ([`model::vehicle::vehicle_info`],
//! offline, built-in tables only).
//!
//! The gateway sends its configuration (`0x7FF GTW_carConfig`, four pages) every few seconds while the vehicle bus
//! is awake, and the pack its energy (0x352) and brick numbers (0x332). They are decoded from the car's newest stored
//! logs, the newest [`DAYS`] record days with decoded logs (at most [`LOGS_PER_DAY`] logs each, newest first), and
//! kept per day in the db's sealed key/value store ([`NS`]) with the logs they came from, so a day is decoded again
//! only when its logs change. A newer day's value of a signal wins; an older day fills what it did not send.

use super::{QResult, decoding};
use crate::records::{self, Outcome};
use crate::{Engine, lock};
use model::vehicle::{CanBuild, TextBuild, WheelCode};
use model::{Car, CarId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The key/value namespace of the build readings kept per day (and an import's car row).
pub const NS: &str = "vehicle";
/// Record days looked at, newest first.
const DAYS: usize = 3;
/// Logs of one day decoded at most (newest first).
const LOGS_PER_DAY: usize = 2;
/// Record days looked back at most for the day a wheel code began, once, as its record is written ([`looked_back`]).
const LOOK_BACK_DAYS: u32 = 60;
/// Bytes of lines read of one log at most (the configuration pages come every few seconds).
const LOG_BYTES: u64 = 64 << 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BuildDay {
    stamp: String,
    can: CanBuild,
}

/// A stored log decoded frame by frame, keeping the build's signals; `None` when it cannot be read.
fn decode_build(e: &Engine, profile: dbc::Profile, name: &str) -> QResult<Option<CanBuild>> {
    let rt = e.handle()?;
    let read = |n: &str| rt.block_on(e.store().read(n)).map_err(|x| crate::Error::Store(x.to_string()));
    let Some(bytes) = read(name)? else { return Ok(None) };
    let side: Value = read(&format!("{name}.json"))?.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let mut decoder = dbc::Decoder::new(profile, &side);
    let mut b = CanBuild::default();
    decoding::read(&bytes, LOG_BYTES, |l| {
        if let logfmt::Line::Frame(fr) = logfmt::Line::parse(l)
            && matches!(fr.id, 0x7FF | 0x352 | 0x332)
        {
            for (sig, v) in decoder.decode(&fr) {
                b.take(&sig.name, v);
            }
        }
    })?;
    Ok(Some(b))
}

/// The build readings of one UTC record day: the kept ones while the day's logs are the same, else decoded and kept.
fn day_build(e: &Engine, c: &Car, d: u32) -> QResult<Option<CanBuild>> {
    let rec = records::day_shared(e.db(), c.id, d)?;
    let mut logs: Vec<(&String, &records::LogEntry)> =
        rec.logs.iter().filter(|(_, en)| en.usable && matches!(en.outcome, Outcome::Decoded { .. })).collect();
    if logs.is_empty() {
        return Ok(None);
    }
    logs.sort_by(|a, b| (b.1.span().1, b.0).cmp(&(a.1.span().1, a.0)));
    logs.truncate(LOGS_PER_DAY);
    let mut h = Sha256::new();
    for (n, en) in &logs {
        h.update(n.as_bytes());
        h.update(en.done_ms.to_be_bytes());
        h.update(en.profile.as_bytes());
    }
    let stamp: String = h.finalize()[..12].iter().map(|b| format!("{b:02x}")).collect();
    let key = format!("car/{}/day/{d}", c.id);
    if let Some(kept) = records::kept::<BuildDay>(e.db(), NS, &key)?
        && kept.stamp == stamp
    {
        return Ok(Some(kept.can));
    }
    let profile = dbc::Profile::from_name(c.profile().dbc_name());
    let mut can = CanBuild::default();
    for (n, en) in &logs {
        // a log's own readings are kept in memory as it was worked on: the day's newest logs change with every
        // log that arrives, and only the new one is read then
        let (log, at) = (crate::memo::key(n), crate::memo::key(&(en.done_ms, &en.profile, profile.name())));
        let b = match e.stamped::<Option<CanBuild>>(c.id, "vehicle-build-log", log, at) {
            Some(b) => b,
            None => {
                let b = std::sync::Arc::new(decode_build(e, profile, n)?);
                e.keep_stamped(c.id, "vehicle-build-log", log, at, b.clone());
                b
            }
        };
        if let Some(b) = &*b {
            can.fill_from(b);
        }
    }
    records::put(e.db(), NS, &key, &BuildDay { stamp, can: can.clone() })?;
    Ok(Some(can))
}

/// What the car's own frames report of its build: the newest record days' readings, and the message its VIN came in.
/// The wheel setting's record ([`wheel_code`]) is brought up to date with the days read.
pub(crate) fn can_build(e: &Engine, c: &Car) -> QResult<CanBuild> {
    let meta = records::meta(e.db(), c.id)?;
    let mut can = CanBuild::default();
    let mut wheel_days: Vec<(u32, Option<u32>)> = Vec::new();
    for &d in meta.days.iter().rev().take(DAYS) {
        if let Some(b) = day_build(e, c, d)? {
            wheel_days.push((d, b.wheel_type));
            can.fill_from(&b);
        }
    }
    {
        // (read, changed and written one at a time with the look-back's own write: neither undoes the other)
        let mut looking = lock(&e.inner.wheel_look_back);
        if let Some(w) = next_wheel_code(wheel_code(e, c.id)?, &wheel_days) {
            records::put(e.db(), NS, &wheel_code_key(c.id), &w)?;
            // the code's first day among the car's stored days before those read, once, as the record is written
            // (the days read may all send it already, as on the first build: their oldest is not the day it
            // changed): on the engine's background threads, as those days may each need decoding, and never here,
            // in a page's request
            let newest = wheel_days.first().map_or(0, |d| d.0);
            let oldest = wheel_days.last().map_or(0, |d| d.0);
            let older: Vec<u32> = meta
                .days
                .iter()
                .rev()
                .copied()
                .filter(|&d| d < oldest && d.saturating_add(LOOK_BACK_DAYS) >= newest)
                .collect();
            let other = wheel_days.iter().any(|&(_, x)| x.is_some_and(|x| x != w.code));
            if !older.is_empty() && !other && e.handle().is_ok() && looking.insert(c.id) {
                look_back_soon(e, c.clone(), w, wheel_days, older);
            }
        }
    }
    can.vin_via = c.vin.as_ref().map(|v| v.via).filter(|v| matches!(v, 0x405 | 0x508));
    Ok(can)
}

/// Looks back over the car's `older` days for the day the code of the wheel setting's record `w` began
/// ([`looked_back`]) on a background thread of the engine ([`Engine::background`]), then writes the record found
/// while `w` is still the one kept. Counted as the engine's work meanwhile ([`Engine::idle`]). The car is in
/// [`crate::Inner::wheel_look_back`] (one look-back per car at a time) until it is done.
fn look_back_soon(e: &Engine, c: Car, w: WheelCode, days: Vec<(u32, Option<u32>)>, older: Vec<u32>) {
    let eng = e.clone();
    let job: Box<dyn FnOnce() + Send> = Box::new(move || {
        let found = if eng.is_stopping() {
            Ok(w)
        } else {
            looked_back(w, &days, &older, |d| Ok(day_build(&eng, &c, d)?.and_then(|b| b.wheel_type)))
        };
        let mut looking = lock(&eng.inner.wheel_look_back);
        looking.remove(&c.id);
        let wrote = match found {
            Ok(found) if found != w => match wheel_code(&eng, c.id) {
                Ok(kept) if kept == Some(w) => {
                    records::put(eng.db(), NS, &wheel_code_key(c.id), &found).map_err(Into::into)
                }
                Ok(_) => Ok(()),
                Err(err) => Err(err),
            },
            Ok(_) => Ok(()),
            Err(err) => Err(err),
        };
        drop(looking);
        if let Err(err) = wrote {
            tracing::warn!(car = c.id, "the wheel setting's look-back: {err}");
        }
    });
    let mut held = lock(&e.inner.wheel_look_back_held);
    match &mut *held {
        Some(jobs) => jobs.push(job),
        None => {
            drop(held);
            start_look_back(e, job);
        }
    }
}

/// Starts a look-back of [`look_back_soon`], counted as the engine's work until it ends.
pub(crate) fn start_look_back(e: &Engine, job: Box<dyn FnOnce() + Send>) {
    let Ok(rt) = e.handle() else {
        // (no runtime: only where no car's lock on the look-backs is held, as `can_build` starts none then)
        job();
        return;
    };
    e.inner.outstanding_add();
    let eng = e.clone();
    Engine::background(&rt, "engine-wheel-look-back", move || {
        struct Done(Engine);
        impl Drop for Done {
            fn drop(&mut self) {
                self.0.inner.outstanding_sub();
            }
        }
        let _done = Done(eng);
        job();
    });
}

fn wheel_code_key(car: CarId) -> String {
    format!("car/{car}/wheel-code")
}

/// The car's wheel setting as its logs have shown it over time (kept apart from the days' readings: those cover only
/// the newest [`DAYS`], and a change would be lost a few days after it).
pub(crate) fn wheel_code(e: &Engine, car: CarId) -> QResult<Option<WheelCode>> {
    Ok(records::kept(e.db(), NS, &wheel_code_key(car))?)
}

/// The wheel setting's record once the newest record days were read (`days`: each one's `GTW_wheelType`, newest
/// first), or `None` while it stays as `kept`. A new code is first seen on the oldest of the days read that sends it
/// with no other code between; the code before it is the one an older day read sends, else the one kept.
fn next_wheel_code(kept: Option<WheelCode>, days: &[(u32, Option<u32>)]) -> Option<WheelCode> {
    let mut seen = days.iter().filter_map(|&(d, c)| c.map(|c| (d, c)));
    let (mut first, code) = seen.next()?;
    let mut before = None;
    for (d, c) in seen {
        if c != code {
            before = Some(c);
            break;
        }
        first = d;
    }
    match kept {
        Some(k) if k.code == code => None,
        Some(k) => Some(WheelCode { code, first_seen_day: first, previous_code: before.or(Some(k.code)) }),
        None => Some(WheelCode { code, first_seen_day: first, previous_code: before }),
    }
}

/// The wheel setting's record `w` about to be written from the days read (`days`, newest first), with the day its
/// code began found among the car's stored days before them (`older`, newest first, at most [`LOOK_BACK_DAYS`] before
/// the newest day read; `code_of` a day's `GTW_wheelType`) when the days read show no other code: the oldest day that
/// sends it with no other code between, and the code before it where an older day sends one. Days that send no code
/// are passed over.
fn looked_back(
    mut w: WheelCode,
    days: &[(u32, Option<u32>)],
    older: &[u32],
    mut code_of: impl FnMut(u32) -> QResult<Option<u32>>,
) -> QResult<WheelCode> {
    if days.iter().any(|&(_, c)| c.is_some_and(|c| c != w.code)) {
        return Ok(w);
    }
    for &d in older {
        match code_of(d)? {
            Some(c) if c == w.code => w.first_seen_day = d,
            Some(c) => {
                w.previous_code = Some(c);
                break;
            }
            None => {}
        }
    }
    Ok(w)
}

fn import_key(car: CarId) -> String {
    format!("car/{car}/teslamate")
}

/// What a TeslaMate import said of the car's build (kept when it is imported).
pub(crate) fn put_imported(db: &db::Db, car: CarId, b: &TextBuild) -> crate::Result<()> {
    records::put(db, NS, &import_key(car), b)
}

pub(crate) fn imported(e: &Engine, car: CarId) -> QResult<Option<TextBuild>> {
    Ok(records::get(e.db(), NS, &import_key(car))?)
}

/// The Tesla API's `vehicle_config`, as kept beside its samples.
pub(crate) fn from_api(api: &tesla::ApiMeta) -> TextBuild {
    TextBuild {
        car_type: api.car_type.clone(),
        trim_badging: api.trim_badging.clone(),
        exterior_color: api.exterior_color.clone(),
        wheel_type: api.wheel_type.clone(),
        roof_color: api.roof_color.clone(),
        spoiler_type: api.spoiler_type.clone(),
        right_hand_drive: api.right_hand_drive,
        lfp_battery: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record after reading on each of `days` (day, code), as `can_build` does: the newest [`DAYS`] days up to it.
    fn walk(days: &[(u32, u32)]) -> Option<WheelCode> {
        let mut kept = None;
        for i in 0..days.len() {
            let read: Vec<(u32, Option<u32>)> =
                days[..=i].iter().rev().take(DAYS).map(|&(d, c)| (d, Some(c))).collect();
            if let Some(w) = next_wheel_code(kept, &read) {
                kept = Some(w);
            }
        }
        kept
    }

    #[test]
    fn a_wheel_setting_change_is_kept_long_after_the_days_read_have_moved_past_it() {
        // code 16 on days 1-3, 37 from day 5 on: read every day, the change stays known on day 12, long after the
        // newest three days have all been 37
        let days = [(1, 16), (2, 16), (3, 16), (5, 37), (6, 37), (7, 37), (8, 37), (12, 37)];
        assert_eq!(walk(&days), Some(WheelCode { code: 37, first_seen_day: 5, previous_code: Some(16) }));
        // read only now and then: the change is seen whenever the next read comes, from the code kept before it
        let mut kept = next_wheel_code(None, &[(3, Some(16)), (2, Some(16)), (1, Some(16))]);
        assert_eq!(kept, Some(WheelCode { code: 16, first_seen_day: 1, previous_code: None }));
        let w = next_wheel_code(kept, &[(14, Some(37)), (13, Some(37)), (10, Some(37))]);
        assert_eq!(w, Some(WheelCode { code: 37, first_seen_day: 10, previous_code: Some(16) }));
        kept = w;
        // nothing new: the record stays as it is (no write); a day with no reading of the code changes nothing
        assert_eq!(next_wheel_code(kept, &[(15, Some(37)), (14, None), (13, Some(37))]), None);
        assert_eq!(next_wheel_code(kept, &[]), None);
        // changed back: the code before is the one kept
        assert_eq!(
            next_wheel_code(kept, &[(20, Some(16))]),
            Some(WheelCode { code: 16, first_seen_day: 20, previous_code: Some(37) })
        );
        // a first record that already sees two codes in its days
        assert_eq!(
            next_wheel_code(None, &[(9, Some(37)), (8, Some(37)), (7, Some(16))]),
            Some(WheelCode { code: 37, first_seen_day: 8, previous_code: Some(16) })
        );
    }

    /// The record `can_build` writes on its first build on `newest`, of a car whose stored days `1..=newest` send
    /// `code(day)` (`None`: no reading that day): the newest [`DAYS`] read, then the days before looked back at.
    fn first_build(newest: u32, code: impl Fn(u32) -> Option<u32>) -> (WheelCode, Vec<u32>) {
        let days: Vec<(u32, Option<u32>)> = (1..=newest).rev().take(DAYS).map(|d| (d, code(d))).collect();
        let w = next_wheel_code(None, &days).unwrap();
        let oldest = days.last().unwrap().0;
        let older: Vec<u32> = (1..oldest).rev().filter(|&d| d + LOOK_BACK_DAYS >= newest).collect();
        let mut asked = Vec::new();
        let w = looked_back(w, &days, &older, |d| {
            asked.push(d);
            Ok(code(d))
        })
        .unwrap();
        (w, asked)
    }

    #[test]
    fn the_first_build_finds_the_day_the_wheel_code_changed_before_the_days_it_reads() {
        // code 16 to day 10, 37 from day 11 (a day with no reading on day 14), first built on day 30: the days read
        // (28-30) all send 37, and the change is found on day 11, the days before it no longer read
        let (w, asked) = first_build(30, |d| {
            if d == 14 {
                None
            } else if d <= 10 {
                Some(16)
            } else {
                Some(37)
            }
        });
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 11, previous_code: Some(16) });
        assert_eq!(asked.last(), Some(&10), "{asked:?}");
        // changed yesterday (day 29, from 16): the days read show it, nothing older is read
        let (w, asked) = first_build(30, |d| Some(if d >= 29 { 37 } else { 16 }));
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 29, previous_code: Some(16) });
        assert!(asked.is_empty(), "{asked:?}");
        // the same code as far back as it looks: its first day the oldest looked at, no code before it
        let (w, asked) = first_build(100, |_| Some(37));
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 40, previous_code: None });
        assert_eq!((asked.first(), asked.last(), asked.len()), (Some(&97), Some(&40), 58));
        // a change found late, from a record kept: the day it began, not the oldest day read
        let kept = Some(WheelCode { code: 16, first_seen_day: 1, previous_code: None });
        let days = [(30, Some(37)), (29, Some(37)), (28, Some(37))];
        let w = next_wheel_code(kept, &days).unwrap();
        let w = looked_back(w, &days, &[27, 26, 25, 24], |d| Ok(Some(if d >= 26 { 37 } else { 16 }))).unwrap();
        assert_eq!(w, WheelCode { code: 37, first_seen_day: 26, previous_code: Some(16) });
    }
}
