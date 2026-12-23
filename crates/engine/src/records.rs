//! What the engine keeps for itself, in the db's sealed key/value store: which logs it has decoded (so a restart carries
//! on and nothing is decoded twice), each log's facts for the timeline, the idle cut points, windows being rebuilt,
//! rebuild jobs, CAN keys waiting for a car, and the costs charges keep.
//!
//! Per car, one record per UTC day the car's logs start on (a log is found from its name alone: the name carries its
//! UTC start), so the records a window needs are a few small files however long the history:
//!
//! ```text
//! engine  car/<id>              CarMeta: the days that have records, first and newest data
//! engine  car/<id>/day/<day>    DayRec: the logs that start that day (facts, or why their data is not used), cut points
//! engine  car/<id>/dirty        windows written to but not yet rebuilt (a crash between the two)
//! engine  car/<id>/rebuild      a rebuild of the car under way
//! engine  car/<id>/rebuild_asked whole rebuilds of the car asked for and not begun yet: their periods
//! engine  car/<id>/rebuild_asked_copied of those, the ones the copy a full rebuild works on has the change of
//! engine  car/<id>/preferred_asked  set since the rebuild a preferred key asks for is noted so ([`crate::jobs`])
//! engine  car/<id>/cleared_rows the drives and charges that rebuild cleared: made again, they take their ids back
//! engine  car/<id>/dropped_keys CAN keys taken from the car whose entries are not taken out yet
//! engine  car/<id>/key_samples  what CAN keys taken from the car leave to do: samples to write again, windows to rebuild
//! engine  car/<id>/redo/<what>  a narrow rebuild of the car asked for and not done yet ([`Redo`]: its positions read
//!                               again, its inputs joined again)
//! engine  car/<id>/charger-types  the kinds of charger an admin set on charges, by the charge's time
//! engine  car/<id>/costs/<mon>  the costs of the charges that start that month (UTC), kept across rebuilds
//! engine  keys/waiting          CAN keys no car claims yet
//! engine  tokens/cars           upload tokens made on a car's page, and that car
//! engine  car/<id>/now_at       when each of the car's newest values was recorded
//! engine  car/<id>/now_from     which of the car's newest values came from the Tesla API (the rest are SMO's)
//! engine  car/<id>/smo_gps      whether SMO's GPS fixes are used for the car's live position ([`SmoGps`])
//! engine  car/<id>/api/<day>    what the Tesla API saw of the car's state that UTC day (spans, clipped to the day)
//! engine  car/<id>/api_dirty    Tesla API data stored but not yet built into the timeline
//! engine  car/<id>/dirty_going, car/<id>/api_dirty_going  the long windows of those notes built in slices and not
//!                               yet to their end: start, end, where the rest noted starts, the write's stamp,
//!                               the stamp of the last build of it from its start ([`noted_going`])
//! engine  car/<id>/api_since_seed  API data stored since a full rebuild of the car began its copy (built in at its
//!                               switch)
//! engine  car/<id>/stream_out   the seconds of the stored Tesla API samples that are no reading of the car, as runs
//! engine  car/<id>/stream_checked  set once the car's stored samples were looked through for them, and its rows
//!                               for places left out ([`crate::stream_out`])
//! engine  car/<id>/left_out     per input, how many readings were left out as they could not be right ([`crate::guarding`])
//! engine  car/<id>/api_meta     the Tesla API's newest values beside the samples (version, settings, charger)
//! engine  car/<id>/teslamate_local_api_meta  local TeslaMate's (the energy added, the estimated range)
//! engine  car/<id>/teslafi_off_can  TeslaFi's newest values no CAN message carries (lock, windows, update ...)
//! engine  car/<id>/teslamate_local_off_can  the same from the owner's own TeslaMate
//! engine  car/<id>/input_versions  the versions the API inputs said the car ran, a stretch per version
//! engine  car/<id>/update_offers  the updates the inputs said waited to be installed, and what came of them
//!                               ([`crate::offers`]); update_offers_imported: those TeslaFi's exports told of;
//!                               update_offers_looked: the kept exports were read again for them
//! engine  car/<id>/fw/...       the firmware fingerprints of the car's logs, their history and the updates found
//!                               from them ([`crate::firmware`])
//! engine  trim/<key>/<month>    which old logs of a CAN key's month are trimmed, and which were left whole and why
//!                               ([`crate::trim`]; a cache: a trimmed log says so itself)
//! ```

use crate::Result;
use db::Db;
use model::CarId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use timeline::LogFacts;

pub(crate) const NS: &str = "engine";

/// The version of how logs are decoded here (with the timeline's rules): entries made by another are made again.
/// 2: a left-out log's hole is held to a few minutes around its name's start (its sidecar's span is not signed).
/// 3: each log's firmware fingerprints are kept ([`crate::firmware`]): older logs are read again for them.
/// 4: a left-out log's hole is its own span alone, held to its name's minute ([`crate::pipeline`]'s `side_span`),
///    never bounded by the car's newest data when it was worked on: holes stored before are made again.
pub const DECODE_VERSION: u32 = 4;

/// The version stamp an entry carries: this crate's decoding and the timeline's rules.
pub(crate) fn rules() -> u32 {
    DECODE_VERSION * 1000 + timeline::RULES_VERSION
}

pub(crate) const DAY_MS: u64 = 86_400_000;

pub(crate) fn day_of(ms: u64) -> u32 {
    u32::try_from(ms / DAY_MS).unwrap_or(u32::MAX)
}

/// The UTC start of a log, from its name.
pub(crate) fn name_start_ms(name: &str) -> Option<u64> {
    let n = trust::LogName::parse(name)?;
    u64::try_from(n.started_ms).ok()
}

/// What became of one log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Outcome {
    /// Decoded: its facts, and the span its samples were written to.
    Decoded { facts: LogFacts, samples_from_ms: Option<u64>, samples_to_ms: Option<u64>, samples: u32 },
    /// Not used (its check failed, or it could not be read): a hole in the car's history, unknown, never asleep.
    Hole { from_ms: u64, to_ms: u64, reason: String },
}

/// One log's entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    /// The CAN key the log came from.
    pub key: String,
    pub outcome: Outcome,
    /// The DBC set it was decoded with (`tesla-3y`, `tesla-sx-legacy`).
    pub profile: String,
    /// [`DECODE_VERSION`] and the timeline's rules it was made with.
    pub rules: u32,
    /// Whether its check allowed its data when it was worked on.
    pub usable: bool,
    /// What its check said (`verified`, `unsigned`, `failed`, ...), and why.
    pub status: String,
    pub reason: Option<String>,
    /// When it was worked on.
    pub done_ms: u64,
    /// Whether the Screenmate's own GPS frames gave it positions (only such a log reads otherwise when the car's GPS
    /// layout changes); not known for logs decoded before it was noted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_gps: Option<bool>,
}

/// The kinds of log left out, as [`LogEntry::hole_kind`] names them.
pub mod hole {
    /// The bridge could not sign it (its sidecar says why): the owner may choose to use it.
    pub const COULD_NOT_SIGN: &str = "could_not_sign";
    /// It has no signature although the car is paired: the owner may choose to use it.
    pub const NOT_SIGNED: &str = "not_signed";
    /// Its check failed otherwise (a bad signature, another key's, changed since signed, a wrong name).
    pub const FAILED_CHECK: &str = "failed_check";
    /// It names another car's VIN than the car's.
    pub const OTHER_VIN: &str = "other_vin";
    /// It could not be read (a damaged file).
    pub const UNREADABLE: &str = "unreadable";
    /// The server recorded it but no longer has it, and has asked the car to send it again: not an error.
    pub const NOT_STORED: &str = "not_stored";
}

impl LogEntry {
    /// Why this log was left out (`None` when it was decoded): one of [`hole`]'s words.
    pub fn hole_kind(&self) -> Option<&'static str> {
        let Outcome::Hole { reason, .. } = &self.outcome else { return None };
        Some(match reason.as_str() {
            "not_stored" => hole::NOT_STORED,
            "other_vin" => hole::OTHER_VIN,
            r if r.starts_with("unreadable") => hole::UNREADABLE,
            _ => match (self.status.as_str(), self.reason.as_deref()) {
                ("could_not_sign", _) => hole::COULD_NOT_SIGN,
                ("failed", Some(trust::NOT_SIGNED_BUT_PAIRED)) => hole::NOT_SIGNED,
                _ => hole::FAILED_CHECK,
            },
        })
    }

    pub fn span(&self) -> (u64, u64) {
        match &self.outcome {
            Outcome::Decoded { facts, .. } => facts.span(),
            Outcome::Hole { from_ms, to_ms, .. } => (*from_ms, *to_ms),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DayRec {
    pub logs: BTreeMap<String, LogEntry>,
    /// The timeline's idle cut points that fall on this day (ms, sorted).
    #[serde(default)]
    pub cuts: Vec<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CarMeta {
    /// Days (since 1970, UTC) that have a [`DayRec`].
    pub days: BTreeSet<u32>,
    /// The earliest and latest data of any log worked on.
    pub first_ms: Option<u64>,
    pub newest_ms: Option<u64>,
    /// Logs decoded and logs left out, in all.
    pub decoded: u64,
    pub holes: u64,
    /// The logs left out, by why ([`LogEntry::hole_kind`]); their sum is `holes` for logs worked on since this was
    /// kept (an older record has fewer).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub holes_by: BTreeMap<String, u64>,
    /// When a log was last worked on, and how long it took (ms).
    pub last_done_ms: Option<u64>,
    pub last_took_ms: Option<u64>,
    /// When the newest log worked on arrived (its upload, not when it was worked on: a re-decode keeps it).
    #[serde(default)]
    pub last_arrived_ms: Option<u64>,
    /// Since when the car is in its state, as its Now says it (a drive's or charge's start while one is under way,
    /// else the start of the newest span of that state), kept as the timeline is rebuilt so the fleet lists read it
    /// without opening the car.
    #[serde(default)]
    pub state_since_ms: Option<u64>,
    /// The state `state_since_ms` is the start of, as the car's Now said it then (its state word: `parked`,
    /// `driving`, ...): a Now that says another state since never takes that time as its own. None: kept before it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_since_word: Option<String>,
    /// Days (since 1970, UTC) with Tesla API state spans.
    #[serde(default)]
    pub api_days: BTreeSet<u32>,
    /// The newest Tesla API data (when it was recorded) and when it came.
    #[serde(default)]
    pub api_last_ms: Option<u64>,
    #[serde(default)]
    pub api_received_ms: Option<u64>,
    /// The same for TeslaFi's API: days with its state spans, its newest data and when it came.
    #[serde(default)]
    pub teslafi_days: BTreeSet<u32>,
    #[serde(default)]
    pub teslafi_last_ms: Option<u64>,
    #[serde(default)]
    pub teslafi_received_ms: Option<u64>,
    /// The same for the local TeslaMate (MQTT).
    #[serde(default)]
    pub tmlocal_days: BTreeSet<u32>,
    #[serde(default)]
    pub tmlocal_last_ms: Option<u64>,
    #[serde(default)]
    pub tmlocal_received_ms: Option<u64>,
    /// The decoding the history was made with ([`crate::full::derived_version`]); none: made before it was kept.
    #[serde(default)]
    pub version: Option<String>,
}

impl CarMeta {
    /// Takes a log into the counts of logs decoded and left out, by its [`LogEntry::hole_kind`].
    pub(crate) fn count(&mut self, kind: Option<&str>) {
        match kind {
            None => self.decoded += 1,
            Some(k) => {
                self.holes += 1;
                *self.holes_by.entry(k.to_string()).or_default() += 1;
            }
        }
    }

    /// Takes `e` out of the counts of logs decoded and left out (it is worked on again, or is gone).
    pub(crate) fn uncount(&mut self, e: &LogEntry) {
        match e.hole_kind() {
            None => self.decoded = self.decoded.saturating_sub(1),
            Some(k) => {
                self.holes = self.holes.saturating_sub(1);
                if let Some(n) = self.holes_by.get_mut(k) {
                    *n = n.saturating_sub(1);
                    if *n == 0 {
                        self.holes_by.remove(k);
                    }
                }
            }
        }
    }

    /// The days with state spans, the newest data and when it came, of one API input (none for SMO, which keeps its
    /// own in its logs). Every input is named, so a new one must be given its own fields here.
    pub(crate) fn api_track(&mut self, input: model::Input) -> Option<ApiTrack<'_>> {
        match input {
            model::Input::Smo => None,
            model::Input::TeslaApi => Some(ApiTrack {
                days: &mut self.api_days,
                last_ms: &mut self.api_last_ms,
                received_ms: &mut self.api_received_ms,
            }),
            model::Input::TeslafiApi => Some(ApiTrack {
                days: &mut self.teslafi_days,
                last_ms: &mut self.teslafi_last_ms,
                received_ms: &mut self.teslafi_received_ms,
            }),
            model::Input::TeslamateLocal => Some(ApiTrack {
                days: &mut self.tmlocal_days,
                last_ms: &mut self.tmlocal_last_ms,
                received_ms: &mut self.tmlocal_received_ms,
            }),
            // no car's input
            model::Input::WallConnector => None,
        }
    }

    /// The days with state spans of one API input ([`Self::api_track`]).
    pub(crate) fn api_days_of(&self, input: model::Input) -> Option<&BTreeSet<u32>> {
        match input {
            model::Input::Smo => None,
            model::Input::TeslaApi => Some(&self.api_days),
            model::Input::TeslafiApi => Some(&self.teslafi_days),
            model::Input::TeslamateLocal => Some(&self.tmlocal_days),
            model::Input::WallConnector => None,
        }
    }

    /// The newest data of one API input (when it was recorded), and when it came.
    pub(crate) fn api_times(&self, input: model::Input) -> (Option<u64>, Option<u64>) {
        match input {
            model::Input::Smo => (None, None),
            model::Input::TeslaApi => (self.api_last_ms, self.api_received_ms),
            model::Input::TeslafiApi => (self.teslafi_last_ms, self.teslafi_received_ms),
            model::Input::TeslamateLocal => (self.tmlocal_last_ms, self.tmlocal_received_ms),
            model::Input::WallConnector => (None, None),
        }
    }

    /// When any input's data last came: SMO's newest log or an API's newest reading. A time later than now is none
    /// (as [`CarMeta::arrived_ms`]).
    pub(crate) fn received_ms(&self) -> Option<u64> {
        let now = crate::now_ms();
        let known = |t: &u64| !ingest::contacts::ahead(*t, now);
        let apis = model::Input::apis().filter_map(|i| self.api_times(i).1).filter(known);
        apis.max().max(self.arrived_ms(now))
    }

    /// When the newest log worked on arrived, by the clock's `now_ms`: not one noted as later than now (it came while
    /// the server's clock was ahead), which would keep the car looking live until then.
    pub fn arrived_ms(&self, now_ms: u64) -> Option<u64> {
        self.last_arrived_ms.filter(|&t| !ingest::contacts::ahead(t, now_ms))
    }

    /// Notes that a log arrived at `at_ms`; whether that changed anything. A time kept from while the server's clock
    /// was ahead gives way to it; one that is itself later than now is not noted.
    pub(crate) fn note_arrived(&mut self, at_ms: u64) -> bool {
        let now = crate::now_ms();
        if ingest::contacts::ahead(at_ms, now) {
            return false;
        }
        let newest = self.arrived_ms(now).max(Some(at_ms));
        let changed = newest != self.last_arrived_ms;
        self.last_arrived_ms = newest;
        changed
    }
}

/// One API input's fields in [`CarMeta`].
pub(crate) struct ApiTrack<'a> {
    pub days: &'a mut BTreeSet<u32>,
    pub last_ms: &'a mut Option<u64>,
    pub received_ms: &'a mut Option<u64>,
}

/// A rebuild of a car under way (kept so a restart carries on with it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RebuildMark {
    pub from_ms: u64,
    pub to_ms: u64,
    pub started_ms: u64,
    /// Whether the window was cleared (all of it): then carrying on only works on the logs not done again yet.
    #[serde(default)]
    pub cleared: bool,
    /// Whether no drive or charge worked out from logs went on across the period's end when it was cleared (or
    /// the period runs to the end of the history): then its logs can rebuild their windows once per run of them.
    /// A mark from before this was kept says no.
    #[serde(default)]
    pub end_clear: bool,
    /// Where the earliest drive or charge worked out from logs that went on across the period's end began, when it
    /// was cleared: its part after the end is kept, so only the logs from shortly before that start are rebuilt a
    /// window each, those before it once per run of logs (`TAIL_MARGIN_MS`). `None` where none
    /// did (see `end_clear`), and in a mark from before this was kept.
    #[serde(default)]
    pub cut_from_ms: Option<u64>,
    /// When the window was cleared (`None`: not yet, or a mark from before this was kept): a repair of the drives
    /// table that came before it is covered by this rebuild ([`crate::repair::covers`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleared_ms: Option<u64>,
}

/// A CAN key no car claims yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitingKey {
    pub first_seen_ms: u64,
    pub last_upload_ms: u64,
    pub logs_waiting: u64,
    /// An admin took it from its car: it waits for an admin, whatever [`crate::NewKeys`] says.
    #[serde(default)]
    pub held: bool,
}

/// What a charge cost, kept with the charge across rebuilds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostEntry {
    pub amount: f64,
    pub currency: String,
    /// `tariff` (the place's price when the charge ended), `manual` (typed in), `free_supercharging`, `teslamate`.
    pub source: String,
    /// For a manual cost: `total`, `per_kwh` or `per_minute`, the amount as entered, and the energy it is over
    /// (`grid`, `pack` or `billed`: the kWh typed with it).
    pub mode: Option<String>,
    pub entered: Option<f64>,
    pub energy_basis: Option<String>,
    /// The place it was priced at, and the parts per rate (tariff costs).
    pub place: Option<u32>,
    #[serde(default)]
    pub parts: Vec<CostPart>,
    pub session_fee: Option<f64>,
    pub gap_ms: u64,
    pub at_ms: u64,
    /// With tiered prices: the billing cycle the charge was priced in.
    #[serde(default)]
    pub cycle: Option<TierCycle>,
    /// What a place's price was worked out from (tariff costs made since this was kept): the charge's end and the
    /// energy priced. A charge that has grown since (a late log) is priced again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<PricedOf>,
    /// A Supercharger invoice's cost (worked out whenever it is read, never kept): the energy billed and the rate it
    /// was billed at ([`crate::invoices::cost_of`]). A typed cost's (kept with it): the kWh the charger billed, where
    /// they were typed, and the rate where it was typed per kWh ([`crate::costs::set_manual_billed`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed: Option<Billed>,
    /// Where a place's price took the charge to be by a position from before it (latitude, longitude): the cost goes
    /// once the charge is not there ([`crate::costs::elsewhere`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stood: Option<(f64, f64)>,
}

/// What a charge's invoices billed: the kWh billed (by energy or by the minute, where the invoice gives them; 0 when
/// none does), and the price per kWh of the charging billed by the kWh (its fees over their kWh; none when the
/// charging was billed by the minute or gives no rate); and the tax, where the invoices' PDFs gave it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Billed {
    pub kwh: f64,
    pub rate: Option<f64>,
    /// `rate` is with the invoices' tax (their charging fees times total over subtotal); the price before tax is
    /// `rate_before_tax`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_tax: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_before_tax: Option<f64>,
    /// The cost before tax and the tax, where the PDF of an invoice gave its tax (the cost is their sum).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax: Option<TaxSplit>,
    /// Why the tax of an invoice of Tesla's is not in the cost (it is the history's figure, before tax).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tax_unread: Option<TaxUnread>,
}

/// A cost's part before tax and its tax.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TaxSplit {
    pub before_tax: f64,
    pub tax: f64,
}

/// Why an invoice's tax is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaxUnread {
    /// Its PDF is not downloaded (yet).
    NoPdf,
    /// Its PDF is not read yet (a server just updated reads them soon after it starts).
    NotRead,
    /// Its PDF could not be read, or its amounts are not the history's.
    Unreadable,
}

impl TaxUnread {
    pub fn word(self) -> &'static str {
        match self {
            TaxUnread::NoPdf => "no_pdf",
            TaxUnread::NotRead => "not_read",
            TaxUnread::Unreadable => "unreadable",
        }
    }
}
/// The charge a tariff cost was worked out from: its span, and its energy (the grid's, else what went into the pack).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PricedOf {
    /// Its start (`None` on a cost kept by a server before, which did not note it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ms: Option<u64>,
    pub end_ms: u64,
    pub kwh: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostPart {
    pub rate: Option<String>,
    pub per_kwh: f64,
    pub kwh: f64,
    pub cost: f64,
    /// A step of tiered prices: its range of the cycle's kWh (`to_kwh` `None`: no end).
    #[serde(default)]
    pub from_kwh: Option<f64>,
    #[serde(default)]
    pub to_kwh: Option<f64>,
}

/// The billing cycle of a charge priced by steps: `[start_ms, end_ms)`, and the cycle's kWh before it (the household's
/// use plus the earlier charges at the place).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierCycle {
    pub start_ms: u64,
    pub end_ms: u64,
    pub before_kwh: f64,
}

pub(crate) fn get<T: DeserializeOwned>(db: &Db, ns: &str, key: &str) -> Result<Option<T>> {
    match db.kv().get(ns, key)? {
        Some(b) => Ok(Some(serde_json::from_slice(&b).map_err(|e| crate::Error::Damaged(format!("{key}: {e}")))?)),
        None => Ok(None),
    }
}

/// A kept working value (a cache): as [`get`], but one that no longer reads (kept by an older version in another
/// shape, or damaged) is as if none was kept, and is worked out again rather than failing the request.
pub(crate) fn kept<T: DeserializeOwned>(db: &Db, ns: &str, key: &str) -> Result<Option<T>> {
    Ok(db.kv().get(ns, key)?.and_then(|b| serde_json::from_slice(&b).ok()))
}

pub(crate) fn put<T: Serialize>(db: &Db, ns: &str, key: &str, v: &T) -> Result<()> {
    put_waited(db, ns, key, v).map(drop)
}

/// [`put`] with a note for the lists' digest ([`crate::digest`]), made only when something observes the store.
pub(crate) fn put_noted<T: Serialize>(
    db: &Db,
    ns: &str,
    key: &str,
    v: &T,
    note: impl FnOnce() -> crate::digest::Note,
) -> Result<()> {
    let b = serde_json::to_vec(v).map_err(|e| crate::Error::Damaged(format!("{key}: {e}")))?;
    if db.kv().observed() {
        db.kv().put_noted(ns, key, &b, &note())?;
    } else {
        db.kv().put_waited(ns, key, &b)?;
    }
    Ok(())
}

/// The note of a car's meta record for the lists' digest.
fn meta_note(m: &CarMeta) -> crate::digest::Note {
    crate::digest::Note::Meta(std::sync::Arc::new(m.clone()))
}

/// [`put`], and how long it waited for the store's own locks ([`db::Kv::put_waited`]).
fn put_waited<T: Serialize>(db: &Db, ns: &str, key: &str, v: &T) -> Result<std::time::Duration> {
    let b = serde_json::to_vec(v).map_err(|e| crate::Error::Damaged(format!("{key}: {e}")))?;
    Ok(db.kv().put_waited(ns, key, &b)?)
}

fn car_key(car: CarId) -> String {
    format!("car/{car}")
}

pub(crate) fn meta(db: &Db, car: CarId) -> Result<CarMeta> {
    let key = car_key(car);
    if let Some(m) = held_get::<CarMeta>(db, &key) {
        return Ok(m.as_deref().cloned().unwrap_or_default());
    }
    Ok(get(db, NS, &key)?.unwrap_or_default())
}

/// A car's meta record as written, never what a hold keeps in memory before its write (the lists' digest:
/// [`crate::digest`]).
pub(crate) fn meta_stored(db: &Db, car: CarId) -> Result<CarMeta> {
    Ok(get(db, NS, &car_key(car))?.unwrap_or_default())
}

/// A car's meta record (for readers outside the engine, such as the connections overview's upload counts): the
/// defaults when the car has none yet.
pub fn car_meta(db: &Db, car: CarId) -> Result<CarMeta> {
    meta(db, car)
}

/// Writes a car's meta record as it is given, for tests of what reads it.
#[doc(hidden)]
pub fn put_car_meta(db: &Db, car: CarId, m: &CarMeta) -> Result<()> {
    put_meta(db, car, m)
}

pub(crate) fn put_meta(db: &Db, car: CarId, m: &CarMeta) -> Result<()> {
    if held_put(db, &car_key(car), Some(std::sync::Arc::new(m.clone()))) {
        return Ok(());
    }
    put_noted(db, NS, &car_key(car), m, || meta_note(m))
}

pub(crate) fn day(db: &Db, car: CarId, d: u32) -> Result<DayRec> {
    Ok(DayRec::clone(&*day_shared(db, car, d)?))
}

/// Day records as last read, with the stored bytes each was read from. A day's record is read many times while its
/// logs are worked on (a log's entry, the entries and cut points of a window, the nearest decoded log), and reading
/// one into a [`DayRec`] costs far more than opening its file: a record whose stored bytes are the ones kept here is
/// not read into a [`DayRec`] again. Nothing here can be out of date: the bytes are read from the db every time.
///
/// Kept per data folder (its key/value store's address) and key: a full rebuild's shadow and the server's own folder
/// hold the same keys with other bytes, and a reading of one used to put the other's out (the server's engine
/// reading a day of the car, for its live inputs or a GPS fit, while the full rebuild read the same day), so that
/// each of the rebuild's logs read its day before into a [`DayRec`] again.
struct DayCache {
    /// By data folder and key.
    kept: BTreeMap<(usize, String), DayKept>,
    /// The keys by when each was last used, the least recently used first.
    used: BTreeMap<u64, (usize, String)>,
    tick: u64,
    /// What the records kept cost, as [`day_cost`] counts it.
    bytes: usize,
}

/// A day record kept: the stored bytes, the record they read as, and when it was last used.
type DayKept = (Vec<u8>, std::sync::Arc<DayRec>, u64);

/// What day records may cost at most, together ([`day_cost`]): the newest days of a few hundred cars (the lists over
/// the cars read each car's newest days, and the live inputs and windows of the cars worked on read theirs), so
/// that a list over every car neither reads each one into a [`DayRec`] again nor puts out the days being worked on.
const DAYS_KEPT_BYTES: usize = 32 << 20;

/// What a day record costs kept: its stored bytes, and [`DAY_READ_TIMES`] as much for the record they read as.
fn day_cost(key: &str, bytes: &[u8]) -> usize {
    key.len() + (1 + DAY_READ_TIMES) * bytes.len()
}

/// About how many times its stored bytes a day record read into a [`DayRec`] costs in memory (a map of entries, each
/// with several strings of its own, every one its own allocation): counted high, so that the bound holds.
const DAY_READ_TIMES: usize = 4;

impl DayCache {
    /// The record kept of `key` in data folder `kv`, when it was read of these `bytes` (marked used now).
    fn hit(&mut self, kv: usize, key: &str, bytes: &[u8]) -> Option<std::sync::Arc<DayRec>> {
        let at = (kv, key.to_string());
        let (b, rec, used) = self.kept.get_mut(&at)?;
        if b.as_slice() != bytes {
            return None;
        }
        let rec = rec.clone();
        self.tick += 1;
        let was = std::mem::replace(used, self.tick);
        self.used.remove(&was);
        self.used.insert(self.tick, at);
        Some(rec)
    }

    /// Keeps `rec`, read of (or written as) `bytes`, for `key` of data folder `kv` (one record per key and data
    /// folder: an older one of the same key goes), the least recently used going once past [`DAYS_KEPT_BYTES`]
    /// (the newest is kept whatever it costs). The records that went are given back, to be let go of once the
    /// cache is no longer locked (a big record takes a while to free).
    #[must_use]
    fn keep(&mut self, kv: usize, key: String, bytes: Vec<u8>, rec: std::sync::Arc<DayRec>) -> Vec<DayKept> {
        let cost = day_cost(&key, &bytes);
        self.tick += 1;
        let at = (kv, key);
        let mut gone = Vec::new();
        if let Some(was) = self.kept.insert(at.clone(), (bytes, rec, self.tick)) {
            self.used.remove(&was.2);
            self.bytes -= day_cost(&at.1, &was.0);
            gone.push(was);
        }
        self.used.insert(self.tick, at);
        self.bytes += cost;
        while self.bytes > DAYS_KEPT_BYTES && self.kept.len() > 1 {
            let Some((_, oldest)) = self.used.pop_first() else { break };
            if let Some(was) = self.kept.remove(&oldest) {
                self.bytes -= day_cost(&oldest.1, &was.0);
                gone.push(was);
            }
        }
        gone
    }
}

static DAY_CACHE: std::sync::Mutex<DayCache> =
    std::sync::Mutex::new(DayCache { kept: BTreeMap::new(), used: BTreeMap::new(), tick: 0, bytes: 0 });

/// [`day`] to read from only (not copied).
pub(crate) fn day_shared(db: &Db, car: CarId, d: u32) -> Result<std::sync::Arc<DayRec>> {
    day_stored(db, car, d)?.read(db)
}

/// A day's record of the car as written, never what a hold keeps in memory before its write (the lists' digest:
/// [`crate::digest`]).
pub(crate) fn day_written(db: &Db, car: CarId, d: u32) -> Result<std::sync::Arc<DayRec>> {
    let key = format!("car/{car}/day/{d}");
    let is = match db.kv().get(NS, &key)? {
        Some(bytes) => Stored::Bytes(bytes),
        None => Stored::Absent,
    };
    DayStored { key, is }.read(db)
}

/// A day's record as stored, its bytes read from the db but not yet read into a [`DayRec`] ([`day_stored`]).
pub(crate) struct DayStored {
    key: String,
    is: Stored,
}

enum Stored {
    /// Held in memory ([`Hold`]): no stored bytes stand for it.
    Held(std::sync::Arc<DayRec>),
    Absent,
    Bytes(Vec<u8>),
}

/// What a day's record is stored as: nothing, or bytes of this length and SHA-256. The same stamp is the same
/// record, whatever wrote it and whether or not it is still kept read in memory ([`DAY_CACHE`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DayStamp {
    Absent,
    Bytes(usize, [u8; 32]),
}

#[cfg(test)]
thread_local! {
    /// Day records read into a [`DayRec`] on this thread (not found kept read: [`DAY_CACHE`]).
    pub(crate) static DAYS_READ_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Forgets the day's record kept read in memory, if it is ([`DAY_CACHE`]), as many other reads would put it out.
#[cfg(test)]
pub(crate) fn forget_kept_day(db: &Db, car: CarId, d: u32) {
    let at = (kv_of(db), format!("car/{car}/day/{d}"));
    let mut c = DAY_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((b, _, used)) = c.kept.remove(&at) {
        c.used.remove(&used);
        c.bytes -= day_cost(&at.1, &b);
    }
}

/// A number of what the day's record is stored as now, told without reading the record ([`db::Kv::stamp`]): what is
/// worked out from the record can be kept with it. `None`: none can be told now (written a moment ago, no record, or
/// held in memory: [`Hold`]).
pub(crate) fn day_stamp(db: &Db, car: CarId, d: u32) -> Result<Option<u64>> {
    let key = format!("car/{car}/day/{d}");
    if held_get::<DayRec>(db, &key).is_some() {
        return Ok(None);
    }
    Ok(db.kv().stamp(NS, &key)?)
}

/// The day's record to work out what is kept with a stamp taken before ([`day_stamp`], `stamped`): as written, never
/// what a hold begun meanwhile keeps in memory (it may go unwritten). Without one, [`day_shared`].
pub(crate) fn day_read(db: &Db, car: CarId, d: u32, stamped: bool) -> Result<std::sync::Arc<DayRec>> {
    if stamped { day_written(db, car, d) } else { day_shared(db, car, d) }
}

/// A day's record of the car as stored ([`DayStored::read`] reads it as [`day_shared`] does).
pub(crate) fn day_stored(db: &Db, car: CarId, d: u32) -> Result<DayStored> {
    let key = format!("car/{car}/day/{d}");
    if let Some(r) = held_get::<DayRec>(db, &key) {
        return Ok(DayStored { key, is: Stored::Held(r.unwrap_or_default()) });
    }
    let is = match db.kv().get(NS, &key)? {
        Some(bytes) => Stored::Bytes(bytes),
        None => Stored::Absent,
    };
    Ok(DayStored { key, is })
}

impl DayStored {
    /// What the record is stored as. `None` while it is held in memory (it has no stored bytes yet).
    pub(crate) fn stamp(&self) -> Option<DayStamp> {
        use sha2::Digest;
        match &self.is {
            Stored::Held(_) => None,
            Stored::Absent => Some(DayStamp::Absent),
            Stored::Bytes(b) => Some(DayStamp::Bytes(b.len(), sha2::Sha256::digest(b).into())),
        }
    }

    /// The record (kept read in memory: [`DAY_CACHE`]).
    pub(crate) fn read(self, db: &Db) -> Result<std::sync::Arc<DayRec>> {
        let key = self.key;
        let bytes = match self.is {
            Stored::Held(r) => return Ok(r),
            Stored::Absent => return Ok(std::sync::Arc::new(DayRec::default())),
            Stored::Bytes(b) => b,
        };
        let kv = kv_of(db);
        if let Some(rec) = DAY_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).hit(kv, &key, &bytes) {
            return Ok(rec);
        }
        let rec: DayRec = serde_json::from_slice(&bytes).map_err(|e| crate::Error::Damaged(format!("{key}: {e}")))?;
        #[cfg(test)]
        DAYS_READ_HERE.set(DAYS_READ_HERE.get() + 1);
        let rec = std::sync::Arc::new(rec);
        let gone =
            DAY_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keep(kv, key, bytes, rec.clone());
        drop(gone);
        Ok(rec)
    }
}

pub(crate) fn put_day(db: &Db, car: CarId, d: u32, rec: &DayRec) -> Result<()> {
    put_day_shared(db, car, d, std::sync::Arc::new(rec.clone()))
}

/// [`put_day`] of a record that is the caller's to give (not copied again).
fn put_day_shared(db: &Db, car: CarId, d: u32, rec: std::sync::Arc<DayRec>) -> Result<()> {
    let key = format!("car/{car}/day/{d}");
    let gone = rec.logs.is_empty() && rec.cuts.is_empty();
    if held_put(db, &key, (!gone).then(|| rec.clone())) {
        return Ok(());
    }
    write_day(db, &key, rec)
}

/// Changes a day's record in place: while the db's records are held ([`Hold`]) the record held is changed as it is
/// (not copied, read or written: a day of a car in sentry mode has about 1,250 entries), else it is read, changed
/// and written ([`day`], [`put_day`]).
pub(crate) fn edit_day(db: &Db, car: CarId, d: u32, f: impl FnOnce(&mut DayRec)) -> Result<()> {
    let key = format!("car/{car}/day/{d}");
    let Some(slot) = held_take::<DayRec>(db, &key) else {
        let mut rec = day(db, car, d)?;
        f(&mut rec);
        return put_day_shared(db, car, d, std::sync::Arc::new(rec));
    };
    let mut rec = match slot {
        Slot::Is(mut r) => std::mem::take(std::sync::Arc::make_mut(&mut r)),
        Slot::Gone => DayRec::default(),
        // (the first change of the day while held: read once)
        Slot::Unread => DayRec::clone(&*day_shared(db, car, d)?),
    };
    f(&mut rec);
    let gone = rec.logs.is_empty() && rec.cuts.is_empty();
    held_put(db, &key, (!gone).then(|| std::sync::Arc::new(rec)));
    Ok(())
}

/// A day's record written (removed when it holds nothing), and kept as written for the next read.
fn write_day(db: &Db, key: &str, rec: std::sync::Arc<DayRec>) -> Result<()> {
    let key = key.to_string();
    if rec.logs.is_empty() && rec.cuts.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    let bytes = serde_json::to_vec(&*rec).map_err(|e| crate::Error::Damaged(format!("{key}: {e}")))?;
    // (the lists' digest keeps the day's newest judged log, worked out here rather than read back)
    if db.kv().observed() {
        let note = crate::digest::Note::Day(crate::query::fleet::judged_of(&rec));
        db.kv().put_noted(NS, &key, &bytes, &note)?;
    } else {
        db.kv().put(NS, &key, &bytes)?;
    }
    // the record as written is what reading these bytes gives (`a_day_record_reads_back_as_it_was_written`): kept,
    // so the next read of the day (the log's window, the next log) does not read it into a DayRec again
    let gone = DAY_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keep(kv_of(db), key, bytes, rec);
    drop(gone);
    Ok(())
}

/// Records held in memory instead of written, while a full rebuild works through a day of logs
/// ([`crate::Options::full_by_day`]): each log adds its entry to the day's record, counts itself in the car's meta
/// record and notes its window dirty, and written each time those records were read, changed and written whole
/// again (a day of a car in sentry mode has about 1,250 entries, so a day's logs cost the square of that). Held,
/// they are changed in memory (reads see them) and written once ([`Hold::write`]) before the day's window is
/// rebuilt and after it, the same bytes the last of those writes gave.
///
/// Crash safety is that of a crash after the last write: a run killed in the middle of a day finds the records as
/// they were before the day's first log (its samples written for some of its logs, which are written again the
/// same when they are worked on again), so it goes on from that log ([`crate::full`]'s carried-on run, and
/// `crates/sentry-mate/src/window_batch.rs` kills one and compares). A hold dropped without [`Hold::write`] (an
/// error, the server stopping, a cancelled run) leaves what it held unwritten, as a kill would.
pub(crate) struct Hold {
    db: Db,
    kv: usize,
    mine: bool,
    /// [`Hold::write`]s so far.
    writes: std::sync::atomic::AtomicU64,
}

/// What can be held: its rank in the writes (the order a log writes them in: the car's newest values, its window
/// noted dirty, its entry, the car's counts) and how it is written.
pub(crate) trait Holdable: std::any::Any + Send + Sync + Clone {
    const RANK: u8;
    fn write(db: &Db, key: &str, v: Option<&Self>) -> Result<()>;
}

impl Holdable for NowAt {
    const RANK: u8 = 0;
    fn write(db: &Db, key: &str, v: Option<&Self>) -> Result<()> {
        match v {
            Some(m) => put(db, NS, key, &m.0),
            None => db.kv().delete(NS, key).map(|_| ()).map_err(Into::into),
        }
    }
}

impl Holdable for NowFrom {
    const RANK: u8 = 0;
    fn write(db: &Db, key: &str, v: Option<&Self>) -> Result<()> {
        write_now_from(db, key, v.map_or(&BTreeMap::new(), |m| &m.0)).map(drop)
    }
}

impl Holdable for Dirty {
    const RANK: u8 = 1;
    fn write(db: &Db, key: &str, v: Option<&Self>) -> Result<()> {
        write_dirty(db, key, v.map_or(&[][..], |d| &d.0))
    }
}

impl Holdable for DayRec {
    const RANK: u8 = 2;
    fn write(db: &Db, key: &str, v: Option<&Self>) -> Result<()> {
        write_day(db, key, std::sync::Arc::new(v.cloned().unwrap_or_default()))
    }
}

impl Holdable for CarMeta {
    const RANK: u8 = 3;
    fn write(db: &Db, key: &str, v: Option<&Self>) -> Result<()> {
        match v {
            Some(m) => put_noted(db, NS, key, m, || meta_note(m)),
            None => db.kv().delete(NS, key).map(|_| ()).map_err(Into::into),
        }
    }
}

type AnyArc = std::sync::Arc<dyn std::any::Any + Send + Sync>;
type WriteFn = fn(&Db, &str, Option<&AnyArc>) -> Result<()>;

struct HeldVal {
    rank: u8,
    /// `None`: removed.
    v: Option<AnyArc>,
    write: WriteFn,
    /// Written as it is by the [`Hold::write`] of this number: kept to be read (the day before's record, which each
    /// log's neighbours are looked for in), not written again.
    clean: Option<u64>,
}

fn write_any<T: Holdable>(db: &Db, key: &str, v: Option<&AnyArc>) -> Result<()> {
    T::write(db, key, v.and_then(|a| a.downcast_ref::<T>()))
}

/// The records held, per db (its key/value store's address) holding them, and of which car (`None`: every car's).
static HELD: std::sync::Mutex<Vec<Held>> = std::sync::Mutex::new(Vec::new());

struct Held {
    kv: usize,
    car: Option<CarId>,
    vals: BTreeMap<String, HeldVal>,
}

fn held() -> std::sync::MutexGuard<'static, Vec<Held>> {
    HELD.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether `key` is of the car `car` (`car/{car}` and what is under it).
fn of_car(car: CarId, key: &str) -> bool {
    key.strip_prefix("car/")
        .and_then(|r| r.strip_prefix(car.to_string().as_str()))
        .is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// The records `db` holds where they hold `key`.
fn holding<'h>(h: &'h mut [Held], kv: usize, key: &str) -> Option<&'h mut BTreeMap<String, HeldVal>> {
    h.iter_mut().find(|x| x.kv == kv).filter(|x| x.car.is_none_or(|c| of_car(c, key))).map(|x| &mut x.vals)
}

pub(crate) fn kv_of(db: &Db) -> usize {
    std::ptr::from_ref(db.kv()) as usize
}

/// Whether `db` holds the records of `car` now (a full rebuild's or a by-day rebuild's day of logs under way).
pub(crate) fn holds_car(db: &Db, car: CarId) -> bool {
    let kv = kv_of(db);
    held().iter().any(|x| x.kv == kv && x.car.is_none_or(|c| c == car))
}

/// A held record as it is: `Unread` (the db holds its records, but not this one yet: read it from the db).
pub(crate) enum Slot<T> {
    Unread,
    Gone,
    Is(std::sync::Arc<T>),
}

/// `None`: the db does not hold its records, or not this one (read it from the db); `Some(None)`: held removed.
fn held_get<T: Holdable>(db: &Db, key: &str) -> Option<Option<std::sync::Arc<T>>> {
    let kv = kv_of(db);
    let mut h = held();
    let vals = holding(&mut h, kv, key)?;
    let v = vals.get(key)?;
    Some(v.v.clone().and_then(|a| a.downcast::<T>().ok()))
}

/// Takes a held record out to change it ([`edit_day`]); `None`: the db does not hold its records.
fn held_take<T: Holdable>(db: &Db, key: &str) -> Option<Slot<T>> {
    let kv = kv_of(db);
    let mut h = held();
    let vals = holding(&mut h, kv, key)?;
    Some(match vals.remove(key) {
        None => Slot::Unread,
        Some(HeldVal { v: None, .. }) => Slot::Gone,
        Some(HeldVal { v: Some(a), .. }) => a.downcast::<T>().map_or(Slot::Unread, Slot::Is),
    })
}

/// Holds a record in place of writing it; `false`: the db does not hold its records (write it).
fn held_put<T: Holdable>(db: &Db, key: &str, v: Option<std::sync::Arc<T>>) -> bool {
    let kv = kv_of(db);
    let mut h = held();
    let Some(vals) = holding(&mut h, kv, key) else { return false };
    let v = v.map(|a| a as AnyArc);
    vals.insert(key.to_string(), HeldVal { rank: T::RANK, v, write: write_any::<T>, clean: None });
    true
}

impl Hold {
    /// Holds `db`'s day records, meta records, dirty windows and when and from where the newest values came, until
    /// the hold goes. A db already held is left
    /// to the hold that holds it (this one holds nothing of its own).
    pub(crate) fn new(db: &Db) -> Hold {
        Hold::of(db, None)
    }

    /// [`Hold::new`] of one car's records only (`Some`): the other cars' are written as they always are.
    pub(crate) fn of(db: &Db, car: Option<CarId>) -> Hold {
        let kv = kv_of(db);
        let mut h = held();
        let mine = !h.iter().any(|x| x.kv == kv);
        if mine {
            h.push(Held { kv, car, vals: BTreeMap::new() });
        }
        Hold { db: db.clone(), kv, mine, writes: std::sync::atomic::AtomicU64::new(0) }
    }

    /// Writes what is held and changed since the last write (the car's newest values, the dirty windows, the day
    /// records, the meta records: the order a log writes them in), and holds on. What it wrote stays held, as
    /// written, to be read (the day before's record is read by every log of the next day, which looks for the logs
    /// around it there): read from memory instead of opened, unsealed and unpacked for every log. What was written
    /// two writes ago or more and not changed since is let go (a day's end writes twice, around its window): the day
    /// before is kept through the next day's logs and goes at that day's end, so a run holds two days' records at
    /// most whatever its length.
    pub(crate) fn write(&self) -> Result<()> {
        if !self.mine {
            return Ok(());
        }
        let n = self.writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let mut todo: Vec<(String, u8, Option<AnyArc>, WriteFn)> = {
            let mut h = held();
            let Some(vals) = h.iter_mut().find(|x| x.kv == self.kv).map(|x| &mut x.vals) else { return Ok(()) };
            vals.retain(|_, v| v.clean.is_none_or(|g| g + 1 >= n));
            vals.iter()
                .filter(|(_, v)| v.clean.is_none())
                .map(|(k, v)| (k.clone(), v.rank, v.v.clone(), v.write))
                .collect()
        };
        // Nothing else writes while this one holds but the live path's times of the car's Now (it takes the car's
        // Now lock, not the car's): it holds the newer and writes them through at once. A record it writes through is
        // written here only while what was taken is still the one held (under the record's [`through`], so the two
        // never cross), so a newer one it wrote meanwhile is never put back to this older one; and what was changed
        // meanwhile is written again until nothing was: the db ends with the held, newest value (the last write of a
        // hold is followed by none, and a value the live path holds after the last look is written through by it,
        // after this). One record's lock at a time, let go before the next.
        while !todo.is_empty() {
            #[cfg(test)]
            tests::between_hold_writes();
            todo.sort_by(|a, b| (a.1, &a.0).cmp(&(b.1, &b.0)));
            for (key, _, v, write) in &todo {
                #[cfg(test)]
                if let Some(hook) = BEFORE_WRITE.get() {
                    hook(&self.db, key);
                }
                if !written_through(key) {
                    write(&self.db, key, v.as_ref())?;
                    continue;
                }
                let _through = through(&self.db, key)?;
                if self.still_held(key, v.as_ref()) {
                    write(&self.db, key, v.as_ref())?;
                }
            }
            let mut again = Vec::new();
            let mut h = held();
            if let Some(vals) = h.iter_mut().find(|x| x.kv == self.kv).map(|x| &mut x.vals) {
                for (key, _, v, _) in todo {
                    // (one taken out meanwhile is being changed: put back, it is written by the next write)
                    let Some(now) = vals.get_mut(&key) else { continue };
                    let same = match (&now.v, &v) {
                        (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
                        (None, None) => true,
                        _ => false,
                    };
                    if same {
                        now.clean = Some(n);
                    } else {
                        again.push((key, now.rank, now.v.clone(), now.write));
                    }
                }
            }
            todo = again;
        }
        Ok(())
    }

    /// Whether `v` is still what this hold holds for `key`.
    fn still_held(&self, key: &str, v: Option<&AnyArc>) -> bool {
        let h = held();
        let Some(vals) = h.iter().find(|x| x.kv == self.kv).map(|x| &x.vals) else { return false };
        vals.get(key).is_some_and(|now| match (&now.v, v) {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        })
    }
}

/// Taken around the live fast path's write of a car's newest values' times and sources ([`put_now_at_through`],
/// [`put_now_from_through`]) and around a hold's write of the same records ([`Hold::write`]): the two never cross,
/// so the hold never writes the copy it took over the newer one the live path wrote meanwhile, and the live path's
/// look at what is stored and its write are one. One lock per record (the store's [`db::Kv::lock_record`]), not one
/// for all: what it keeps apart is the writes of one record, and every car's merge writes its own (one lock for all
/// had each car's merge wait for every other car's syncs). Records share the store's 64 stripes, a record's the one
/// its writes take too (two records that share one wait for each other once, not twice), and another store's records
/// never share them. One is held at a time, never two (a merge's two records are written one after the other, a
/// hold's one by one), so they need no order among them. Taken before [`HELD`], never while it is held.
fn through<'a>(db: &'a Db, key: &str) -> Result<std::sync::MutexGuard<'a, ()>> {
    Ok(db.kv().lock_record(NS, key)?)
}

/// [`through`], and how long it was waited for.
fn through_timed<'a>(db: &'a Db, key: &str) -> Result<(std::sync::MutexGuard<'a, ()>, std::time::Duration)> {
    let t = std::time::Instant::now();
    let g = through(db, key)?;
    Ok((g, t.elapsed()))
}

/// Whether the live fast path writes `key` straight to the db, held or not.
fn written_through(key: &str) -> bool {
    key.ends_with("/now_at") || key.ends_with("/now_from")
}

#[cfg(test)]
thread_local! {
    /// Called by [`Hold::write`] before each record it writes (tests: a live write that comes in between). One
    /// thread's own, as the hold's write runs on the thread that asks it: tests that run side by side never call each
    /// other's.
    pub(crate) static BEFORE_WRITE: std::cell::Cell<Option<BeforeWrite>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) type BeforeWrite = fn(&Db, &str);

impl Drop for Hold {
    fn drop(&mut self) {
        if self.mine {
            held().retain(|x| x.kv != self.kv);
        }
    }
}

/// A car's records as stored, by key, for tests that compare two data folders: its meta record, its windows
/// noted dirty, when and from where its newest values came, and per day of logs its day's record and firmware notes
/// and tallies, then its firmware history.
#[doc(hidden)]
pub fn stored_records(db: &Db, car: CarId) -> Result<Vec<(String, serde_json::Value)>> {
    let mut keys =
        vec![car_key(car), format!("car/{car}/dirty"), format!("car/{car}/now_at"), format!("car/{car}/now_from")];
    for d in meta(db, car)?.days {
        keys.push(format!("car/{car}/day/{d}"));
        keys.push(format!("car/{car}/fw/day/{d}"));
        keys.push(format!("car/{car}/fw/sum/{d}"));
    }
    keys.push(format!("car/{car}/fw/history"));
    let mut out = Vec::new();
    for k in keys {
        if let Some(v) = get::<serde_json::Value>(db, NS, &k)? {
            out.push((k, v));
        }
    }
    Ok(out)
}

/// The entry of one log, if it was worked on.
pub(crate) fn entry(db: &Db, car: CarId, name: &str) -> Result<Option<LogEntry>> {
    let Some(start) = name_start_ms(name) else { return Ok(None) };
    Ok(day_shared(db, car, day_of(start))?.logs.get(name).cloned())
}

pub(crate) fn dirty(db: &Db, car: CarId) -> Result<Vec<(u64, u64)>> {
    let key = format!("car/{car}/dirty");
    if let Some(d) = held_get::<Dirty>(db, &key) {
        return Ok(d.map(|d| d.0.clone()).unwrap_or_default());
    }
    Ok(get(db, NS, &key)?.unwrap_or_default())
}

pub(crate) fn put_dirty(db: &Db, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
    let key = format!("car/{car}/dirty");
    if held_put(db, &key, (!spans.is_empty()).then(|| std::sync::Arc::new(Dirty(spans.to_vec())))) {
        return Ok(());
    }
    write_dirty(db, &key, spans)
}

/// A car's windows written to and not rebuilt yet, as held ([`Hold`]).
#[derive(Clone, Serialize)]
#[serde(transparent)]
struct Dirty(Vec<(u64, u64)>);

fn write_dirty(db: &Db, key: &str, spans: &[(u64, u64)]) -> Result<()> {
    let key = key.to_string();
    if spans.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &spans)
}

/// A narrow rebuild of a car: only what one change touches is worked out again ([`crate::jobs`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Redo {
    /// The logs whose positions came from the Screenmate's own GPS frames, decoded again (a GPS layout changed).
    Positions,
    /// The car's windows built again from what is stored, nothing decoded again (its source order changed).
    Inputs,
}

impl Redo {
    fn key(self, car: CarId) -> String {
        match self {
            Redo::Positions => format!("car/{car}/redo/positions"),
            Redo::Inputs => format!("car/{car}/redo/inputs"),
        }
    }
}

/// What a narrow rebuild's note is stored as: its generation (each ask for the rebuild makes a later one), or the
/// `true` an older version stored (the first generation).
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum RedoNote {
    Gen(u64),
    Flag(bool),
}

impl RedoNote {
    fn generation(self) -> Option<u64> {
        match self {
            RedoNote::Gen(g) => Some(g),
            RedoNote::Flag(true) => Some(1),
            RedoNote::Flag(false) => None,
        }
    }
}

/// The generation of the narrow rebuild of the car that waits, if one does (noted before its job starts, cleared
/// once it is done: a restart in between does it then). Whoever clears it clears the generation it began with
/// ([`crate::Engine::clear_redo_if`]): an ask that came meanwhile is a later one, and stays.
pub(crate) fn redo(db: &Db, car: CarId, what: Redo) -> Result<Option<u64>> {
    Ok(get::<RedoNote>(db, NS, &what.key(car))?.and_then(RedoNote::generation))
}

/// Notes the narrow rebuild asked for once more (a later generation); the car's lock held by the caller.
pub(crate) fn bump_redo(db: &Db, car: CarId, what: Redo) -> Result<u64> {
    let next = redo(db, car, what)?.unwrap_or(0).saturating_add(1);
    put(db, NS, &what.key(car), &next)?;
    Ok(next)
}

/// Notes the narrow rebuild asked for at generation `generation`; the car's lock held by the caller.
pub(crate) fn set_redo(db: &Db, car: CarId, what: Redo, generation: u64) -> Result<()> {
    put(db, NS, &what.key(car), &generation)
}

/// Takes the note away when it still is generation `generation`; the car's lock held by the caller.
pub(crate) fn clear_redo_if(db: &Db, car: CarId, what: Redo, generation: u64) -> Result<()> {
    if redo(db, car, what)? == Some(generation) {
        db.kv().delete(NS, &what.key(car))?;
    }
    Ok(())
}

pub(crate) fn rebuild_mark(db: &Db, car: CarId) -> Result<Option<RebuildMark>> {
    get(db, NS, &format!("car/{car}/rebuild"))
}

pub(crate) fn put_rebuild_mark(db: &Db, car: CarId, m: Option<&RebuildMark>) -> Result<()> {
    let key = format!("car/{car}/rebuild");
    match m {
        Some(m) => put(db, NS, &key, m),
        None => {
            db.kv().delete(NS, &key)?;
            Ok(())
        }
    }
}

/// The whole rebuilds of the car asked for that no job has put its mark for yet ([`RebuildMark`]): their periods. Noted
/// before the job is listed, and taken away once a mark covers them or the job is cancelled
/// ([`crate::Engine::rebuild_because`]): a server killed in between asks for them again at its next start.
pub(crate) fn rebuild_asked(db: &Db, car: CarId) -> Result<Vec<(u64, u64)>> {
    Ok(get(db, NS, &format!("car/{car}/rebuild_asked"))?.unwrap_or_default())
}

pub(crate) fn put_rebuild_asked(db: &Db, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
    let key = format!("car/{car}/rebuild_asked");
    if spans.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &spans)
}

/// Of the whole rebuilds asked for ([`rebuild_asked`]), those whose change is in the copy the car's full rebuild is
/// made from: done with its switch ([`crate::Engine::asked_switched`]). One asked for again since is not.
pub(crate) fn asked_copied(db: &Db, car: CarId) -> Result<Vec<(u64, u64)>> {
    Ok(get(db, NS, &format!("car/{car}/rebuild_asked_copied"))?.unwrap_or_default())
}

pub(crate) fn put_asked_copied(db: &Db, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
    let key = format!("car/{car}/rebuild_asked_copied");
    if spans.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &spans)
}

/// Whether the car's preferred key was set by a server that notes the rebuild it asks for ([`rebuild_asked`]), or one
/// set before was looked at since ([`crate::Engine::preferred_key_followed`]).
pub(crate) fn preferred_asked(db: &Db, car: CarId) -> Result<bool> {
    Ok(get(db, NS, &format!("car/{car}/preferred_asked"))?.unwrap_or(false))
}

pub(crate) fn put_preferred_asked(db: &Db, car: CarId) -> Result<()> {
    put(db, NS, &format!("car/{car}/preferred_asked"), &true)
}

/// A drive or charge as a rebuild tells it: its id, start and end (ms).
pub(crate) type RowSpan = (u64, u64, u64);

/// The drives and charges a rebuild in place cleared, noted before they go (`car/<id>/cleared_rows`): the same ones
/// made again take their ids back once the rebuild is done ([`crate::Engine::give_ids_back`]). An id comes from the
/// start a row had when it was first made, which a late log or another input may have moved since, so a row made from
/// nothing can get another; what an owner typed on it (a cost, a purpose) is kept by its id.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ClearedRows {
    /// The times rebuilt: what starts outside them was never taken out.
    pub spans: Vec<(u64, u64)>,
    pub drives: Vec<RowSpan>,
    pub charges: Vec<RowSpan>,
}

impl ClearedRows {
    /// Adds the rows about to go of a rebuild of `span`. One that overlaps a row noted before is that row, made again
    /// since (a clearing done again after a restart): the row noted first is the one whose id counts.
    pub(crate) fn add(&mut self, span: (u64, u64), drives: Vec<RowSpan>, charges: Vec<RowSpan>) {
        if !self.spans.contains(&span) {
            self.spans.push(span);
        }
        for (noted, rows) in [(&mut self.drives, drives), (&mut self.charges, charges)] {
            let new: Vec<RowSpan> =
                rows.into_iter().filter(|r| !noted.iter().any(|n| n.0 == r.0 || rows_overlap(n, r))).collect();
            noted.extend(new);
        }
    }

    /// Which of `now`, the car's rows of a kind, are rows of `noted` (`drives` or `charges`) made again under another
    /// id: the id each has, and the row it was. As a window rebuilt carries ids ([`crate::pipeline::carry_ids`]): a
    /// row takes the first one it overlaps whose id no row has.
    pub(crate) fn made_again(&self, noted: &[RowSpan], now: &[RowSpan]) -> Vec<(u64, RowSpan)> {
        let there: std::collections::HashSet<u64> = now.iter().map(|r| r.0).collect();
        let ids: std::collections::HashSet<u64> = noted.iter().map(|r| r.0).collect();
        let mut gone: Vec<RowSpan> = noted.iter().copied().filter(|r| !there.contains(&r.0)).collect();
        gone.sort_by_key(|r| (r.1, r.0));
        let rebuilt = |t: u64| self.spans.iter().any(|s| s.0 <= t && t < s.1);
        let mut made: Vec<RowSpan> = now.iter().copied().filter(|r| !ids.contains(&r.0) && rebuilt(r.1)).collect();
        made.sort_by_key(|r| (r.1, r.0));
        let (mut out, mut at) = (Vec::new(), 0);
        for m in made {
            // (the rows of a kind never overlap each other: one that ended before this starts is no later one's)
            while gone.get(at).is_some_and(|g| g.2.max(g.1 + 1) <= m.1) {
                at += 1;
            }
            if let Some(g) = gone.get(at).filter(|g| rows_overlap(g, &m)) {
                out.push((m.0, *g));
                at += 1;
            }
        }
        out
    }
}

/// Whether two rows overlap (an empty one as its first millisecond).
fn rows_overlap(a: &RowSpan, b: &RowSpan) -> bool {
    a.1 < b.2.max(b.1 + 1) && b.1 < a.2.max(a.1 + 1)
}

pub(crate) fn cleared_rows(db: &Db, car: CarId) -> Result<Option<ClearedRows>> {
    get(db, NS, &format!("car/{car}/cleared_rows"))
}

pub(crate) fn put_cleared_rows(db: &Db, car: CarId, rows: Option<&ClearedRows>) -> Result<()> {
    let key = format!("car/{car}/cleared_rows");
    match rows {
        Some(r) => put(db, NS, &key, r),
        None => {
            db.kv().delete(NS, &key)?;
            Ok(())
        }
    }
}

/// The CAN keys taken from a car whose entries there are not taken out yet ([`crate::Engine::drop_key`]): noted with
/// the car's record, before the car's lock is waited for, so a restart in between still takes them out (its writer
/// holds the lock of the cars' records).
pub(crate) fn dropped_keys(db: &Db, car: CarId) -> Result<Vec<String>> {
    Ok(get(db, NS, &format!("car/{car}/dropped_keys"))?.unwrap_or_default())
}

pub(crate) fn put_dropped_keys(db: &Db, car: CarId, keys: &[String]) -> Result<()> {
    let key = format!("car/{car}/dropped_keys");
    if keys.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &keys)
}

pub(crate) fn waiting_keys(db: &Db) -> Result<BTreeMap<String, WaitingKey>> {
    Ok(get(db, NS, "keys/waiting")?.unwrap_or_default())
}

/// The names admins gave CAN Bridge keys (key → name). Kept apart from the cars, so a key keeps its name when it
/// moves to another car or waits for one, and through every rebuild.
pub(crate) fn key_names(db: &Db) -> Result<BTreeMap<String, String>> {
    Ok(get(db, NS, "keys/names")?.unwrap_or_default())
}

pub(crate) fn put_key_names(db: &Db, m: &BTreeMap<String, String>) -> Result<()> {
    put(db, NS, "keys/names", m)
}

/// Upload tokens made on a car's page (token id → car): their key goes to that car.
pub(crate) fn token_cars(db: &Db) -> Result<BTreeMap<String, CarId>> {
    Ok(get(db, NS, "tokens/cars")?.unwrap_or_default())
}

pub(crate) fn put_token_cars(db: &Db, m: &BTreeMap<String, CarId>) -> Result<()> {
    put(db, NS, "tokens/cars", m)
}

/// When each value of a car's Now was recorded (field → ms).
pub(crate) fn now_at(db: &Db, car: CarId) -> Result<BTreeMap<String, u64>> {
    let key = format!("car/{car}/now_at");
    if let Some(m) = held_get::<NowAt>(db, &key) {
        return Ok(m.map(|m| m.0.clone()).unwrap_or_default());
    }
    Ok(get(db, NS, &key)?.unwrap_or_default())
}

/// Whether the car's record `key` is stored as `v` (`None`: no record, as a write of `now_from` with no input leaves
/// it) and no hold of the db holds the car's records: a write of it would change nothing but cost a sealed file's and
/// its folder's syncs (a merge into the car's Now whose values' times, or the inputs they came from, did not move:
/// most merges leave `now_from` as it was). A hold of the car's records is left to write them as it does (what it
/// holds may be newer than the store's). Nothing changes on disk: the record is as a write would have left it.
fn stored_as<T: DeserializeOwned + PartialEq>(db: &Db, key: &str, v: Option<&T>) -> bool {
    if holding(&mut held(), kv_of(db), key).is_some() {
        return false;
    }
    stored(db, key, v)
}

/// Whether the db stores `key` as `v`, held or not ([`stored_as`]).
fn stored<T: DeserializeOwned + PartialEq>(db: &Db, key: &str, v: Option<&T>) -> bool {
    // (one that does not read is written again, as before)
    get::<T>(db, NS, key).is_ok_and(|stored| stored.as_ref() == v)
}

/// Whether it was held or written (`false`: stored as it is already, nothing written: [`stored_as`]).
pub(crate) fn put_now_at(db: &Db, car: CarId, m: &BTreeMap<String, u64>) -> Result<bool> {
    let key = format!("car/{car}/now_at");
    if held_put(db, &key, Some(std::sync::Arc::new(NowAt(m.clone())))) {
        return Ok(true);
    }
    if stored_as(db, &key, Some(m)) {
        return Ok(false);
    }
    put(db, NS, &key, m)?;
    Ok(true)
}

/// What a write through did ([`put_now_at_through`], [`put_now_from_through`], [`put_now_times_through`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Through {
    /// Held or written (`false`: no hold, and stored as it is already: [`stored`]).
    pub written: bool,
    /// The waits for locks: the records' own ([`through`]: a hold's write of the same record, or another car's
    /// write whose record shares the lock) and the store's around its write ([`db::Kv::put_waited`]: a compaction
    /// taking records into a bundle, a write of a key that shares its stripe). The rest of the time is the look at
    /// what is stored and the write.
    pub waited: std::time::Duration,
}

/// [`put_now_at`] for the live fast path, which never takes the car's lock and so is no part of a hold: written to
/// the db at once (a hold dropped unwritten, a rebuild stopped, never loses it), and the held copy, when the car's
/// records are held, replaced too (so the hold's own write later writes this, never an older one). The db is written
/// only when what it stores is not this already ([`stored`], held or not). Under the car's Now lock, as every other
/// write of these records ([`put_now_at`], [`put_now_from`]: a rebuild's, held or not) is but a hold's own write,
/// which takes the record's lock instead: no hold's copy of them is put between this one's look at the hold and its
/// write.
pub(crate) fn put_now_at_through(db: &Db, car: CarId, m: &BTreeMap<String, u64>) -> Result<Through> {
    let key = format!("car/{car}/now_at");
    let (_through, mut waited) = through_timed(db, &key)?;
    let held = held_put(db, &key, Some(std::sync::Arc::new(NowAt(m.clone()))));
    if stored(db, &key, Some(m)) {
        return Ok(Through { written: held, waited });
    }
    waited += put_waited(db, NS, &key, m)?;
    Ok(Through { written: true, waited })
}

/// [`put_now_from`] for the live fast path, as [`put_now_at_through`].
pub(crate) fn put_now_from_through(db: &Db, car: CarId, m: &BTreeMap<String, model::Input>) -> Result<Through> {
    let key = format!("car/{car}/now_from");
    let (_through, mut waited) = through_timed(db, &key)?;
    let held = held_put(db, &key, (!m.is_empty()).then(|| std::sync::Arc::new(NowFrom(m.clone()))));
    if stored(db, &key, (!m.is_empty()).then_some(m)) {
        return Ok(Through { written: held, waited });
    }
    waited += write_now_from(db, &key, m)?;
    Ok(Through { written: true, waited })
}

/// [`put_now_at_through`] and [`put_now_from_through`] together, for a Now written straight to the store while the
/// car's records may be held (the live path's): held, so the day's logs read them, and written at once too, so a run
/// killed before the day's records are written does not leave the stored Now's newest values without their times.
/// Each record is a file of its own, written only when it changed: a merge usually moves the times alone, one write
/// (two would need one record of both, another format on disk). Whether either was held or written, and the two
/// records' locks' waits together.
pub(crate) fn put_now_times_through(
    db: &Db,
    car: CarId,
    at: &BTreeMap<String, u64>,
    from: &BTreeMap<String, model::Input>,
) -> Result<Through> {
    let at = put_now_at_through(db, car, at)?;
    let from = put_now_from_through(db, car, from)?;
    Ok(Through { written: at.written || from.written, waited: at.waited + from.waited })
}

/// When each of a car's newest values was recorded, as held ([`Hold`]).
#[derive(Clone, Serialize)]
#[serde(transparent)]
struct NowAt(BTreeMap<String, u64>);

/// Which of a car's newest values came from an API, as held ([`Hold`]).
#[derive(Clone, Serialize)]
#[serde(transparent)]
struct NowFrom(BTreeMap<String, model::Input>);

pub(crate) fn put_waiting_keys(db: &Db, keys: &BTreeMap<String, WaitingKey>) -> Result<()> {
    put(db, NS, "keys/waiting", keys)
}

/// The car's battery health tests found in its history, oldest first (worked out from the samples, made again by a
/// full rebuild).
pub(crate) fn health_tests(db: &Db, car: CarId) -> Result<Vec<model::HealthTest>> {
    Ok(kept(db, NS, &format!("car/{car}/health/tests"))?.unwrap_or_default())
}

pub(crate) fn put_health_tests(db: &Db, car: CarId, tests: &[model::HealthTest]) -> Result<()> {
    let key = format!("car/{car}/health/tests");
    if tests.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &tests)
}

/// What the owner read in the Service mode for each health test (by its id), %: theirs, never worked out, so it
/// stays through a full rebuild.
pub(crate) fn health_service(db: &Db, car: CarId) -> Result<BTreeMap<u64, f64>> {
    Ok(get(db, NS, &format!("car/{car}/health/service"))?.unwrap_or_default())
}

pub(crate) fn put_health_service(db: &Db, car: CarId, m: &BTreeMap<u64, f64>) -> Result<()> {
    let key = format!("car/{car}/health/service");
    if m.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, m)
}

pub(crate) fn month_of(ms: u64) -> String {
    let (y, m, _) = trust::name::civil_from_days(i64::try_from(ms / DAY_MS).unwrap_or(0));
    format!("{y:04}-{m:02}")
}

pub(crate) fn costs(db: &Db, car: CarId, start_ms: u64) -> Result<BTreeMap<u64, CostEntry>> {
    Ok(get(db, NS, &format!("car/{car}/costs/{}", month_of(start_ms)))?.unwrap_or_default())
}

pub(crate) fn cost(db: &Db, car: CarId, charge: u64, start_ms: u64) -> Result<Option<CostEntry>> {
    Ok(costs(db, car, start_ms)?.remove(&charge))
}

pub(crate) fn put_cost(db: &Db, car: CarId, charge: u64, start_ms: u64, c: Option<CostEntry>) -> Result<()> {
    change_costs(db, car, start_ms, |all| match c {
        Some(c) => {
            all.insert(charge, c);
            true
        }
        None => all.remove(&charge).is_some(),
    })
}

/// Changes of the costs kept for a month are made one at a time: a record is read, changed and written whole.
static COSTS_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Changes the costs kept of the charges that start in the month of `start_ms` in one write; `f` answers whether it
/// changed any (nothing is written else).
pub(crate) fn change_costs(
    db: &Db,
    car: CarId,
    start_ms: u64,
    f: impl FnOnce(&mut BTreeMap<u64, CostEntry>) -> bool,
) -> Result<()> {
    let _one = crate::lock(&COSTS_WRITE);
    let mut all = costs(db, car, start_ms)?;
    if !f(&mut all) {
        return Ok(());
    }
    put(db, NS, &format!("car/{car}/costs/{}", month_of(start_ms)), &all)
}

/// Every entry of a car whose span meets `[from_ms, to_ms)` (and, with `around`, the nearest decoded log before and
/// after it), in time order. Reads only the days that can hold them.
pub(crate) fn entries_between(
    db: &Db,
    car: CarId,
    meta: &CarMeta,
    from_ms: u64,
    to_ms: u64,
) -> Result<Vec<(String, LogEntry)>> {
    // a log starts at most a few minutes before its data ends; a day either side covers what spills over
    let lo = day_of(from_ms).saturating_sub(1);
    let hi = day_of(to_ms.saturating_sub(1).max(from_ms));
    let mut out = Vec::new();
    for &d in meta.days.range(lo..=hi) {
        for (name, e) in &day_shared(db, car, d)?.logs {
            let (a, b) = e.span();
            if b >= from_ms && a < to_ms {
                out.push((name.clone(), e.clone()));
            }
        }
    }
    out.sort_by_key(|(n, e)| (e.span().0, n.clone()));
    Ok(out)
}

/// The nearest decoded log that ends before `ms` (`before`) or starts at or after it, looking day by day.
pub(crate) fn nearest_decoded(db: &Db, car: CarId, meta: &CarMeta, ms: u64, before: bool) -> Result<Option<LogFacts>> {
    let d0 = day_of(ms);
    let days: Vec<u32> = if before {
        meta.days.range(..=d0.saturating_add(1)).rev().copied().collect()
    } else {
        meta.days.range(d0.saturating_sub(1)..).copied().collect()
    };
    for (i, d) in days.into_iter().enumerate() {
        let rec = day_shared(db, car, d)?;
        let mut best: Option<LogFacts> = None;
        for e in rec.logs.values() {
            let Outcome::Decoded { facts, .. } = &e.outcome else { continue };
            let (a, b) = facts.span();
            let better = |cur: &LogFacts| if before { b > cur.span().1 } else { a < cur.span().0 };
            if (before && b < ms || !before && a >= ms) && best.as_ref().is_none_or(better) {
                best = Some(facts.clone());
            }
        }
        if best.is_some() {
            return Ok(best);
        }
        // the first two days looked at can hold the answer on either side of `ms`; past them, any log of the day is it
        if i > 64 {
            break;
        }
    }
    Ok(None)
}

/// The cut points of a car in `(from_ms, to_ms)` (both open), sorted.
pub(crate) fn cuts_between(db: &Db, car: CarId, meta: &CarMeta, from_ms: u64, to_ms: u64) -> Result<Vec<u64>> {
    let mut out = Vec::new();
    for &d in meta.days.range(day_of(from_ms)..=day_of(to_ms.saturating_sub(1).max(from_ms))) {
        out.extend(day_shared(db, car, d)?.cuts.iter().copied().filter(|&c| c > from_ms && c < to_ms));
    }
    out.sort_unstable();
    Ok(out)
}

/// Replaces the cut points in `(from_ms, to_ms)` with `cuts`.
pub(crate) fn replace_cuts(
    db: &Db,
    car: CarId,
    meta: &mut CarMeta,
    from_ms: u64,
    to_ms: u64,
    cuts: &[u64],
) -> Result<()> {
    let mut days: BTreeSet<u32> =
        meta.days.range(day_of(from_ms)..=day_of(to_ms.saturating_sub(1).max(from_ms))).copied().collect();
    days.extend(cuts.iter().map(|&c| day_of(c)));
    for d in days {
        let mut rec = day(db, car, d)?;
        let before = rec.cuts.clone();
        rec.cuts.retain(|&c| c <= from_ms || c >= to_ms);
        rec.cuts.extend(cuts.iter().copied().filter(|&c| day_of(c) == d && c > from_ms && c < to_ms));
        rec.cuts.sort_unstable();
        rec.cuts.dedup();
        if rec.cuts != before {
            put_day(db, car, d, &rec)?;
            if rec.logs.is_empty() && rec.cuts.is_empty() {
                meta.days.remove(&d);
            } else {
                meta.days.insert(d);
            }
        }
    }
    Ok(())
}

/// Whether SMO's GPS fixes are used for the car's live position: the newest rebuild that compared them with an API's
/// fixes of the same moments ([`timeline::fuse::gps_cross_check`]) said so, up to `to_ms` of the car's history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SmoGps {
    pub trusted: bool,
    pub to_ms: u64,
}

pub(crate) fn smo_gps(db: &Db, car: CarId) -> Result<Option<SmoGps>> {
    get(db, NS, &format!("car/{car}/smo_gps"))
}

pub(crate) fn put_smo_gps(db: &Db, car: CarId, v: &SmoGps) -> Result<()> {
    put(db, NS, &format!("car/{car}/smo_gps"), v)
}

/// Which of a car's newest values came from the Tesla API (field → input; a field not here is SMO's).
pub(crate) fn now_from(db: &Db, car: CarId) -> Result<BTreeMap<String, model::Input>> {
    let key = format!("car/{car}/now_from");
    if let Some(m) = held_get::<NowFrom>(db, &key) {
        return Ok(m.map(|m| m.0.clone()).unwrap_or_default());
    }
    Ok(get(db, NS, &key)?.unwrap_or_default())
}

/// As [`put_now_at`].
pub(crate) fn put_now_from(db: &Db, car: CarId, m: &BTreeMap<String, model::Input>) -> Result<bool> {
    let key = format!("car/{car}/now_from");
    if held_put(db, &key, (!m.is_empty()).then(|| std::sync::Arc::new(NowFrom(m.clone())))) {
        return Ok(true);
    }
    if stored_as(db, &key, (!m.is_empty()).then_some(m)) {
        return Ok(false);
    }
    write_now_from(db, &key, m)?;
    Ok(true)
}

/// How long it waited for the store's own locks ([`put_waited`]).
fn write_now_from(db: &Db, key: &str, m: &BTreeMap<String, model::Input>) -> Result<std::time::Duration> {
    if m.is_empty() {
        return Ok(db.kv().delete_waited(NS, key)?.1);
    }
    put_waited(db, NS, key, m)
}

fn api_key(car: CarId, input: model::Input, d: u32) -> String {
    // (the Tesla API's key was the first and keeps its short word; SMO has no API days, its key is never written)
    let word = match input {
        model::Input::Smo => "smo_api",
        model::Input::TeslaApi => "api",
        model::Input::TeslafiApi => "teslafi_api",
        model::Input::TeslamateLocal => "teslamate_local",
        model::Input::WallConnector => "wall_connector",
    };
    format!("car/{car}/{word}/{d}")
}

/// One API input's state spans of one UTC day (the Tesla API's, or TeslaFi's kept apart).
pub(crate) fn api_day(db: &Db, car: CarId, input: model::Input, d: u32) -> Result<Vec<timeline::ApiSpan>> {
    Ok(get(db, NS, &api_key(car, input, d))?.unwrap_or_default())
}

pub(crate) fn put_api_day(db: &Db, car: CarId, input: model::Input, d: u32, spans: &[timeline::ApiSpan]) -> Result<()> {
    let key = api_key(car, input, d);
    if spans.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &spans)
}

/// Lays `new` over `old`: where they meet, `new`'s state wins, except that the vehicle list's "online" never takes
/// the place of a stretch the car's values came in; spans of one state that meet or overlap are joined. Sorted, no
/// overlaps.
pub(crate) fn lay_api(old: &[timeline::ApiSpan], new: &timeline::ApiSpan) -> Vec<timeline::ApiSpan> {
    let mut out = lay_one(old, new);
    if new.state == timeline::ApiState::Online && !new.data {
        let kept: Vec<timeline::ApiSpan> = old
            .iter()
            .filter(|o| o.state == timeline::ApiState::Online && o.data)
            .filter(|o| o.end_ms > new.start_ms && o.start_ms < new.end_ms)
            .copied()
            .collect();
        for k in kept {
            out = lay_one(&out, &k);
        }
    }
    out
}

fn lay_one(old: &[timeline::ApiSpan], new: &timeline::ApiSpan) -> Vec<timeline::ApiSpan> {
    let mut out: Vec<timeline::ApiSpan> = Vec::with_capacity(old.len() + 2);
    let same = |a: &timeline::ApiSpan| a.state == new.state && a.data == new.data;
    for o in old {
        if o.end_ms <= new.start_ms || o.start_ms >= new.end_ms || same(o) {
            out.push(*o);
            continue;
        }
        // the parts of another state outside `new`
        if o.start_ms < new.start_ms {
            out.push(timeline::ApiSpan { end_ms: new.start_ms, ..*o });
        }
        if o.end_ms > new.end_ms {
            out.push(timeline::ApiSpan { start_ms: new.end_ms, ..*o });
        }
    }
    out.push(*new);
    out.sort_by_key(|a| (a.start_ms, a.end_ms));
    let mut joined: Vec<timeline::ApiSpan> = Vec::with_capacity(out.len());
    for a in out {
        match joined.last_mut() {
            Some(l) if l.state == a.state && l.data == a.data && a.start_ms <= l.end_ms => {
                l.end_ms = l.end_ms.max(a.end_ms)
            }
            _ => joined.push(a),
        }
    }
    joined
}

/// The APIs' state spans (the Tesla API's and TeslaFi's, each naming its input) that meet `[from_ms, to_ms)`,
/// clipped to it, sorted.
pub(crate) fn api_between(
    db: &Db,
    car: CarId,
    meta: &CarMeta,
    from_ms: u64,
    to_ms: u64,
) -> Result<Vec<timeline::ApiSpan>> {
    let mut out = Vec::new();
    let days = day_of(from_ms)..=day_of(to_ms.saturating_sub(1).max(from_ms));
    for input in model::Input::apis() {
        let Some(set) = meta.api_days_of(input) else { continue };
        for &d in set.range(days.clone()) {
            for a in api_day(db, car, input, d)? {
                let (x, y) = (a.start_ms.max(from_ms), a.end_ms.min(to_ms));
                if y > x {
                    out.push(timeline::ApiSpan { start_ms: x, end_ms: y, inputs: model::Inputs::from(input), ..a });
                }
            }
        }
    }
    out.sort_by_key(|a| (a.start_ms, a.end_ms));
    Ok(out)
}

/// What is left to do of the CAN keys taken from a car ([`crate::Engine::drop_key_rest`]): where their logs' samples
/// are still to take out, and the windows to build again once they are out, noted to rebuild only once no such
/// seconds are left (rebuilt before, they would be built again from the samples the keys gave, and crossed off).
/// Kept, so a crash or an error part way leaves it for the next look at the car, never the key's samples in the car
/// for good (its writer holds the car's lock).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct KeySamples {
    pub samples: Vec<(u64, u64)>,
    pub windows: Vec<(u64, u64)>,
}

impl KeySamples {
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty() && self.windows.is_empty()
    }
}

pub(crate) fn key_samples(db: &Db, car: CarId) -> Result<KeySamples> {
    Ok(get(db, NS, &format!("car/{car}/key_samples"))?.unwrap_or_default())
}

pub(crate) fn put_key_samples(db: &Db, car: CarId, k: &KeySamples) -> Result<()> {
    let key = format!("car/{car}/key_samples");
    if k.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, k)
}

pub(crate) fn api_dirty(db: &Db, car: CarId) -> Result<Vec<(u64, u64)>> {
    Ok(get(db, NS, &format!("car/{car}/api_dirty"))?.unwrap_or_default())
}

fn api_since_seed_key(car: CarId) -> String {
    format!("car/{car}/api_since_seed")
}

/// The API data an input stored since a full rebuild of the car started its copy ([`start_api_since_seed`]), as
/// spans, joined where they meet: what the new history was not built with. `None`: no run is noting it.
pub(crate) fn api_since_seed(db: &Db, car: CarId) -> Result<Option<Vec<(u64, u64)>>> {
    get(db, NS, &api_since_seed_key(car))
}

/// From now on, the API data an input stores is noted for the full rebuild of the car too ([`api_since_seed`]),
/// what was noted before let go. Called with the car's lock held, as an input's data is stored.
pub(crate) fn start_api_since_seed(db: &Db, car: CarId) -> Result<()> {
    put(db, NS, &api_since_seed_key(car), &Vec::<(u64, u64)>::new())
}

/// No longer noted for a full rebuild ([`api_since_seed`]).
pub(crate) fn end_api_since_seed(db: &Db, car: CarId) -> Result<()> {
    db.kv().delete(NS, &api_since_seed_key(car))?;
    Ok(())
}

/// An input's data stored over `span`: noted to be built into the timeline ([`api_dirty`]), and for a full rebuild of
/// the car under way ([`api_since_seed`]). Called with the car's lock held.
pub(crate) fn note_api_stored(db: &Db, car: CarId, span: (u64, u64)) -> Result<()> {
    let mut dirty = api_dirty(db, car)?;
    dirty.push(span);
    put_api_dirty(db, car, &crate::pipeline::join_spans(dirty))?;
    if let Some(mut since) = api_since_seed(db, car)? {
        since.push(span);
        put(db, NS, &api_since_seed_key(car), &crate::pipeline::join_spans(since))?;
    }
    Ok(())
}

fn noted_going_key(car: CarId, api: bool) -> String {
    if api { format!("car/{car}/api_dirty_going") } else { format!("car/{car}/dirty_going") }
}

/// The long windows of a car's note ([`api_dirty`] when `api`, else [`dirty`]) built in slices and not yet to their
/// end ([`crate::pipeline::Engine::rebuild_noted`]): each one's start and end, and where the rest of it noted starts.
/// Kept beside the note so the rest is built as the window's (its GPS fixes planned over all of it, as built whole)
/// whatever comes between two slices, a restart included. Each one also carries the stamp of the write that put it
/// there, new for every write ([`crate::pipeline::going_stamp`]): a build keeps its plan of the window from slice to
/// slice only while the entry is the one it wrote itself. And the stamp of the last write that built the window from
/// its start (or put it in a new history): a build whose plan is older than that never fuses with it again; one
/// that only built somewhere inside the window counts toward the window's few plans
/// ([`crate::pipeline::Engine::rebuild_noted`]). One kept by an older version, with no stamp, reads with stamps 0,
/// which no write gives: its window is planned again; one with a single stamp reads it as both.
pub(crate) fn noted_going(db: &Db, car: CarId, api: bool) -> Result<Vec<crate::pipeline::Going>> {
    let key = noted_going_key(car, api);
    let v: Vec<Vec<u64>> = get(db, NS, &key)?.unwrap_or_default();
    v.into_iter()
        .map(|e| match e[..] {
            [s, t, at] => Ok((s, t, at, 0, 0)),
            [s, t, at, stamp] => Ok((s, t, at, stamp, stamp)),
            [s, t, at, stamp, whole] => Ok((s, t, at, stamp, whole)),
            _ => Err(crate::Error::Damaged(format!("{key}: an entry of {} values", e.len()))),
        })
        .collect()
}

/// [`noted_going`] written again, each entry whose window meets `[from, end)` with a new stamp: something built
/// rows there ([`crate::pipeline::going_built`]: from the window's start, where `[from, end)` holds it), or a full
/// rebuild's switch put in the new history's (all of them, from `0`: each from its start).
pub(crate) fn restamp_noted_going(db: &Db, car: CarId, api: bool, from: u64, end: u64) -> Result<()> {
    let mut v = noted_going(db, car, api)?;
    if !v.iter().any(|g| g.0 < end && from < g.1) {
        return Ok(());
    }
    crate::pipeline::going_built(&mut v, from, end, crate::pipeline::going_stamp());
    put_noted_going(db, car, api, &v)
}

pub(crate) fn put_noted_going(db: &Db, car: CarId, api: bool, v: &[crate::pipeline::Going]) -> Result<()> {
    let key = noted_going_key(car, api);
    if v.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &v)
}

pub(crate) fn put_api_dirty(db: &Db, car: CarId, spans: &[(u64, u64)]) -> Result<()> {
    let key = format!("car/{car}/api_dirty");
    if spans.is_empty() {
        db.kv().delete(NS, &key)?;
        return Ok(());
    }
    put(db, NS, &key, &spans)
}

/// An API input's newest values beside its samples, and the software version it last named.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiMetaRec {
    #[serde(default)]
    pub meta: tesla::ApiMeta,
    /// The version the API last named, and the last time it named it.
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub version_seen_ms: Option<u64>,
    /// Its word that an update installs, while it stands.
    #[serde(default)]
    pub installing: Option<model::off_can::Installing>,
}

/// Where an input's newest values beside its samples are kept: `None` for SMO (it has none: its values are its
/// samples). The Tesla API's keep their first key.
fn api_meta_key(car: CarId, input: model::Input) -> Option<String> {
    match input {
        model::Input::Smo => None,
        model::Input::TeslaApi => Some(format!("car/{car}/api_meta")),
        model::Input::TeslafiApi => Some(format!("car/{car}/teslafi_api_meta")),
        model::Input::TeslamateLocal => Some(format!("car/{car}/teslamate_local_api_meta")),
        model::Input::WallConnector => None,
    }
}

/// An input's newest values beside its samples (empty for SMO, and before the input sent any).
pub(crate) fn api_meta(db: &Db, car: CarId, input: model::Input) -> Result<ApiMetaRec> {
    match api_meta_key(car, input) {
        Some(k) => Ok(get(db, NS, &k)?.unwrap_or_default()),
        None => Ok(ApiMetaRec::default()),
    }
}

pub(crate) fn put_api_meta(db: &Db, car: CarId, input: model::Input, m: &ApiMetaRec) -> Result<()> {
    match api_meta_key(car, input) {
        // (the Tesla API's build is one of what the door placard's pressures are worked out of: the lists' digest)
        Some(k) if input == model::Input::TeslaApi => put_noted(db, NS, &k, m, || {
            crate::digest::Note::Api(std::sync::Arc::new(crate::query::vehicle::from_api(&m.meta)))
        }),
        Some(k) => put(db, NS, &k, m),
        None => Ok(()),
    }
}

/// TeslaFi's newest poll's values no CAN message carries, with TeslaFi's time of the poll.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TeslafiOffCan {
    pub at_ms: u64,
    pub values: model::OffCan,
    /// Its word that an update installs, while it stands.
    pub installing: Option<model::off_can::Installing>,
}

/// Where an input's newest values no CAN message carries are kept: `None` for SMO (CAN has none of them) and the
/// Tesla API (kept in its `api_meta`).
fn off_can_key(car: CarId, input: model::Input) -> Option<String> {
    match input {
        model::Input::Smo | model::Input::TeslaApi | model::Input::WallConnector => None,
        model::Input::TeslafiApi => Some(format!("car/{car}/teslafi_off_can")),
        model::Input::TeslamateLocal => Some(format!("car/{car}/teslamate_local_off_can")),
    }
}

/// An input's newest values no CAN message carries (TeslaFi's, local TeslaMate's).
pub(crate) fn off_can_of(db: &Db, car: CarId, input: model::Input) -> Result<TeslafiOffCan> {
    match off_can_key(car, input) {
        Some(k) => Ok(get(db, NS, &k)?.unwrap_or_default()),
        None => Ok(TeslafiOffCan::default()),
    }
}

pub(crate) fn put_off_can_of(db: &Db, car: CarId, input: model::Input, m: &TeslafiOffCan) -> Result<()> {
    match off_can_key(car, input) {
        Some(k) => put(db, NS, &k, m),
        None => Ok(()),
    }
}

/// One stretch of an API input saying the car ran `version`: the first and the last reading that said it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionSeen {
    pub input: model::Input,
    pub version: String,
    pub first_ms: u64,
    pub last_ms: u64,
}

/// How many stretches a car keeps (a car changes version a few dozen times a year).
const VERSIONS_KEPT: usize = 400;

fn versions_key(car: CarId) -> String {
    format!("car/{car}/input_versions")
}

/// The versions the API inputs said the car ran, oldest first by `first_ms`.
pub(crate) fn input_versions(db: &Db, car: CarId) -> Result<Vec<VersionSeen>> {
    Ok(kept(db, NS, &versions_key(car))?.unwrap_or_default())
}

/// Writes the versions the API inputs said the car ran (oldest first by `first_ms`).
pub(crate) fn put_input_versions(db: &Db, car: CarId, all: &[VersionSeen]) -> Result<()> {
    put(db, NS, &versions_key(car), &all)
}

/// Notes that `input` read the car's version as `version` at `at_ms`: the input's stretch for it grows, or a new one
/// starts when the version is not the one the input said last. A reading older than the input's newest stretch is
/// left out (readings come in order; a late one says nothing new).
pub(crate) fn note_input_version(db: &Db, car: CarId, input: model::Input, version: &str, at_ms: u64) -> Result<()> {
    let version = version.trim();
    if version.is_empty() || at_ms == 0 {
        return Ok(());
    }
    let mut all = input_versions(db, car)?;
    let last = all.iter_mut().filter(|s| s.input == input).max_by_key(|s| s.first_ms);
    match last {
        Some(s) if at_ms < s.first_ms => return Ok(()),
        Some(s) if s.version == version => {
            if at_ms <= s.last_ms {
                return Ok(());
            }
            s.last_ms = at_ms;
        }
        Some(s) if at_ms <= s.last_ms => return Ok(()),
        _ => all.push(VersionSeen { input, version: version.to_string(), first_ms: at_ms, last_ms: at_ms }),
    }
    all.sort_by_key(|s| (s.first_ms, s.input));
    let over = all.len().saturating_sub(VERSIONS_KEPT);
    all.drain(..over);
    put(db, NS, &versions_key(car), &all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use timeline::{ApiSpan, ApiState};

    type Between = Box<dyn FnMut()>;

    thread_local! {
        /// Run by [`Hold::write`] after it took what to write and before it writes it (tests: a write meanwhile).
        static BETWEEN: std::cell::RefCell<Option<Between>> = const { std::cell::RefCell::new(None) };
    }

    pub(super) fn between_hold_writes() {
        if let Some(mut f) = BETWEEN.with(|b| b.borrow_mut().take()) {
            f();
        }
    }

    fn test_db() -> (Db, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap_or_else(|e| panic!("{e}"));
        let (v, _) = vault::Vault::create(&data, &dir.path().join("keys"), vault::Kdf::FAST_FOR_TESTS)
            .unwrap_or_else(|e| panic!("{e}"));
        (Db::open(&data, std::sync::Arc::new(v), db::Options::default()).unwrap_or_else(|e| panic!("{e}")), dir)
    }

    /// The live path writes the car's Now times through while a hold's last write has taken its older ones and not
    /// written them yet: the db keeps the live path's, not the older ones written over them, once the hold is gone.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn the_live_paths_now_times_written_during_a_holds_last_write_are_kept() {
        let (db, _dir) = test_db();
        let car: CarId = 7;
        let old_at = BTreeMap::from([("speed_kmh".to_string(), 1_000u64)]);
        let new_at = BTreeMap::from([("speed_kmh".to_string(), 5_000u64), ("soc".to_string(), 5_000u64)]);
        let new_from = BTreeMap::from([("speed_kmh".to_string(), model::Input::TeslaApi)]);
        {
            let hold = Hold::of(&db, Some(car));
            put_now_at(&db, car, &old_at).unwrap();
            assert!(get::<BTreeMap<String, u64>>(&db, NS, &format!("car/{car}/now_at")).unwrap().is_none(), "held");
            let (d, at, from) = (db.clone(), new_at.clone(), new_from.clone());
            BETWEEN.with(|b| {
                *b.borrow_mut() = Some(Box::new(move || {
                    put_now_times_through(&d, car, &at, &from).unwrap();
                }));
            });
            hold.write().unwrap();
            assert_eq!(now_at(&db, car).unwrap(), new_at, "the held times are the live path's");
        }
        assert_eq!(get::<BTreeMap<String, u64>>(&db, NS, &format!("car/{car}/now_at")).unwrap(), Some(new_at));
        assert_eq!(now_from(&db, car).unwrap(), new_from);
    }

    /// The day records kept are bounded by what they cost, not by how many: the newest days of hundreds of cars stay
    /// (a list over every car read each one into a record again when only 24 were kept), a record of other bytes is
    /// read again, and the least recently used go first once past the bound.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn day_records_kept_are_bounded_by_what_they_cost() {
        let mut c = DayCache { kept: BTreeMap::new(), used: BTreeMap::new(), tick: 0, bytes: 0 };
        let rec = || std::sync::Arc::new(DayRec::default());
        let counted = |c: &DayCache| c.kept.iter().map(|((_, k), (b, _, _))| day_cost(k, b)).sum::<usize>();
        for car in 0..300 {
            assert!(c.keep(1, format!("car/{car}/day/20454"), vec![b'x'; 1000], rec()).is_empty());
        }
        assert_eq!(c.kept.len(), 300);
        assert!(c.hit(1, "car/0/day/20454", &[b'x'; 1000]).is_some());
        assert!(c.hit(1, "car/1/day/20454", &[b'y'; 1000]).is_none(), "other bytes are read again");
        assert!(c.hit(2, "car/1/day/20454", &[b'x'; 1000]).is_none(), "another data folder's");
        // the same key again: one record of it, its cost counted once
        let again = rec();
        assert_eq!(
            c.keep(1, "car/5/day/20454".into(), vec![b'z'; 10], again.clone()).len(),
            1,
            "the older one given back"
        );
        assert_eq!(c.kept.len(), 300);
        assert!(std::sync::Arc::ptr_eq(&c.hit(1, "car/5/day/20454", b"zzzzzzzzzz").unwrap(), &again));
        assert_eq!(c.bytes, counted(&c));
        // big days, about 150 small ones short of the bound together, put the least recently used out (car 0 was
        // used last of the small ones but car 5: it outlives car 1), and the cost stays under the bound
        let small = day_cost("car/100/day/20454", &[b'x'; 1000]);
        let big = (DAYS_KEPT_BYTES - 150 * small) / (3 * (1 + DAY_READ_TIMES));
        let mut gone = 0;
        for d in 0..3 {
            gone += c.keep(1, format!("car/900/day/{d}"), vec![b'b'; big], rec()).len();
        }
        assert_eq!(c.kept.len(), 303 - gone);
        assert!(c.kept.len() > 100, "{}", c.kept.len());
        assert!(c.bytes <= DAYS_KEPT_BYTES && c.bytes == counted(&c), "{} of {DAYS_KEPT_BYTES}", c.bytes);
        assert!(c.hit(1, "car/1/day/20454", &[b'x'; 1000]).is_none());
        assert!(c.hit(1, "car/0/day/20454", &[b'x'; 1000]).is_some());
        assert_eq!(c.kept.len(), c.used.len());
        // one record past the bound alone is still kept (the newest)
        let left = c.kept.len();
        assert_eq!(c.keep(1, "car/901/day/0".into(), vec![b'b'; DAYS_KEPT_BYTES], rec()).len(), left);
        assert_eq!(c.kept.len(), 1);
        assert!(c.hit(1, "car/901/day/0", &vec![b'b'; DAYS_KEPT_BYTES]).is_some());
    }

    /// Why a log was left out, by what its check and its decoding said; the counts follow a log that is worked on
    /// again or removed.
    #[test]
    fn logs_left_out_are_named_and_counted_by_kind() {
        let hole = |reason: &str, status: &str, why: Option<&str>| LogEntry {
            key: "k".into(),
            outcome: Outcome::Hole { from_ms: 0, to_ms: 1, reason: reason.into() },
            profile: "tesla-3y".into(),
            rules: rules(),
            usable: false,
            status: status.into(),
            reason: why.map(str::to_string),
            done_ms: 0,
            internal_gps: None,
        };
        let kind = |e: &LogEntry| e.hole_kind();
        assert_eq!(kind(&hole("failed_check", "could_not_sign", None)), Some(hole::COULD_NOT_SIGN));
        assert_eq!(kind(&hole("failed_check", "failed", Some(trust::NOT_SIGNED_BUT_PAIRED))), Some(hole::NOT_SIGNED));
        assert_eq!(kind(&hole("failed_check", "failed", Some("bad signature"))), Some(hole::FAILED_CHECK));
        assert_eq!(kind(&hole("other_vin", "verified", None)), Some(hole::OTHER_VIN));
        assert_eq!(kind(&hole("unreadable: cut short", "verified", None)), Some(hole::UNREADABLE));
        assert_eq!(kind(&hole("not_stored", "verified", None)), Some(hole::NOT_STORED));
        let mut m = CarMeta::default();
        let (a, b) = (hole("failed_check", "could_not_sign", None), hole("other_vin", "verified", None));
        m.count(a.hole_kind());
        m.count(a.hole_kind());
        m.count(b.hole_kind());
        m.count(None);
        assert_eq!((m.decoded, m.holes), (1, 3));
        assert_eq!(m.holes_by.get(hole::COULD_NOT_SIGN), Some(&2));
        m.uncount(&a);
        m.uncount(&b);
        assert_eq!((m.decoded, m.holes), (1, 1));
        assert_eq!(m.holes_by.get(hole::OTHER_VIN), None, "a kind with none left is dropped");
        assert_eq!(m.holes_by.values().sum::<u64>(), m.holes);
    }

    fn sp(a: u64, b: u64, state: ApiState, data: bool) -> ApiSpan {
        ApiSpan { start_ms: a, end_ms: b, state, data, inputs: model::Inputs::NONE }
    }

    /// When the newest log arrived, by a clock that was ahead once: not told while it is later than now, and gone with
    /// the next log; a log's own wrong time never takes the place of a right one.
    #[test]
    fn an_arrival_noted_by_a_clock_that_was_ahead_is_not_told_and_gives_way() {
        let now = crate::now_ms();
        let day = DAY_MS;
        let mut m = CarMeta { last_arrived_ms: Some(now + 3 * day), ..CarMeta::default() };
        assert_eq!((m.arrived_ms(now), m.received_ms()), (None, None));
        m.api_received_ms = Some(now - 2 * day);
        assert_eq!(m.received_ms(), Some(now - 2 * day), "an API's right time is not hidden by it");
        assert!(!m.note_arrived(now + 2 * day));
        assert!(m.note_arrived(now - day));
        assert_eq!((m.last_arrived_ms, m.received_ms()), (Some(now - day), Some(now - day)));
        assert!(!m.note_arrived(now - 2 * day), "an older log");
        assert!(!m.note_arrived(now + day));
        assert_eq!(m.last_arrived_ms, Some(now - day));
        m.api_received_ms = Some(now + day);
        assert_eq!(m.received_ms(), Some(now - day));
    }

    /// A mark kept before the earliest start of a cut drive was noted says none: the logs of its period get a window
    /// each, as they did.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_rebuild_mark_an_older_version_kept_has_no_cut_drive() {
        let old = r#"{"from_ms":1,"to_ms":9,"started_ms":3,"cleared":true,"end_clear":false}"#;
        let m: RebuildMark = serde_json::from_str(old).unwrap();
        assert_eq!((m.cleared, m.end_clear, m.cut_from_ms), (true, false, None));
        assert_eq!(m.cleared_ms, None);
        let new = RebuildMark { cut_from_ms: Some(5), ..m };
        let back: RebuildMark = serde_json::from_str(&serde_json::to_string(&new).unwrap()).unwrap();
        assert_eq!(back, new);
    }

    /// A rebuild's rows take the ids the rows it cleared had, however often it cleared them, and no row from outside
    /// the time it made again takes one.
    #[test]
    fn rows_made_again_take_the_ids_noted_at_the_clearing() {
        let mut c = ClearedRows::default();
        c.add((100, 1000), vec![(7, 200, 300), (8, 400, 500)], vec![]);
        // cleared again after a restart: 21 is 7 made again meanwhile, 9 is new
        c.add((100, 1000), vec![(21, 190, 250), (8, 400, 500), (9, 600, 700)], vec![(3, 200, 300)]);
        assert_eq!(c.spans, [(100, 1000)]);
        assert_eq!(c.drives, [(7, 200, 300), (8, 400, 500), (9, 600, 700)]);
        assert_eq!(c.charges, [(3, 200, 300)]);
        // 31 and 32 are 7 split in two (the first takes its id), 8 has its own, 33 and 34 were never cleared
        let now = [(33, 50, 210), (31, 195, 240), (32, 250, 300), (8, 400, 500), (34, 1200, 1300)];
        assert_eq!(c.made_again(&c.drives, &now), [(31, (7, 200, 300))]);
        assert_eq!(c.made_again(&c.drives, &[(8, 400, 500), (35, 450, 650)]), [(35, (9, 600, 700))]);
        assert!(c.made_again(&c.drives, &[]).is_empty());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_redo_note_an_older_version_stored_reads_as_the_first_generation() {
        for (stored, read) in [("true", Some(1)), ("false", None), ("7", Some(7))] {
            let n: RedoNote = serde_json::from_str(stored).unwrap();
            assert_eq!(n.generation(), read, "{stored}");
        }
    }

    /// [`put_day`] keeps the record it wrote as the reading of its bytes: every field of a day record, of every kind
    /// of entry, reads back as it was written.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_day_record_reads_back_as_it_was_written() {
        use timeline::{Closed, LogFacts, NotRecorded};
        let facts = |closed| LogFacts {
            start_ms: 1_793_491_200_000,
            end_ms: 1_793_491_260_000,
            first_frame_ms: Some(1_793_491_199_500),
            last_frame_ms: Some(1_793_491_259_999),
            closed,
            buses: vec!["can0".into(), "can1".into()],
            not_recorded: vec![
                NotRecorded { at_ms: 1_793_491_200_000, paused_ms: Some(360_000) },
                NotRecorded { at_ms: 1_793_491_230_000, paused_ms: None },
            ],
            dropped: 3,
        };
        let entry = |outcome, internal_gps| LogEntry {
            key: "feedc0ffee42".into(),
            outcome,
            profile: "tesla-3y".into(),
            rules: rules(),
            usable: true,
            status: "verified".into(),
            reason: Some("a reason, \"quoted\" and ünïcode".into()),
            done_ms: 1_793_500_000_123,
            internal_gps,
        };
        let mut rec = DayRec { logs: BTreeMap::new(), cuts: vec![1_793_491_500_000, 1_793_491_800_000] };
        let closed = [Closed::Rotate, Closed::Quiet, Closed::Stop, Closed::Size, Closed::Flush, Closed::Unknown];
        for (i, c) in closed.into_iter().enumerate() {
            let gps = [None, Some(true), Some(false)][i % 3];
            let out = Outcome::Decoded {
                facts: facts(c),
                samples_from_ms: (i % 2 == 0).then_some(1_793_491_200_000),
                samples_to_ms: (i % 2 == 0).then_some(1_793_491_261_000),
                samples: 60 * i as u32,
            };
            rec.logs.insert(format!("feedc0ffee42_20261101T00{i:02}00Z_{i}.log.xz"), entry(out, gps));
        }
        let hole = Outcome::Hole { from_ms: 5, to_ms: 60_005, reason: "unreadable: cut short".into() };
        rec.logs.insert("feedc0ffee42_20261101T0100Z_9.log.xz".into(), entry(hole, None));
        let mut empty = entry(
            Outcome::Decoded { facts: LogFacts::default(), samples_from_ms: None, samples_to_ms: None, samples: 0 },
            None,
        );
        empty.reason = None;
        rec.logs.insert("feedc0ffee42_20261101T0200Z_10.log.xz".into(), empty);
        let back: DayRec = serde_json::from_slice(&serde_json::to_vec(&rec).unwrap()).unwrap();
        assert_eq!(back, rec);
    }

    /// Whether a car's records are held: while a hold of it (or of every car) is there, not before or after.
    #[test]
    fn a_car_is_held_while_a_hold_of_it_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let db = Db::open(&data, std::sync::Arc::new(v), db::Options::default()).unwrap();
        assert!(!holds_car(&db, 7));
        let one = Hold::of(&db, Some(7));
        assert!(holds_car(&db, 7) && !holds_car(&db, 8));
        drop(one);
        assert!(!holds_car(&db, 7));
        let all = Hold::new(&db);
        assert!(holds_car(&db, 7) && holds_car(&db, 8));
        drop(all);
        assert!(!holds_car(&db, 8));
    }

    /// A hold keeps what it wrote to be read from memory (the day before's record, read by every log of the next
    /// day), writes it again only once it changed, and lets it go at the next day's end (two writes later).
    #[test]
    fn a_hold_keeps_what_it_wrote_to_be_read_and_lets_it_go_after_the_next_day() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let db = Db::open(&data, std::sync::Arc::new(v), db::Options::default()).unwrap();
        let car: CarId = 7;
        let rec = |cut: u64| DayRec { logs: BTreeMap::new(), cuts: vec![cut] };
        let stored = |d: u32| get::<DayRec>(&db, NS, &format!("car/{car}/day/{d}")).unwrap();
        let hold = Hold::new(&db);
        put_day(&db, car, 1, &rec(10)).unwrap();
        assert_eq!(stored(1), None, "held, not written");
        hold.write().unwrap();
        assert_eq!(stored(1), Some(rec(10)));
        // (changed behind the hold's back: what is read is what the hold wrote, from memory)
        put(&db, NS, &format!("car/{car}/day/1"), &rec(11)).unwrap();
        assert_eq!(*day_shared(&db, car, 1).unwrap(), rec(10));
        // not written again while it does not change
        hold.write().unwrap();
        assert_eq!(stored(1), Some(rec(11)));
        // changed while held: written at the next write
        edit_day(&db, car, 1, |r| r.cuts.push(12)).unwrap();
        hold.write().unwrap();
        assert_eq!(stored(1), Some(DayRec { logs: BTreeMap::new(), cuts: vec![10, 12] }));
        // the next day's two writes, and the day before is let go: read from the db again
        put_day(&db, car, 2, &rec(20)).unwrap();
        hold.write().unwrap();
        put(&db, NS, &format!("car/{car}/day/1"), &rec(13)).unwrap();
        assert_eq!(*day_shared(&db, car, 1).unwrap(), DayRec { logs: BTreeMap::new(), cuts: vec![10, 12] });
        hold.write().unwrap();
        assert_eq!(*day_shared(&db, car, 1).unwrap(), rec(13));
        assert_eq!(*day_shared(&db, car, 2).unwrap(), rec(20));
        drop(hold);
        assert_eq!(stored(2), Some(rec(20)));
    }

    /// The live fast path writes when the car's newest values were recorded while a hold of the car writes its own
    /// older copy (between the hold taking what to write and writing it), and the hold goes right after: the db keeps
    /// the live one, never the hold's older one.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_holds_write_never_puts_an_older_now_over_the_live_one() {
        let dir = tempfile::tempdir().unwrap();
        let (data, keys) = (dir.path().join("data"), dir.path().join("keys"));
        std::fs::create_dir_all(&data).unwrap();
        let (v, _) = vault::Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        let db = Db::open(&data, std::sync::Arc::new(v), db::Options::default()).unwrap();
        const CAR: CarId = 77;
        static FIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let at = |ms: u64| BTreeMap::from([("speed".to_string(), ms)]);
        let hold = Hold::of(&db, Some(CAR));
        // (a rebuild's log, its Now held)
        put_now_at(&db, CAR, &at(1_000)).unwrap();
        BEFORE_WRITE.set(Some(|db, key| {
            if key == format!("car/{CAR}/now_at") && !FIRED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                put_now_at_through(db, CAR, &BTreeMap::from([("speed".to_string(), 2_000)])).unwrap();
            }
        }));
        hold.write().unwrap();
        BEFORE_WRITE.set(None);
        assert!(FIRED.load(std::sync::atomic::Ordering::SeqCst), "the live write never came in between");
        drop(hold);
        let stored = get::<BTreeMap<String, u64>>(&db, NS, &format!("car/{CAR}/now_at")).unwrap();
        assert_eq!(stored, Some(at(2_000)), "the hold's older copy was written over the live one");
        assert_eq!(now_at(&db, CAR).unwrap(), at(2_000));
    }

    /// A Now's times as stored already are not written again (no hold): only what changed is; while a hold of the car's
    /// records is on they are held as before, and the live path's written through only when the store has others.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_now_s_times_as_stored_already_are_not_written_again() {
        let (db, _dir) = test_db();
        let car: CarId = 5;
        let at = |ms: u64| BTreeMap::from([("speed".to_string(), ms)]);
        let from = BTreeMap::from([("speed".to_string(), model::Input::TeslaApi)]);
        let none = BTreeMap::new();
        // (none stored reads as none: nothing to write)
        assert!(!put_now_from_through(&db, car, &none).unwrap().written);
        assert!(put_now_times_through(&db, car, &at(1_000), &from).unwrap().written);
        assert!(!put_now_times_through(&db, car, &at(1_000), &from).unwrap().written);
        // the times moved alone: they are written, the inputs are not
        assert!(put_now_at_through(&db, car, &at(2_000)).unwrap().written);
        assert!(!put_now_from_through(&db, car, &from).unwrap().written);
        assert!(!put_now_at(&db, car, &at(2_000)).unwrap() && !put_now_from(&db, car, &from).unwrap());
        assert_eq!((now_at(&db, car).unwrap(), now_from(&db, car).unwrap()), (at(2_000), from.clone()));
        // a hold of the car's records: held (a write would wait for the slow disk; the store has these already)
        let hold = Hold::of(&db, Some(car));
        let slow = std::time::Duration::from_secs(3);
        db.pause_writes(slow);
        let t = std::time::Instant::now();
        assert!(put_now_at_through(&db, car, &at(2_000)).unwrap().written);
        assert!(t.elapsed() < slow, "written again: {:?}", t.elapsed());
        db.pause_writes(std::time::Duration::ZERO);
        assert!(put_now_from(&db, car, &from).unwrap());
        // the held one moved by the live path, and so written by the hold as the live path wrote it
        assert!(put_now_at_through(&db, car, &at(3_000)).unwrap().written);
        hold.write().unwrap();
        drop(hold);
        assert_eq!(get::<BTreeMap<String, u64>>(&db, NS, &format!("car/{car}/now_at")).unwrap(), Some(at(3_000)));
        assert!(put_now_from_through(&db, car, &none).unwrap().written);
        assert_eq!(now_from(&db, car).unwrap(), none);
    }

    /// Many cars' merges write their Now's times at once on a slow disk: each car's record waits for no other car's
    /// write (one lock for all had them write one after the other, the merges falling behind with every car added).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn many_cars_now_times_are_written_through_at_once() {
        let (db, _dir) = test_db();
        const CARS: CarId = 64;
        // (the store's names key, written at its first use: once a store, before its disk is slowed)
        assert!(get::<BTreeMap<String, u64>>(&db, NS, "car/0/now_at").unwrap().is_none());
        let slow = std::time::Duration::from_millis(100);
        db.pause_writes(slow);
        let at = |car: CarId| BTreeMap::from([("speed".to_string(), 1_000 + u64::from(car))]);
        let t = std::time::Instant::now();
        let waited: Vec<std::time::Duration> = std::thread::scope(|s| {
            let cars: Vec<_> = (1..=CARS)
                .map(|car| {
                    let db = &db;
                    s.spawn(move || {
                        // (the times moved alone: one write per car, the inputs stored as none already)
                        let put = put_now_times_through(db, car, &at(car), &BTreeMap::new()).unwrap();
                        assert!(put.written);
                        put.waited
                    })
                })
                .collect();
            cars.into_iter().map(|c| c.join().unwrap()).collect()
        });
        let took = t.elapsed();
        // what each write waited for its record's lock, not the time all took (which a busy machine stretches): one
        // after the other, every car but the first waits for another's write, slow at least; at once, most cars'
        // records have a lock of their own and wait for none (those that share one wait for each other)
        assert!(waited.iter().filter(|w| **w < slow / 2).count() > CARS as usize / 4, "{waited:?}");
        // (and the time all took, loosely: writes kept one after the other by a lock the waits above do not count
        // take CARS × slow at least, 6.4 s; at once, a few writes' time, far under this even on a busy machine)
        assert!(took < slow * CARS / 2, "{took:?} for {CARS} cars, {slow:?} each; waited {waited:?}");
        for car in 1..=CARS {
            assert_eq!(now_at(&db, car).unwrap(), at(car));
        }
    }

    /// A hold's write of a car's Now times and the live path's write of the same record still wait for each other: the
    /// live one, coming while the hold writes, waits for the hold's write to end and is what the db keeps.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_holds_write_and_a_live_write_of_the_same_record_never_cross() {
        let (db, _dir) = test_db();
        let car: CarId = 9;
        let key = format!("car/{car}/now_at");
        let at = |ms: u64| BTreeMap::from([("speed".to_string(), ms)]);
        let hold = Hold::of(&db, Some(car));
        // (a rebuild's log, its Now held; the store's names key written at its first use, before its disk is slowed)
        put_now_at(&db, car, &at(1_000)).unwrap();
        assert!(get::<BTreeMap<String, u64>>(&db, NS, &key).unwrap().is_none());
        let slow = std::time::Duration::from_secs(1);
        db.pause_writes(slow);
        let (tx, rx) = std::sync::mpsc::channel();
        let writing = std::thread::spawn(move || {
            BETWEEN.with(|b| {
                *b.borrow_mut() = Some(Box::new(move || tx.send(()).unwrap()));
            });
            hold.write().unwrap();
            hold
        });
        rx.recv().unwrap();
        // (the hold has the record's lock: it writes it, slowly. The db's own lock: no other test's record shares it)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !db.kv().record_locked(NS, &key).unwrap() {
            assert!(std::time::Instant::now() < until, "the hold never took the record's lock");
            std::thread::yield_now();
        }
        let put = put_now_at_through(&db, car, &at(2_000)).unwrap();
        db.pause_writes(std::time::Duration::ZERO);
        // (the hold may write the live one again, having found it changed after its own write: never the older one)
        let hold = writing.join().unwrap();
        assert!(put.written);
        // (the hold's write had most of its slow second left: the live one waited for much of it, though a busy
        // machine may start its wait late; one that took no lock would not wait at all)
        assert!(put.waited > slow / 5, "the live write did not wait for the hold's: {:?}", put.waited);
        assert_eq!(get::<BTreeMap<String, u64>>(&db, NS, &key).unwrap(), Some(at(2_000)));
        hold.write().unwrap();
        drop(hold);
        assert_eq!(get::<BTreeMap<String, u64>>(&db, NS, &key).unwrap(), Some(at(2_000)));
        assert_eq!(now_at(&db, car).unwrap(), at(2_000));
    }

    #[test]
    fn api_spans_are_laid_newest_first_and_joined() {
        let mut v = lay_api(&[], &sp(0, 10, ApiState::Asleep, false));
        v = lay_api(&v, &sp(10, 20, ApiState::Asleep, false));
        assert_eq!(v, vec![sp(0, 20, ApiState::Asleep, false)]);
        v = lay_api(&v, &sp(15, 30, ApiState::Online, true));
        assert_eq!(v, vec![sp(0, 15, ApiState::Asleep, false), sp(15, 30, ApiState::Online, true)]);
        // the vehicle list's online over it keeps where the car's values came
        v = lay_api(&v, &sp(12, 40, ApiState::Online, false));
        assert_eq!(
            v,
            vec![
                sp(0, 12, ApiState::Asleep, false),
                sp(12, 15, ApiState::Online, false),
                sp(15, 30, ApiState::Online, true),
                sp(30, 40, ApiState::Online, false),
            ]
        );
    }
}
