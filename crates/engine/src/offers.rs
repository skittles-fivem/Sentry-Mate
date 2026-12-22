//! The updates each car was offered, and what came of them: the inputs keep only the newest status, so an update that
//! waited and then went would leave no trace.
//!
//! **What is kept** (`car/<id>/update_offers`): per offer its version, the version the car ran then, the inputs that
//! told of it, its steps (offered, downloading, downloaded, scheduled, installing: when each was first and last seen,
//! the highest %), when it was last seen waiting, and how it ended: installed, gone without installing, or replaced by
//! another version. Written when one of those changes, never per reading: the time it was last seen waiting is the
//! input's reading before the one that says otherwise. The imports' offers are kept apart
//! (`car/<id>/update_offers_imported`), since an import's rows move with it ([`crate::rehome`]).
//!
//! **What does not end an offer.** An input that says nothing (a car asleep, a TeslaFi row with an empty status, an
//! input that stopped; a local TeslaMate that says none is available and still names a newer version: its word is of
//! `available` alone); a reading older than the last; one single "none waits". It is gone once an input that had told
//! of it says at two readings [`CONFIRM_MS`] apart that none waits, or a second such input says so, while no other
//! input still says that it waits. When it went is a window: last seen waiting, first seen gone. A version installed
//! ends it at once: the car's own version is the one that waited. An offer one single reading told of is kept but not
//! shown until a second one does; it is dropped when the next says that none waits.
//!
//! **From before.** The first time a car's record is made, the newest readings the inputs had left are looked at: an
//! update one of them says waits is where its history begins (when it was offered is not known then). Older readings
//! were written over and can't be had back; TeslaFi's exports have theirs ([`fill_from_uploads`]).

use crate::query::software::{agree, newer, valid_version, version_part};
use crate::records::{self, NS};
use crate::{Engine, Event, Result, lock};
use db::Db;
use model::{CarId, Input, Inputs, OffCan};
use serde::{Deserialize, Serialize};

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 60 * MINUTE_MS;
/// How far apart an input's two readings that none waits must be.
const CONFIRM_MS: u64 = 5 * MINUTE_MS;
/// The same while the update was to install (the car restarts in the middle of it, and its answers are odd then).
const CONFIRM_INSTALL_MS: u64 = HOUR_MS;
/// How long another input that still says the update waits holds back the word of one that says none does.
const HELD_MS: u64 = 6 * HOUR_MS;
/// An update gone whose version the car runs this soon after was installed.
const INSTALLED_LATE_MS: u64 = 2 * HOUR_MS;
/// An input that stops telling of an update has its last word kept when it is this much newer than the one kept.
const QUIET_MS: u64 = 30 * MINUTE_MS;
/// An update is told as waiting while an input said so this lately (a car asleep over night still counts).
const HEARD_MS: u64 = 24 * HOUR_MS;
/// The offers kept per car (the newest).
const MOST: usize = 200;
/// Offers of one version an import told of this near each other are one.
const SAME_IMPORT_MS: u64 = 30 * 24 * HOUR_MS;

/// How far an update was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Offered,
    Downloading,
    /// Downloaded: it waits for its install.
    Downloaded,
    Scheduled,
    Installing,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Offered => "offered",
            Kind::Downloading => "downloading",
            Kind::Downloaded => "downloaded",
            Kind::Scheduled => "scheduled",
            Kind::Installing => "installing",
        }
    }

    /// The step a status word of a waiting update says ([`model::off_can::update_words`]).
    fn of(status: &str, pct: Option<f64>) -> Kind {
        let whole = pct.is_some_and(|p| p >= 100.0);
        match status {
            "installing" => Kind::Installing,
            "scheduled" => Kind::Scheduled,
            "downloaded" => Kind::Downloaded,
            _ if whole => Kind::Downloaded,
            "downloading" => Kind::Downloading,
            _ if pct.is_some_and(|p| p > 0.0) => Kind::Downloading,
            _ => Kind::Offered,
        }
    }
}

/// One step of an offer. `last_ms` is written when the update left the step, not while it stays in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub kind: Kind,
    pub first_ms: u64,
    pub last_ms: u64,
    /// The highest % seen in it.
    pub pct: Option<f64>,
    /// The input that said it first; none for an import's.
    pub input: Option<Input>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Installed,
    /// None waits any more, and the car runs the version it ran before.
    Gone,
    /// Another version was offered or installed instead.
    Replaced,
}

/// How an offer ended: between `from_ms` (last seen waiting) and `to_ms` (first seen otherwise).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct End {
    pub outcome: Outcome,
    pub from_ms: u64,
    pub to_ms: u64,
    /// The reading that made it sure.
    pub known_ms: u64,
    pub inputs: Inputs,
    /// The version that took its place.
    #[serde(default)]
    pub by: Option<String>,
    /// The car said it was in service mode in that window (a fact beside it, not a cause).
    #[serde(default)]
    pub service: bool,
}

/// An update a car was offered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub version: Option<String>,
    /// The version the car ran then.
    pub installed: Option<String>,
    pub inputs: Inputs,
    pub first_ms: u64,
    /// Last seen waiting, as far as it is written (see [`Step::last_ms`]).
    pub last_ms: u64,
    /// The step it is in, or was in last.
    pub now: Kind,
    /// In the order they were first seen.
    pub steps: Vec<Step>,
    /// Two readings told of it.
    pub sure: bool,
    /// It waited already when the record began: when it was offered is not known.
    #[serde(default)]
    pub from_start: bool,
    #[serde(default)]
    pub end: Option<End>,
    /// The car ran its version later, after it had gone.
    #[serde(default)]
    pub ran_ms: Option<u64>,
}

impl Offer {
    /// The highest % seen, 100 once it was downloaded.
    pub fn pct(&self) -> Option<f64> {
        self.steps.iter().filter_map(|s| s.pct).reduce(f64::max)
    }

    pub fn step(&self, kind: Kind) -> Option<&Step> {
        self.steps.iter().find(|s| s.kind == kind)
    }

    /// The input's last reading before `t` that still said it waits: its times are kept now that it says otherwise.
    fn leave(&mut self, before: Option<&Heard>) {
        let Some(b) = before else { return };
        let Some(w) = b.waits_as(self) else { return };
        self.last_ms = self.last_ms.max(b.at_ms);
        if let Some(s) = self.steps.iter_mut().find(|s| s.kind == w.kind) {
            s.last_ms = s.last_ms.max(b.at_ms);
            s.pct = s.pct.into_iter().chain(w.pct).reduce(f64::max);
        }
    }
}

/// An input's word against the open offer that one reading does not make sure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Doubt {
    input: Input,
    /// The other version it says waits; none: that none waits.
    says: Option<String>,
    first_ms: u64,
}

/// What a car keeps.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Rec {
    /// Oldest first. Only the last one can be open.
    offers: Vec<Offer>,
    doubts: Vec<Doubt>,
    /// The car said it was in service mode since the open offer was last seen waiting.
    service: bool,
}

/// What a reading says of a waiting update.
#[derive(Debug, Clone, PartialEq)]
enum Word {
    /// Nothing (no status, or one not known).
    Nothing,
    NoneWaits,
    Waits(Waiting),
}

#[derive(Debug, Clone, PartialEq)]
struct Waiting {
    kind: Kind,
    version: Option<String>,
    pct: Option<f64>,
}

/// One reading of an input, as this record takes it.
#[derive(Debug, Clone, PartialEq)]
struct Heard {
    input: Input,
    at_ms: u64,
    /// The version the car runs.
    runs: Option<String>,
    word: Word,
}

impl Heard {
    fn of(input: Input, at_ms: u64, v: &OffCan) -> Heard {
        let version =
            |s: &Option<String>| s.as_deref().map(version_part).filter(|s| valid_version(s)).map(str::to_string);
        let runs = version(&v.version);
        let status = v.update_status.as_deref().map(|s| s.trim().to_ascii_lowercase()).unwrap_or_default();
        let waits = version(&v.update_version);
        let names_newer = waits.as_ref().is_some_and(|w| runs.as_ref().is_none_or(|r| newer(w, r)));
        let word = match v.update_status.as_deref().and_then(model::off_can::update_words) {
            None => Word::Nothing,
            // (TeslaMate tells only whether one is available: one that downloads or installs may be none to it)
            Some((false, _)) if names_newer && input == Input::TeslamateLocal => Word::Nothing,
            Some((false, _)) => Word::NoneWaits,
            Some(_) => {
                // (the version the car runs already, or an older one: left over from before its install)
                let old = waits.is_some() && !names_newer;
                let pct = v.update_download_pct;
                let kind = Kind::of(&status, pct);
                if old { Word::Nothing } else { Word::Waits(Waiting { kind, version: waits, pct }) }
            }
        };
        Heard { input, at_ms, runs, word }
    }

    /// What it says of `o` when it says that `o` waits (a reading that names no version says so of any).
    fn waits_as(&self, o: &Offer) -> Option<&Waiting> {
        let Word::Waits(w) = &self.word else { return None };
        let same = match (&w.version, &o.version) {
            (Some(a), Some(b)) => agree(a, b),
            _ => true,
        };
        same.then_some(w)
    }
}

/// What a change is judged by besides the reading itself, read only when it is needed.
trait Around {
    /// The newest readings of every input.
    fn newest(&self) -> Vec<Heard>;
    /// Whether the car said it was in service mode at `from_ms` or later.
    fn service_since(&self, from_ms: u64) -> bool;
}

/// Takes the reading `now` of an input whose reading before it was `before`. Whether the record changed.
fn hear(rec: &mut Rec, before: Option<&Heard>, now: &Heard, around: &dyn Around) -> bool {
    let ran = runs(rec, before, now);
    let said = match &now.word {
        Word::Nothing => quiet(rec, before),
        Word::NoneWaits => none_waits(rec, before, now, around),
        Word::Waits(w) => waits(rec, before, now, w, around),
    };
    let over = rec.offers.len().saturating_sub(MOST);
    rec.offers.drain(..over);
    ran || said
}

/// The version the car runs, against the last offer.
fn runs(rec: &mut Rec, before: Option<&Heard>, now: &Heard) -> bool {
    let Some(v) = &now.runs else { return false };
    let Some(o) = rec.offers.last_mut() else { return false };
    let named = o.version.is_some();
    let same = o.version.as_deref().is_some_and(|w| agree(w, v));
    let moved = [&o.installed, &o.version].into_iter().flatten().any(|x| newer(v, x));
    match &mut o.end {
        None => {
            if now.at_ms <= o.first_ms {
                return false;
            }
            if !same && !moved {
                if o.installed.is_none() {
                    o.installed = Some(v.clone());
                    return true;
                }
                return false;
            }
            if !o.sure && named && !same {
                // (one reading alone told of it, and the car runs another: never sure that it waited)
                rec.offers.pop();
                rec.doubts.clear();
                rec.service = false;
                return true;
            }
            o.leave(before);
            let outcome = if same || !named { Outcome::Installed } else { Outcome::Replaced };
            o.version.get_or_insert_with(|| v.clone());
            o.sure = true;
            o.end = Some(End {
                outcome,
                from_ms: o.last_ms.min(now.at_ms),
                to_ms: now.at_ms,
                known_ms: now.at_ms,
                inputs: now.input.into(),
                by: (outcome == Outcome::Replaced).then(|| v.clone()),
                service: false,
            });
            rec.doubts.clear();
            rec.service = false;
            true
        }
        Some(end) if end.outcome == Outcome::Gone => {
            let runs_it = same || (!named && moved);
            if !runs_it || o.ran_ms.is_some() || now.at_ms <= end.from_ms {
                return false;
            }
            if now.at_ms <= end.to_ms.saturating_add(INSTALLED_LATE_MS) {
                // (its install: the word of none waiting came before the new version did)
                end.outcome = Outcome::Installed;
                (end.to_ms, end.known_ms) = (now.at_ms, now.at_ms);
                end.inputs.insert(now.input);
                o.version.get_or_insert_with(|| v.clone());
            } else {
                o.ran_ms = Some(now.at_ms);
            }
            true
        }
        Some(_) => false,
    }
}

/// An input that says nothing of an update: its last word that one waits is kept.
fn quiet(rec: &mut Rec, before: Option<&Heard>) -> bool {
    let Some(o) = rec.offers.last_mut().filter(|o| o.end.is_none()) else { return false };
    let Some(b) = before.filter(|b| b.waits_as(o).is_some()) else { return false };
    if b.at_ms < o.last_ms.saturating_add(QUIET_MS) {
        return false;
    }
    o.leave(before);
    true
}

/// Whether another input's newest reading still says `o` waits, at `since` or later; and the newest time before
/// `since` that one says so.
fn others_say(o: &Offer, input: Input, since: u64, around: &dyn Around) -> (bool, Option<u64>) {
    let all = around.newest();
    let say: Vec<u64> = all.iter().filter(|h| h.input != input && h.waits_as(o).is_some()).map(|h| h.at_ms).collect();
    (say.iter().any(|t| *t >= since), say.into_iter().filter(|t| *t < since).max())
}

/// Whether another input that told that the update went still said lately that none waits.
fn others_deny(end: &End, now: &Heard, around: &dyn Around) -> bool {
    let told = |h: &Heard| h.input != now.input && end.inputs.contains(h.input) && h.word == Word::NoneWaits;
    let all = around.newest();
    all.iter().any(|h| told(h) && now.at_ms < h.at_ms.saturating_add(HELD_MS))
}

fn none_waits(rec: &mut Rec, before: Option<&Heard>, now: &Heard, around: &dyn Around) -> bool {
    let Some(o) = rec.offers.last_mut().filter(|o| o.end.is_none()) else { return false };
    // (an input that never told of it may not know of updates at all)
    if !o.inputs.contains(now.input) || now.at_ms <= o.first_ms {
        return false;
    }
    if !o.sure {
        rec.offers.pop();
        rec.doubts.clear();
        return true;
    }
    let mut changed = false;
    if !rec.doubts.iter().any(|d| d.input == now.input && d.says.is_none()) {
        o.leave(before);
        rec.service |= around.service_since(o.last_ms);
        rec.doubts.retain(|d| d.input != now.input);
        rec.doubts.push(Doubt { input: now.input, says: None, first_ms: now.at_ms });
        changed = true;
    }
    let none: Vec<&Doubt> = rec.doubts.iter().filter(|d| d.says.is_none()).collect();
    let mine = none.iter().find(|d| d.input == now.input).map_or(now.at_ms, |d| d.first_ms);
    let since = none.iter().map(|d| d.first_ms).min().unwrap_or(mine);
    let installs = o.now >= Kind::Scheduled;
    let wait = if installs { CONFIRM_INSTALL_MS } else { CONFIRM_MS };
    let second = !installs && none.len() > 1;
    let for_ms = now.at_ms.saturating_sub(mine);
    if for_ms < wait && !second {
        return changed;
    }
    let (held, last) = others_say(o, now.input, since, around);
    if held && for_ms < HELD_MS {
        return changed;
    }
    o.last_ms = o.last_ms.max(last.unwrap_or(0));
    let to_ms = none.iter().map(|d| d.first_ms).filter(|t| *t > o.last_ms).min().unwrap_or(now.at_ms);
    o.end = Some(End {
        outcome: Outcome::Gone,
        from_ms: o.last_ms,
        to_ms,
        known_ms: now.at_ms,
        inputs: none.iter().map(|d| d.input).collect(),
        by: None,
        service: rec.service || around.service_since(o.last_ms),
    });
    rec.doubts.clear();
    rec.service = false;
    true
}

fn waits(rec: &mut Rec, before: Option<&Heard>, now: &Heard, w: &Waiting, around: &dyn Around) -> bool {
    let Some(o) = rec.offers.last_mut() else {
        rec.offers.push(first_seen(before, now, w));
        return true;
    };
    if let Some(end) = &o.end {
        if now.at_ms <= end.to_ms {
            return false;
        }
        let fits = now.waits_as(o).is_some();
        // the version the car runs since: one no newer is left over from before
        let since = match end.outcome {
            Outcome::Installed => o.version.as_deref(),
            Outcome::Replaced => end.by.as_deref(),
            Outcome::Gone => None,
        };
        let old = match (w.version.as_deref(), since) {
            (Some(v), Some(s)) => !newer(v, s),
            (None, Some(_)) => now.at_ms < end.to_ms.saturating_add(INSTALLED_LATE_MS),
            _ => false,
        };
        // (an input that never stopped saying it, against the others)
        let stuck = fits && before.is_some_and(|b| b.waits_as(o).is_some());
        // (nor one that lags, having said nothing in between: TeslaFi never says that none waits)
        if old || stuck || (fits && end.outcome == Outcome::Gone && others_deny(end, now, around)) {
            return false;
        }
        rec.offers.push(first_seen(before, now, w));
        return true;
    }
    if now.waits_as(o).is_some() {
        let doubts = rec.doubts.len();
        rec.doubts.retain(|d| d.input != now.input);
        let mut changed = rec.doubts.len() != doubts;
        if rec.doubts.is_empty() {
            changed |= std::mem::take(&mut rec.service);
        }
        if !o.sure && now.at_ms > o.first_ms {
            o.sure = true;
            changed = true;
        }
        if !o.inputs.contains(now.input) {
            o.inputs.insert(now.input);
            changed = true;
        }
        if o.version.is_none() && w.version.is_some() {
            o.version.clone_from(&w.version);
            changed = true;
        }
        return step(o, before, now, w) || changed;
    }
    // another version than the one that waits
    let Some(v) = w.version.as_deref() else { return false };
    let counts = o.inputs.contains(now.input) || o.version.as_deref().is_some_and(|x| newer(v, x));
    if now.at_ms <= o.first_ms || !counts {
        return false;
    }
    let says = |d: &Doubt| d.says.as_deref().is_some_and(|x| agree(x, v));
    let mut changed = false;
    if !rec.doubts.iter().any(|d| d.input == now.input && says(d)) {
        o.leave(before);
        rec.doubts.retain(|d| d.input != now.input);
        rec.doubts.push(Doubt { input: now.input, says: Some(v.to_string()), first_ms: now.at_ms });
        changed = true;
    }
    let mine = rec.doubts.iter().find(|d| d.input == now.input).map_or(now.at_ms, |d| d.first_ms);
    let second = rec.doubts.iter().any(|d| d.input != now.input && says(d));
    let since = rec.doubts.iter().filter(|d| says(d)).map(|d| d.first_ms).min().unwrap_or(mine);
    let for_ms = now.at_ms.saturating_sub(mine);
    if for_ms < CONFIRM_MS && !second {
        return changed;
    }
    let (held, last) = others_say(o, now.input, since, around);
    if held && for_ms < HELD_MS {
        return changed;
    }
    o.last_ms = o.last_ms.max(last.unwrap_or(0));
    let to_ms = since.max(o.last_ms);
    let inputs: Inputs = rec.doubts.iter().filter(|d| says(d)).map(|d| d.input).collect();
    let mut next = offer(now, w);
    (next.first_ms, next.sure, next.inputs) = (to_ms, true, inputs);
    if let Some(s) = next.steps.first_mut() {
        s.first_ms = to_ms;
    }
    next.installed = next.installed.or_else(|| o.installed.clone());
    if o.sure {
        o.end = Some(End {
            outcome: Outcome::Replaced,
            from_ms: o.last_ms,
            to_ms,
            known_ms: now.at_ms,
            inputs,
            by: Some(v.to_string()),
            service: false,
        });
    } else {
        rec.offers.pop();
    }
    rec.offers.push(next);
    rec.doubts.clear();
    rec.service = false;
    true
}

/// An offer an input tells of; when it is the input's very first reading, it may have waited long before.
fn first_seen(before: Option<&Heard>, now: &Heard, w: &Waiting) -> Offer {
    Offer { from_start: before.is_none(), ..offer(now, w) }
}

/// An offer as one reading tells of it.
fn offer(now: &Heard, w: &Waiting) -> Offer {
    let at = now.at_ms;
    Offer {
        version: w.version.clone(),
        installed: now.runs.clone(),
        inputs: now.input.into(),
        first_ms: at,
        last_ms: at,
        now: w.kind,
        steps: vec![Step { kind: w.kind, first_ms: at, last_ms: at, pct: w.pct, input: Some(now.input) }],
        sure: false,
        from_start: false,
        end: None,
        ran_ms: None,
    }
}

/// The step a reading that says `o` waits puts it in. Written: a step not seen before, one the input left, and the %
/// only as it is whole or 10 more than the one kept.
fn step(o: &mut Offer, before: Option<&Heard>, now: &Heard, w: &Waiting) -> bool {
    let moved = before.is_some_and(|b| b.waits_as(o).is_some_and(|p| p.kind != w.kind));
    if moved {
        o.leave(before);
    }
    let new = match o.steps.iter_mut().find(|s| s.kind == w.kind) {
        Some(s) => {
            let (had, has) = (s.pct.unwrap_or(-10.0), w.pct.unwrap_or(-10.0));
            let more = has > had && (has >= 100.0 || has >= had + 10.0);
            if more {
                s.pct = w.pct;
                s.last_ms = s.last_ms.max(now.at_ms);
                o.last_ms = o.last_ms.max(now.at_ms);
            }
            more
        }
        None => {
            let at = now.at_ms;
            o.steps.push(Step { kind: w.kind, first_ms: at, last_ms: at, pct: w.pct, input: Some(now.input) });
            o.last_ms = o.last_ms.max(at);
            if w.kind > o.now {
                o.now = w.kind;
            }
            true
        }
    };
    if moved {
        o.now = w.kind;
    }
    new || moved
}

/// A record begun from the newest readings the inputs left: what they still say.
fn begun(mut readings: Vec<Heard>) -> Rec {
    struct Alone;
    impl Around for Alone {
        fn newest(&self) -> Vec<Heard> {
            Vec::new()
        }
        fn service_since(&self, _: u64) -> bool {
            false
        }
    }
    readings.sort_by_key(|h| (h.at_ms, h.input));
    let mut rec = Rec::default();
    for h in &readings {
        hear(&mut rec, None, h, &Alone);
        // (one reading is all there is: it was the car's word until now)
        rec.offers.iter_mut().for_each(|o| (o.sure, o.from_start) = (true, true));
    }
    // (what came of an older one is not in them: when it ended is not known)
    rec.offers.retain(|o| o.end.is_none());
    rec.doubts.clear();
    rec
}

fn key(car: CarId) -> String {
    format!("car/{car}/update_offers")
}

/// The newest readings the inputs left.
fn newest(db: &Db, car: CarId) -> Result<Vec<Heard>> {
    let mut out = Vec::new();
    for input in Input::apis() {
        let m = records::api_meta(db, car, input)?.meta;
        if m.at_ms > 0 {
            out.push(Heard::of(input, m.at_ms, &m.off_can));
        }
        let o = records::off_can_of(db, car, input)?;
        if o.at_ms > 0 {
            out.push(Heard::of(input, o.at_ms, &o.values));
        }
    }
    Ok(out)
}

struct Stored<'a> {
    db: &'a Db,
    car: CarId,
}

impl Around for Stored<'_> {
    fn newest(&self) -> Vec<Heard> {
        newest(self.db, self.car).unwrap_or_default()
    }

    fn service_since(&self, from_ms: u64) -> bool {
        let on = |a: Option<bool>, b: Option<bool>| a == Some(true) || b == Some(true);
        for i in [Input::TeslaApi, Input::TeslamateLocal] {
            let Ok(r) = records::api_meta(self.db, self.car, i) else { continue };
            if r.meta.at_ms >= from_ms && on(r.meta.service_mode, r.meta.service_mode_plus) {
                return true;
            }
        }
        let now = self.db.entry(self.car).ok().flatten().and_then(|e| e.summary.now);
        let Some(n) = now else { return false };
        // (when the car sent that word, not when it sent anything: an old one stays in its newest values)
        let times = records::now_at(self.db, self.car).unwrap_or_default();
        let sent = |f: &str| times.get(f).copied().unwrap_or(if times.is_empty() { n.at_ms } else { 0 });
        let x = &n.sample.extra;
        (x.service_mode == Some(true) && sent("extra.service_mode") >= from_ms)
            || (x.service_mode_plus == Some(true) && sent("extra.service_mode_plus") >= from_ms)
    }
}

/// A car's offers as they are now, oldest first: the stored ones, or what the inputs' newest readings say before there
/// is a record; and whether the last one waits: an input's newest reading says so, read in the last [`HEARD_MS`].
pub(crate) fn offers(db: &Db, car: CarId) -> Result<(Vec<Offer>, bool)> {
    let readings = newest(db, car)?;
    let mut rec = match records::kept::<Rec>(db, NS, &key(car))? {
        Some(r) => r,
        None => begun(readings.clone()),
    };
    let mut waits = false;
    let lately = crate::now_ms().saturating_sub(HEARD_MS);
    if let Some(o) = rec.offers.last_mut().filter(|o| o.end.is_none()) {
        let from = o.first_ms;
        for h in readings.iter().filter(|h| h.at_ms >= from) {
            waits |= o.sure && h.at_ms >= lately && h.waits_as(o).is_some();
            o.leave(Some(h));
        }
    }
    rec.offers.retain(|o| o.sure);
    Ok((rec.offers, waits))
}

/// The last offer that is sure, only when it is gone (what the Overview tells), read without the inputs' readings.
pub(crate) fn last_gone(db: &Db, car: CarId) -> Result<Option<Offer>> {
    let rec = records::kept::<Rec>(db, NS, &key(car))?;
    let last = rec.and_then(|r| r.offers.into_iter().rev().find(|o| o.sure));
    Ok(last.filter(|o| o.end.as_ref().is_some_and(|e| e.outcome == Outcome::Gone)))
}

impl Engine {
    /// An input's newest reading, `now`, is about to be kept over `before` (each with its time; 0: there was none):
    /// what it says of a waiting update goes in the car's history. Called with the car's Now lock held; a trouble here
    /// never holds up the reading.
    pub(crate) fn update_heard(&self, input: Input, car: CarId, before: (u64, &OffCan), now: (u64, &OffCan)) {
        if let Err(x) = self.update_heard_now(input, car, before, now) {
            tracing::warn!("car {car}: noting what {} says of an update: {x}", input.name());
        }
    }

    fn update_heard_now(&self, input: Input, car: CarId, before: (u64, &OffCan), now: (u64, &OffCan)) -> Result<()> {
        let new = Heard::of(input, now.0, now.1);
        let old = (before.0 > 0).then(|| Heard::of(input, before.0, before.1));
        // (most readings: nothing said of an update, as before)
        let waited = old.as_ref().is_some_and(|b| b.word != Word::Nothing);
        if new.word == Word::Nothing && !waited && old.as_ref().is_some_and(|b| b.runs == new.runs) {
            return Ok(());
        }
        let db = &self.inner.db;
        let (mut rec, begins) = match records::kept::<Rec>(db, NS, &key(car))? {
            Some(r) => (r, false),
            None => (begun(newest(db, car)?), true),
        };
        let changed = hear(&mut rec, old.as_ref(), &new, &Stored { db, car });
        if changed || begins {
            records::put(db, NS, &key(car), &rec)?;
        }
        if changed {
            let from_ms = rec.offers.last().map_or(new.at_ms, |o| o.first_ms.min(new.at_ms));
            self.emit(Event::Rows { car, kinds: vec!["updates"], from_ms, to_ms: new.at_ms.saturating_add(1) });
        }
        Ok(())
    }
}

/// The offers whose words all came from `input` before `cut`: what moves when its data is dated again.
pub(crate) fn of_input_before(db: &Db, car: CarId, input: Input, cut: u64) -> Result<Vec<Offer>> {
    let rec = records::kept::<Rec>(db, NS, &key(car))?.unwrap_or_default();
    let ends = |o: &Offer| o.end.as_ref().is_none_or(|e| e.known_ms < cut && e.inputs.is_subset(input.into()));
    Ok(rec.offers.into_iter().filter(|o| o.inputs == Inputs::from(input) && o.last_ms < cut && ends(o)).collect())
}

/// Puts those offers at their new times, each only while it is still as it was. The caller holds the car's Now lock.
pub(crate) fn redate(db: &Db, car: CarId, all: &[Offer], f: impl Fn(u64) -> u64) -> Result<()> {
    if all.is_empty() {
        return Ok(());
    }
    let mut rec = records::kept::<Rec>(db, NS, &key(car))?.unwrap_or_default();
    let mut changed = false;
    for o in &mut rec.offers {
        if all.contains(o) {
            moved(o, &f);
            changed = true;
        }
    }
    if changed {
        rec.offers.sort_by_key(|o| o.first_ms);
        records::put(db, NS, &key(car), &rec)?;
    }
    Ok(())
}

fn moved(o: &mut Offer, f: &dyn Fn(u64) -> u64) {
    (o.first_ms, o.last_ms) = (f(o.first_ms), f(o.last_ms));
    o.ran_ms = o.ran_ms.map(f);
    for s in &mut o.steps {
        (s.first_ms, s.last_ms) = (f(s.first_ms), f(s.last_ms));
    }
    if let Some(e) = &mut o.end {
        (e.from_ms, e.to_ms, e.known_ms) = (f(e.from_ms), f(e.to_ms), f(e.known_ms));
    }
}

// ---- the imports' ----

static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn imported_key(car: CarId) -> String {
    format!("car/{car}/update_offers_imported")
}

/// The updates a car's imported rows said waited (TeslaFi's): when each was first and last seen waiting. What came of
/// them is not in those rows; the car's installed updates tell it.
pub(crate) fn imported(db: &Db, car: CarId) -> Result<Vec<Offer>> {
    Ok(records::kept(db, NS, &imported_key(car))?.unwrap_or_default())
}

fn change_imported(db: &Db, car: CarId, f: impl FnOnce(&mut Vec<Offer>)) -> Result<bool> {
    let _one = lock(&WRITING);
    let had = imported(db, car)?;
    let mut now = had.clone();
    f(&mut now);
    now.sort_by_key(|o| o.first_ms);
    let over = now.len().saturating_sub(2 * MOST);
    now.drain(..over);
    if now == had {
        return Ok(false);
    }
    records::put(db, NS, &imported_key(car), &now)?;
    Ok(true)
}

/// Those in the stretches `spans` (what moves with an import's rows).
pub(crate) fn imported_in(db: &Db, car: CarId, spans: &[(u64, u64)]) -> Result<Vec<Offer>> {
    let inside = |o: &Offer| spans.iter().any(|&(a, z)| a <= o.first_ms && o.first_ms <= z);
    Ok(imported(db, car)?.into_iter().filter(inside).collect())
}

pub(crate) fn take_imported(db: &Db, car: CarId, offers: &[Offer]) -> Result<()> {
    if offers.is_empty() {
        return Ok(());
    }
    change_imported(db, car, |v| v.retain(|o| !offers.contains(o))).map(drop)
}

/// Adds offers an import told of; one of the same version near one there widens that one (the next month's file).
/// Whether anything is new.
pub(crate) fn add_imported(db: &Db, car: CarId, offers: &[Offer]) -> Result<bool> {
    if offers.is_empty() {
        return Ok(false);
    }
    change_imported(db, car, |v| offers.iter().for_each(|o| join(v, o)))
}

/// Adds `o` to `all`: in one with the same version near it there, when there is one.
fn join(all: &mut Vec<Offer>, o: &Offer) {
    let near = |x: &Offer| {
        x.version == o.version
            && x.first_ms <= o.last_ms.saturating_add(SAME_IMPORT_MS)
            && o.first_ms <= x.last_ms.saturating_add(SAME_IMPORT_MS)
    };
    let Some(x) = all.iter_mut().find(|x| near(x)) else {
        all.push(o.clone());
        return;
    };
    if o.first_ms < x.first_ms {
        x.installed = o.installed.clone().or_else(|| x.installed.take());
    }
    (x.first_ms, x.last_ms) = (x.first_ms.min(o.first_ms), x.last_ms.max(o.last_ms));
    for s in &o.steps {
        match x.steps.iter_mut().find(|t| t.kind == s.kind) {
            Some(t) => {
                (t.first_ms, t.last_ms) = (t.first_ms.min(s.first_ms), t.last_ms.max(s.last_ms));
                t.pct = t.pct.into_iter().chain(s.pct).reduce(f64::max);
            }
            None => x.steps.push(s.clone()),
        }
    }
    x.steps.sort_by_key(|s| (s.first_ms, s.kind));
    x.now = x.steps.iter().max_by_key(|s| s.last_ms).map_or(x.now, |s| s.kind);
}

/// `all` with the imported offer `o`: in the live one it tells of too (then it is known when that was offered), else on
/// its own. The place of the one it went in.
pub(crate) fn with_imported(all: &mut [Offer], o: &Offer) -> Option<usize> {
    const DAY_MS: u64 = 24 * HOUR_MS;
    let same = |x: &Offer| {
        x.version == o.version
            && x.first_ms <= o.last_ms.saturating_add(DAY_MS)
            && o.first_ms <= x.last_ms.saturating_add(DAY_MS)
    };
    let i = all.iter().position(same)?;
    let x = &mut all[i];
    let (last_ms, now) = (x.last_ms, x.now);
    x.from_start &= x.first_ms <= o.first_ms;
    let mut one = vec![x.clone()];
    join(&mut one, o);
    if let Some(y) = one.pop() {
        *x = y;
    }
    // (how it ended is the live one's word)
    if x.end.is_some() {
        (x.last_ms, x.now) = (last_ms, now);
    }
    Some(i)
}

/// Offers an import's rows told of, as they are kept here.
pub(crate) fn from_rows(offers: Vec<import::UpdateOffered>) -> Vec<Offer> {
    let one = |o: import::UpdateOffered| {
        let mut out = Offer {
            version: o.version.filter(|v| valid_version(v)),
            installed: o.installed.filter(|v| valid_version(v)),
            inputs: Inputs::NONE,
            first_ms: o.first_ms,
            last_ms: o.last_ms,
            now: Kind::Offered,
            steps: Vec::new(),
            sure: true,
            from_start: false,
            end: None,
            ran_ms: None,
        };
        for s in &o.steps {
            let kind = Kind::of(&s.status, s.pct.filter(|_| s.status != "downloading"));
            out.steps.push(Step { kind, first_ms: s.first_ms, last_ms: s.last_ms, pct: s.pct, input: None });
        }
        out
    };
    // (two words of one step are one step)
    let mut all = Vec::new();
    for o in offers.into_iter().map(one) {
        let steps = Offer { steps: Vec::new(), ..o.clone() };
        let mut whole = vec![steps];
        join(&mut whole, &o);
        all.append(&mut whole);
    }
    all
}

/// Adds the offers a kept upload read again tells of, when its times are the ones the car's rows were stored at: most
/// of the newest `drives` read with them are the car's own (an upload can be read again in another time zone than it
/// was imported in, to find the right one).
pub(crate) fn add_replayed(e: &Engine, car: CarId, offers: &[Offer], drives: &[model::Drive]) -> Result<()> {
    let db = &e.inner.db;
    if offers.is_empty() {
        return Ok(());
    }
    let (mut had, mut n) = (0, 0);
    for d in drives.iter().rev().take(20) {
        n += 1;
        had += usize::from(db.get::<model::Drive>(car, d.id)?.is_some_and(|x| x.start_ms == d.start_ms));
    }
    if had * 2 > n && add_imported(db, car, offers)? {
        let from_ms = offers.iter().map(|o| o.first_ms).min().unwrap_or(0);
        let to_ms = offers.iter().map(|o| o.last_ms).max().unwrap_or(from_ms).saturating_add(1);
        e.emit(Event::Rows { car, kinds: vec!["updates"], from_ms, to_ms });
    }
    Ok(())
}

/// Moves imported offers with the rows they came from, dated again ([`crate::import_rezone`]).
pub(crate) fn dated(offers: &mut [Offer], f: &dyn Fn(u64) -> u64) {
    offers.iter_mut().for_each(|o| moved(o, f));
}

/// Set once a car's kept uploads were looked through ([`fill_from_uploads`]).
fn looked_key(car: CarId) -> String {
    format!("car/{car}/update_offers_looked")
}

/// The updates the TeslaFi exports imported before told of, read again from the imports' kept uploads, once per car
/// (an older server did not read those columns). The rows are read through [`crate::importer::ReplaySink`], which
/// keeps nothing else. A car whose uploads can't be read is looked at again at the next start. Work of its own, not a
/// step of another's: years of files take a while. It waits for nothing: with files to read and the web side that has
/// them still to come, it ends and is sent again then ([`Engine::import_replay_now`]).
pub(crate) fn fill_from_uploads(e: &Engine) -> Result<()> {
    let db = &e.inner.db;
    for car in crate::rehome::car_ids(e)? {
        e.stop_point()?;
        if records::kept::<bool>(db, NS, &looked_key(car))?.unwrap_or(false) || e.teslafi_utc_busy(car) {
            continue;
        }
        // (no TeslaFi import: nothing to look in, nothing written)
        if crate::importer::import_state(db, car)?.and_then(|s| s.teslafi).is_none_or(|t| t.pieces.is_empty()) {
            continue;
        }
        let Some(uploads) = e.import_replay_now() else { return Ok(()) };
        let read = uploads.updates(e, car);
        // (stopped meanwhile: not all may have been read, the next start does it again)
        e.stop_point()?;
        match read {
            Ok(()) => note_looked(db, car)?,
            Err(x) => tracing::warn!("car {car}: the updates its TeslaFi files tell of can't be read: {x:?}"),
        }
    }
    Ok(())
}

/// Notes that a car's kept uploads need no look ([`fill_from_uploads`]): they had it, or its first TeslaFi import was
/// this server's, which read what they tell as it came.
pub(crate) fn note_looked(db: &Db, car: CarId) -> Result<()> {
    records::put(db, NS, &looked_key(car), &true)
}

#[cfg(test)]
mod tests;
