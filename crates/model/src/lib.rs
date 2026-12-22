//! Sentry Mate's shared types: the contract between the parts that work out the car's history (`timeline`), keep it
//! (`db`), bring old history in (`import`), and show it (`web`).
//!
//! Units, everywhere: time in milliseconds since 1970 UTC (`*_ms`), distance in km, speed in km/h, power in kW,
//! energy in kWh, temperature in °C, tire pressure in bar, voltage in V, current in A. A value the car didn't send
//! is `None`, never 0. Power is positive out of the pack (driving, heating) and negative into it (charging,
//! regenerating), as Sentry Six Manager shows it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod charge_kind;
pub mod feed;
pub mod gps;
pub mod health;
pub mod off_can;
pub mod vehicle;

pub use health::{HealthDetected, HealthOutcome, HealthPhase, HealthTest};
pub use off_can::{OffCan, OffCanNow, Sourced};

pub type CarId = u32;
pub type DriveId = u64;
pub type ChargeId = u64;
pub type PlaceId = u32;

/// The row family a piece of history belongs to: what the engine builds from live inputs (and may rebuild), or what
/// an import brought in (never touched by a rebuild). Which live input gave a row is in its `inputs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Source {
    /// Worked out by the engine from live inputs (SMO logs, the Tesla API). Stored as `can`, the word older servers
    /// wrote.
    #[default]
    #[serde(rename = "can")]
    Live,
    /// Brought in from a TeslaMate backup (Tesla API data: a point every few seconds, unsigned). In a query it also
    /// names imported rows as a whole ([`Source::family`]).
    #[serde(rename = "teslamate")]
    Teslamate,
    /// Brought in from TeslaFi's data download (Tesla API data polled about once a minute, unsigned). Kept with the
    /// other imported rows: the same family as [`Source::Teslamate`], its own site.
    #[serde(rename = "teslafi")]
    Teslafi,
}

impl Source {
    /// Every source.
    pub const ALL: [Source; 3] = [Source::Live, Source::Teslamate, Source::Teslafi];

    /// Whether the row was imported (from any site).
    pub fn is_imported(self) -> bool {
        self.site().is_some()
    }

    /// Its place in [`Source::ALL`], for per-source arrays (`[T; Source::ALL.len()]`).
    pub const fn index(self) -> usize {
        match self {
            Source::Live => 0,
            Source::Teslamate => 1,
            Source::Teslafi => 2,
        }
    }

    /// The site an imported row came from.
    pub fn site(self) -> Option<ImportSite> {
        match self {
            Source::Live => None,
            Source::Teslamate => Some(ImportSite::Teslamate),
            Source::Teslafi => Some(ImportSite::Teslafi),
        }
    }

    /// The row family: [`Source::Live`], or [`Source::Teslamate`] for every imported row (a rebuild never touches
    /// those, and where both cover the same time one side is shown).
    pub fn family(self) -> Source {
        if self.is_imported() { Source::Teslamate } else { Source::Live }
    }

    /// The source of rows imported from `site`.
    pub fn of_site(site: ImportSite) -> Source {
        match site {
            ImportSite::Teslamate => Source::Teslamate,
            ImportSite::Teslafi => Source::Teslafi,
        }
    }
}

/// A live input: where the engine's own history comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    /// SMO, the Screenmate CAN Bridge: signed CAN logs.
    Smo,
    /// The Tesla Owner API, polled by this server.
    TeslaApi,
    /// TeslaFi's API (for owners who pay for TeslaFi): TeslaFi's own polls of the car, read by this server.
    TeslafiApi,
    /// The owner's own TeslaMate server, read live over its MQTT broker (and its database for catch-up).
    TeslamateLocal,
    /// A Tesla Wall Connector (Gen 3) on the owner's network: the charger's side of a charge (energy from the wall,
    /// current, voltage, phases), kept as its own series and session log by the `wallconnector` crate. Not a car's
    /// input: it is in none of [`Input::ALL`], a [`SourceOrder`] or a row's [`Inputs`], and never feeds a car's
    /// history; its values are shown beside a charge, labelled as its own.
    WallConnector,
}

impl Input {
    /// Every input, in the order they win by default where two cover the same time (a car's [`SourceOrder`] may
    /// set another): SMO, then the Tesla API, then TeslaFi, then the local TeslaMate.
    pub const ALL: [Input; 4] = [Input::Smo, Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal];

    /// Every input, the Wall Connector's (no car's input) too.
    pub const EVERY: [Input; 5] =
        [Input::Smo, Input::TeslaApi, Input::TeslafiApi, Input::TeslamateLocal, Input::WallConnector];

    /// The inputs other than SMO (the APIs), in [`Input::ALL`]'s order.
    pub fn apis() -> impl Iterator<Item = Input> {
        Input::ALL.into_iter().filter(|i| *i != Input::Smo)
    }

    /// Its place in [`Input::ALL`], for per-input arrays (`[T; Input::ALL.len()]`).
    pub const fn index(self) -> usize {
        match self {
            Input::Smo => 0,
            Input::TeslaApi => 1,
            Input::TeslafiApi => 2,
            Input::TeslamateLocal => 3,
            // past Input::ALL: no per-input array of a car holds it
            Input::WallConnector => 4,
        }
    }

    /// Its bit in [`Inputs`] (in memory only: a set is stored as words).
    const fn bit(self) -> u8 {
        1 << self.index()
    }
}

// An input more than [`Inputs`] has bits for must widen it (it is stored as words, so that changes nothing on disk).
const _: () = assert!(Input::ALL.len() <= u8::BITS as usize);

/// A set of live inputs (stored as a list of words, `["smo", "tesla_api"]`). Empty on rows written before inputs were
/// kept: a live row then counts as SMO, the only live input there was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Inputs(u8);

impl Inputs {
    pub const NONE: Inputs = Inputs(0);
    pub const SMO: Inputs = Inputs(Input::Smo.bit());
    pub const TESLA_API: Inputs = Inputs(Input::TeslaApi.bit());
    /// SMO and the Tesla API.
    pub const BOTH: Inputs = Inputs(Input::Smo.bit() | Input::TeslaApi.bit());
    pub const TESLAFI_API: Inputs = Inputs(Input::TeslafiApi.bit());
    pub const TESLAMATE_LOCAL: Inputs = Inputs(Input::TeslamateLocal.bit());

    pub fn is_empty(&self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, i: Input) -> bool {
        self.0 & i.bit() != 0
    }

    pub fn insert(&mut self, i: Input) {
        self.0 |= i.bit();
    }

    pub fn union(self, o: Inputs) -> Inputs {
        Inputs(self.0 | o.0)
    }

    /// Whether every input in it is one of `o`'s.
    pub fn is_subset(self, o: Inputs) -> bool {
        self.0 & !o.0 == 0
    }

    /// The inputs that are not SMO (the APIs).
    pub fn without_smo(self) -> Inputs {
        Inputs(self.0 & !Input::Smo.bit())
    }

    /// In a fixed order ([`Input::ALL`]'s): SMO first.
    pub fn iter(self) -> impl Iterator<Item = Input> {
        Input::ALL.into_iter().filter(move |i| self.contains(*i))
    }
}

impl From<Input> for Inputs {
    fn from(i: Input) -> Inputs {
        Inputs(i.bit())
    }
}

impl FromIterator<Input> for Inputs {
    fn from_iter<T: IntoIterator<Item = Input>>(it: T) -> Inputs {
        let mut s = Inputs::NONE;
        for i in it {
            s.insert(i);
        }
        s
    }
}

impl Serialize for Inputs {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for Inputs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Inputs, D::Error> {
        Ok(Vec::<Input>::deserialize(d)?.into_iter().collect())
    }
}

impl Input {
    /// The input's short name a page shows: "SMO", "Tesla API", "TeslaFi", "local TeslaMate".
    pub fn name(self) -> &'static str {
        match self {
            Input::Smo => "SMO",
            Input::TeslaApi => "Tesla API",
            Input::TeslafiApi => "TeslaFi",
            Input::TeslamateLocal => "local TeslaMate",
            Input::WallConnector => "Wall Connector",
        }
    }

    /// The input's word (`smo`, `tesla_api`, `teslafi_api`, `teslamate_local`).
    pub fn word(self) -> &'static str {
        match self {
            Input::Smo => "smo",
            Input::TeslaApi => "tesla_api",
            Input::TeslafiApi => "teslafi_api",
            Input::TeslamateLocal => "teslamate_local",
            Input::WallConnector => "wall_connector",
        }
    }

    /// The input of a word, of a car's inputs only ([`Input::ALL`]: never the Wall Connector).
    pub fn from_word(w: &str) -> Option<Input> {
        Input::ALL.into_iter().find(|i| i.word() == w)
    }
}

/// The order a car's live inputs win in where two cover the same time, highest first: every input once (the car's
/// `source_order` setting; [`SourceOrder::default`] is [`Input::ALL`]: SMO, the Tesla API, TeslaFi, local
/// TeslaMate). Imports always come after every live input. Stored as its words; a list that is not every input
/// exactly once is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "Vec<Input>", into = "Vec<Input>")]
pub struct SourceOrder([Input; Input::ALL.len()]);

impl Default for SourceOrder {
    fn default() -> SourceOrder {
        SourceOrder(Input::ALL)
    }
}

impl SourceOrder {
    /// The order of `list`, when it names every input exactly once.
    pub fn new(list: &[Input]) -> Option<SourceOrder> {
        if list.len() != Input::ALL.len() || !Input::ALL.iter().all(|i| list.iter().filter(|x| *x == i).count() == 1) {
            return None;
        }
        let mut out = Input::ALL;
        for (slot, i) in out.iter_mut().zip(list) {
            *slot = *i;
        }
        Some(SourceOrder(out))
    }

    /// Every input, highest first.
    pub fn iter(&self) -> impl Iterator<Item = Input> + '_ {
        self.0.iter().copied()
    }

    /// Where `i` stands (0: it wins over every other).
    pub fn rank(&self, i: Input) -> usize {
        self.0.iter().position(|x| *x == i).unwrap_or(self.0.len())
    }

    /// The first input of `set` in this order.
    pub fn first_of(&self, set: Inputs) -> Option<Input> {
        self.iter().find(|i| set.contains(*i))
    }

    /// The words, highest first.
    pub fn words(&self) -> Vec<&'static str> {
        self.iter().map(Input::word).collect()
    }

    pub fn is_default(&self) -> bool {
        *self == SourceOrder::default()
    }
}

impl TryFrom<Vec<Input>> for SourceOrder {
    type Error = String;
    fn try_from(v: Vec<Input>) -> Result<SourceOrder, String> {
        SourceOrder::new(&v).ok_or_else(|| "a source order names every live input exactly once".to_string())
    }
}

impl From<SourceOrder> for Vec<Input> {
    fn from(o: SourceOrder) -> Vec<Input> {
        o.0.to_vec()
    }
}

/// A site history can be imported from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportSite {
    Teslamate,
    Teslafi,
}

impl ImportSite {
    pub const ALL: [ImportSite; 2] = [ImportSite::Teslamate, ImportSite::Teslafi];

    /// Its place in [`ImportSite::ALL`], for tables with one slot per site.
    pub fn index(self) -> usize {
        match self {
            ImportSite::Teslamate => 0,
            ImportSite::Teslafi => 1,
        }
    }

    /// The word the API writes (`site`).
    pub fn word(self) -> &'static str {
        match self {
            ImportSite::Teslamate => "teslamate",
            ImportSite::Teslafi => "teslafi",
        }
    }

    /// The site's name as people know it.
    pub fn name(self) -> &'static str {
        match self {
            ImportSite::Teslamate => "TeslaMate",
            ImportSite::Teslafi => "TeslaFi",
        }
    }

    pub fn from_word(w: &str) -> Option<ImportSite> {
        match w {
            "teslamate" => Some(ImportSite::Teslamate),
            "teslafi" => Some(ImportSite::Teslafi),
            _ => None,
        }
    }
}

/// Where a row or a value came from, as the API names it: SMO, the Tesla API, TeslaFi's API, or an import from a
/// site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Origin {
    Smo,
    TeslaApi,
    TeslafiApi,
    TeslamateLocal,
    /// A Wall Connector's own readings ([`Input::WallConnector`]).
    WallConnector,
    Import(ImportSite),
    /// The car's live CAN stream, shown over its Now on the Overview while it streams (memory only: never stored, so
    /// no [`Input`] is one: [`Origin::input`]).
    SmoLive,
}

impl Origin {
    /// The input whose stored data this origin names: none for an import or the live stream (which is never stored).
    pub fn input(self) -> Option<Input> {
        match self {
            Origin::Smo => Some(Input::Smo),
            Origin::TeslaApi => Some(Input::TeslaApi),
            Origin::TeslafiApi => Some(Input::TeslafiApi),
            Origin::TeslamateLocal => Some(Input::TeslamateLocal),
            Origin::WallConnector => Some(Input::WallConnector),
            Origin::Import(_) | Origin::SmoLive => None,
        }
    }

    /// `smo`, `tesla_api`, `teslafi_api`, `smo_live` or `import`.
    pub fn kind(self) -> &'static str {
        match self {
            Origin::Smo => "smo",
            Origin::SmoLive => "smo_live",
            Origin::TeslaApi => "tesla_api",
            Origin::TeslafiApi => "teslafi_api",
            Origin::TeslamateLocal => "teslamate_local",
            Origin::WallConnector => "wall_connector",
            Origin::Import(_) => "import",
        }
    }

    /// The site of an import.
    pub fn site(self) -> Option<ImportSite> {
        match self {
            Origin::Import(s) => Some(s),
            _ => None,
        }
    }

    /// One word for filters and CSV: `smo`, `tesla_api`, `import:teslamate`, `import:teslafi`.
    pub fn word(self) -> String {
        match self {
            Origin::Import(s) => format!("import:{}", s.word()),
            o => o.kind().to_string(),
        }
    }

    /// A short label a page can show: "Data from SMO", "Data from the Tesla API", "Imported from TeslaMate".
    pub fn label(self) -> String {
        match self {
            Origin::Smo => "Data from SMO".into(),
            Origin::SmoLive => "Live stream from the car".into(),
            Origin::TeslaApi => "Data from the Tesla API".into(),
            Origin::TeslafiApi => "Data from TeslaFi".into(),
            Origin::TeslamateLocal => "Data from local TeslaMate".into(),
            Origin::WallConnector => "Data from the Wall Connector".into(),
            Origin::Import(s) => format!("Imported from {}", s.name()),
        }
    }

    fn short(self) -> String {
        match self {
            Origin::Smo => "SMO".into(),
            Origin::SmoLive => "the car's live stream".into(),
            Origin::TeslaApi => "the Tesla API".into(),
            Origin::TeslafiApi => "TeslaFi".into(),
            Origin::TeslamateLocal => "local TeslaMate".into(),
            Origin::WallConnector => "the Wall Connector".into(),
            Origin::Import(s) => s.name().into(),
        }
    }

    /// The origins of a row: its live inputs (SMO for an older live row that names none), or its import.
    pub fn of_row(source: Source, inputs: Inputs) -> Vec<Origin> {
        match source {
            Source::Teslamate => vec![Origin::Import(ImportSite::Teslamate)],
            Source::Teslafi => vec![Origin::Import(ImportSite::Teslafi)],
            Source::Live if inputs.is_empty() => vec![Origin::Smo],
            Source::Live => inputs.iter().map(Origin::from).collect(),
        }
    }

    /// One label for several origins: "Data from SMO and the Tesla API", "Data from SMO; imported from TeslaMate".
    pub fn label_of(origins: &[Origin]) -> String {
        let live: Vec<String> = origins.iter().filter(|o| o.site().is_none()).map(|o| o.short()).collect();
        let imported: Vec<String> = origins.iter().filter(|o| o.site().is_some()).map(|o| o.short()).collect();
        let and = |v: &[String]| match v {
            [] => String::new(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        };
        match (live.is_empty(), imported.is_empty()) {
            (true, true) => "No data yet".into(),
            (false, true) => format!("Data from {}", and(&live)),
            (true, false) => format!("Imported from {}", and(&imported)),
            (false, false) => format!("Data from {}; imported from {}", and(&live), and(&imported)),
        }
    }
}

impl From<Input> for Origin {
    fn from(i: Input) -> Origin {
        match i {
            Input::Smo => Origin::Smo,
            Input::TeslaApi => Origin::TeslaApi,
            Input::TeslafiApi => Origin::TeslafiApi,
            Input::TeslamateLocal => Origin::TeslamateLocal,
            Input::WallConnector => Origin::WallConnector,
        }
    }
}

/// Where a time series is stored: one stream per input, and one for imports. Points of different streams never mix
/// on disk; reads fuse them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stream {
    /// From SMO logs (dir `can`, as older servers wrote it).
    Smo,
    /// From the Tesla API (dir `tesla-api`).
    TeslaApi,
    /// From TeslaFi's API, read live (dir `teslafi-api`; not the TeslaFi import's `teslafi`).
    TeslafiApi,
    /// From the owner's own TeslaMate, read live (dir `teslamate-local`; not the TeslaMate import's `teslamate`).
    TeslamateLocal,
    /// From a TeslaMate import (dir `teslamate`).
    Teslamate,
    /// From a TeslaFi import (dir `teslafi`).
    Teslafi,
    /// A Wall Connector's readings (the `wallconnector` crate's own files, `wall-connector`): no car's stream, in
    /// none of [`Stream::ALL`], [`Stream::LIVE`] or [`Stream::IMPORTED`], never in a car's series.
    WallConnector,
}

impl Stream {
    pub const ALL: [Stream; 6] =
        [Stream::Smo, Stream::TeslaApi, Stream::TeslafiApi, Stream::TeslamateLocal, Stream::Teslamate, Stream::Teslafi];

    /// The live streams, in the order they win: SMO, the Tesla API, TeslaFi's API, the local TeslaMate.
    pub const LIVE: [Stream; 4] = [Stream::Smo, Stream::TeslaApi, Stream::TeslafiApi, Stream::TeslamateLocal];

    /// The streams imports are kept in.
    pub const IMPORTED: [Stream; 2] = [Stream::Teslamate, Stream::Teslafi];

    /// Whether it holds imported points.
    pub fn is_imported(self) -> bool {
        match self {
            Stream::Smo | Stream::TeslaApi | Stream::TeslafiApi | Stream::TeslamateLocal | Stream::WallConnector => {
                false
            }
            Stream::Teslamate | Stream::Teslafi => true,
        }
    }

    /// Its place in [`Stream::ALL`], for per-stream arrays (`[T; Stream::ALL.len()]`). Never stored: a new stream
    /// may take any place.
    pub const fn index(self) -> usize {
        match self {
            Stream::Smo => 0,
            Stream::TeslaApi => 1,
            Stream::TeslafiApi => 2,
            Stream::TeslamateLocal => 3,
            Stream::Teslamate => 4,
            Stream::Teslafi => 5,
            // past Stream::ALL: no per-stream array of a car holds it
            Stream::WallConnector => 6,
        }
    }

    /// The series directory's suffix.
    pub fn dir_name(self) -> &'static str {
        match self {
            Stream::Smo => "can",
            Stream::TeslaApi => "tesla-api",
            Stream::TeslafiApi => "teslafi-api",
            Stream::TeslamateLocal => "teslamate-local",
            Stream::Teslamate => "teslamate",
            Stream::Teslafi => "teslafi",
            Stream::WallConnector => "wall-connector",
        }
    }

    pub fn origin(self) -> Origin {
        match self {
            Stream::Smo => Origin::Smo,
            Stream::TeslaApi => Origin::TeslaApi,
            Stream::TeslafiApi => Origin::TeslafiApi,
            Stream::TeslamateLocal => Origin::TeslamateLocal,
            Stream::Teslamate => Origin::Import(ImportSite::Teslamate),
            Stream::Teslafi => Origin::Import(ImportSite::Teslafi),
            Stream::WallConnector => Origin::WallConnector,
        }
    }

    /// The stream of an import site's points.
    pub fn of_site(site: ImportSite) -> Stream {
        match site {
            ImportSite::Teslamate => Stream::Teslamate,
            ImportSite::Teslafi => Stream::Teslafi,
        }
    }
}

/// A row family reads its own stream: live rows the SMO stream (the Tesla API's is named on its own), imports theirs.
impl From<Source> for Stream {
    fn from(s: Source) -> Stream {
        match s {
            Source::Live => Stream::Smo,
            Source::Teslamate => Stream::Teslamate,
            Source::Teslafi => Stream::Teslafi,
        }
    }
}

impl From<Input> for Stream {
    fn from(i: Input) -> Stream {
        match i {
            Input::Smo => Stream::Smo,
            Input::TeslaApi => Stream::TeslaApi,
            Input::TeslafiApi => Stream::TeslafiApi,
            Input::TeslamateLocal => Stream::TeslamateLocal,
            Input::WallConnector => Stream::WallConnector,
        }
    }
}

/// The DBC set a car is decoded with (`dbc::Profile` by name).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CarProfile {
    /// Model 3 and Y, and the 2021+ Model S and X.
    #[default]
    Tesla3Y,
    /// Model S and X before the 2021 refresh.
    TeslaSxLegacy,
}

impl CarProfile {
    pub fn dbc_name(self) -> &'static str {
        match self {
            CarProfile::Tesla3Y => "tesla-3y",
            CarProfile::TeslaSxLegacy => "tesla-sx-legacy",
        }
    }
}

/// What the car's VIN says (the serial number is never kept).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct VinInfo {
    /// The VIN without its last six characters (the serial), e.g. `7SAYGDEE1NF`.
    pub vin_prefix: String,
    /// `3`, `Y`, `S`, `X`, `C` (Cybertruck), `T` (Semi) or `A` (Cybercab): [`vehicle::model_name`] names it.
    pub model: Option<char>,
    pub year: Option<u16>,
    /// The plant letter (11th character).
    pub plant: Option<char>,
    /// Which message it came from: 0x405 or 0x508.
    pub via: u32,
}

/// A car, as the owner set it up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Car {
    pub id: CarId,
    pub name: String,
    /// The CAN Bridge keys (one per install: a Screenmate, an app reinstall, a Raspberry Pi logger) that belong to
    /// this car. A key belongs to one car.
    pub vehicle_keys: Vec<String>,
    /// When two keys record at once, the one the timeline uses (else the verified one with fewer drops).
    pub preferred_key: Option<String>,
    /// From the CAN bus, when seen.
    pub vin: Option<VinInfo>,
    /// `None`: automatic (from the VIN, else Model 3/Y).
    pub profile_setting: Option<CarProfile>,
    /// IANA time zone, e.g. `America/Chicago` (days, tariffs and the UI's clock follow it), when the owner set it
    /// ([`Car::typed_zone`]); otherwise only what the car started with, and the engine works the zone out.
    pub time_zone: String,
    /// Whether the owner set `time_zone`. `None` on older records, which had no such notion: set unless it is
    /// `UTC`, the zone every car started in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone_typed: Option<bool>,
    /// Wh per km at the wheels used for range figures, when known.
    pub efficiency_wh_km: Option<f64>,
    pub created_ms: u64,
    /// The live inputs the car has had data from (empty on older records: SMO, when it has CAN keys).
    #[serde(default, skip_serializing_if = "Inputs::is_empty")]
    pub inputs: Inputs,
}

impl VinInfo {
    /// What a VIN says, keeping only its first 11 characters; `via` is the CAN message it came in (0 when it came
    /// from elsewhere). `None` when the text is no VIN.
    pub fn from_vin(vin: &str, via: u32) -> Option<VinInfo> {
        vehicle::vin_info(vin, via)
    }

    /// The model's name: `Model Y`, `Cybertruck`.
    pub fn model_name(&self) -> Option<&'static str> {
        self.model.and_then(vehicle::model_name)
    }

    /// The DBC set this VIN calls for: a Model S or X from before the 2021 refresh gets the legacy set, every other
    /// car the Model 3/Y set. A car that sends its VIN in 0x508 is a legacy one; otherwise VIN position 8 tells
    /// (model year 2021 had both kinds), and only a VIN without a known position 8 falls back to its year.
    pub fn profile(&self) -> CarProfile {
        let legacy_sx = match vehicle::platform_of(&self.vin_prefix) {
            Some(p) => p == "legacy",
            None => matches!(self.model, Some('S') | Some('X')) && self.year.is_some_and(|y| y < 2021),
        };
        if self.via == 0x508 || legacy_sx { CarProfile::TeslaSxLegacy } else { CarProfile::Tesla3Y }
    }

    /// Whether [`VinInfo::profile`] is the car's own set for certain, not only the one used for want of a better: the
    /// VIN came in the car's frames, and it is a Model 3 or Y, or a Model S or X known to be from before or after the
    /// 2021 refresh. No set is made for the other models (Cybertruck, Semi, Cybercab).
    pub fn profile_sure(&self) -> bool {
        let platform = vehicle::platform_of(&self.vin_prefix);
        match (self.model, self.via) {
            (_, 0) => false,
            (Some('3' | 'Y'), via) => via != 0x508,
            (Some('S' | 'X'), 0x508) => platform != Some("refresh"),
            // (model year 2021 had both kinds)
            (Some('S' | 'X'), _) => platform.is_some() || self.year.is_some_and(|y| y != 2021),
            _ => false,
        }
    }
}

impl Car {
    /// The time zone the owner set, if they did (an older record's `UTC` counts as not set).
    pub fn typed_zone(&self) -> Option<&str> {
        let typed = self.time_zone_typed.unwrap_or(self.time_zone != "UTC");
        typed.then_some(self.time_zone.as_str())
    }

    /// The DBC set in use: the setting, else what the VIN says, else Model 3/Y.
    pub fn profile(&self) -> CarProfile {
        if let Some(p) = self.profile_setting {
            return p;
        }
        self.vin.as_ref().map_or(CarProfile::Tesla3Y, VinInfo::profile)
    }
}

/// Gear, as the drive inverter reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Gear {
    P,
    R,
    N,
    D,
}

/// AC (onboard charger) or DC (fast charger).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChargeKind {
    Ac,
    Dc,
}

/// What a sample's battery % rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SocBasis {
    /// The car's own screen figure (`UI_uSOE`, else `SOCUI292`, on a Model 3/Y; `SOCUI302` on a legacy S/X).
    Screen,
    /// The pack's energy (0x352): (energy remaining less the buffer) over (full pack less the buffer), because the
    /// screen figure was not there.
    BmsEnergy,
    /// The rated range against the range at a % shown earlier in the same log, because neither the screen figure
    /// nor the pack's energy was there.
    RatedRange,
}

impl SocBasis {
    /// Whether the % is Sentry Mate's own estimate (the pack's energy, the rated range), not a figure the car shows.
    /// An estimate is for working things out with (capacity, efficiency, a charge's time to full); it is never shown as
    /// the battery %.
    pub fn is_estimate(self) -> bool {
        matches!(self, SocBasis::BmsEnergy | SocBasis::RatedRange)
    }

    pub fn word(self) -> &'static str {
        match self {
            SocBasis::Screen => "screen",
            SocBasis::BmsEnergy => "bms_energy",
            SocBasis::RatedRange => "rated_range",
        }
    }
}

/// The car once a second, from its decoded signals: the last value of each in that second. The timeline is built
/// from these, and positions and charge curves are kept as these.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Sample {
    /// The start of the second.
    pub t_ms: u64,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// GPS accuracy, m.
    pub gps_accuracy_m: Option<f64>,
    pub elevation_m: Option<f64>,
    pub speed_kmh: Option<f64>,
    pub gear: Option<Gear>,
    pub odometer_km: Option<f64>,
    /// Battery % as the car's screen shows it, or worked out from the pack's energy or the rated range where the
    /// screen's own figure is not there ([`Sample::soc_basis`] says which; [`Sample::car_soc`] is the car's figure
    /// alone, what is shown as the battery %).
    pub soc: Option<f64>,
    /// What `soc` rests on (none: an API input, which sends the car's own `battery_level`, or a point stored before
    /// the basis was kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soc_basis: Option<SocBasis>,
    /// Battery % from the battery controller (may differ from the screen; kept for checking).
    pub soc_bms: Option<f64>,
    /// Rated range, km.
    pub range_km: Option<f64>,
    pub ideal_range_km: Option<f64>,
    pub energy_remaining_kwh: Option<f64>,
    /// Pack voltage and current; power = V × I / 1000, positive out of the pack.
    pub battery_voltage_v: Option<f64>,
    pub battery_current_a: Option<f64>,
    pub battery_power_kw: Option<f64>,
    pub battery_temp_c: Option<f64>,
    pub outside_temp_c: Option<f64>,
    pub inside_temp_c: Option<f64>,
    /// The car says it is charging (BMS_CHARGING, or the first charge status signal there).
    pub charging: Option<bool>,
    pub charge_kind: Option<ChargeKind>,
    /// Power going into the pack while charging, kW (positive).
    pub charge_power_kw: Option<f64>,
    pub charger_voltage_v: Option<f64>,
    pub charger_current_a: Option<f64>,
    /// Lifetime energy counters of the pack, kWh (when the car sends them).
    pub total_charge_kwh: Option<f64>,
    pub total_discharge_kwh: Option<f64>,
    pub lv_voltage_v: Option<f64>,
    /// Tire pressures, bar: front left, front right, rear left, rear right where the input names the wheels (the
    /// APIs, the chassis bus's 0x31F and 0x219). A Now kept from an older server may hold 0x219's in an order it did
    /// not know ([`SampleExtra::tires_mapped`] false).
    pub tpms_bar: [Option<f64>; 4],
    /// Body, build, comfort and charge-detail values (doors, modes, car configuration, charge limit ...). Kept out of
    /// the stored points: only the car's Now and MQTT use them. Absent in JSON when none is known.
    #[serde(default, skip_serializing_if = "SampleExtra::is_empty")]
    pub extra: SampleExtra,
}

/// [`SampleExtra::signal_ms`]'s name for every value of a sample that has no time of its own there.
pub const EVERY_VALUE: &str = "every_value";

impl Sample {
    /// Whether all the sample has are a broker's kept copies ([`SampleExtra::signal_ms`]): what the car said last, not
    /// known when. Nothing in it says that the car was read at the sample's time.
    pub fn is_kept_copy(&self) -> bool {
        self.extra.signal_ms.get(EVERY_VALUE) == Some(&0)
    }

    /// The battery % as the car itself shows it: the screen's figure on CAN, or an API input's `battery_level`; never
    /// Sentry Mate's own estimate ([`SocBasis::is_estimate`]). What the battery % shown anywhere is read from.
    pub fn car_soc(&self) -> Option<f64> {
        self.soc.filter(|_| !self.soc_basis.is_some_and(SocBasis::is_estimate))
    }
}

/// The less frequent values of a [`Sample`], each decoded from a named DBC signal (never guessed): `None` when the car
/// did not send it (or sent "not available"). Flags are `true` when the thing is so (a door open, Sentry mode on).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SampleExtra {
    // car configuration (0x7FF GTW_carConfig, multiplexed): the DBC's value name in lower case, or `code_<n>` for a
    // value the DBC has no name for
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wheels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spoiler: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roof: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_hand_drive: Option<bool>,
    /// GPS heading, degrees 0 to 360 (chassis bus, so only while driving).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading_deg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sentry_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_mode: Option<bool>,
    /// Service Mode Plus (0x284 bit 36, only with `service_mode`): a technician's laptop with Tesla's Toolbox is or was
    /// connected to the car.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service_mode_plus: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_on: Option<bool>,
    /// The screen's "keep accessory power on" (0x273 `UI_accessoryPowerRequest`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accessory_power: Option<bool>,
    /// The car's power state: `off`, `conditioning`, `accessory` or `drive` (0x225 `VCRIGHT_vehiclePowerStateDBG`,
    /// else 0x242 `VCLEFT_vehiclePowerStateDBG`); whether the car is powered, not the keep accessory power setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_state: Option<String>,
    /// The electric parking brake engaged (the rear calipers' own state, 0x288 / 0x228).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parking_brake: Option<bool>,
    /// The car's Tow mode on (0x293 `UI_trailerMode`): it turns on as a trailer is plugged in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tow_mode: Option<bool>,
    /// A trailer's wiring: `connected`, `not_connected` or `fault` (0x3E2 `VCLEFT_trailerDetected`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailer: Option<String>,
    /// The outside lights on: the tail lights lit (0x3E2 `VCLEFT_tailLightStatus`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lights_on: Option<bool>,
    /// The left and the right turn signal blinking (0x3F5 `VCFRONT_indicatorLeftRequest`, `...RightRequest`); both:
    /// the hazard lights (the flash as the car locks or unlocks, under 2 s of both, is neither).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_left: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_right: Option<bool>,
    /// The coolant's temperature at the battery's inlet, °C (0x321 `VCFRONT_tempCoolantBatInlet`, vehicle bus).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_inlet_c: Option<f64>,
    /// The coolant's temperature at the powertrain's inlet, °C (0x321 `VCFRONT_tempCoolantPTInlet`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub powertrain_inlet_c: Option<f64>,
    /// The rear drive unit's power, kW, positive driving (0x266 `RearPower266`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rear_motor_kw: Option<f64>,
    /// The front drive unit's power, kW, positive driving (0x2E5 `FrontPower2E5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub front_motor_kw: Option<f64>,
    /// The rear drive unit's stator end winding temperature, °C (`DIR_statorEndWindingTemp`; legacy S/X `MotorTemp306`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rear_motor_c: Option<f64>,
    /// The front drive unit's stator end winding temperature, °C (`DIF_statorEndWindingTemp`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub front_motor_c: Option<f64>,
    /// The rear drive unit's rotor magnet temperature estimate, °C (`DIR_magnetTempEst`, 0x7D5 page 47; raw 0 is no
    /// reading).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rear_magnet_c: Option<f64>,
    /// The front drive unit's rotor magnet temperature estimate, °C (`DIF_magnetTempEst`, 0x757 page 47).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub front_magnet_c: Option<f64>,
    /// The rear inverter's IGBT junction temperature, °C (`DI_IGBTJunctTemp`, 0x5D5; raw 255 is no reading).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rear_inverter_c: Option<f64>,
    /// The front inverter's IGBT junction temperature, °C (`DIF_IGBTJunctTemp`, 0x556).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub front_inverter_c: Option<f64>,
    /// The charge port's three pin temperatures, °C (`CP_pinTemperature1` to `3`, 0x75D page 1; raw 0 and 255 are no reading).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_pin1_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_pin2_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_pin3_c: Option<f64>,
    /// The climate set point of the driver's and the passenger's side, °C (`UI_hvacReqTempSetpointLeft` and `Right`,
    /// 0x2F3): 15 is the car's "LO" and 28 its "HI"; a value above that is no reading.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setpoint_left_c: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setpoint_right_c: Option<f64>,
    /// The four tyres' temperatures, °C (`VCSEC_TPMSTemperature0` to `3`, 0x219): in the order of
    /// [`Sample::tpms_bar`], the wheels'. One value like the pressures: all four from one sample.
    #[serde(skip_serializing_if = "four_empty")]
    pub tire_temp_c: [Option<f64>; 4],
    /// The four tyre sensors' own batteries, V (`VCSEC_TPMSBatVoltage0` to `3`, 0x219): always by wheel, front left,
    /// front right, rear left, rear right. Sent only while the sensors are awake (mostly while driving): the car's Now
    /// keeps each wheel's last reading, with its own time.
    #[serde(skip_serializing_if = "four_empty")]
    pub tire_battery_v: [Option<f64>; 4],
    /// The DC-DC converter's 12 V output current, A (`PCS_dcdcLvOutputCurrent`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lv_dcdc_a: Option<f64>,
    /// The DC-DC converter's 12 V bus voltage, V (`PCS_dcdcLvBusVolt`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lv_dcdc_v: Option<f64>,
    /// The 12 V battery's current, A, positive charging it (0x261 `v12vBattCurrent261`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lv_battery_a: Option<f64>,
    /// The cruise / Autopilot set speed, km/h (`DAS_setSpeed`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set_speed_kph: Option<f64>,
    /// The speed limit the car knows, km/h (`DAS_fusedSpeedLimit`, else `UI_mppSpeedLimit`, both in the car's own display units, converted by `UI_distanceUnits`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_limit_kph: Option<f64>,
    /// Keep climate on: `off`, `on`, `dog` or `camp` (the DBC's PARTY).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_climate: Option<String>,
    /// Doors open, by the car's physical sides: the left body controller (0x102) has the left doors, the right one
    /// (0x103) the right doors. Which side the driver sits is `right_hand_drive` (car configuration).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door_fl: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door_fr: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door_rl: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door_rr: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trunk_open: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frunk_open: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub climate_on: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preconditioning_cabin: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preconditioning_battery: Option<bool>,
    /// Usable state of energy, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usable_soc: Option<f64>,
    /// Sentry Mate's own estimate of the battery % (the pack's energy, else the rated range) from SMO's newest sample
    /// that had no screen figure. The Now only: what its figures are worked out with where the car's own % is not
    /// there; never shown as the battery % ([`Sample::soc`] of the Now is the car's figure alone).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soc_estimate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugged_in: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_port_open: Option<bool>,
    /// The charge status word: `disconnected`, `no_power`, `about_to_charge`, `charging`, `complete`, `stopped`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_status: Option<String>,
    /// Charge limit, %.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_limit_pct: Option<f64>,
    /// The AC current set on the screen, A.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_current_request_a: Option<f64>,
    /// The AC current the car may draw, A, and which limit sets it: `pilot`, `cable` or `car`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_current_limit_a: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charge_limit_source: Option<String>,
    /// AC phases in use, 1 to 3. [`Sample::charger_voltage_v`] and [`Sample::charger_current_a`] are one phase's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charger_phases: Option<f64>,
    /// The power on the AC line into the onboard charger as the car itself says it, all phases together, kW (coarse:
    /// 0.1 kW steps on the bus).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charger_line_kw: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_to_full_min: Option<f64>,
    /// A tyre more than 10 % below its recommended pressure ([`tyre_low`]; the car's own warning where it sends one).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tire_low: Option<bool>,
    /// The car's recommended (cold) tyre pressures, bar: front and rear axle (0x219 page 4).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tire_recommended_front_bar: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tire_recommended_rear_bar: Option<f64>,
    /// Whether [`Sample::tpms_bar`] is in wheel order (front left, front right, rear left, rear right): `true` when
    /// the input names the wheels (every input does now), `false` only in a Now kept from an older server;
    /// `None` with no pressures (or from an input that does not say).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tires_mapped: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub energy_at_destination_kwh: Option<f64>,
    /// The energy the pack still takes to reach the car's charge limit, kWh (`BMS_energyToChargeComplete`, 0x352).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_to_charge_kwh: Option<f64>,
    /// The energy the pack keeps back below 0 %, kWh (`BMS_energyBuffer`, 0x352): the full pack less this is usable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_kwh: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub navigating: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_installing: Option<bool>,
    // The values the battery health test is told by. Unlike the other values here these are kept in the stored
    // points (as is `plugged_in`), so a test is found from the stored history.
    /// The battery's nominal full pack energy, kWh (0x352 page 0): what the Service mode's health test measures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub full_pack_kwh: Option<f64>,
    /// The battery controller's state, as the DBC's code (`BMS_state`: 0 standby, 1 drive, 2 support, 3 charge, ...
    /// 8 test, 10 diag).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bms_state: Option<u8>,
    /// The high voltage state, as the DBC's code (`BMS_hvState`: 0 down ... 4 up for charge, 6 up).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bms_hv_state: Option<u8>,
    /// The charge status as the DBC's code (`BMS_uiChargeStatus`: 0 disconnected, 1 no power, 2 about to charge, 3
    /// charging, 4 complete, 5 stopped); [`SampleExtra::charge_status`] is its word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bms_charge_status: Option<u8>,
    /// The battery controller asks to keep the pack warm (`BMS_keepWarmRequest`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep_warm: Option<bool>,
    /// The power of the pack's PTC heaters, kW (left and right current times the heater voltage).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ptc_kw: Option<f64>,
    /// The car is actively heating the battery (`VCFRONT_isActiveHeatingBattery`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub battery_heating_active: Option<bool>,
    /// What the thermal system asks of the waste heat (`VCFRONT_wasteHeatRequestType`: 0 none, 1 partial, 2 full).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waste_heat_type: Option<u8>,
    /// For the [`CAN_READINGS`] (by name): when the car last sent the signal (ms), within its hold. With the value
    /// there, the time the value was received (a value is held a few seconds, so it may be older than the sample);
    /// with the value `None`, the car sent the signal saying it has no reading (SNA), unlike a signal not sent at
    /// all, which is not listed. The car's Now never keeps it.
    ///
    /// The local TeslaMate's samples have it for their slow values, by the names the Now's times go by
    /// (`outside_temp_c`, `extra.plugged_in`): when each was sent. TeslaMate sends a value only when it changes and a
    /// sample has every value it sent last, so one may be hours older than the sample. 0: not known, the broker's kept
    /// copy of it ([`Sample::is_kept_copy`]). Not part of the stored points.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub signal_ms: std::collections::BTreeMap<String, u64>,
    /// The voltage of every brick of the pack, with the coolest and warmest temperature sensor (0x401, 0x332): the
    /// newest value of each, with when it was sent. A CAN log's last sample has it (the whole log's newest), and the
    /// car's Now keeps it; it is not part of the stored points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bricks: Option<Box<PackBricks>>,
    /// The newest thermal readings, each with when it was sent: on a CAN log's last sample and in the car's Now, as
    /// the bricks are; not part of the stored points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thermal: Option<Box<Thermal>>,
}

/// The pack's bricks as the car last sent them (0x401 `ID401BrickVoltages`, 0x332 page 0): the latest value of each
/// brick with its time, never a history. Follows the rule of the [`CAN_READINGS`] (an SNA the car sends clears the
/// value, one more than [`CAN_READING_STALE_MS`] older than the car's newest CAN data is cleared), but its shape
/// (many values, each with its time) is its own, so it is not in that list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PackBricks {
    /// Per brick in series order (index 0 = brick 1 = the DBC's `Brick0`): (voltage in 0.1 mV, when it was sent in
    /// ms). A voltage of 0 says the car sent no reading for it (SNA or out of range), or the value went stale; its
    /// time is kept so an older log can not bring an older value back. `None`: never sent.
    pub v: Vec<Option<(u16, u64)>>,
    /// The highest brick number ever sent with a real reading (bricks past the pack, sent as SNA, do not count).
    pub count: u16,
    /// The coolest temperature sensor of the pack (0x332 page 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_min: Option<BrickTemp>,
    /// The warmest temperature sensor of the pack.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temp_max: Option<BrickTemp>,
}

/// The pack's coolest or warmest temperature sensor, as of `at_ms` (the pack gives no temperature per brick).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BrickTemp {
    /// °C; `None`: the car said it has no reading, or it went stale.
    pub c: Option<f64>,
    /// The sensor's number as the car sends it (0 to 15), when it is a sensor number.
    pub sensor: Option<u8>,
    pub at_ms: u64,
}

impl BrickTemp {
    /// The newer of two (the later time; the second on a tie).
    fn newer(a: Option<BrickTemp>, b: Option<BrickTemp>) -> Option<BrickTemp> {
        match (a, b) {
            (Some(x), Some(y)) => Some(if y.at_ms >= x.at_ms { y } else { x }),
            (x, y) => y.or(x),
        }
    }

    fn aged(self, t_ms: u64) -> BrickTemp {
        if self.c.is_some() && self.at_ms.saturating_add(CAN_READING_STALE_MS) < t_ms {
            BrickTemp { c: None, sensor: None, at_ms: self.at_ms }
        } else {
            self
        }
    }
}

impl PackBricks {
    /// Whether the car has sent nothing of its bricks.
    pub fn is_empty(&self) -> bool {
        self.count == 0 && self.v.iter().all(Option::is_none) && self.temp_min.is_none() && self.temp_max.is_none()
    }

    /// Notes brick `n` (1 for the first) as sent at `t_ms`: `volts_x10000` of 0 says no reading. A real reading
    /// raises the count to at least `n`.
    pub fn set(&mut self, n: usize, volts_x10000: u16, t_ms: u64) {
        if n == 0 {
            return;
        }
        if self.v.len() < n {
            self.v.resize(n, None);
        }
        if self.v[n - 1].is_none_or(|(_, t)| t <= t_ms) {
            self.v[n - 1] = Some((volts_x10000, t_ms));
        }
        if volts_x10000 > 0 {
            self.count = self.count.max(u16::try_from(n).unwrap_or(u16::MAX));
        }
    }

    /// Keeps the bricks as long as the highest one that ever had a reading (the car sends SNA for the pages past its
    /// pack).
    pub fn trim(&mut self) {
        self.v.truncate(usize::from(self.count));
    }

    /// Takes in what `newer` knows: each brick and each temperature from the later of the two (`newer` on a tie),
    /// the count the highest.
    pub fn merge(&mut self, newer: &PackBricks) {
        if self.v.len() < newer.v.len() {
            self.v.resize(newer.v.len(), None);
        }
        for (mine, theirs) in self.v.iter_mut().zip(&newer.v) {
            match (*mine, *theirs) {
                (Some((_, a)), Some((_, b))) if b < a => {}
                (_, Some(_)) => *mine = *theirs,
                _ => {}
            }
        }
        self.count = self.count.max(newer.count);
        self.temp_min = BrickTemp::newer(self.temp_min, newer.temp_min);
        self.temp_max = BrickTemp::newer(self.temp_max, newer.temp_max);
        self.trim();
    }

    /// Clears what is more than [`CAN_READING_STALE_MS`] older than `t_ms` (the car's newest CAN data): a brick's
    /// voltage becomes 0 (no reading, its time kept), a temperature `None`.
    pub fn age_out(&mut self, t_ms: u64) {
        for brick in self.v.iter_mut().flatten() {
            if brick.0 != 0 && brick.1.saturating_add(CAN_READING_STALE_MS) < t_ms {
                brick.0 = 0;
            }
        }
        self.temp_min = self.temp_min.map(|b| b.aged(t_ms));
        self.temp_max = self.temp_max.map(|b| b.aged(t_ms));
    }

    /// When the car last sent anything of its bricks (ms).
    pub fn newest_ms(&self) -> Option<u64> {
        self.v
            .iter()
            .flatten()
            .map(|(_, t)| *t)
            .chain(self.temp_min.map(|b| b.at_ms))
            .chain(self.temp_max.map(|b| b.at_ms))
            .max()
    }
}

/// The newest thermal readings the car sent (pumps, flows, valves, refrigerant), by their API name: the value, or
/// `None` where the car said it has none or the reading went stale (its time kept, so an older log can not bring an
/// older value back), and when it was sent (ms). Newest only, in the car's Now and the live view, never in the stored
/// points. The table of readings is the decoder's (`timeline::thermal`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Thermal(BTreeMap<String, (Option<f64>, u64)>);

impl Thermal {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Notes a reading as sent at `t_ms`, unless a newer one is there.
    pub fn set(&mut self, name: &str, value: Option<f64>, t_ms: u64) {
        match self.0.get_mut(name) {
            Some(kept) if kept.1 > t_ms => {}
            Some(kept) => *kept = (value, t_ms),
            None => {
                self.0.insert(name.to_string(), (value, t_ms));
            }
        }
    }

    /// A reading and when it was sent; `None`: never sent, or the car has none.
    pub fn get(&self, name: &str) -> Option<(f64, u64)> {
        let (v, t) = self.word(name)?;
        Some((v?, t))
    }

    /// The newest word of a reading (none in it: the car has none) and when it was sent.
    pub fn word(&self, name: &str) -> Option<(Option<f64>, u64)> {
        self.0.get(name).copied()
    }

    /// Takes in what `newer` knows: each reading from the later of the two (`newer` on a tie).
    pub fn merge(&mut self, newer: &Thermal) {
        for (name, (v, t)) in &newer.0 {
            self.set(name, *v, *t);
        }
    }

    /// Clears the readings more than [`CAN_READING_STALE_MS`] older than `t_ms` (the car's newest CAN data).
    pub fn age_out(&mut self, t_ms: u64) {
        for r in self.0.values_mut() {
            if r.1.saturating_add(CAN_READING_STALE_MS) < t_ms {
                r.0 = None;
            }
        }
    }

    /// When the car last sent any of them (ms).
    pub fn newest_ms(&self) -> Option<u64> {
        self.0.values().map(|(_, t)| *t).max()
    }
}

/// The [`SampleExtra`] values only the car's CAN bus gives (no API input sends them), by name: the coolant inlets,
/// the drive units' power and temperatures, the 12 V system and the speeds. A reading the car says it has none of
/// (SNA) clears the car's Now's, and the Now does not keep one more than [`CAN_READING_STALE_MS`] older than the
/// car's newest CAN data (as Sentry Six Manager shows them). The pack's bricks ([`PackBricks`]) follow the same rule
/// but are not in this list: each brick has its own time.
pub const CAN_READINGS: &[&str] = &[
    "battery_inlet_c",
    "powertrain_inlet_c",
    "rear_motor_kw",
    "front_motor_kw",
    "rear_motor_c",
    "front_motor_c",
    "rear_magnet_c",
    "front_magnet_c",
    "rear_inverter_c",
    "front_inverter_c",
    "charge_pin1_c",
    "charge_pin2_c",
    "charge_pin3_c",
    "setpoint_left_c",
    "setpoint_right_c",
    "lv_dcdc_a",
    "lv_dcdc_v",
    "lv_battery_a",
    "set_speed_kph",
    "speed_limit_kph",
];

/// How much older than the car's newest CAN data a [`CAN_READINGS`] value may be and still be the car's current one
/// (ms): five minutes.
pub const CAN_READING_STALE_MS: u64 = 300_000;

/// The AC phases in use from the phase count the Tesla API gives (`charger_phases`, which TeslaFi and TeslaMate pass
/// on as it is): it says 2 for a three-phase charge. `None` for a count that is none (0, more than 3).
pub fn api_phases(count: f64) -> Option<f64> {
    match count.round() {
        1.0 => Some(1.0),
        2.0 | 3.0 => Some(3.0),
        _ => None,
    }
}

impl SampleExtra {
    pub fn is_empty(&self) -> bool {
        *self == SampleExtra::default()
    }
}

/// The name a wheel's [`SampleExtra::tire_battery_v`] has its own time under in the car's Now (`i`: 0 front left, 1
/// front right, 2 rear left, 3 rear right).
pub fn tire_battery_field(i: usize) -> &'static str {
    const FIELDS: [&str; 4] =
        ["extra.tire_battery_v0", "extra.tire_battery_v1", "extra.tire_battery_v2", "extra.tire_battery_v3"];
    FIELDS[i.min(3)]
}

/// Whether none of four tyres' values is known (`serde`'s `skip_serializing_if`).
fn four_empty(t: &[Option<f64>; 4]) -> bool {
    t.iter().all(Option::is_none)
}

/// A tyre is low when its pressure is more than this far below its recommended (cold) pressure (0.1: 10 %).
pub const TYRE_LOW_FRACTION: f64 = 0.1;

/// The lowest recommended tyre pressure that is one (bar): below it (the raw 0 of `VCSEC_TPMSRecommendedPressure0`
/// and `1`, which a car with none to give sends) is no reading. A Now stored before this rule may still hold a 0: it
/// is dropped when the Now is put together again and when it is published (MQTT).
pub const MIN_RECOMMENDED_BAR: f64 = 1.0;

/// A GPS heading below this (degrees) is one only while the car sends other headings too: the raw 0 and 1 of
/// `UI_gpsVehicleHeading` (0x3D9, 0.0078125° a bit), 0° and 0.0078°. Some cars send only those, driving or parked: no
/// heading at all, and a raw 1 is no other heading that could vouch for the 0s. Only those two raw values: a real
/// heading a little either side of north (0.3°, 359.6°) is a heading as any other, so a car that sets off northbound
/// at the start of a log keeps it. A Now stored before this rule may still hold one: it goes at the car's next sample
/// without a heading.
pub const HEADING_STUCK_BELOW_DEG: f64 = 2.0 * 0.007_812_5;

/// Whether a GPS heading (degrees) is the raw 0 or 1 of a car that may send nothing else (below
/// [`HEADING_STUCK_BELOW_DEG`]).
pub fn heading_near_north(deg: f64) -> bool {
    deg < HEADING_STUCK_BELOW_DEG
}

/// Each of four tyre pressures judged against the recommended pressures (`recommended`: front, rear axle; any unit,
/// the same as the pressures'): `Some(true)` when it is more than [`TYRE_LOW_FRACTION`] below, `Some(false)` when not,
/// `None` when its pressure or its recommended one is not known. `mapped`: the pressures are in wheel order (front
/// left, front right, rear left, rear right) and each is judged against its own axle's. Not mapped, which wheel each
/// is is not known: every tyre is judged against the lower of the two (both needed), so a rear tyre at the rear's
/// pressure is never called low against a higher front one. That gives no false alarm; a tyre between the two (low
/// for the higher axle only) is missed.
pub fn tyre_lows(pressures: &[Option<f64>; 4], recommended: [Option<f64>; 2], mapped: bool) -> [Option<bool>; 4] {
    let against = tyre_against(recommended, mapped);
    [0, 1, 2, 3].map(|i| pressures[i].zip(against[i]).map(|(p, r)| p < r * (1.0 - TYRE_LOW_FRACTION)))
}

/// The recommended pressure each of four tyres is judged against ([`tyre_lows`]): its axle's when `mapped`, else the
/// lower of the two.
pub fn tyre_against(recommended: [Option<f64>; 2], mapped: bool) -> [Option<f64>; 4] {
    let recommended = recommended.map(|r| r.filter(|r| r.is_finite() && *r > 0.0));
    let lower = match recommended {
        [Some(a), Some(b)] => Some(a.min(b)),
        _ => None,
    };
    [0, 1, 2, 3].map(|i| if mapped { recommended[i / 2] } else { lower })
}

/// Whether a tyre is low ([`tyre_lows`]): `true` when any is, `false` when all four are judged and none is, else not
/// known.
pub fn tyre_low(pressures: &[Option<f64>; 4], recommended: [Option<f64>; 2], mapped: bool) -> Option<bool> {
    let lows = tyre_lows(pressures, recommended, mapped);
    if lows.contains(&Some(true)) {
        Some(true)
    } else if lows.iter().all(|l| *l == Some(false)) {
        Some(false)
    } else {
        None
    }
}

/// Whether the car was reachable and what it was doing, over a span.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// Frames on the car's buses.
    Online,
    /// The bridge closed a log as quiet and no frames came after: the car slept.
    Asleep,
    /// No log covers it, or recording was paused (`# not recorded`): we don't know. Never counted as sleep.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateSpan {
    pub car: CarId,
    pub state: State,
    pub start_ms: u64,
    pub end_ms: u64,
    /// The buses that sent frames in it (`can0`, `can1`, ...): the vehicle bus awake with the chassis asleep is a
    /// parked car kept awake (charging, keeping the pack warm).
    pub buses: Vec<String>,
    pub source: Source,
    /// The live inputs that gave it (empty on older rows: SMO). Imported rows leave it empty.
    #[serde(default, skip_serializing_if = "Inputs::is_empty")]
    pub inputs: Inputs,
}

/// A point of a drive's track or of the car parked: a [`Sample`] reduced to what maps and charts need.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Position {
    pub t_ms: u64,
    pub lat: f64,
    pub lon: f64,
    pub elevation_m: Option<f64>,
    pub speed_kmh: Option<f64>,
    pub power_kw: Option<f64>,
    pub soc: Option<f64>,
    pub odometer_km: Option<f64>,
    pub range_km: Option<f64>,
    pub outside_temp_c: Option<f64>,
    pub inside_temp_c: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Drive {
    pub id: DriveId,
    pub car: CarId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub start: Option<Position>,
    pub end: Option<Position>,
    pub start_place: Option<PlaceId>,
    pub end_place: Option<PlaceId>,
    /// Addresses (reverse geocoded), when looked up.
    pub start_address: Option<String>,
    pub end_address: Option<String>,
    pub start_odometer_km: Option<f64>,
    pub end_odometer_km: Option<f64>,
    /// From the odometer (GPS only when the car sent no odometer).
    pub distance_km: Option<f64>,
    pub speed_max_kmh: Option<f64>,
    pub power_max_kw: Option<f64>,
    pub power_min_kw: Option<f64>,
    /// Integrated battery power over the drive (regenerated energy taken off).
    pub energy_used_kwh: Option<f64>,
    pub start_soc: Option<f64>,
    pub end_soc: Option<f64>,
    pub start_range_km: Option<f64>,
    pub end_range_km: Option<f64>,
    pub outside_temp_avg_c: Option<f64>,
    pub inside_temp_avg_c: Option<f64>,
    pub ascent_m: Option<f64>,
    pub descent_m: Option<f64>,
    pub source: Source,
    /// The live inputs that gave it (empty on older rows: SMO). Imported rows leave it empty.
    #[serde(default, skip_serializing_if = "Inputs::is_empty")]
    pub inputs: Inputs,
    /// The timeline rules that made it; a drive made by older rules is made again.
    pub rules_version: u32,
}

impl Drive {
    pub fn duration_min(&self) -> f64 {
        self.end_ms.saturating_sub(self.start_ms) as f64 / 60_000.0
    }

    /// Wh per km over the drive, when both are known.
    pub fn efficiency_wh_km(&self) -> Option<f64> {
        match (self.energy_used_kwh, self.distance_km) {
            (Some(e), Some(d)) if d > 0.1 => Some(e * 1000.0 / d),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Charge {
    pub id: ChargeId,
    pub car: CarId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub position: Option<Position>,
    pub place: Option<PlaceId>,
    pub address: Option<String>,
    pub kind: Option<ChargeKind>,
    /// The most AC phases in use while it charged (1 or 3), as its input gave them: with
    /// [`Charge::charger_voltage_max_v`], what tells the kind when no input said it ([`crate::charge_kind`]). Only
    /// read to infer the kind (marked as inferred), never stored as one. Absent: not given (and on older rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charger_phases_max: Option<u8>,
    /// The highest charger voltage the car reported while it charged, V (a DC charger's is the pack's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub charger_voltage_max_v: Option<f64>,
    /// Into the pack (integrated charge power, or the pack's lifetime counter where sent).
    pub energy_added_kwh: Option<f64>,
    /// From the grid, where known (AC: the charger's input); losses = used − added.
    pub energy_used_kwh: Option<f64>,
    /// How much of the charge each of the two energies was measured over, when that differs by more than a little
    /// (one input's values cover only part of the charge): the two are then not compared, so the charge has no
    /// efficiency or losses. Absent: both over the same span, or one of them not known (and on older rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub energy_spans: Option<EnergySpans>,
    pub start_soc: Option<f64>,
    pub end_soc: Option<f64>,
    pub start_range_km: Option<f64>,
    pub end_range_km: Option<f64>,
    pub power_max_kw: Option<f64>,
    pub outside_temp_avg_c: Option<f64>,
    pub battery_temp_avg_c: Option<f64>,
    /// In the place's currency, at the price of each moment.
    pub cost: Option<f64>,
    pub source: Source,
    /// The live inputs that gave it (empty on older rows: SMO). Imported rows leave it empty.
    #[serde(default, skip_serializing_if = "Inputs::is_empty")]
    pub inputs: Inputs,
    pub rules_version: u32,
}

impl Charge {
    /// What is known of the charge that tells its kind when no input said it ([`crate::charge_kind`]): its phases,
    /// charger voltage, top power and length, and the kind of saved place it was at (`place`).
    pub fn kind_hints(&self, place: Option<PlaceKind>) -> charge_kind::KindHints {
        charge_kind::KindHints {
            phases: self.charger_phases_max.map(f64::from),
            charger_voltage_v: self.charger_voltage_max_v,
            power_kw: self.power_max_kw,
            place,
            charging_ms: Some(self.end_ms.saturating_sub(self.start_ms)),
        }
    }

    pub fn duration_min(&self) -> f64 {
        self.end_ms.saturating_sub(self.start_ms) as f64 / 60_000.0
    }

    /// Whether the energy added and the grid energy can be compared (an efficiency, losses): both known and measured
    /// over the same span ([`Charge::energy_spans`]).
    pub fn energies_comparable(&self) -> bool {
        self.energy_added_kwh.is_some() && self.energy_used_kwh.is_some() && self.energy_spans.is_none()
    }
}

/// The time of a charge each of its energies was measured over (ms, inside the charge): the energy added
/// (`added_ms`), the grid energy (`grid_ms`), and both at once (`both_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EnergySpans {
    pub added_ms: u64,
    pub grid_ms: u64,
    pub both_ms: u64,
}

/// A point of a charge curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ChargePoint {
    pub t_ms: u64,
    pub power_kw: Option<f64>,
    pub voltage_v: Option<f64>,
    pub current_a: Option<f64>,
    pub soc: Option<f64>,
    pub battery_temp_c: Option<f64>,
    pub range_km: Option<f64>,
}

/// A software update the car installed (when the logs show it).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Update {
    pub car: CarId,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    pub version: String,
    pub source: Source,
    /// The live inputs that gave it (empty on older rows: SMO). Imported rows leave it empty.
    #[serde(default, skip_serializing_if = "Inputs::is_empty")]
    pub inputs: Inputs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlaceKind {
    Home,
    Work,
    Charger,
    Other,
}

/// A saved place (geofence) with its own radius and electricity price.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub id: PlaceId,
    pub name: String,
    pub kind: PlaceKind,
    pub lat: f64,
    pub lon: f64,
    /// 10 m to 5 km.
    pub radius_m: f64,
    pub price: Option<PricePlan>,
}

pub const MIN_RADIUS_M: f64 = 10.0;
pub const MAX_RADIUS_M: f64 = 5000.0;
pub const DEFAULT_RADIUS_M: f64 = 200.0;

/// One price, or a time-of-use plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricePlan {
    /// ISO 4217, e.g. `USD`.
    pub currency: String,
    /// Price per kWh when no rate below applies.
    pub per_kwh: f64,
    /// Time-of-use rates, in the car's time zone; the first that matches wins.
    pub rates: Vec<Rate>,
    /// A fixed fee per charge session (e.g. a public charger's).
    pub session_fee: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub name: String,
    pub per_kwh: f64,
    /// Days it applies: 0 = Monday … 6 = Sunday.
    pub days: Vec<u8>,
    /// `HH:MM` local; `to` before `from` runs past midnight.
    pub from: String,
    pub to: String,
}

/// A car's most recent values, for the Now page, MQTT and Home Assistant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Now {
    pub car: CarId,
    /// When these values were recorded (not when they arrived).
    pub at_ms: u64,
    pub state: Option<State>,
    pub driving: bool,
    pub sample: Sample,
    pub place: Option<PlaceId>,
    /// Sentry Mate's own range estimate (energy left at the recent consumption), km: worked out, labelled as such.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_estimated_km: Option<f64>,
    /// The Data health rule's verdict for the car's logger, when it was worked out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthy: Option<bool>,
    /// Since when the car is in its state (the timeline's newest span, the drive's or charge's start), when it was
    /// worked out (filled for MQTT, not stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    /// The trim as Car settings shows it (filled for MQTT, not stored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<String>,
    /// The values no CAN message carries, from the API inputs ([`off_can::fuse`]; filled for MQTT, not stored).
    /// (Boxed: a car waiting for the broker keeps a small Now.)
    #[serde(default, skip_serializing_if = "off_can_empty")]
    pub off_can: Box<OffCanNow>,
    /// The software version the car runs, as the Now page shows it: an API input's reading, or the newest update
    /// row's version (filled for MQTT, never stored or sent).
    #[serde(skip)]
    pub software: Option<SoftwareNow>,
}

/// The software version a car runs, with where it came from ([`Now::software`]).
#[derive(Debug, Clone, PartialEq)]
pub struct SoftwareNow {
    pub version: String,
    /// The API input that read it, or the import an update row came from; `None` for a live row no API input gave.
    pub origin: Option<Origin>,
    /// When it was read (an update row's: when the update ended, or started while it installs).
    pub at_ms: u64,
    /// The API input's reading is older than its age limit (an update row's version never is).
    pub stale: bool,
}

impl Now {
    /// Whether the car drives, as every reader of a stored Now takes it (the Now page, the fleet, MQTT, the drive
    /// going on): the flag the pipeline set, unless the sample says the car stands still: in P, or charging with no
    /// gear out of P. (The pipeline clears a P or a charge that a moving speed overruled, so the two agree; a Now
    /// stored before that may still carry one.)
    pub fn drives(&self) -> bool {
        self.driving
            && match self.sample.gear {
                Some(Gear::D | Gear::R | Gear::N) => true,
                Some(Gear::P) => false,
                None => self.sample.charging != Some(true),
            }
    }
}

#[allow(clippy::borrowed_box)]
fn off_can_empty(o: &Box<OffCanNow>) -> bool {
    o.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored Now drives by its flag only where its sample does not say the car stands still.
    #[test]
    fn a_now_drives_by_its_flag_unless_in_park_or_charging_with_no_gear() {
        let n = |driving, gear, charging| Now {
            driving,
            sample: Sample { gear, charging, speed_kmh: Some(30.0), ..Sample::default() },
            ..Now::default()
        };
        assert!(n(true, Some(Gear::D), Some(true)).drives());
        assert!(n(true, Some(Gear::R), None).drives());
        assert!(n(true, None, None).drives());
        assert!(n(true, None, Some(false)).drives());
        assert!(!n(true, Some(Gear::P), None).drives(), "in P");
        assert!(!n(true, None, Some(true)).drives(), "charging with no gear");
        assert!(!n(false, Some(Gear::D), None).drives(), "the flag says not");
    }

    /// The per-source, per-input and per-stream lists stay whole as variants are added: every variant once, at its
    /// own index, each input with its own bit (an [`Inputs`] holds 8), and every stream live or imported.
    #[test]
    fn enum_lists_cover_every_variant() {
        for (k, s) in Source::ALL.into_iter().enumerate() {
            assert_eq!(s.index(), k);
        }
        for (k, s) in ImportSite::ALL.into_iter().enumerate() {
            assert_eq!(s.index(), k);
            assert_eq!(Source::of_site(s).site(), Some(s));
            assert!(Stream::IMPORTED.contains(&Stream::of_site(s)));
        }
        assert!(Input::ALL.len() <= 8);
        let mut bits = 0u8;
        for i in Input::ALL {
            assert_eq!(i.bit().count_ones(), 1);
            assert_eq!(bits & i.bit(), 0, "{i:?} shares a bit");
            bits |= i.bit();
            assert!(Stream::LIVE.contains(&Stream::from(i)));
            assert_eq!(Inputs::from(i).without_smo().is_empty(), i == Input::Smo);
        }
        assert_eq!(Stream::LIVE.len(), Input::ALL.len());
        assert_eq!(Stream::IMPORTED.len(), ImportSite::ALL.len());
        assert_eq!(Stream::LIVE.len() + Stream::IMPORTED.len(), Stream::ALL.len());
        for s in Stream::ALL {
            assert_eq!(Stream::LIVE.contains(&s), !s.is_imported());
            assert_eq!(Stream::IMPORTED.contains(&s), s.is_imported());
        }
    }

    fn vin(model: Option<char>, year: Option<u16>, via: u32) -> VinInfo {
        VinInfo { vin_prefix: String::new(), model, year, plant: None, via }
    }

    #[test]
    fn the_dbc_set_from_the_vin() {
        assert_eq!(vin(Some('Y'), Some(2024), 0x405).profile(), CarProfile::Tesla3Y);
        assert_eq!(vin(Some('3'), Some(2018), 0x405).profile(), CarProfile::Tesla3Y);
        assert_eq!(vin(Some('S'), Some(2022), 0x405).profile(), CarProfile::Tesla3Y, "a refreshed Model S");
        assert_eq!(vin(Some('S'), Some(2017), 0x508).profile(), CarProfile::TeslaSxLegacy);
        assert_eq!(vin(Some('X'), Some(2019), 0).profile(), CarProfile::TeslaSxLegacy, "a VIN from a sidecar");
        assert_eq!(vin(None, None, 0x508).profile(), CarProfile::TeslaSxLegacy, "0x508 is sent by legacy cars only");
        assert_eq!(vin(None, None, 0).profile(), CarProfile::Tesla3Y);
        for sure in [
            vin(Some('Y'), None, 0x405),
            vin(Some('3'), Some(2018), 0x405),
            vin(Some('S'), Some(2022), 0x405),
            vin(Some('X'), None, 0x508),
            VinInfo { vin_prefix: "5YJSA1E57MF".into(), ..vin(Some('S'), Some(2021), 0x405) },
        ] {
            assert!(sure.profile_sure(), "{sure:?}");
        }
        // a Cybertruck, a Semi, a Cybercab, no known model, an S of either kind, and a VIN not from the car's frames
        for unsure in [
            VinInfo::from_vin("7G2CEHEE8PF000004", 0x405).unwrap(),
            vin(Some('T'), Some(2023), 0x405),
            vin(Some('A'), Some(2026), 0x405),
            vin(None, None, 0x405),
            vin(None, None, 0x508),
            vin(Some('S'), None, 0x405),
            vin(Some('S'), Some(2021), 0x405),
            vin(Some('Y'), Some(2024), 0),
        ] {
            assert!(!unsure.profile_sure(), "{unsure:?}");
        }
        let mut car = Car {
            id: 1,
            name: "test".into(),
            vehicle_keys: vec![],
            preferred_key: None,
            vin: Some(vin(Some('S'), Some(2017), 0x508)),
            profile_setting: None,
            time_zone: "UTC".into(),
            time_zone_typed: Some(true),
            efficiency_wh_km: None,
            created_ms: 0,
            inputs: Default::default(),
        };
        assert_eq!(car.profile(), CarProfile::TeslaSxLegacy);
        car.profile_setting = Some(CarProfile::Tesla3Y);
        assert_eq!(car.profile(), CarProfile::Tesla3Y, "the setting wins");
        car.vin = None;
        car.profile_setting = None;
        assert_eq!(car.profile(), CarProfile::Tesla3Y);
    }

    #[test]
    fn the_dbc_set_from_vin_position_8() {
        // model year 2021 had both: position 8 tells, not the year (made-up VINs: the year code is always P)
        let legacy = VinInfo::from_vin("5YJSA1E2XPF000001", 0).unwrap();
        assert_eq!(legacy.profile(), CarProfile::TeslaSxLegacy);
        let refresh = VinInfo::from_vin("5YJSA1E57PF000002", 0).unwrap();
        assert_eq!(refresh.profile(), CarProfile::Tesla3Y);
        let plaid_2020_year_code = VinInfo { year: Some(2020), ..VinInfo::from_vin("5YJXCAE60PF000003", 0).unwrap() };
        assert_eq!(plaid_2020_year_code.profile(), CarProfile::Tesla3Y, "position 8 = 6 is a refresh car");
        let truck = VinInfo::from_vin("7G2CEHEE8PF000004", 0x405).unwrap();
        assert_eq!((truck.model_name(), truck.profile()), (Some("Cybertruck"), CarProfile::Tesla3Y));
    }

    #[test]
    fn enum_lists_cover_every_variant_in_index_order() {
        for (i, s) in Stream::ALL.into_iter().enumerate() {
            assert_eq!(s.index(), i, "{s:?}");
            assert_eq!(Stream::LIVE.contains(&s), !s.is_imported(), "{s:?}: LIVE and IMPORTED split ALL");
            assert_eq!(Stream::IMPORTED.contains(&s), s.is_imported(), "{s:?}");
        }
        assert_eq!(Stream::LIVE.len() + Stream::IMPORTED.len(), Stream::ALL.len());
        let dirs: std::collections::HashSet<_> = Stream::ALL.iter().map(|s| s.dir_name()).collect();
        assert_eq!(dirs.len(), Stream::ALL.len(), "every stream has its own directory");
        for (i, x) in Input::ALL.into_iter().enumerate() {
            assert_eq!(x.index(), i, "{x:?}");
            assert_eq!(Stream::from(x), Stream::LIVE[i], "inputs and live streams win in the same order");
        }
        assert_eq!(Input::ALL.len(), Stream::LIVE.len());
        for (i, s) in Source::ALL.into_iter().enumerate() {
            assert_eq!(s.index(), i, "{s:?}");
            assert_eq!(Stream::from(s).is_imported(), s.is_imported(), "{s:?}");
        }
        for site in ImportSite::ALL {
            assert!(Stream::IMPORTED.contains(&Stream::of_site(site)));
            assert_eq!(Source::of_site(site).site(), Some(site));
        }
        let all: Inputs = Input::ALL.into_iter().collect();
        assert_eq!(all.iter().count(), Input::ALL.len(), "every input has its own bit");
    }

    #[test]
    fn source_orders_name_every_input_once() {
        let d = SourceOrder::default();
        assert_eq!(d.words(), vec!["smo", "tesla_api", "teslafi_api", "teslamate_local"]);
        assert_eq!(serde_json::to_string(&d).unwrap(), r#"["smo","tesla_api","teslafi_api","teslamate_local"]"#);
        let o: SourceOrder = serde_json::from_str(r#"["tesla_api","smo","teslamate_local","teslafi_api"]"#).unwrap();
        assert_eq!((o.rank(Input::TeslaApi), o.rank(Input::Smo), o.rank(Input::TeslafiApi)), (0, 1, 3));
        assert_eq!(o.first_of(Inputs::BOTH), Some(Input::TeslaApi));
        for bad in [r#"["smo","smo","teslafi_api","teslamate_local"]"#, r#"["smo","tesla_api","teslafi_api"]"#, "[]"] {
            assert!(serde_json::from_str::<SourceOrder>(bad).is_err(), "{bad}");
        }
        for i in Input::ALL {
            assert_eq!(Input::from_word(i.word()), Some(i));
            assert_eq!(Origin::from(i).kind(), i.word());
        }
    }

    #[test]
    fn inputs_read_and_write_as_words() {
        let both: Inputs = [Input::TeslaApi, Input::Smo].into_iter().collect();
        assert_eq!(both, Inputs::BOTH);
        assert_eq!(serde_json::to_string(&both).unwrap(), r#"["smo","tesla_api"]"#);
        assert_eq!(serde_json::from_str::<Inputs>(r#"["tesla_api"]"#).unwrap(), Inputs::TESLA_API);
        assert!(Inputs::NONE.is_empty());
        assert!(serde_json::from_str::<Inputs>(r#"["fleet_api"]"#).is_err(), "an unknown input is refused");
        let all: Inputs = Input::ALL.into_iter().collect();
        assert_eq!(serde_json::to_string(&all).unwrap(), r#"["smo","tesla_api","teslafi_api","teslamate_local"]"#);
        assert_eq!(serde_json::from_str::<Inputs>(r#"["teslafi_api"]"#).unwrap(), Inputs::TESLAFI_API);
        assert_eq!(all.without_smo(), Inputs::TESLA_API.union(Inputs::TESLAFI_API).union(Inputs::TESLAMATE_LOCAL));
        assert!(Inputs::TESLAFI_API.is_subset(all) && !all.is_subset(Inputs::BOTH));
    }

    #[test]
    fn local_teslamate_is_a_live_input_of_its_own() {
        assert_eq!(Origin::TeslamateLocal.word(), "teslamate_local");
        assert_eq!(Origin::TeslamateLocal.label(), "Data from local TeslaMate");
        assert_eq!(Stream::from(Input::TeslamateLocal).dir_name(), "teslamate-local");
        assert_ne!(Stream::TeslamateLocal.dir_name(), Stream::Teslamate.dir_name(), "never mixed with the import");
        assert_eq!(serde_json::from_str::<Inputs>(r#"["teslamate_local"]"#).unwrap(), Inputs::TESLAMATE_LOCAL);
        assert_eq!(
            Origin::label_of(&[Origin::TeslafiApi, Origin::TeslamateLocal]),
            "Data from TeslaFi and local TeslaMate"
        );
    }

    #[test]
    fn teslafi_api_is_a_live_input_of_its_own() {
        assert_eq!(Origin::TeslafiApi.kind(), "teslafi_api");
        assert_eq!(Origin::TeslafiApi.word(), "teslafi_api");
        assert_eq!(Origin::TeslafiApi.label(), "Data from TeslaFi");
        assert_eq!(Origin::TeslafiApi.site(), None);
        assert_eq!(Stream::from(Input::TeslafiApi).dir_name(), "teslafi-api");
        assert_ne!(Stream::TeslafiApi.dir_name(), Stream::Teslafi.dir_name(), "never mixed with the import");
        assert!(!Stream::TeslafiApi.is_imported());
        assert_eq!(
            Origin::of_row(Source::Live, Inputs::SMO.union(Inputs::TESLAFI_API)),
            vec![Origin::Smo, Origin::TeslafiApi]
        );
        assert_eq!(
            Origin::label_of(&[Origin::Smo, Origin::TeslaApi, Origin::TeslafiApi]),
            "Data from SMO, the Tesla API and TeslaFi"
        );
        assert_eq!(
            Origin::label_of(&[Origin::TeslafiApi, Origin::Import(ImportSite::Teslafi)]),
            "Data from TeslaFi; imported from TeslaFi"
        );
    }

    #[test]
    fn the_live_stream_is_an_origin_of_its_own_and_no_input() {
        assert_eq!(Origin::SmoLive.kind(), "smo_live");
        assert_eq!(Origin::SmoLive.word(), "smo_live");
        assert_eq!(Origin::SmoLive.label(), "Live stream from the car");
        assert_eq!(Origin::SmoLive.site(), None);
        assert_ne!(Origin::SmoLive.kind(), Origin::Smo.kind(), "never read as a log's");
        // never stored: no input is it, and every input's origin is one
        assert_eq!(Origin::SmoLive.input(), None);
        assert_eq!(Origin::Import(ImportSite::Teslafi).input(), None);
        for i in Input::ALL.into_iter().chain([Input::WallConnector]) {
            assert_eq!(Origin::from(i).input(), Some(i));
            assert_ne!(Origin::from(i), Origin::SmoLive);
        }
        assert_eq!(
            Origin::label_of(&[Origin::SmoLive, Origin::TeslaApi]),
            "Data from the car's live stream and the Tesla API"
        );
    }

    #[test]
    fn source_keeps_its_stored_words() {
        assert_eq!(serde_json::to_string(&Source::Live).unwrap(), r#""can""#);
        assert_eq!(serde_json::from_str::<Source>(r#""teslamate""#).unwrap(), Source::Teslamate);
        assert_eq!(Stream::from(Source::Live).dir_name(), "can");
        assert_eq!(Stream::TeslaApi.dir_name(), "tesla-api");
    }

    #[test]
    fn a_row_written_before_inputs_reads_as_smo() {
        let old = r#"{"car":1,"start_ms":5,"end_ms":null,"version":"2026.38.4","source":"can"}"#;
        let u: Update = serde_json::from_str(old).unwrap();
        assert!(u.inputs.is_empty());
        assert_eq!(Origin::of_row(u.source, u.inputs), vec![Origin::Smo]);
        assert_eq!(serde_json::to_string(&u).unwrap(), old, "an empty set is not written");
        assert_eq!(Origin::of_row(Source::Teslamate, Inputs::NONE), vec![Origin::Import(ImportSite::Teslamate)]);
        assert_eq!(Origin::of_row(Source::Live, Inputs::BOTH), vec![Origin::Smo, Origin::TeslaApi]);
    }

    #[test]
    fn labels() {
        assert_eq!(Origin::Smo.label(), "Data from SMO");
        assert_eq!(Origin::TeslaApi.label(), "Data from the Tesla API");
        assert_eq!(Origin::Import(ImportSite::Teslamate).label(), "Imported from TeslaMate");
        assert_eq!(Origin::label_of(&[Origin::Smo, Origin::TeslaApi]), "Data from SMO and the Tesla API");
        assert_eq!(
            Origin::label_of(&[Origin::Smo, Origin::Import(ImportSite::Teslamate)]),
            "Data from SMO; imported from TeslaMate"
        );
        assert_eq!(Origin::label_of(&[]), "No data yet");
        assert_eq!(Origin::Import(ImportSite::Teslamate).word(), "import:teslamate");
        assert_eq!(Origin::Import(ImportSite::Teslafi).word(), "import:teslafi");
        assert_eq!(Origin::Import(ImportSite::Teslafi).label(), "Imported from TeslaFi");
        assert_eq!(
            Origin::label_of(&[
                Origin::Smo,
                Origin::Import(ImportSite::Teslamate),
                Origin::Import(ImportSite::Teslafi)
            ]),
            "Data from SMO; imported from TeslaMate and TeslaFi"
        );
    }

    #[test]
    fn teslafi_rows_are_imported_rows_of_their_own_site() {
        assert_eq!(serde_json::to_string(&Source::Teslafi).unwrap(), r#""teslafi""#);
        assert_eq!(serde_json::from_str::<Source>(r#""teslafi""#).unwrap(), Source::Teslafi);
        assert_eq!(Source::Teslafi.family(), Source::Teslamate);
        assert_eq!(Source::Teslamate.family(), Source::Teslamate);
        assert_eq!(Source::Live.family(), Source::Live);
        assert!(Source::Teslafi.is_imported() && !Source::Live.is_imported());
        assert_eq!(Origin::of_row(Source::Teslafi, Inputs::NONE), vec![Origin::Import(ImportSite::Teslafi)]);
        assert_eq!(Stream::from(Source::Teslafi).dir_name(), "teslafi");
        assert_eq!(ImportSite::from_word("teslafi"), Some(ImportSite::Teslafi));
        for site in ImportSite::ALL {
            assert_eq!(Source::of_site(site).site(), Some(site));
            assert_eq!(Stream::of_site(site).origin(), Origin::Import(site));
        }
    }

    fn bricks(sent: &[(usize, u16, u64)]) -> PackBricks {
        let mut b = PackBricks::default();
        for &(n, v, t) in sent {
            b.set(n, v, t);
        }
        b
    }

    #[test]
    fn pack_bricks_merge_keeps_the_newer_of_each_brick() {
        let mut kept = bricks(&[(1, 39_120, 2_000), (2, 39_100, 5_000), (3, 39_090, 1_000)]);
        // the newer log has brick 1 and 3 again, the older log brick 2 (an older time) and a fourth brick
        let other = bricks(&[(1, 39_121, 4_000), (2, 39_000, 3_000), (4, 39_110, 4_000)]);
        kept.merge(&other);
        assert_eq!(kept.v[0], Some((39_121, 4_000)));
        assert_eq!(kept.v[1], Some((39_100, 5_000)), "an older reading never moves a brick back");
        assert_eq!(kept.v[2], Some((39_090, 1_000)));
        assert_eq!(kept.v[3], Some((39_110, 4_000)));
        assert_eq!(kept.count, 4);
        // the same time: the merged one
        kept.merge(&bricks(&[(3, 39_095, 1_000)]));
        assert_eq!(kept.v[2], Some((39_095, 1_000)));
    }

    #[test]
    fn an_sna_brick_clears_the_kept_one_at_its_time() {
        let mut kept = bricks(&[(1, 39_120, 2_000), (2, 39_100, 2_000), (3, 39_090, 2_000)]);
        kept.merge(&bricks(&[(2, 0, 3_000)]));
        assert_eq!(kept.v[1], Some((0, 3_000)), "no reading, at the time it was said");
        // an older log cannot bring the value back
        kept.merge(&bricks(&[(2, 39_100, 2_500)]));
        assert_eq!(kept.v[1], Some((0, 3_000)));
        // a newer one does
        kept.merge(&bricks(&[(2, 39_101, 3_500)]));
        assert_eq!(kept.v[1], Some((39_101, 3_500)));
    }

    #[test]
    fn a_brick_older_than_five_minutes_of_newer_can_data_is_cleared_but_keeps_its_time() {
        let mut kept = bricks(&[(1, 39_120, 1_000), (2, 39_100, 200_000)]);
        kept.temp_min = Some(BrickTemp { c: Some(24.0), sensor: Some(3), at_ms: 1_000 });
        kept.temp_max = Some(BrickTemp { c: Some(26.5), sensor: Some(11), at_ms: 200_000 });
        // exactly five minutes older is still current
        kept.age_out(1_000 + CAN_READING_STALE_MS);
        assert_eq!(kept.v[0], Some((39_120, 1_000)));
        kept.age_out(1_001 + CAN_READING_STALE_MS);
        assert_eq!(kept.v[0], Some((0, 1_000)), "stale: no reading, its time kept");
        assert_eq!(kept.v[1], Some((39_100, 200_000)));
        assert_eq!(kept.temp_min, Some(BrickTemp { c: None, sensor: None, at_ms: 1_000 }));
        assert_eq!(kept.temp_max.and_then(|t| t.c), Some(26.5));
        assert_eq!(kept.newest_ms(), Some(200_000));
        assert_eq!(kept.count, 2, "the pack is as big as it was");
    }

    #[test]
    fn the_count_is_the_highest_brick_ever_sent_with_a_reading() {
        // bricks past the pack come as SNA (0): they do not count, and a merge keeps them out
        let b = bricks(&[(1, 39_120, 1_000), (2, 39_100, 1_000), (3, 0, 1_000), (4, 0, 1_000)]);
        assert_eq!(b.count, 2);
        let mut taken = PackBricks::default();
        taken.merge(&b);
        assert_eq!((taken.count, taken.v.len()), (2, 2));
        let mut kept = bricks(&[(5, 39_000, 1_000)]);
        assert_eq!((kept.count, kept.v.len()), (5, 5));
        kept.merge(&b);
        assert_eq!(kept.count, 5, "never goes down");
        assert_eq!(kept.v[0], Some((39_120, 1_000)));
        assert_eq!((kept.v[2], kept.v[3]), (Some((0, 1_000)), Some((0, 1_000))), "said to have no reading");
        assert!(kept.v[4].is_some_and(|b| b.0 == 39_000));
        assert!(PackBricks::default().is_empty() && !kept.is_empty());
        // a stored one reads back
        let json = serde_json::to_string(&kept).unwrap();
        assert_eq!(serde_json::from_str::<PackBricks>(&json).unwrap(), kept);
    }
}
