//! What a car's connection readings come to ([`crate::link`]): how the SMO app is now, and why when it is quiet, the
//! last day's signal, and the spells it was offline. Worked out from the readings and the time alone ([`view`]).

use crate::link::{Event, Net, Reading};
use crate::parts::DAY;
use serde::Serialize;

/// The app sends a reading every 15 s while the live stream runs, else every 60 s: nothing for longer than this is a
/// silence. (By the server's clock.)
pub const QUIET_MS: u64 = 3 * 60_000;
/// A new run of the app is told of this long.
pub const RESTARTED_MS: u64 = 2 * 60_000;
/// No CAN frame for longer than this: the car's CAN is quiet.
pub const CAN_QUIET_MS: u64 = 60_000;
/// Logs wait and none went up for longer than this: the uploads are stuck. The logs must have waited a minute too, as
/// one that was only just finished waits for a moment as well.
pub const STUCK_MS: u64 = 5 * 60_000;
const WAITED_MS: u64 = 60_000;
/// A signal at or under this is weak: Wi-Fi (RSSI), and a mobile network (RSRP).
pub const WEAK_WIFI_DBM: i32 = -80;
pub const WEAK_CELLULAR_DBM: i32 = -115;
/// The most points of the last day, and the most spells offline.
pub const MAX_RECENT: usize = 500;
pub const MAX_OUTAGES: usize = 20;
/// A reading taken this long before it came in was kept while there was no connection.
const KEPT_MS: u64 = 45_000;
/// Live frames that came this long after a goodbye say that the unit is on all the same (the last ones come as it goes).
const STILL_ON_MS: u64 = KEPT_MS;

/// How the app is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// It never sent a reading (or none that is still kept).
    #[default]
    None,
    Ok,
    /// Connected over a weak signal.
    Weak,
    /// Connected to a network without internet.
    NoInternet,
    /// Connected, and CAN logs that wait do not go up.
    UploadsStuck,
    /// Connected, and no CAN frame comes from the car.
    CanQuiet,
    /// The app, or the unit itself, started a moment ago.
    Restarted,
    /// Its readings stopped with no goodbye. Why is known only once it is back.
    Lost,
    /// They stopped after it said that the unit goes to sleep, or off.
    Asleep,
    Off,
}

/// Why the app was offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// It ran, and had no network.
    Signal,
    /// It ran, on a network without internet.
    NoInternet,
    /// It ran, on a network with internet, and could not reach this server.
    Server,
    /// The app stopped and started again.
    App,
    /// The unit itself started again (it had lost its power, or it restarted).
    Unit,
    /// The same run of the app, with no reading from the time between: the unit held it still.
    Paused,
}

/// A point of the last day.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Point {
    pub t: u64,
    pub net: Option<Net>,
    pub rssi_dbm: Option<i32>,
    pub internet: Option<bool>,
}

/// A spell in which this server heard nothing of the app, by the server's clock.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Outage {
    pub start_ms: u64,
    pub end_ms: u64,
    pub why: Why,
    /// Readings from within it came afterwards: the app ran all the same.
    pub alive: bool,
    /// The network and its signal as the last reading before it said.
    pub net: Option<Net>,
    pub rssi_dbm: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct View {
    /// The newest reading: of those that came in last, the latest by its own time. (The app sends them oldest first, so
    /// one that comes in later was taken later, also when the unit's clock went back meanwhile.)
    pub last: Option<Reading>,
    /// When a reading last came in.
    pub heard_ms: Option<u64>,
    pub state: State,
    pub state_since_ms: Option<u64>,
    /// All that is wrong by the last reading, the worst first (`state` names one).
    pub reasons: Vec<State>,
    /// With [`State::Restarted`]: the unit itself started again, not the app alone.
    pub rebooted: bool,
    /// Oldest first.
    pub recent: Vec<Point>,
    /// Newest first.
    pub outages: Vec<Outage>,
}

impl View {
    /// The same with what the car's live stream says: `live_ms`, when its newest frame came in. The app sends both, so
    /// while frames come it is connected, whatever became of its readings: never lost, asleep or off.
    pub fn with_live(mut self, live_ms: Option<u64>, now: u64) -> View {
        let gone = matches!(self.state, State::Lost | State::Asleep | State::Off);
        let after = self.heard_ms.unwrap_or(0).saturating_add(STILL_ON_MS);
        if gone && live_ms.is_some_and(|l| l > after && now.saturating_sub(l) <= QUIET_MS) {
            (self.state, self.state_since_ms) = (State::Ok, None);
            self.reasons.clear();
        }
        self
    }
}

/// What `readings` (of one car, in any order) come to at `now`.
pub fn view<'a>(readings: impl IntoIterator<Item = &'a Reading>, now: u64) -> View {
    let mut rs: Vec<&Reading> = readings.into_iter().collect();
    rs.sort_by_key(|r| (r.at(), r.received_ms, r.seq));
    // (how it is now: by the order they came in, see [`View::last`])
    let mut came = rs.clone();
    came.sort_by_key(|r| (r.received_ms, r.at(), r.seq));
    let Some(last) = came.last().copied() else { return View::default() };
    let heard = last.received_ms;
    let reasons = troubles(&came, came.len() - 1);
    let mut out = View {
        last: Some(last.clone()),
        heard_ms: Some(heard),
        recent: recent(&rs, now),
        outages: outages(&rs),
        ..View::default()
    };
    let (state, since) = if last.goodbye() {
        (if last.event == Event::Shutdown { State::Off } else { State::Asleep }, last.at())
    } else if now.saturating_sub(heard) > QUIET_MS {
        out.reasons = reasons;
        (State::Lost, heard)
    } else {
        let worst = reasons.first().copied().unwrap_or(State::Ok);
        out.reasons = reasons;
        match started(&came).filter(|(first, _)| now.saturating_sub(first.at()) <= RESTARTED_MS) {
            Some((first, rebooted)) => {
                out.rebooted = rebooted;
                (State::Restarted, first.at())
            }
            None => (worst, since_when(&came, worst)),
        }
    };
    out.state = state;
    out.state_since_ms = Some(since);
    out
}

/// What is wrong by the reading `i` of `rs` (in the order they were taken), the worst first.
fn troubles(rs: &[&Reading], i: usize) -> Vec<State> {
    let r = rs[i];
    let mut out = Vec::new();
    if r.internet == Some(false) || r.net == Some(Net::None) {
        out.push(State::NoInternet);
    }
    if uploads_stuck(rs, i) {
        out.push(State::UploadsStuck);
    }
    let weak = match (r.net, r.rssi_dbm) {
        (Some(Net::None), _) => false,
        (Some(Net::Wifi), Some(d)) if d <= WEAK_WIFI_DBM => true,
        (Some(Net::Cellular), Some(d)) if d <= WEAK_CELLULAR_DBM => true,
        _ => r.level == Some(0),
    };
    if weak {
        out.push(State::Weak);
    }
    if r.can_age_ms.is_some_and(|a| a > CAN_QUIET_MS) {
        out.push(State::CanQuiet);
    }
    out
}

fn uploads_stuck(rs: &[&Reading], i: usize) -> bool {
    let waits = |r: &Reading| r.logs_waiting.is_some_and(|n| n > 0);
    let r = rs[i];
    if !waits(r) || r.upload_error.is_some() {
        return waits(r);
    }
    // (both by the app's clock)
    r.last_upload_ms.is_some_and(|u| r.t.saturating_sub(u) > STUCK_MS)
        && rs[..=i]
            .iter()
            .rev()
            .take_while(|x| x.run == r.run && waits(x))
            .any(|x| r.at().saturating_sub(x.at()) >= WAITED_MS)
}

/// The first reading of the newest run, when there was a run before it, and whether the unit itself started between
/// the two.
fn started<'a>(rs: &[&'a Reading]) -> Option<(&'a Reading, bool)> {
    let run = rs.last()?.run;
    let i = rs.iter().position(|r| r.run == run)?;
    let before = rs[i.checked_sub(1)?];
    Some((rs[i], rebooted(before, rs[i])))
}

/// Whether the unit started after `before` was taken, as `r` says how long it is on.
fn rebooted(before: &Reading, r: &Reading) -> bool {
    r.up_s.is_some_and(|up| r.at().saturating_sub(up * 1000) > before.at())
}

/// Since when the connected app is in `state`, as the readings of its run without a silence between them say.
fn since_when(rs: &[&Reading], state: State) -> u64 {
    let Some((last, older)) = rs.split_last() else { return 0 };
    if state == State::CanQuiet {
        return last.at().saturating_sub(last.can_age_ms.unwrap_or(0));
    }
    let mut first = *last;
    for (i, &r) in older.iter().enumerate().rev() {
        let on = r.run == first.run && !r.goodbye() && first.received_ms.abs_diff(r.received_ms) <= QUIET_MS;
        if !on || troubles(rs, i).first().copied().unwrap_or(State::Ok) != state {
            break;
        }
        first = r;
    }
    first.at()
}

/// The points of the day before `now`, at most [`MAX_RECENT`] of them, spread evenly, the first and the last kept.
fn recent(rs: &[&Reading], now: u64) -> Vec<Point> {
    let day = &rs[rs.partition_point(|r| r.at() < now.saturating_sub(DAY))..];
    let point = |r: &Reading| Point { t: r.at(), net: r.net, rssi_dbm: r.rssi_dbm, internet: r.internet };
    if day.len() <= MAX_RECENT {
        return day.iter().map(|r| point(r)).collect();
    }
    (0..MAX_RECENT).map(|i| point(day[i * (day.len() - 1) / (MAX_RECENT - 1)])).collect()
}

/// The newest spells this server heard nothing, newest first. One after a goodbye is none, unless readings kept from
/// it say that the app ran again before it was heard.
fn outages(rs: &[&Reading]) -> Vec<Outage> {
    let mut heard = rs.to_vec();
    heard.sort_by_key(|r| (r.received_ms, r.at(), r.seq));
    let Some(mut before) = heard.first().copied() else { return Vec::new() };
    let mut out = Vec::new();
    for pair in heard.windows(2) {
        let (a, back) = (pair[0], pair[1]);
        if a.at() >= before.at() {
            before = a;
        }
        if back.received_ms - a.received_ms > QUIET_MS {
            spells(rs, before, a.received_ms, back, &mut out);
        }
    }
    out.reverse();
    out.truncate(MAX_OUTAGES);
    out
}

/// Adds the spells offline of the silence from `start_ms`, when a reading last came in (the newest one then known is
/// `before`), to `back`, the first that came in after it. `rs`: all readings in the order they were taken. A goodbye
/// ends a spell, also one kept from the silence itself: the unit slept or was off from there to the next reading.
fn spells<'a>(rs: &[&'a Reading], before: &'a Reading, start_ms: u64, back: &Reading, out: &mut Vec<Outage>) {
    let end_ms = back.received_ms;
    let from = rs.partition_point(|r| r.at() <= before.at());
    let to = rs.partition_point(|r| r.at() < end_ms.saturating_sub(KEPT_MS));
    let mut before = before;
    let mut start = if before.goodbye() { None } else { Some(start_ms) };
    let mut kept: Vec<&'a Reading> = Vec::new();
    for &r in rs.get(from..to).unwrap_or_default().iter().filter(|r| r.received_ms >= end_ms) {
        let since = *start.get_or_insert(r.at());
        kept.push(r);
        if r.goodbye() {
            out.extend(outage(before, since, r.at(), &kept, back));
            (before, start) = (r, None);
            kept.clear();
        }
    }
    if let Some(since) = start {
        out.extend(outage(before, since, end_ms, &kept, back));
    }
}

/// The spell offline from `start_ms` to `end_ms`, unless too short to be one: `before` was taken before it, `kept`
/// within it, `back` came in after it.
fn outage(before: &Reading, start_ms: u64, end_ms: u64, kept: &[&Reading], back: &Reading) -> Option<Outage> {
    if end_ms.saturating_sub(start_ms) <= QUIET_MS {
        return None;
    }
    let why = if kept.iter().any(|r| r.net == Some(Net::None) || r.event == Event::NetLost) {
        Why::Signal
    } else if kept.iter().any(|r| r.internet == Some(false)) {
        Why::NoInternet
    } else if !kept.is_empty() {
        Why::Server
    } else if back.run == before.run {
        Why::Paused
    } else if rebooted(before, back) {
        Why::Unit
    } else {
        Why::App
    };
    Some(Outage { start_ms, end_ms, why, alive: !kept.is_empty(), net: before.net, rssi_dbm: before.rssi_dbm })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const T0: u64 = 1_797_530_400_000;
    const SEC: u64 = 1000;
    const MIN: u64 = 60 * SEC;

    /// A good reading of the run `run`, taken and received at `T0 + at`.
    fn r(run: u64, seq: u64, at: u64) -> Reading {
        Reading {
            run,
            seq,
            t: T0 + at,
            received_ms: T0 + at,
            event: Event::Tick,
            up_s: Some(100_000 + at / SEC),
            net: Some(Net::Wifi),
            rssi_dbm: Some(-60),
            level: Some(3),
            internet: Some(true),
            rtt_ms: Some(80),
            can_age_ms: Some(40),
            logs_waiting: Some(0),
            last_upload_ms: None,
            upload_error: None,
            temp_c: None,
        }
    }

    /// Good readings of run 1, one a minute, from the minute `from` to `until`.
    fn minutes(from: u64, until: u64) -> Vec<Reading> {
        (from..=until).map(|m| r(1, m + 1, m * MIN)).collect()
    }

    fn state(rs: &[Reading], at: u64) -> (State, Option<u64>) {
        let v = view(rs, T0 + at);
        (v.state, v.state_since_ms.map(|s| s - T0))
    }

    #[test]
    fn none_and_ok() {
        let v = view(&[], T0);
        assert_eq!((v.state, v.state_since_ms, v.last, v.heard_ms), (State::None, None, None, None));
        assert!(v.recent.is_empty() && v.outages.is_empty() && v.reasons.is_empty());
        // (the order they are given in does not matter)
        let mut rs = minutes(0, 10);
        rs.reverse();
        assert_eq!(state(&rs, 10 * MIN + 30 * SEC), (State::Ok, Some(0)));
        assert_eq!(view(&rs, T0 + 10 * MIN).last.unwrap().seq, 11);
    }

    #[test]
    fn what_is_wrong_while_connected() {
        let with = |f: &dyn Fn(&mut Reading)| {
            let mut rs = minutes(0, 10);
            rs[9..].iter_mut().for_each(f);
            let v = view(&rs, T0 + 10 * MIN + SEC);
            (v.state, v.state_since_ms.unwrap() - T0, v.reasons)
        };
        for (d, state) in [(-79, State::Ok), (-80, State::Weak), (-95, State::Weak)] {
            assert_eq!(with(&|r| r.rssi_dbm = Some(d)).0, state, "{d}");
        }
        for (d, state) in [(-114, State::Ok), (-115, State::Weak)] {
            assert_eq!(with(&|r| (r.net, r.rssi_dbm) = (Some(Net::Cellular), Some(d))).0, state, "{d}");
        }
        assert_eq!(with(&|r| r.level = Some(0)), (State::Weak, 9 * MIN, vec![State::Weak]));
        // a cable has no signal to be weak
        assert_eq!(with(&|r| (r.net, r.rssi_dbm, r.level) = (Some(Net::Ethernet), None, None)).0, State::Ok);
        assert_eq!(with(&|r| r.internet = Some(false)), (State::NoInternet, 9 * MIN, vec![State::NoInternet]));
        // nothing said of it is no trouble
        assert_eq!(with(&|r| (r.internet, r.level, r.can_age_ms) = (None, None, None)).0, State::Ok);
        // the CAN is quiet since its last frame
        assert_eq!(with(&|r| r.can_age_ms = Some(60_000)).0, State::Ok);
        let quiet = with(&|r| r.can_age_ms = Some(61_000));
        assert_eq!(quiet, (State::CanQuiet, 10 * MIN - 61_000, vec![State::CanQuiet]));
        // several at once: the worst is the state, all are named
        let all = with(&|r| {
            (r.internet, r.rssi_dbm, r.can_age_ms) = (Some(false), Some(-88), Some(MIN * 9));
            (r.logs_waiting, r.upload_error) = (Some(2), Some("timeout".into()));
        });
        assert_eq!(all.2, [State::NoInternet, State::UploadsStuck, State::Weak, State::CanQuiet]);
        assert_eq!(all.0, State::NoInternet);
    }

    #[test]
    fn uploads_are_stuck_when_logs_wait_and_none_goes_up() {
        let with = |waiting: [u64; 2], uploaded: Option<u64>, error: Option<&str>| {
            let mut rs = minutes(0, 10);
            for (r, n) in rs[9..].iter_mut().zip(waiting) {
                (r.logs_waiting, r.last_upload_ms) = (Some(n), uploaded.map(|ago| T0 + 10 * MIN - ago));
                r.upload_error = error.map(str::to_string);
            }
            view(&rs, T0 + 10 * MIN).state
        };
        assert_eq!(with([1, 1], Some(6 * MIN), None), State::UploadsStuck);
        assert_eq!(with([1, 1], Some(5 * MIN), None), State::Ok);
        // a log that was finished just now, after a while without any
        assert_eq!(with([0, 1], Some(20 * MIN), None), State::Ok);
        assert_eq!(with([0, 0], Some(20 * MIN), None), State::Ok);
        assert_eq!(with([0, 1], None, Some("http_503")), State::UploadsStuck);
        assert_eq!(with([0, 0], None, Some("timeout")), State::Ok, "nothing waits");
        assert_eq!(with([3, 3], None, None), State::Ok, "not known since when");
    }

    #[test]
    fn stopped_with_and_without_a_goodbye() {
        let mut rs = minutes(0, 10);
        rs[10].rssi_dbm = Some(-86);
        assert_eq!(state(&rs, 13 * MIN), (State::Weak, Some(10 * MIN)));
        let v = view(&rs, T0 + 13 * MIN + 1);
        assert_eq!((v.state, v.state_since_ms), (State::Lost, Some(T0 + 10 * MIN)));
        assert_eq!(v.reasons, [State::Weak], "what the last reading said");
        assert!(v.outages.is_empty(), "not over yet, and why is not known");
        for (event, said) in [(Event::Sleep, State::Asleep), (Event::Shutdown, State::Off)] {
            rs[10].event = event;
            assert_eq!(state(&rs, 10 * MIN + SEC), (said, Some(10 * MIN)), "at once");
            assert_eq!(state(&rs, 600 * MIN), (said, Some(10 * MIN)));
        }
        // awake again in the same run
        rs.push(r(1, 12, 500 * MIN));
        assert_eq!(state(&rs, 500 * MIN), (State::Ok, Some(500 * MIN)));
        assert!(view(&rs, T0 + 500 * MIN).outages.is_empty(), "asleep is not offline");
    }

    #[test]
    fn a_clock_that_went_back_does_not_leave_it_asleep() {
        let mut rs = minutes(0, 600);
        rs[600].event = Event::Sleep;
        // awake again, in the same run and in a new one, with a clock that is nine hours behind
        for run in [1, 2] {
            let mut rs = rs.clone();
            let back = |i: u64| Reading { received_ms: T0 + (700 + i) * MIN, ..r(run, 602 + i, (160 + i) * MIN) };
            rs.extend((0..5).map(back));
            let v = view(&rs, T0 + 704 * MIN);
            assert_eq!((v.state, v.heard_ms), (State::Ok, Some(T0 + 704 * MIN)), "run {run}");
            assert_eq!(v.last.unwrap().seq, 606);
            assert!(v.recent.windows(2).all(|w| w[0].t <= w[1].t), "the day stays in the order of its times");
        }
    }

    #[test]
    fn a_live_stream_says_that_it_is_connected() {
        let mut rs = minutes(0, 10);
        rs[10].rssi_dbm = Some(-86);
        let with = |rs: &[Reading], live: Option<u64>, at: u64| {
            let v = view(rs, T0 + at).with_live(live.map(|l| T0 + l), T0 + at);
            (v.state, v.state_since_ms.map(|s| s - T0), v.reasons)
        };
        let nine = 550 * MIN;
        assert_eq!(with(&rs, Some(nine - SEC), nine), (State::Ok, None, vec![]));
        // none, or one that stopped too
        let lost = (State::Lost, Some(10 * MIN), vec![State::Weak]);
        assert_eq!(with(&rs, None, nine), lost);
        assert_eq!(with(&rs, Some(nine - 4 * MIN), nine), lost);
        // while readings come they say it better
        assert_eq!(with(&rs, Some(11 * MIN), 11 * MIN).0, State::Weak);
        for (event, said) in [(Event::Sleep, State::Asleep), (Event::Shutdown, State::Off)] {
            rs[10].event = event;
            assert_eq!(with(&rs, Some(nine - SEC), nine).0, State::Ok);
            assert_eq!(with(&rs, Some(10 * MIN + 5 * SEC), 11 * MIN).0, said, "its last frames");
        }
        // an app that never sent a reading is not told of
        assert_eq!(with(&[], Some(nine), nine).0, State::None);
    }

    #[test]
    fn a_new_run_is_told_of_for_two_minutes() {
        let mut rs = minutes(0, 10);
        // the first run there is did not start again
        assert_eq!(state(&rs, 10 * MIN).0, State::Ok);
        rs.push(Reading { event: Event::Start, ..r(2, 1, 11 * MIN) });
        let v = view(&rs, T0 + 12 * MIN);
        assert_eq!((v.state, v.state_since_ms, v.rebooted), (State::Restarted, Some(T0 + 11 * MIN), false));
        rs[11].up_s = Some(40);
        assert!(view(&rs, T0 + 12 * MIN).rebooted, "the unit is on for 40 s, and was before");
        rs.push(r(2, 2, 13 * MIN));
        assert_eq!(state(&rs, 13 * MIN), (State::Restarted, Some(11 * MIN)));
        assert_eq!(state(&rs, 13 * MIN + 1), (State::Ok, Some(11 * MIN)));
        assert!(view(&rs, T0 + 13 * MIN).outages.is_empty(), "too short to be one");
    }

    /// Readings up to 10 minutes, then `kept` ones from the silence that came in with one at 40 minutes, of the run
    /// `run`.
    fn silence(kept: &[Reading], run: u64, up_s: u64) -> Vec<Outage> {
        let mut rs = minutes(0, 10);
        rs[10].rssi_dbm = Some(-86);
        rs.extend(kept.iter().map(|k| Reading { received_ms: T0 + 40 * MIN, ..k.clone() }));
        rs.push(Reading { up_s: Some(up_s), ..r(run, 900, 40 * MIN) });
        rs.push(r(run, 901, 41 * MIN));
        view(&rs, T0 + 41 * MIN).outages
    }

    #[test]
    fn why_it_was_offline_is_known_once_it_is_back() {
        let on = 100_000;
        let whys = |kept: &[Reading], run, up_s| {
            let o = silence(kept, run, up_s);
            assert_eq!(o.len(), 1, "{o:?}");
            assert_eq!((o[0].start_ms, o[0].end_ms), (T0 + 10 * MIN, T0 + 40 * MIN));
            assert_eq!((o[0].net, o[0].rssi_dbm), (Some(Net::Wifi), Some(-86)), "the last signal");
            (o[0].why, o[0].alive)
        };
        // nothing came from the time between
        assert_eq!(whys(&[], 1, on), (Why::Paused, false));
        assert_eq!(whys(&[], 2, on), (Why::App, false));
        assert_eq!(whys(&[], 2, 90), (Why::Unit, false));
        // it did: the app ran
        let some = |f: &dyn Fn(&mut Reading)| {
            let mut v: Vec<Reading> = (0..20).map(|i| r(1, 12 + i, 11 * MIN + i * 15 * SEC)).collect();
            v[5..].iter_mut().for_each(f);
            v
        };
        let none = some(&|r| (r.net, r.internet, r.rssi_dbm) = (Some(Net::None), Some(false), None));
        assert_eq!(whys(&none, 1, on), (Why::Signal, true));
        assert_eq!(whys(&none, 2, 90), (Why::Signal, true), "also when a new run sent them");
        assert_eq!(whys(&some(&|r| r.internet = Some(false)), 1, on), (Why::NoInternet, true));
        assert_eq!(whys(&some(&|_| {}), 1, on), (Why::Server, true));
        // only what was taken just before it came in: the reading that says it is back
        let late = [r(1, 12, 40 * MIN - 20 * SEC)];
        assert_eq!(whys(&late, 1, on), (Why::Paused, false));
    }

    #[test]
    fn a_silence_after_a_goodbye_counts_from_when_it_ran_again() {
        let mut rs = minutes(0, 10);
        rs[10].event = Event::Sleep;
        let kept = |m: u64| Reading { net: Some(Net::None), received_ms: T0 + 200 * MIN, ..r(1, m, m * MIN) };
        rs.extend((180..200).map(kept));
        rs.push(r(1, 300, 200 * MIN));
        let o = view(&rs, T0 + 200 * MIN).outages;
        assert_eq!(o.iter().map(|o| (o.start_ms - T0, o.end_ms - T0)).collect::<Vec<_>>(), [(180 * MIN, 200 * MIN)]);
        assert_eq!((o[0].why, o[0].alive), (Why::Signal, true));
    }

    #[test]
    fn a_goodbye_said_offline_ends_the_spell() {
        let mut rs = minutes(0, 10);
        let kept = |m: u64| Reading { net: Some(Net::None), received_ms: T0 + 500 * MIN, ..r(1, m, m * MIN) };
        rs.extend((12..=20).map(kept));
        rs[19].event = Event::Sleep;
        rs.push(r(1, 300, 500 * MIN));
        let o = view(&rs, T0 + 500 * MIN).outages;
        assert_eq!(o.len(), 1, "{o:?}");
        assert_eq!((o[0].start_ms, o[0].end_ms, o[0].why), (T0 + 10 * MIN, T0 + 20 * MIN, Why::Signal));
    }

    #[test]
    fn the_newest_twenty_silences_and_an_even_day() {
        // on for a minute every ten, for ten hours
        let rs: Vec<Reading> = (0..60).map(|i| r(1, i + 1, i * 10 * MIN)).collect();
        let v = view(&rs, T0 + 590 * MIN);
        assert_eq!(v.outages.len(), MAX_OUTAGES);
        assert_eq!((v.outages[0].start_ms, v.outages[0].end_ms), (T0 + 580 * MIN, T0 + 590 * MIN));
        assert!(v.outages.windows(2).all(|w| w[0].start_ms == w[1].end_ms));
        assert_eq!(v.recent.len(), 60);
        // two days, one reading a minute
        let rs = minutes(0, 2880);
        let v = view(&rs, T0 + 2880 * MIN);
        assert_eq!(v.recent.len(), MAX_RECENT);
        assert_eq!((v.recent[0].t, v.recent[MAX_RECENT - 1].t), (T0 + 1440 * MIN, T0 + 2880 * MIN));
        assert!(v.recent.windows(2).all(|w| w[0].t < w[1].t && w[1].t - w[0].t <= 3 * MIN));
    }
}
