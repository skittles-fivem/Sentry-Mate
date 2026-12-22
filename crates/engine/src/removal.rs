//! Removing a car: one car and everything recorded for it, for good.
//!
//! **Nothing is deleted while the server runs.** Whoever asks writes a small note ([`write`]) and the server starts
//! again; the start finds the note ([`due`]) and removes the car ([`run`]) before it opens the upload port, the engine,
//! the inputs or the web side. So there is one way through, also after a crash: a note is there, and the start does
//! every step from the first again. Each step can be done again.
//!
//! ```text
//! <data>/removals/<slug>.sealed   the note (slug: c1 for car 1)
//! <data>/.removals                which data folder this is: a note that came with another folder's data says so
//! <data>/.removed/<slug>/         the car's folders, moved here at once and deleted once the server runs again
//! ```
//!
//! The steps, in their order ([`Step`]):
//!
//! 1. the note takes in the keys and the upload tokens the car has now, and lets go of any that is another car's;
//!    then the tokens are deleted, so that nothing sends anything for the car any more;
//! 2. the car's folders (its CAN logs, app logs, link readings, Sentry USB logs) are moved away;
//! 3. its small files and the exports kept here (they hold the car) go;
//! 4. every input leaves its vehicle out; the imports forget it;
//! 5. the shared records and settings forget it, then its own records go;
//! 6. its history and its place in the fleet go, the place last: until then the car is still there to be asked for;
//! 7. the journals of what the cars share are folded, so that they keep no old value of it;
//! 8. the web side's files and the accounts forget it, and the note says that the rest is the running server's.
//!
//! **Another car is never touched.** A key or a token is this car's only while the fleet and the token say so at the
//! start itself; a folder of a key that was moved once is never touched again, also when the car still has the key: it
//! may be a CAN Bridge that goes on in another car. A key that no car has afterwards waits for an admin (`held`), so no
//! start gives it to a car or makes one for it.
//!
//! A step that fails stops the removal, not the server: the note says why ([`Note::error`]), and it is tried again at
//! the next start or when it is asked for again. On a full disk the folders moved away are deleted at once and the
//! steps are tried once more. A file that can't be read at all stops nothing: it is told.

use crate::records::{self, NS};
use db::Db;
use ingest::Tokens;
use model::CarId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use vault::{Vault, disk};

/// Where the notes are, in the data folder.
pub const DIR: &str = "removals";
/// Where a car's folders are moved to, in the data folder.
pub const MOVED: &str = ".removed";
/// Which data folder this is (its name starts with a dot: no export and no move takes it along).
const HOME: &str = ".removals";
const HOME_LABEL: &str = "removals-home";
/// The store of the CAN logs, in the data folder.
const CAN: &str = "can";
/// The stores with a folder for each CAN key.
const KEY_DIRS: [&str; 3] = [CAN, ingest::app_logs::DIR, ingest::link::DIR];

/// Why a part of a removal failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    /// Said so a person can read it.
    pub text: String,
    /// The disk had no room.
    pub full: bool,
}

impl Fail {
    pub fn new(text: impl Into<String>) -> Fail {
        Fail { text: text.into(), full: false }
    }

    /// The same, naming what it is about.
    fn about(self, what: &str) -> Fail {
        Fail { text: format!("{what}: {}", self.text), full: self.full }
    }
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl std::error::Error for Fail {}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Fail {
        Fail { full: disk::is_full(&e), text: e.to_string() }
    }
}

impl From<vault::Error> for Fail {
    fn from(e: vault::Error) -> Fail {
        Fail { full: matches!(&e, vault::Error::Io(e) if disk::is_full(e)), text: e.to_string() }
    }
}

impl From<db::Error> for Fail {
    fn from(e: db::Error) -> Fail {
        Fail { full: e.is_full(), text: e.to_string() }
    }
}

impl From<crate::Error> for Fail {
    fn from(e: crate::Error) -> Fail {
        let full = match &e {
            crate::Error::Db(e) => e.is_full(),
            crate::Error::Io(e) => disk::is_full(e),
            _ => false,
        };
        Fail { full, text: e.to_string() }
    }
}

macro_rules! of_store {
    ($($e:ty),*) => {$(
        impl From<$e> for Fail {
            fn from(e: $e) -> Fail {
                Fail { full: e.is_full(), text: e.to_string() }
            }
        }
    )*};
}
of_store!(tesla::StoreError, teslafi::StoreError, tmlocal::StoreError, wallconnector::StoreError);

/// How far a removal is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Asked for: the next start removes the car.
    #[default]
    Asked,
    /// The car is gone: the running server deletes what was moved away and looks that nothing is left.
    Finishing,
}

/// A car to be removed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Note {
    pub car: CarId,
    pub name: String,
    /// The car's CAN keys.
    pub keys: Vec<String>,
    /// The ids of its upload tokens.
    pub token_ids: Vec<String>,
    pub asked_ms: u64,
    /// The account that asked.
    pub by: String,
    pub stage: Stage,
    /// Why the last try failed.
    pub error: Option<String>,
    /// What was published of it on the MQTT broker is still to be cleared.
    pub mqtt_owed: bool,
}

/// A note as it is kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Kept {
    note: Note,
    /// The data folder it was written in ([`home`]).
    home: String,
    /// The folders of its keys that were moved away already (`can/<key>`): one that is there again is not the car's to
    /// lose, whoever sent it, and is never touched again.
    #[serde(default)]
    moved: Vec<String>,
    /// When the car was made (known until it leaves the fleet).
    #[serde(default)]
    created_ms: Option<u64>,
}

impl Kept {
    fn was_moved(&self, dir: &str, key: &str) -> bool {
        self.moved.iter().any(|m| m.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) == Some(key))
    }

    /// Whether the key was dealt with by a try before: its tokens were deleted, then its CAN logs moved away.
    fn key_done(&self, key: &str) -> bool {
        self.was_moved(CAN, key)
    }

    /// Notes the folders that lie among those moved away and are not noted: the try that moved them was cut off before
    /// it could say so.
    fn see_moved(&mut self, data: &Path) -> Result<(), Fail> {
        let rd = match std::fs::read_dir(data.join(MOVED).join(slug(self.note.car))) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(Fail::from(e).about("its files moved away")),
        };
        for e in rd {
            let name = e.map_err(|e| Fail::from(e).about("its files moved away"))?.file_name();
            // (`<dir>-<key>-<random>`: move_away)
            let Some((of, _)) = name.to_str().and_then(|n| n.rsplit_once('-')) else { continue };
            for dir in KEY_DIRS {
                if let Some(key) = of.strip_prefix(dir).and_then(|r| r.strip_prefix('-'))
                    && ingest::is_car_key(key)
                    && !self.was_moved(dir, key)
                {
                    self.moved.push(format!("{dir}/{key}"));
                }
            }
        }
        Ok(())
    }
}

/// A step of [`run`] that is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The note has the car's keys and tokens of now.
    Noted,
    Tokens,
    Folders,
    Files,
    Inputs,
    Records,
    Car,
    Folded,
    Web,
}

impl Step {
    pub const ALL: [Step; 9] = [
        Step::Noted,
        Step::Tokens,
        Step::Folders,
        Step::Files,
        Step::Inputs,
        Step::Records,
        Step::Car,
        Step::Folded,
        Step::Web,
    ];
}

/// The parts of a removal that other crates do. Each can be done again.
#[allow(clippy::type_complexity)]
pub struct Others<'a> {
    /// Deletes the exports kept in the data folder.
    pub exports: &'a (dyn Fn(&Path) -> Result<(), Fail> + Sync),
    /// The web side's settings (they are the db's).
    pub settings: &'a (dyn Fn(&Db, &Note) -> Result<(), Fail> + Sync),
    /// The web side's files (the imports first: called before the car leaves the fleet, and once more after).
    pub files: &'a (dyn Fn(&Path, &Arc<Vault>, &Note) -> Result<(), Fail> + Sync),
    /// Called after each step (tests stop there).
    pub after: &'a (dyn Fn(Step) -> Result<(), Fail> + Sync),
}

/// How a removal ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub car: CarId,
    pub name: String,
    /// Why it was not done.
    pub error: Option<Fail>,
}

/// A car's name in paths and settings.
fn slug(car: CarId) -> String {
    format!("c{car}")
}

fn note_path(data: &Path, car: CarId) -> PathBuf {
    data.join(DIR).join(format!("{}.sealed", slug(car)))
}

fn note_label(car: CarId) -> String {
    format!("{DIR}/{}", slug(car))
}

/// The notes are written by one at a time.
fn notes() -> MutexGuard<'static, ()> {
    static NOTES: Mutex<()> = Mutex::new(());
    NOTES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether what the vault says of a file is that it is no file of its own.
fn unreadable(e: &vault::Error) -> bool {
    matches!(e, vault::Error::Damaged | vault::Error::NotSealed)
}

/// Which data folder this is, once a note was written here.
fn home(data: &Path, v: &Vault) -> Result<Option<String>, Fail> {
    match v.read_file(&data.join(HOME), HOME_LABEL) {
        Ok(b) => Ok(b.and_then(|b| String::from_utf8(b.to_vec()).ok())),
        Err(e) if unreadable(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A name no other has.
fn random() -> Result<String, Fail> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| Fail::new(format!("no random numbers: {e}")))?;
    Ok(hex::encode(b))
}

/// The note of `car` as it is kept (none: no note, or a file that is none).
fn read(data: &Path, v: &Vault, car: CarId) -> Result<Option<Kept>, Fail> {
    match v.read_file(&note_path(data, car), &note_label(car)) {
        Ok(b) => Ok(b.and_then(|b| serde_json::from_slice::<Kept>(&b).ok()).filter(|k| k.note.car == car)),
        Err(e) if unreadable(&e) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save(data: &Path, v: &Vault, k: &Kept) -> Result<(), Fail> {
    let b = serde_json::to_vec(k).map_err(|e| Fail::new(e.to_string()))?;
    disk::make_dirs(&data.join(DIR))?;
    v.write_file(&note_path(data, k.note.car), &note_label(k.note.car), &b)?;
    disk::sync_dir(&data.join(DIR))?;
    Ok(())
}

/// Writes the note of a car to be removed, over the one there may be (what a try before had done stays known). From
/// then on the car is removed at the next start. An error: the first note of a car is not there.
pub fn write(data: &Path, v: &Vault, note: &Note) -> Result<(), Fail> {
    let _one = notes();
    let home = match home(data, v)? {
        Some(h) => h,
        None => {
            let h = format!("{}{}", random()?, random()?);
            v.write_file(&data.join(HOME), HOME_LABEL, h.as_bytes())?;
            disk::sync_dir(data)?;
            h
        }
    };
    let before = read(data, v, note.car)?.filter(|k| k.home == home);
    let first = before.is_none();
    let mut k = Kept { note: note.clone(), home, moved: Vec::new(), created_ms: None };
    if let Some(b) = before {
        (k.moved, k.created_ms) = (b.moved, b.created_ms);
        // (deleted by a try before, their last contacts and their car perhaps not yet)
        let ids = b.note.token_ids.into_iter().filter(|id| !note.token_ids.contains(id));
        k.note.token_ids.extend(ids);
    }
    save(data, v, &k).inspect_err(|_| {
        // (the note may be in place though its folder's sync failed)
        if first {
            let _ = disk::remove_file(&note_path(data, note.car));
        }
    })
}

/// The files that look like notes, with the car each is named for.
fn files(data: &Path) -> Result<Vec<(PathBuf, Option<CarId>)>, Fail> {
    let rd = match std::fs::read_dir(data.join(DIR)) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut out = Vec::new();
    for e in rd {
        let path = e?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let car = name.strip_prefix('c').and_then(|n| n.strip_suffix(".sealed")).and_then(|n| n.parse::<CarId>().ok());
        // (c01 is no name of car 1's note)
        let car = car.filter(|c| note_path(data, *c) == path);
        out.push((path, car));
    }
    out.sort();
    Ok(out)
}

/// The cars being removed. A note that came here with another data folder's data (an export brought back) is not one:
/// nobody asked for it here.
pub fn pending(data: &Path, v: &Vault) -> Result<Vec<Note>, Fail> {
    let mut out = Vec::new();
    let all = files(data)?;
    if all.is_empty() {
        return Ok(out);
    }
    let home = home(data, v)?;
    for car in all.into_iter().filter_map(|(_, car)| car) {
        if let Some(k) = read(data, v, car)?
            && home.as_ref() == Some(&k.home)
        {
            out.push(k.note);
        }
    }
    Ok(out)
}

/// What a start has to do: the notes of cars asked to be removed. Any other file among them (a note from another data
/// folder, one that can't be read, half a file a crash left) is taken away, so that it holds back no export; the car
/// it names stays.
pub fn due(data: &Path, v: &Vault) -> Result<Vec<Note>, Fail> {
    let all = files(data)?;
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let ours = pending(data, v)?;
    for (path, car) in all {
        if car.is_some_and(|c| ours.iter().any(|n| n.car == c)) {
            continue;
        }
        if path.extension().is_some_and(|x| x == "sealed") {
            let which = car.map(|c| format!(" of car {c}")).unwrap_or_default();
            tracing::warn!(
                "the request to remove a car{which} was not made on this server, or can't be read: it is dropped, and \
                 nothing is removed for it"
            );
        }
        if let Err(e) = disk::remove_file(&path) {
            tracing::warn!("{} could not be removed: {e}", path.display());
        }
    }
    Ok(ours.into_iter().filter(|n| n.stage == Stage::Asked).collect())
}

/// Whether any note is there, whoever's (cheap: nothing is opened).
pub fn any(data: &Path) -> bool {
    files(data).is_ok_and(|f| !f.is_empty())
}

/// The removal of `car` is over: its note goes.
pub fn done(data: &Path, car: CarId) -> Result<(), Fail> {
    let _one = notes();
    let dir = data.join(DIR);
    disk::remove_file(&note_path(data, car))?;
    if !dir.is_dir() {
        return Ok(());
    }
    disk::sync_dir(&dir)?;
    // (the last one: nothing of a removal stays. A folder that is not empty stays)
    if std::fs::remove_dir(&dir).is_ok() {
        disk::remove_file(&data.join(HOME))?;
        disk::sync_dir(data)?;
    }
    Ok(())
}

/// Removes every car a note asks for ([`due`]). Blocking, on a thread that may wait for `rt`; nothing else of the
/// server is open, and no other process writes the data folder (the caller holds the write gate's pause). It never
/// panics, and what fails is told and noted: the server starts all the same.
pub fn run(data: &Path, v: &Arc<Vault>, rt: &tokio::runtime::Handle, others: &Others<'_>) -> Result<Vec<Ended>, Fail> {
    let mut out = Vec::new();
    for note in due(data, v)? {
        let (car, name) = (note.car, note.name.clone());
        tracing::info!("removing car {car} and everything recorded for it");
        let once = || {
            catch_unwind(AssertUnwindSafe(|| steps(data, v, rt, car, others)))
                .unwrap_or_else(|p| Err(Fail::new(format!("it stopped unexpectedly ({})", said_by(&*p)))))
        };
        let mut r = once();
        if let Err(e) = &r
            && e.full
        {
            tracing::warn!("removing car {car}: the disk is full ({e}); what was moved away goes first");
            r = match free(data, v, car) {
                Ok(()) => once(),
                Err(e) => Err(e),
            };
        }
        let error = r.err();
        if let Some(e) = &error {
            tracing::error!("car {car} was not removed, and part of its data may be gone: {e}");
            let noted = read(data, v, car).and_then(|k| match k {
                Some(mut k) => {
                    k.note.error = Some(e.text.clone());
                    save(data, v, &k)
                }
                None => Ok(()),
            });
            if let Err(e) = noted {
                tracing::error!("removing car {car}: why it failed could not be noted: {e}");
            }
        }
        out.push(Ended { car, name, error });
    }
    Ok(out)
}

/// What a panic said.
fn said_by(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no reason given".into())
}

/// Deletes the car's folders moved away: the room they take. That they were moved stays noted.
fn free(data: &Path, v: &Vault, car: CarId) -> Result<(), Fail> {
    let mut k = read(data, v, car)?;
    if let Some(k) = &mut k {
        k.see_moved(data)?;
    }
    disk::remove_tree(&data.join(MOVED).join(slug(car))).map_err(|e| Fail::from(e).about("its files"))?;
    k.map_or(Ok(()), |k| save(data, v, &k))
}

/// What can't be read stops nothing; it is told.
struct Said(Vec<String>);

impl Said {
    fn unless_damaged<T, E: Into<Fail>>(
        &mut self,
        what: &str,
        damaged: impl Fn(&E) -> bool,
        r: Result<T, E>,
    ) -> Result<Option<T>, Fail> {
        match r {
            Ok(t) => Ok(Some(t)),
            Err(e) => {
                let bad = damaged(&e);
                let f = Into::<Fail>::into(e).about(what);
                if !bad {
                    return Err(f);
                }
                tracing::error!("removing a car: {f}");
                self.0.push(f.text);
                Ok(None)
            }
        }
    }

    fn records<T>(&mut self, what: &str, r: crate::Result<T>) -> Result<Option<T>, Fail> {
        self.unless_damaged(what, damaged_record, r)
    }
}

pub(crate) fn damaged_record(e: &crate::Error) -> bool {
    match e {
        crate::Error::Damaged(_) => true,
        crate::Error::Db(e) => e.is_damage(),
        _ => false,
    }
}

/// Every step, from the first.
fn steps(
    data: &Path,
    v: &Arc<Vault>,
    rt: &tokio::runtime::Handle,
    car: CarId,
    others: &Others<'_>,
) -> Result<(), Fail> {
    let Some(mut k) = read(data, v, car)? else { return Err(Fail::new("its note can't be read")) };
    let mut said = Said(Vec::new());
    // (opening it finishes a switch of a rebuilt history cut off part way)
    let db = Db::open(data, v.clone(), db::Options::default()).map_err(|e| Fail::from(e).about("the history"))?;
    let tokens = rt
        .block_on(Tokens::open(data.join("tokens.json"), v.clone()))
        .map_err(|e| Fail::from(e).about("the upload tokens"))?;

    // 1. what is the car's now
    let listed = rt.block_on(tokens.list());
    k.see_moved(data)?;
    whats_its(&db, &listed, &mut k, &mut said)?;
    save(data, v, &k)?;
    (others.after)(Step::Noted)?;
    for id in &k.note.token_ids {
        rt.block_on(tokens.delete(id)).map_err(|e| Fail::from(e).about("its upload tokens"))?;
    }
    // (a token that stays, made for another car, and the key it goes on sending for)
    let still_sent: BTreeSet<String> = listed
        .iter()
        .filter(|t| !t.revoked && !k.note.token_ids.contains(&t.id))
        .filter_map(|t| t.vehicle_key.clone())
        .collect();
    let its: Vec<String> = k.note.keys.iter().filter(|x| !k.key_done(x)).cloned().collect();
    tokens
        .contacts()
        .forget(&k.note.token_ids, &its)
        .map_err(|e| Fail::from(e).about("its CAN Bridges' last contacts"))?;
    drop(tokens);
    (others.after)(Step::Tokens)?;

    // 2. its folders
    move_away(data, car, ingest::pi_logs::DIR, &slug(car))?;
    for key in k.note.keys.clone() {
        if !k.key_done(&key) {
            remove_small(&data.join(CAN).join(".waiting"), &key)?;
        }
        for dir in KEY_DIRS {
            if k.was_moved(dir, &key) {
                continue;
            }
            move_away(data, car, dir, &key)?;
            // (from here on this folder is never touched again, whoever sends for the key then)
            k.moved.push(format!("{dir}/{key}"));
            save(data, v, &k)?;
        }
    }
    (others.after)(Step::Folders)?;

    // 3. the small files
    remove_small(&data.join(".carlink"), &format!("seq-{}", slug(car)))?;
    remove_small(&data.join(crate::gps_fit::DIR), &format!("request-{}", slug(car)))?;
    remove_small(&data.join(crate::gps_fit::DIR), &format!("answer-{}", slug(car)))?;
    (others.exports)(data)?;
    (others.after)(Step::Files)?;

    // 4. the inputs (a vehicle this car was made for, its match not saved yet, would make the car again)
    let asks = match k.created_ms {
        Some(at) => said.records("the new cars asked for", crate::tesla_in::new_car_asks(&db, at))?.unwrap_or_default(),
        None => Vec::new(),
    };
    let left_out = tesla::Store::new(data, v.clone()).forget_car(car, &asks);
    said.unless_damaged("the Tesla accounts", tesla::StoreError::is_damage, left_out)?;
    let left_out = teslafi::Store::new(data, v.clone()).forget_car(car, &asks);
    said.unless_damaged("the TeslaFi accounts", teslafi::StoreError::is_damage, left_out)?;
    let left_out = tmlocal::Store::new(data, v.clone()).forget_car(car, &asks);
    said.unless_damaged("the local TeslaMate", tmlocal::StoreError::is_damage, left_out)?;
    let left_out = wallconnector::Store::new(data, v.clone()).forget_car(car);
    said.unless_damaged("the Wall Connectors", wallconnector::StoreError::is_damage, left_out)?;
    (others.files)(data, v, &k.note)?;
    (others.after)(Step::Inputs)?;

    // 5. the records
    db.forget_switch_of(car).map_err(|e| Fail::from(e).about("its rebuild"))?;
    shared_records(data, &db, &k, &still_sent, &mut said)?;
    (others.settings)(&db, &k.note)?;
    own_records(data, &db, &k, &mut said)?;
    (others.after)(Step::Records)?;

    // 6. and 7. the car
    db.remove_car(car).map_err(|e| Fail::from(e).about("its history"))?;
    (others.after)(Step::Car)?;
    db.fold_shared().map_err(|e| Fail::from(e).about("the list of cars and the settings"))?;
    drop(db);
    (others.after)(Step::Folded)?;

    // 8. what the web side keeps of the cars there are
    (others.files)(data, v, &k.note)?;
    (others.after)(Step::Web)?;
    k.note.stage = Stage::Finishing;
    k.note.error = (!said.0.is_empty()).then(|| said.0.join("; "));
    save(data, v, &k)
}

/// The keys and the tokens that are the car's at this moment, into its note.
fn whats_its(db: &Db, tokens: &[ingest::tokens::Token], k: &mut Kept, said: &mut Said) -> Result<(), Fail> {
    let car = k.note.car;
    let all = crate::rehome::all_cars(db)?;
    let others: BTreeSet<&str> =
        all.iter().filter(|c| c.id != car).flat_map(|c| c.vehicle_keys.iter().map(String::as_str)).collect();
    let mut keys: BTreeSet<String> = match all.iter().find(|c| c.id == car) {
        Some(c) => {
            k.note.name.clone_from(&c.name);
            k.created_ms = Some(c.created_ms);
            // (what it has now: a key taken from it since it was asked for is not its own any more. One a try before
            // dealt with stays noted: its records are still to go)
            let dealt_with = k.moved.iter().filter_map(|m| m.strip_prefix(CAN)?.strip_prefix('/'));
            c.vehicle_keys.iter().map(String::as_str).chain(dealt_with).map(str::to_string).collect()
        }
        // (its place in the fleet is gone already: the note knows)
        None => k.note.keys.iter().cloned().collect(),
    };
    keys.retain(|x| ingest::is_car_key(x) && !others.contains(x.as_str()));

    let made_for = said.records("the upload tokens' cars", records::token_cars(db))?.unwrap_or_default();
    let another = |c: &CarId| *c != car && all.iter().any(|x| x.id == *c);
    let is_its = |t: &ingest::tokens::Token| match (&t.vehicle_key, made_for.get(&t.id)) {
        // (made on another car's page: that car's, whatever key it sends for)
        (_, Some(c)) if another(c) => false,
        // (made on this car's page: its own, unless the key went to another car or to none)
        (Some(key), Some(c)) if *c == car => keys.contains(key),
        // (made elsewhere: whose the key is decides. A key dealt with before has none of its tokens left: one there
        // is was made since)
        (Some(key), _) => keys.contains(key) && !k.key_done(key),
        (None, c) => c == Some(&car),
    };
    let mut ids: BTreeSet<String> = tokens.iter().filter(|t| is_its(t)).map(|t| t.id.clone()).collect();
    // (those deleted already: their last contacts and their car may still be kept)
    ids.extend(k.note.token_ids.iter().filter(|id| !tokens.iter().any(|t| t.id == **id)).cloned());
    k.note.keys = keys.into_iter().collect();
    k.note.token_ids = ids.into_iter().collect();
    Ok(())
}

/// Moves `<data>/<dir>/<name>` away at once, under a name nothing has. None there is fine.
fn move_away(data: &Path, car: CarId, dir: &str, name: &str) -> Result<(), Fail> {
    let from = data.join(dir).join(name);
    let failed = |e: std::io::Error| Fail::from(e).about(&format!("{dir}/{name}"));
    if !from.try_exists().map_err(failed)? {
        return Ok(());
    }
    let to = data.join(MOVED).join(slug(car));
    disk::make_dirs(&to).map_err(failed)?;
    match disk::rename(&from, &to.join(format!("{dir}-{name}-{}", random()?))) {
        // (a folder on a disk of its own)
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => disk::remove_tree(&from).map_err(failed)?,
        r => r.map_err(failed)?,
    }
    disk::sync_dir(&to).map_err(failed)?;
    disk::sync_dir(&data.join(dir)).map_err(failed)
}

/// Removes the file `name` in `dir`. None there is fine.
fn remove_small(dir: &Path, name: &str) -> Result<(), Fail> {
    let file = dir.join(name);
    let failed = |e: std::io::Error| Fail::from(e).about(&file.display().to_string());
    if !file.try_exists().map_err(failed)? {
        return Ok(());
    }
    disk::remove_file(&file).map_err(failed)?;
    disk::sync_dir(dir).map_err(failed)
}

/// Whether the store of the CAN logs has a folder of `key`.
fn has_logs(data: &Path, key: &str) -> bool {
    data.join(CAN).join(key).is_dir()
}

/// The records the cars share, without the car.
fn shared_records(data: &Path, db: &Db, k: &Kept, still_sent: &BTreeSet<String>, said: &mut Said) -> Result<(), Fail> {
    let (car, now) = (k.note.car, crate::now_ms());
    said.records("the full rebuild's record", crate::full::forget_car(db, car, now))?;
    said.records("the rebuilds' history", crate::history::forget_car(db, car))?;
    said.records("the rows held for a car", crate::rehome::forget_car(db, car))?;
    said.records("the saved trips", crate::query::trips::forget_car(db, car))?;
    said.records("the charging invoices", crate::invoices::forget_car(db, car))?;
    if let Some(at) = k.created_ms {
        said.records("the new cars asked for", crate::tesla_in::forget_new_car(db, at))?;
    }
    said.records("the upload tokens' cars", token_cars(db, k))?;
    said.records("the CAN keys' names", key_names(data, db, k))?;
    said.records("the CAN keys no car has", hold_unclaimed(data, db, k, still_sent))?;
    Ok(())
}

fn token_cars(db: &Db, k: &Kept) -> crate::Result<()> {
    let mut m = records::token_cars(db)?;
    let n = m.len();
    m.retain(|id, c| *c != k.note.car && !k.note.token_ids.contains(id));
    if m.len() == n { Ok(()) } else { records::put_token_cars(db, &m) }
}

fn key_names(data: &Path, db: &Db, k: &Kept) -> crate::Result<()> {
    let mut m = records::key_names(db)?;
    let n = m.len();
    m.retain(|key, _| !k.note.keys.contains(key) || has_logs(data, key));
    if m.len() == n { Ok(()) } else { records::put_key_names(db, &m) }
}

/// Every key no car has waits for an admin from now on: with one car less, the rules for a new key could give it to
/// the only car left, or make a car for it. The car's own keys, their logs gone, wait no more; but one that has logs
/// again, or is still sent for with another car's token (`still_sent`), waits too: an admin says whose it is now.
fn hold_unclaimed(data: &Path, db: &Db, k: &Kept, still_sent: &BTreeSet<String>) -> crate::Result<()> {
    let car = k.note.car;
    // (the car itself is about to go: its keys are no car's)
    let others = crate::rehome::all_cars(db)?.into_iter().filter(|c| c.id != car);
    let claimed: BTreeSet<String> = others.flat_map(|c| c.vehicle_keys).collect();
    let stays = |key: &String| has_logs(data, key) || still_sent.contains(key);
    let before = records::waiting_keys(db)?;
    let mut m: BTreeMap<String, records::WaitingKey> = before.clone();
    m.retain(|key, _| !k.note.keys.contains(key) || stays(key));
    for w in m.values_mut() {
        w.held = true;
    }
    // (its logs are counted when it is next heard of)
    let now = crate::now_ms();
    let new = || records::WaitingKey { first_seen_ms: now, last_upload_ms: now, logs_waiting: 0, held: true };
    for key in k.note.keys.iter().filter(|x| still_sent.contains(*x) && !claimed.contains(*x)) {
        m.entry(key.clone()).or_insert_with(new);
    }
    let rd = match std::fs::read_dir(data.join(CAN)) {
        Ok(rd) => Some(rd),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    for e in rd.into_iter().flatten() {
        let e = e?;
        let Ok(key) = e.file_name().into_string() else { continue };
        if !e.file_type()?.is_dir() || !ingest::is_car_key(&key) || claimed.contains(&key) || m.contains_key(&key) {
            continue;
        }
        tracing::info!("removing car {car}: the CAN key {key} has logs here and no car: it waits for an admin");
        m.insert(key, new());
    }
    if m == before { Ok(()) } else { records::put_waiting_keys(db, &m) }
}

/// Whether the record `key` of `namespace` is the car's own, by how it is written. (The slash is part of it: car 1 is
/// not car 10.)
fn is_own(namespace: &str, key: &str, car: CarId) -> bool {
    let under = |of: &str| key.strip_prefix(of).is_some_and(|rest| rest.starts_with('/'));
    let at = |of: &str| key == of || under(of);
    at(&format!("car/{car}")) || at(&slug(car)) || (namespace == "update-version" && under(&car.to_string()))
}

/// The car's own records, in every namespace there is: by how their keys are written, so that none is forgotten.
fn own_records(data: &Path, db: &Db, k: &Kept, said: &mut Said) -> Result<(), Fail> {
    let kv = db.kv();
    let store = |e: db::Error| Fail::from(e).about("the store");
    let its_keys: Vec<&String> = k.note.keys.iter().filter(|x| !has_logs(data, x)).collect();
    for u in kv.usage().map_err(store)? {
        let ns = u.namespace.as_str();
        // (a damaged file hides its keys: told, and those that can be read go)
        let keys = match said.unless_damaged("a file of the store", db::Error::is_damage, kv.keys(ns))? {
            Some(keys) => keys,
            None => kv.keys_readable(ns).map_err(store)?,
        };
        for key in keys {
            // (what was cut from a CAN key's logs, kept by key and month)
            let trimmed = ns == NS
                && key
                    .strip_prefix("trim/")
                    .and_then(|r| r.split_once('/'))
                    .is_some_and(|(x, _)| its_keys.iter().any(|i| i.as_str() == x));
            if trimmed || is_own(ns, &key, k.note.car) {
                kv.delete(ns, &key).map_err(store)?;
            }
        }
    }
    if kv.namespaces().map_err(store)? != kv.usage().map_err(store)?.len() {
        said.0.push("the store has files none of which can be read".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn car_1_is_not_car_10() {
        for key in ["car/1", "car/1/days/2026-01", "c1", "c1/orders"] {
            assert!(is_own("engine", key, 1), "{key}");
            assert!(!is_own("engine", key, 10), "{key}");
        }
        for key in ["car/10", "car/10/days/2026-01", "c10", "c10/orders", "car/11", "c12/x", "cars/1", "1/x", "xc1"] {
            assert!(!is_own("engine", key, 1), "{key}");
        }
        assert!(is_own("update-version", "1/updates", 1));
        assert!(!is_own("update-version", "10/updates", 1) && !is_own("update-version", "1", 1));
        assert!(!is_own("trips", "1/updates", 1), "only the updates are kept so");
    }

    #[test]
    fn a_note_goes_and_comes_and_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        let (data, keys) = (d.path().join("data"), d.path().join("keys"));
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        assert!(pending(&data, &v).unwrap().is_empty() && !any(&data));
        assert!(!data.join(HOME).exists() && !data.join(DIR).exists(), "looking writes nothing");
        let n = Note { car: 3, name: "Made up".into(), asked_ms: 5, by: "admin".into(), ..Note::default() };
        write(&data, &v, &n).unwrap();
        let n4 = Note { car: 4, stage: Stage::Finishing, ..n.clone() };
        write(&data, &v, &n4).unwrap();
        assert_eq!(pending(&data, &v).unwrap(), vec![n.clone(), n4]);
        assert_eq!(due(&data, &v).unwrap(), vec![n.clone()], "one that is finishing is the running server's");
        // what a try had done stays known when it is asked for again
        let mut k = read(&data, &v, 3).unwrap().unwrap();
        k.moved.push("can/abcd".into());
        save(&data, &v, &k).unwrap();
        write(&data, &v, &Note { asked_ms: 9, ..n }).unwrap();
        let k = read(&data, &v, 3).unwrap().unwrap();
        assert!(k.key_done("abcd") && !k.key_done("abc") && !k.was_moved("app-logs", "abcd"));
        // a folder moved away and not noted before the server stopped is seen
        let mut k = k;
        std::fs::create_dir_all(data.join(MOVED).join("c3/app-logs-abcd-0011223344556677")).unwrap();
        std::fs::create_dir_all(data.join(MOVED).join("c30/link-abcd-0011223344556677")).unwrap();
        k.see_moved(&data).unwrap();
        assert_eq!(k.moved, ["can/abcd", "app-logs/abcd"]);
        done(&data, 3).unwrap();
        assert!(any(&data));
        done(&data, 4).unwrap();
        done(&data, 4).unwrap();
        assert!(!data.join(HOME).exists() && !data.join(DIR).exists());
    }

    /// An export brought back with a note in it (or a file put there) removes nothing.
    #[test]
    fn a_note_of_another_data_folder_is_dropped() {
        let d = tempfile::tempdir().unwrap();
        let (data, keys) = (d.path().join("data"), d.path().join("keys"));
        let (v, _) = Vault::create(&data, &keys, vault::Kdf::FAST_FOR_TESTS).unwrap();
        write(&data, &v, &Note { car: 3, ..Note::default() }).unwrap();
        // (what an export takes along: the note, not the folder's own mark)
        std::fs::remove_file(data.join(HOME)).unwrap();
        assert!(pending(&data, &v).unwrap().is_empty());
        assert!(any(&data), "only a start takes it away");
        assert!(due(&data, &v).unwrap().is_empty());
        assert!(!any(&data));
        // the same where this folder has a mark of its own
        write(&data, &v, &Note { car: 3, ..Note::default() }).unwrap();
        let foreign = std::fs::read(note_path(&data, 3)).unwrap();
        std::fs::remove_file(data.join(HOME)).unwrap();
        write(&data, &v, &Note { car: 4, ..Note::default() }).unwrap();
        std::fs::write(note_path(&data, 3), foreign).unwrap();
        std::fs::write(data.join(DIR).join("c5.sealed"), b"nothing sealed").unwrap();
        let cars: Vec<CarId> = due(&data, &v).unwrap().iter().map(|n| n.car).collect();
        assert_eq!(cars, vec![4]);
        assert_eq!(files(&data).unwrap().len(), 1);
    }
}
