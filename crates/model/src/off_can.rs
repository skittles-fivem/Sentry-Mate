//! Values no CAN message carries (the software version text, a waiting update, the lock state, the windows, the
//! sunroof, the charge schedule, the route), as the API inputs read them, and the car's newest of each fused across
//! the inputs that gave one.
//!
//! Each input hands over what it read as an [`OffCan`] with the time it was read. [`fuse`] takes them in the order
//! inputs win (the car's [`SourceOrder`], by default SMO, the Tesla API, TeslaFi's API, local TeslaMate), value by
//! value: the first input with a value
//! that is not stale gives it; when every input's value is stale, the first one's is kept, marked stale. A value is
//! stale once it is older than its age limit ([`max_age_ms`]): the lock state an hour after the input stopped
//! reading the car is no longer the lock state. Nothing is guessed: a value an input did not send is `None`.
//!
//! An update waits only until the car runs it: a reading that says one waits is left out once a newer reading of any
//! input names its version as the car's own, and with no update waiting there is no waiting version or download %.
//!
//! Whether an update installs is one rule for every page and MQTT, [`installing`]: any input that says so is enough,
//! and its word stands through the silence of an install, until the car's own word on CAN goes from on to off.

use crate::{Input, SourceOrder};
use serde::{Deserialize, Serialize};

/// Locked, windows, sunroof: stale an hour after they were read.
pub const BODY_MAX_AGE_MS: u64 = 3_600_000;
/// A waiting update, and the word that none installs: 6 hours.
pub const UPDATE_MAX_AGE_MS: u64 = 6 * 3_600_000;
/// The word that an update installs: 2 hours (the car may be silent for up to about an hour of it).
pub const INSTALLING_MAX_AGE_MS: u64 = 2 * 3_600_000;
/// How long after the car's own word on CAN said an install ended another input may first tell of that same install (an
/// answer from a cache, or a status that lags): 15 minutes.
pub const INSTALL_ECHO_MS: u64 = 15 * 60_000;
/// The charge schedule and the departure time: 12 hours.
pub const SCHEDULE_MAX_AGE_MS: u64 = 12 * 3_600_000;
/// The route: 10 minutes (it changes by the minute while driving).
pub const ROUTE_MAX_AGE_MS: u64 = 600_000;
/// The software version text: 30 days (it changes only with an update).
pub const VERSION_MAX_AGE_MS: u64 = 30 * 86_400_000;

/// What one input read of the values CAN does not carry. Each `None` when the input did not say.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OffCan {
    /// The software version the car reports, e.g. `2026.32.5` (the build hash left out).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The update status word as the input wrote it, lower case: `""` (none waiting), `available`, `scheduled`,
    /// `downloading`, `downloading_wifi_wait`, `installing` ...
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_status: Option<String>,
    /// The version of the update waiting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_version: Option<String>,
    /// How much of the waiting update is downloaded, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_download_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked: Option<bool>,
    /// Windows open (not closed), by seat: driver front, passenger front, driver rear, passenger rear (the Tesla
    /// API's `fd`, `fp`, `rd`, `rp`).
    pub windows: [Option<bool>; 4],
    /// Any window open, from an input that gives one flag for all four (local TeslaMate's `windows_open`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows_open: Option<bool>,
    /// The sunroof's position word (`closed`, `open`, `vent` ...), lower case.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunroof_state: Option<String>,
    /// How far the sunroof is open, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunroof_pct: Option<f64>,
    /// When a scheduled charge starts (UTC ms). As the input gave it: one that has passed is left out by [`fuse`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_charge_start_ms: Option<u64>,
    /// The scheduled departure time (UTC ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_departure_ms: Option<u64>,
    /// The navigation's destination name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_destination: Option<String>,
    /// Distance left to the destination, km.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_km: Option<f64>,
    /// Minutes left to the destination.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_min: Option<f64>,
    /// The traffic delay on the route, minutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_traffic_min: Option<f64>,
}

impl OffCan {
    pub fn is_empty(&self) -> bool {
        *self == OffCan::default()
    }
}

/// One input's reading of [`OffCan`] values, with when it was read.
#[derive(Debug, Clone, Copy)]
pub struct Reading<'a> {
    pub input: Input,
    pub at_ms: u64,
    pub values: &'a OffCan,
}

/// An input's word that an update installs, kept beside its newest reading ([`Installing::after`]): a reading that says
/// nothing of updates does not end it, and an answer from a cache does not begin it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installing {
    /// When the input first said so, of this install.
    pub since_ms: u64,
    /// When it last said so.
    pub at_ms: u64,
    /// The version it installs, where the input named it.
    #[serde(default)]
    pub version: Option<String>,
}

impl Installing {
    /// The word kept once an input's reading `now` follows `before` (each with its time), whose word was `kept`.
    pub fn after(kept: Option<&Installing>, before: (u64, &OffCan), now: (u64, &OffCan)) -> Option<Installing> {
        let named = |o: &OffCan| waiting_version(o).map(str::to_string);
        // (a reading kept before this word was: its status tells)
        let was = kept.cloned().or_else(|| {
            let says = words(before.1).is_some_and(|w| w.1);
            says.then(|| Installing { since_ms: before.0, at_ms: before.0, version: named(before.1) })
        });
        match words(now.1) {
            None => was,
            Some((_, false)) => None,
            Some((_, true)) => {
                let known = was.as_ref().and_then(|w| w.version.clone()).or_else(|| named(before.1));
                let version = named(now.1).or(known);
                // (another version is another install)
                let same = was.filter(|w| w.version.is_none() || w.version == version);
                Some(Installing { since_ms: same.map_or(now.0, |w| w.since_ms), at_ms: now.0, version })
            }
        }
    }
}

/// An input's last word of whether an update installs ([`installing`]).
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub input: Input,
    pub on: bool,
    /// Since when it says so, and when it last did.
    pub since_ms: u64,
    pub at_ms: u64,
    pub version: Option<String>,
}

impl Word {
    /// What a reading says, `kept` beside it; `None` when it has no word of it.
    pub fn read(r: &Reading<'_>, kept: Option<&Installing>) -> Option<Word> {
        let named = || waiting_version(r.values).map(str::to_string);
        let (on, since_ms, at_ms, version) = match (words(r.values), kept) {
            (Some((_, false)), _) => (false, r.at_ms, r.at_ms, None),
            (Some((_, true)), Some(k)) => (true, k.since_ms, r.at_ms, k.version.clone()),
            (Some((_, true)), None) => (true, r.at_ms, r.at_ms, named()),
            (None, Some(k)) => (true, k.since_ms, k.at_ms, k.version.clone()),
            (None, None) => return None,
        };
        Some(Word { input: r.input, on, since_ms, at_ms, version })
    }
}

/// What the car did, which ends an install said before it.
#[derive(Debug, Clone, Default)]
pub struct Did<'a> {
    /// When it last drove.
    pub drove_ms: Option<u64>,
    /// The versions inputs said it ran, each with when one said so.
    pub ran: Vec<(&'a str, u64)>,
    /// When the car's own word on CAN last was that one installs, now that it says none does: the end of that install.
    pub can_on_ms: Option<u64>,
}

impl Did<'_> {
    /// Whether the install `w` tells of is over: the car drove since, or ran its version, or its own word on CAN was on
    /// since, or up to [`INSTALL_ECHO_MS`] before it, and is off again (an off with no on since `w` began ends nothing
    /// else: the car begins minutes after an API says so). Of a word that names no version: another than before was first read since, or shortly before it (the car's
    /// bit on CAN, or an answer from a cache, still said so once the new version was read).
    fn over(&self, w: &Word) -> bool {
        fn part(v: &str) -> &str {
            v.split_whitespace().next().unwrap_or("")
        }
        let first = |v: &str| self.ran.iter().filter(|r| part(r.0) == part(v)).map(|r| r.1).min();
        let ran = match &w.version {
            Some(v) => first(v).is_some(),
            None => self.ran.iter().any(|new| {
                first(new.0).is_some_and(|t| {
                    t.saturating_add(INSTALLING_MAX_AGE_MS) > w.since_ms
                        && self.ran.iter().any(|old| old.1 < t && part(old.0) != part(new.0))
                })
            }),
        };
        ran || self.drove_ms.is_some_and(|t| t > w.since_ms)
            || self.can_on_ms.is_some_and(|t| t.saturating_add(INSTALL_ECHO_MS) >= w.since_ms)
    }
}

/// Whether an update installs at `now_ms`, by each input's last word of it (`words`), and the word that tells: the
/// newest that says so, read in the last [`INSTALLING_MAX_AGE_MS`] and not over since ([`Did`]). One input that says
/// none installs is no evidence against another that says so: it ends its own word alone. With none left that says so
/// it is `false` by the newest word, stale when all are too old (the car's own on CAN stays its last word).
pub fn installing<'a>(now_ms: u64, words: &'a [Word], did: &Did<'_>) -> Option<(Sourced<bool>, &'a Word)> {
    let stale = |w: &Word| {
        let kind = if w.on { Kind::Installing } else { Kind::Update };
        (w.on || w.input != Input::Smo) && now_ms.saturating_sub(w.at_ms) > max_age_ms(kind)
    };
    let on = words.iter().filter(|w| w.on && !stale(w) && !did.over(w)).max_by_key(|w| w.at_ms);
    let w = on.or_else(|| words.iter().max_by_key(|w| (!stale(w), w.at_ms)))?;
    Some((Sourced { value: on.is_some(), at_ms: w.at_ms, input: w.input, stale: stale(w) }, w))
}

/// A value with when it was read, which input gave it, and whether it is stale (older than its age limit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sourced<T> {
    pub value: T,
    pub at_ms: u64,
    pub input: Input,
    pub stale: bool,
}

/// The car's newest [`OffCan`] values across its inputs ([`fuse`]), each tagged with the input that gave it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OffCanNow {
    pub version: Option<Sourced<String>>,
    /// An update is waiting (available, scheduled, downloading or installing).
    pub update_available: Option<Sourced<bool>>,
    pub update_version: Option<Sourced<String>>,
    pub update_download_pct: Option<Sourced<f64>>,
    /// An update is installing ([`installing`]).
    pub update_installing: Option<Sourced<bool>>,
    pub locked: Option<Sourced<bool>>,
    /// Any window open: from one input's four windows (never mixed), `None` unless it gave all four or one open.
    pub windows_open: Option<Sourced<bool>>,
    /// Driver front, passenger front, driver rear, passenger rear.
    pub windows: [Option<Sourced<bool>>; 4],
    pub sunroof_state: Option<Sourced<String>>,
    pub sunroof_pct: Option<Sourced<f64>>,
    pub scheduled_charge_start_ms: Option<Sourced<u64>>,
    pub scheduled_departure_ms: Option<Sourced<u64>>,
    pub route_destination: Option<Sourced<String>>,
    pub route_km: Option<Sourced<f64>>,
    pub route_min: Option<Sourced<f64>>,
    pub route_traffic_min: Option<Sourced<f64>>,
}

impl OffCanNow {
    pub fn is_empty(&self) -> bool {
        *self == OffCanNow::default()
    }
}

/// Which value an age limit is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Version,
    Update,
    /// The word that an update installs (that none does: [`Kind::Update`]).
    Installing,
    Body,
    Schedule,
    Route,
}

/// How long a value of `kind` stays current after it was read.
pub fn max_age_ms(kind: Kind) -> u64 {
    match kind {
        Kind::Version => VERSION_MAX_AGE_MS,
        Kind::Update => UPDATE_MAX_AGE_MS,
        Kind::Installing => INSTALLING_MAX_AGE_MS,
        Kind::Body => BODY_MAX_AGE_MS,
        Kind::Schedule => SCHEDULE_MAX_AGE_MS,
        Kind::Route => ROUTE_MAX_AGE_MS,
    }
}

/// Whether an update status word says an update is waiting, and whether it is installing. `None` for a word not
/// known (never guessed).
pub fn update_words(status: &str) -> Option<(bool, bool)> {
    match status.trim().to_ascii_lowercase().as_str() {
        "" | "none" => Some((false, false)),
        "available" | "scheduled" | "downloading" | "downloading_wifi_wait" | "wifi_wait" | "downloaded" => {
            Some((true, false))
        }
        "installing" => Some((true, true)),
        _ => None,
    }
}

/// [`update_words`] of a reading's update status.
fn words(o: &OffCan) -> Option<(bool, bool)> {
    o.update_status.as_deref().and_then(update_words)
}

/// The version a reading says waits to be installed.
fn waiting_version(o: &OffCan) -> Option<&str> {
    o.update_version.as_deref().map(str::trim).filter(|v| !v.is_empty() && words(o).is_none_or(|w| w.0))
}

/// Whether the update the reading `r` says waits is installed: a newer one of `all` names its version as the car's.
fn installed_since(r: &Reading<'_>, all: &[Reading<'_>]) -> bool {
    waiting_version(r.values).is_some_and(|waits| {
        all.iter().any(|n| n.at_ms > r.at_ms && n.values.version.as_deref().is_some_and(|v| v.trim() == waits))
    })
}

/// The car's newest values across `readings` at `now_ms`, the inputs winning in `order` (see the module docs).
/// `update_installing` by the readings alone: what else ends an install is the caller's to give to [`installing`].
pub fn fuse(now_ms: u64, readings: &[Reading<'_>], order: &SourceOrder) -> OffCanNow {
    let mut rs: Vec<Reading<'_>> = readings.to_vec();
    rs.sort_by_key(|r| (order.rank(r.input), std::cmp::Reverse(r.at_ms)));
    let stale = |at: u64, kind: Kind| now_ms.saturating_sub(at) > max_age_ms(kind);
    fn pick<T: Clone>(
        rs: &[Reading<'_>],
        kind: Kind,
        stale: &dyn Fn(u64, Kind) -> bool,
        get: &dyn Fn(&OffCan) -> Option<T>,
    ) -> Option<Sourced<T>> {
        let all: Vec<Sourced<T>> = rs
            .iter()
            .filter_map(|r| {
                get(r.values).map(|value| Sourced {
                    value,
                    at_ms: r.at_ms,
                    input: r.input,
                    stale: stale(r.at_ms, kind),
                })
            })
            .collect();
        all.iter().find(|s| !s.stale).cloned().or_else(|| all.into_iter().next())
    }
    let st = &stale;
    let said: Vec<Word> = rs.iter().filter_map(|r| Word::read(r, None)).collect();
    let ran = rs.iter().filter_map(|r| Some((r.values.version.as_deref()?, r.at_ms))).collect();
    // (the update's values: from the readings whose update is not installed since)
    let ups: Vec<Reading<'_>> = rs.iter().copied().filter(|r| !installed_since(r, &rs)).collect();
    let mut out = OffCanNow {
        version: pick(&rs, Kind::Version, st, &|o| o.version.clone().filter(|v| !v.trim().is_empty())),
        update_available: pick(&ups, Kind::Update, st, &|o| words(o).map(|w| w.0)),
        update_version: pick(&ups, Kind::Update, st, &|o| waiting_version(o).map(str::to_string)),
        update_download_pct: pick(&ups, Kind::Update, st, &|o| {
            o.update_download_pct.filter(|p| (0.0..=100.0).contains(p) && words(o).is_none_or(|w| w.0))
        }),
        update_installing: installing(now_ms, &said, &Did { ran, ..Did::default() }).map(|i| i.0),
        locked: pick(&rs, Kind::Body, st, &|o| o.locked),
        windows_open: pick(&rs, Kind::Body, st, &|o| match o.windows {
            w if w.contains(&Some(true)) => Some(true),
            [Some(false), Some(false), Some(false), Some(false)] => Some(false),
            _ => o.windows_open,
        }),
        windows: [None, None, None, None],
        sunroof_state: pick(&rs, Kind::Body, st, &|o| o.sunroof_state.clone().filter(|s| !s.trim().is_empty())),
        sunroof_pct: pick(&rs, Kind::Body, st, &|o| o.sunroof_pct.filter(|p| (0.0..=100.0).contains(p))),
        // (a time that has passed is no schedule any more: an input goes on answering the last one for weeks. It is
        // left out, not moved on to the next day, which would be a guess)
        scheduled_charge_start_ms: pick(&rs, Kind::Schedule, st, &|o| {
            o.scheduled_charge_start_ms.filter(|t| *t > now_ms)
        }),
        scheduled_departure_ms: pick(&rs, Kind::Schedule, st, &|o| o.scheduled_departure_ms.filter(|t| *t > now_ms)),
        route_destination: pick(&rs, Kind::Route, st, &|o| {
            o.route_destination.clone().filter(|s| !s.trim().is_empty())
        }),
        route_km: pick(&rs, Kind::Route, st, &|o| o.route_km.filter(|k| *k >= 0.0)),
        route_min: pick(&rs, Kind::Route, st, &|o| o.route_min.filter(|k| *k >= 0.0)),
        route_traffic_min: pick(&rs, Kind::Route, st, &|o| o.route_traffic_min.filter(|k| *k >= 0.0)),
    };
    for i in 0..4 {
        out.windows[i] = pick(&rs, Kind::Body, st, &|o| o.windows[i]);
    }
    // (none waits: another input's older word of one is no version or % of it)
    if out.update_available.as_ref().is_some_and(|w| !w.value) {
        (out.update_version, out.update_download_pct) = (None, None);
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const H: u64 = 3_600_000;

    #[test]
    fn the_order_inputs_win_in_and_staleness() {
        let api = OffCan { locked: Some(true), version: Some("2026.32.5".into()), ..OffCan::default() };
        let fi = OffCan {
            locked: Some(false),
            windows: [Some(false); 4],
            update_status: Some("available".into()),
            update_version: Some("2026.38.1".into()),
            ..OffCan::default()
        };
        let now = 10 * H;
        let n = fuse(
            now,
            &[
                Reading { input: Input::TeslafiApi, at_ms: now - 60_000, values: &fi },
                Reading { input: Input::TeslaApi, at_ms: now - 120_000, values: &api },
            ],
            &SourceOrder::default(),
        );
        let l = n.locked.unwrap();
        assert_eq!((l.value, l.input, l.stale), (true, Input::TeslaApi, false), "the Tesla API wins over TeslaFi");
        assert_eq!(n.windows_open.as_ref().map(|w| (w.value, w.input)), Some((false, Input::TeslafiApi)));
        assert_eq!(n.update_available.as_ref().map(|w| w.value), Some(true));
        assert_eq!(n.update_installing.as_ref().map(|w| w.value), Some(false));
        assert_eq!(n.version.as_ref().map(|v| v.value.as_str()), Some("2026.32.5"));

        // the Tesla API stopped reading the car two hours ago: TeslaFi's fresh lock state wins
        let n = fuse(
            now,
            &[
                Reading { input: Input::TeslaApi, at_ms: now - 2 * H, values: &api },
                Reading { input: Input::TeslafiApi, at_ms: now - 60_000, values: &fi },
            ],
            &SourceOrder::default(),
        );
        assert_eq!(n.locked.as_ref().map(|l| (l.value, l.input, l.stale)), Some((false, Input::TeslafiApi, false)));
        // every input stopped: the first one's value, marked stale (the version stays current far longer)
        let n =
            fuse(now, &[Reading { input: Input::TeslaApi, at_ms: now - 2 * H, values: &api }], &SourceOrder::default());
        assert_eq!(n.locked.as_ref().map(|l| (l.value, l.stale)), Some((true, true)));
        assert_eq!(n.version.as_ref().map(|v| v.stale), Some(false));
        assert!(fuse(now, &[], &SourceOrder::default()).is_empty());

        // the car puts TeslaFi above the Tesla API: TeslaFi's lock state wins, the Tesla API still gives the version
        let order = SourceOrder::new(&[Input::TeslafiApi, Input::Smo, Input::TeslaApi, Input::TeslamateLocal]).unwrap();
        let n = fuse(
            now,
            &[
                Reading { input: Input::TeslaApi, at_ms: now - 30_000, values: &api },
                Reading { input: Input::TeslafiApi, at_ms: now - 60_000, values: &fi },
            ],
            &order,
        );
        assert_eq!(n.locked.as_ref().map(|l| (l.value, l.input)), Some((false, Input::TeslafiApi)));
        assert_eq!(n.version.as_ref().map(|v| v.input), Some(Input::TeslaApi));
    }

    /// A schedule time that has passed is none, however newly it was read; a coming one is given, also where the first
    /// input's has passed.
    #[test]
    fn a_schedule_time_that_has_passed_is_left_out() {
        let now = 1_800_000_000_000;
        let at = |start: u64, departure: u64| OffCan {
            scheduled_charge_start_ms: Some(start),
            scheduled_departure_ms: Some(departure),
            ..OffCan::default()
        };
        let times = |readings: &[Reading<'_>]| {
            let n = fuse(now, readings, &SourceOrder::default());
            (n.scheduled_charge_start_ms.map(|t| t.value), n.scheduled_departure_ms.map(|t| (t.value, t.input)))
        };
        let (past, coming) = (at(now - 11 * 24 * H, now), at(now + H, now + 2 * H));
        let old = Reading { input: Input::TeslaApi, at_ms: now - 60_000, values: &past };
        assert_eq!(times(&[old]), (None, None));
        let shown = |i: Input| (Some(now + H), Some((now + 2 * H, i)));
        let new = Reading { values: &coming, ..old };
        assert_eq!(times(&[new]), shown(Input::TeslaApi));
        assert_eq!(times(&[old, Reading { input: Input::TeslafiApi, ..new }]), shown(Input::TeslafiApi));
    }

    /// A reading of `input` `ago_ms` before `10 * H`.
    fn read(input: Input, ago_ms: u64, values: &OffCan) -> Reading<'_> {
        Reading { input, at_ms: 10 * H - ago_ms, values }
    }

    /// A reading's values: the car's version, the update status and the update's version and download %.
    fn update(version: &str, status: &str, waits: Option<&str>, pct: Option<f64>) -> OffCan {
        OffCan {
            version: Some(version.into()),
            update_status: Some(status.into()),
            update_version: waits.map(str::to_string),
            update_download_pct: pct,
            ..OffCan::default()
        }
    }

    /// Whether an update waits, its version, its download % and whether it installs.
    type Update = (Option<bool>, Option<String>, Option<f64>, Option<bool>);
    fn shown(readings: &[Reading<'_>]) -> Update {
        let n = fuse(10 * H, readings, &SourceOrder::default());
        (
            n.update_available.map(|x| x.value),
            n.update_version.map(|x| x.value),
            n.update_download_pct.map(|x| x.value),
            n.update_installing.map(|x| x.value),
        )
    }

    #[test]
    fn an_update_the_car_runs_by_a_newer_reading_no_longer_waits() {
        // the Tesla API stopped with the update installing; TeslaFi has read the car since
        let api = update("2026.32.5", "installing", Some("2026.38.1"), Some(100.0));
        let fi = update(" 2026.38.1", "", None, None);
        let both = [read(Input::TeslaApi, 2 * H, &api), read(Input::TeslafiApi, 60_000, &fi)];
        assert_eq!(shown(&both), (Some(false), None, None, Some(false)));
        // the other input's reading of that version older than the word of the update: it still waits, yet a version
        // the car ran already is not installing (an answer from a cache)
        let both = [read(Input::TeslaApi, 60_000, &api), read(Input::TeslafiApi, 2 * H, &fi)];
        assert_eq!(shown(&both), (Some(true), Some("2026.38.1".into()), Some(100.0), Some(false)));
    }

    const NEW: &str = "2026.38.1";

    /// A word said once, at `at_ms`.
    fn word(input: Input, on: bool, at_ms: u64) -> Word {
        Word { input, on, since_ms: at_ms, at_ms, version: None }
    }

    /// Whether an update installs at `10 * H`: the value, its input, how old it is and whether it is stale.
    fn told(words: &[Word], did: &Did<'_>) -> Option<(bool, Input, u64, bool)> {
        installing(10 * H, words, did).map(|(s, _)| (s.value, s.input, 10 * H - s.at_ms, s.stale))
    }

    #[test]
    fn any_input_that_says_an_update_installs_is_enough() {
        let (now, did) = (10 * H, Did::default());
        for input in [Input::Smo, Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal] {
            // every other input says none does, and later
            let others = [Input::Smo, Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal];
            let mut all: Vec<Word> =
                others.into_iter().filter(|i| *i != input).map(|i| word(i, false, now - 1_000)).collect();
            all.push(word(input, true, now - 60_000));
            assert_eq!(told(&all, &did), Some((true, input, 60_000, false)));
        }
        // its own newer word ends it: each input has one word, its last
        assert_eq!(told(&[word(Input::Smo, false, now)], &did), Some((false, Input::Smo, 0, false)));
        assert_eq!(told(&[], &did), None);
        // two say so: the newest word tells
        let two = [word(Input::TeslaApi, true, now - H), word(Input::Smo, true, now - 60_000)];
        assert_eq!(told(&two, &did), Some((true, Input::Smo, 60_000, false)));
    }

    #[test]
    fn only_the_word_installing_is_an_install() {
        for status in ["", "available", "scheduled", "downloading", "downloading_wifi_wait"] {
            let o = update("2026.32.5", status, Some(NEW), None);
            let w = Word::read(&read(Input::TeslaApi, 0, &o), None);
            assert_eq!(w.map(|w| w.on), Some(false), "{status:?}");
        }
        let o = update("2026.32.5", "something_new", Some(NEW), None);
        assert_eq!(Word::read(&read(Input::TeslaApi, 0, &o), None), None, "a word not known says nothing");
    }

    #[test]
    fn an_install_stands_two_hours_with_nothing_new() {
        let did = Did::default();
        for (ago, value, stale) in [(H, true, false), (2 * H, true, false), (2 * H + 1, false, true)] {
            let w = [word(Input::TeslaApi, true, 10 * H - ago)];
            assert_eq!(told(&w, &did), Some((value, Input::TeslaApi, ago, stale)), "{ago} ms");
        }
        // another input's word that none does is current for longer
        let w = [word(Input::TeslaApi, true, 7 * H), word(Input::TeslafiApi, false, 6 * H)];
        assert_eq!(told(&w, &did), Some((false, Input::TeslafiApi, 4 * H, false)));
        // the car's own last word on CAN stays, however long it sleeps
        assert_eq!(told(&[word(Input::Smo, false, H)], &did), Some((false, Input::Smo, 9 * H, false)));
    }

    #[test]
    fn a_drive_ends_an_install_said_before_it_also_one_a_cache_repeats() {
        // said since 1 h ago and again just now; the car drove half an hour ago
        let cached = Word { since_ms: 9 * H, ..word(Input::TeslafiApi, true, 10 * H - 1_000) };
        let drove = |t: u64| Did { drove_ms: Some(t), ..Did::default() };
        assert_eq!(told(std::slice::from_ref(&cached), &drove(9 * H + H / 2)).map(|t| t.0), Some(false));
        assert_eq!(told(&[cached], &drove(8 * H)).map(|t| t.0), Some(true), "parked since before it");
    }

    #[test]
    fn the_cars_own_word_going_off_ends_an_install_that_began_before() {
        // an API says so since 1 h ago, and still; the car's own word is off
        let api = Word { since_ms: 9 * H, ..word(Input::TeslaApi, true, 10 * H - 1_000) };
        let both = [api, word(Input::Smo, false, 10 * H - 60_000)];
        let on = |can_on_ms: Option<u64>| told(&both, &Did { can_on_ms, ..Did::default() }).map(|t| t.0);
        assert_eq!(on(None), Some(true), "it has not begun yet");
        assert_eq!(on(Some(9 * H - INSTALL_ECHO_MS - 1)), Some(true), "on for an install before this one");
        assert_eq!(on(Some(9 * H - INSTALL_ECHO_MS)), Some(false), "the same install, first told of late");
        assert_eq!(on(Some(9 * H)), Some(false));
        assert_eq!(on(Some(9 * H + H / 2)), Some(false));
    }

    #[test]
    fn the_new_version_ends_an_install_also_one_a_cache_repeats() {
        let w = |version: Option<&str>| {
            [Word { version: version.map(str::to_string), since_ms: 9 * H, ..word(Input::TeslafiApi, true, 10 * H) }]
        };
        let on = |version: Option<&str>, ran: &[(&'static str, u64)]| {
            told(&w(version), &Did { ran: ran.to_vec(), ..Did::default() }).map(|t| t.0)
        };
        let (old, new) = (("2026.32.5", H), ("2026.38.1 abc123", 9 * H + 60_000));
        assert_eq!(on(Some(NEW), &[old]), Some(true));
        assert_eq!(on(Some(NEW), &[old, new]), Some(false));
        // the old answer came back once the car ran it: said since after the new version was read
        assert_eq!(on(Some(NEW), &[old, (NEW, 8 * H)]), Some(false));
        // a word that names no version ends with one the car runs for the first time since, or shortly before it was
        // said again; one that runs for longer is no word against a later install
        assert_eq!(on(None, &[old, new]), Some(false));
        assert_eq!(on(None, &[old, (NEW, 8 * H)]), Some(false));
        assert_eq!(on(None, &[old, (NEW, 6 * H)]), Some(true));
        assert_eq!(on(None, &[old, ("2026.32.5", 9 * H + 60_000)]), Some(true), "another input's word of the old one");
        assert_eq!(on(None, &[new]), Some(true), "the first version ever read is no change");
    }

    #[test]
    fn the_word_kept_beside_an_inputs_readings() {
        let says = |status: &str, waits: Option<&str>| update("2026.32.5", status, waits, None);
        let nothing = OffCan { locked: Some(true), ..OffCan::default() };
        let kept = |since_ms: u64, at_ms: u64, v: Option<&str>| {
            Some(Installing { since_ms, at_ms, version: v.map(str::to_string) })
        };
        let (waits, on, bare) = (says("available", Some(NEW)), says("installing", Some(NEW)), says("installing", None));
        // it begins, named by the reading before where its own does not say
        let first = Installing::after(None, (1, &waits), (2, &bare));
        assert_eq!(first, kept(2, 2, Some(NEW)));
        // it goes on: since then, last said now
        let again = Installing::after(first.as_ref(), (2, &bare), (3, &on));
        assert_eq!(again, kept(2, 3, Some(NEW)));
        // a reading with no status, or one not known, leaves it as it was
        assert_eq!(Installing::after(again.as_ref(), (3, &on), (4, &nothing)), again);
        assert_eq!(Installing::after(again.as_ref(), (3, &on), (4, &says("something_new", None))), again);
        let silent = read(Input::TeslaApi, 0, &nothing);
        assert_eq!(Word::read(&silent, again.as_ref()).map(|w| (w.on, w.since_ms, w.at_ms)), Some((true, 2, 3)));
        // another status ends it, and a reading after that does not bring it back
        let ended = Installing::after(again.as_ref(), (3, &on), (4, &says("", None)));
        assert_eq!(ended, None);
        assert_eq!(Installing::after(None, (4, &says("", None)), (5, &nothing)), None);
        // another version is another install
        let other = says("installing", Some("2026.44.1"));
        assert_eq!(Installing::after(again.as_ref(), (3, &on), (9, &other)), kept(9, 9, Some("2026.44.1")));
        // a reading kept before the word was
        assert_eq!(Installing::after(None, (3, &on), (9, &on)), kept(3, 9, Some(NEW)));
        assert_eq!(Installing::after(None, (3, &on), (9, &nothing)), kept(3, 3, Some(NEW)));
    }

    #[test]
    fn no_update_waiting_has_no_version_or_percent_of_another_input() {
        let api = update("2026.38.1", "", None, None);
        // (its own word of the version it runs left out: only the Tesla API's none tells)
        let api = OffCan { version: None, ..api };
        let fi = update("2026.32.5", "downloading", Some("2026.38.1"), Some(35.0));
        let both = [read(Input::TeslaApi, 60_000, &api), read(Input::TeslafiApi, 2 * H, &fi)];
        assert_eq!(shown(&both), (Some(false), None, None, Some(false)));
        let api = OffCan { version: Some("2026.38.1".into()), ..api };
        let both = [read(Input::TeslaApi, 60_000, &api), read(Input::TeslafiApi, 2 * H, &fi)];
        assert_eq!(shown(&both), (Some(false), None, None, Some(false)));
    }

    #[test]
    fn another_input_names_the_version_of_an_update_the_first_says_waits() {
        let api = update("2026.32.5", "available", None, None);
        let fi = update("2026.32.5", "available", Some("2026.38.1"), None);
        let both = [read(Input::TeslaApi, 60_000, &api), read(Input::TeslafiApi, 120_000, &fi)];
        assert_eq!(shown(&both), (Some(true), Some("2026.38.1".into()), None, Some(false)));
    }

    /// A newer "none" of an input lower in the car's order does not go over the first's, the update not installed.
    #[test]
    fn the_order_holds_while_the_car_does_not_run_the_update() {
        let api = update("2026.32.5", "available", Some("2026.38.1"), None);
        let fi = update("2026.32.5", "", None, None);
        let both = [read(Input::TeslaApi, 2 * H, &api), read(Input::TeslafiApi, 60_000, &fi)];
        assert_eq!(shown(&both), (Some(true), Some("2026.38.1".into()), None, Some(false)));
    }

    #[test]
    fn update_words_and_windows_are_never_guessed() {
        assert_eq!(update_words(""), Some((false, false)));
        assert_eq!(update_words("Installing"), Some((true, true)));
        assert_eq!(update_words("something_new"), None);
        let half = OffCan { windows: [Some(false), None, None, None], ..OffCan::default() };
        let n = fuse(0, &[Reading { input: Input::TeslaApi, at_ms: 0, values: &half }], &SourceOrder::default());
        assert_eq!(n.windows_open, None, "three windows unknown: not all closed");
        assert_eq!(n.windows[0].as_ref().map(|w| w.value), Some(false));
        let none = OffCan {
            update_status: Some(String::new()),
            update_version: Some("2026.38.1".into()),
            ..OffCan::default()
        };
        let n = fuse(0, &[Reading { input: Input::TeslaApi, at_ms: 0, values: &none }], &SourceOrder::default());
        assert_eq!(n.update_version, None, "no update waiting: no waiting version");
    }
}
