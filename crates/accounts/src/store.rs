//! Where accounts are kept, all sealed with the vault, with no account name in any file name:
//!
//! ```text
//! <dir>/index.journal        who exists: id, name, role, two-step on, interface, car count (a journal)
//! <dir>/account-<id>.sealed  that account's secrets: password hash, two-step secret, recovery code hashes
//! <dir>/cars-<id>.sealed     the cars it is limited to (`null`: all cars)
//! ```
//!
//! An account that was never limited has no cars file, and its index line says all cars. Where the index says that an
//! account is limited and its cars file is not there, the file is missing: the account sees no car, stays limited in the
//! index, and the owner is told, until its cars are set again.
//!
//! The index is small per account and held in memory (a sign-in finds an account by name in O(log n), the admin
//! count is kept, lists page in name order). Everything else is per account, read when that account is used and
//! kept in a bounded cache of recently used accounts, so an account limited to thousands of cars costs memory only
//! while it is in use, and a request about one account never reads another's files.
//!
//! Each cached account has its own lock: changes to one account never wait for another's (or for a password being
//! hashed: hashing happens outside every lock). A slot in use is never dropped from the cache, so there is never
//! more than one lock per account.

use crate::error::{Error, Result, corrupt};
use crate::journal::{self, Journal};
use crate::role::{CarAccess, Role};
use crate::{AccountId, AccountView};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use vault::Vault;
use vault::records::Condition;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// What the index keeps of an account.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Summary {
    pub id: AccountId,
    /// As typed when made.
    pub name: String,
    /// The name in lower case: names are unique ignoring case.
    pub key: String,
    pub role: Role,
    pub two_step: bool,
    pub ui_pack: Option<String>,
    /// How many cars it is limited to (`None`: all).
    pub cars: Option<u64>,
    pub created_ms: u64,
    /// It has no password yet (it came with a plain export's restore): it can't sign in until an admin sets one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub password_needed: bool,
}

impl Summary {
    pub(crate) fn view(&self) -> AccountView {
        AccountView {
            id: self.id,
            name: self.name.clone(),
            role: self.role,
            two_step: self.two_step,
            cars: self.cars,
            ui_pack: self.ui_pack.clone(),
            created_ms: self.created_ms,
            password_needed: self.password_needed,
        }
    }

    /// The same account, with what its own files say of it (a missing cars file says nothing: it stays limited).
    fn as_its_files_say(&self, l: &Loaded) -> Summary {
        Summary {
            two_step: l.secrets.totp.is_some(),
            cars: l.cars.count(self.cars),
            password_needed: l.secrets.password.is_empty(),
            ..self.clone()
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "e", rename_all = "kebab-case")]
enum IndexEvent {
    Put(Summary),
    Remove {
        id: AccountId,
    },
    /// The next id to give (ids are never given twice, so nothing left behind can be taken for a new account).
    Next {
        id: AccountId,
    },
}

/// The index journal's label.
const INDEX: &str = "accounts/index";

/// Between the name of an account's file and when it was moved aside (ms), in the name of one whose account is not in
/// the index ([`Files::unlisted_aside`]). Not [`journal::DAMAGED`]: nothing is damaged, and there is no notice of it.
const UNLISTED: &str = ".unlisted-";

/// The index's lines, taken in one after the other.
struct Replay {
    by_id: HashMap<AccountId, Summary>,
    next_id: AccountId,
    /// A line said nothing this version can read: a cut one, or one of a newer version (it may name an account).
    unread: bool,
}

impl Replay {
    fn new() -> Replay {
        Replay { by_id: HashMap::new(), next_id: 1, unread: false }
    }

    fn take(&mut self, line: &[u8]) {
        match serde_json::from_slice(line) {
            Ok(IndexEvent::Put(s)) => {
                self.next_id = self.next_id.max(s.id + 1);
                self.by_id.insert(s.id, s);
            }
            Ok(IndexEvent::Remove { id }) => {
                self.by_id.remove(&id);
            }
            Ok(IndexEvent::Next { id }) => self.next_id = self.next_id.max(id),
            // the cut end of an interrupted append
            Err(_) => self.unread = true,
        }
    }
}

/// The bytes an index line takes in the journal.
fn line_len(e: &IndexEvent) -> Result<u64> {
    Ok(serde_json::to_vec(e).map_err(corrupt)?.len() as u64 + 1)
}

/// An index whose end was cut off ([`mend_index`]).
pub(crate) struct Mended {
    /// The account as the lost line had it, known from the account's own files: to be written again. `None`: the line
    /// was one cut short, and what it was to say is not known.
    pub account: Option<Summary>,
    /// The lost line may have given that account every car, but its cars file is missing: `account` is as the index had
    /// it before, limited.
    pub still_limited: bool,
    /// Where a copy of the damaged index is kept.
    pub kept: PathBuf,
}

/// What [`mend_index`] found.
pub(crate) enum Found {
    /// The index is as it was. The files moved aside because their account is not in it, by their new names.
    Kept { unlisted: Vec<String> },
    /// Its end was cut off.
    Cut(Mended),
}

/// Looks at the index before it is opened. One that reads is left alone, and files left of an account that is not in
/// it (one whose index line could not be written, or whose removal stopped before its files were gone) are moved
/// aside, so that they are not taken for a lost line later. One whose last record does not read is cut
/// before it only when the account files prove what it said, and that is then to be written again: an account's file is
/// written before its index line (two-step sign-in, its cars, a password it needed), so a lost line of those is one
/// account whose files say something else than the index does, and a line that says so is exactly as long as what was
/// lost (each start sets the index right by the files, [`follow_the_files`], so an older difference is not taken for
/// it). A last record cut short is a change that was never said to be done: it is cut off, a copy kept and told, while
/// each account in the index has its file and each file its account. Anything else (an account added or removed, a role,
/// a design, damage in the middle, an index that is gone or holds nobody while there are account files) can't be known
/// and is an error: the server must not start on a guess, nor think that nobody has an account yet.
///
/// `first_setup_cut`: whether everything else shows that nobody ever had an account, asked when the one file there is
/// is that of the first account (a crash between writing it and its index line).
pub(crate) fn mend_index(
    vault: &Vault,
    files: &Files,
    path: &Path,
    now: u64,
    first_setup_cut: impl FnOnce() -> bool,
) -> Result<Found> {
    let as_it_is = || Ok(Found::Kept { unlisted: Vec::new() });
    let mut good = Replay::new();
    let (found, torn) = journal::examine(vault, path, INDEX, |l| good.take(l))?;
    let refused = |what: &str| {
        corrupt(format!(
            "{}, the list of accounts, {what}. The server does not start without all of it: an account, a role or a \
             limit could be lost without a word. Nothing was changed. Stop Sentry Mate, put the whole accounts folder \
             back from a backup and start it again; do not delete the file (docs/install.md, \"The list of accounts or \
             of signed-in devices is damaged\")",
            path.display()
        ))
    };
    let cut = |end: u64| {
        journal::cut_tail(path, end, now).map_err(|e| {
            corrupt(format!(
                "{}, the list of accounts, is damaged at its end, and no copy of it could be kept before mending it \
                 ({e}). Make room on the disk and start Sentry Mate again",
                path.display()
            ))
        })
    };
    let (end, lost) = match found {
        Condition::Whole | Condition::Empty | Condition::Short { .. } if good.by_id.is_empty() => {
            let ids = files.ids()?;
            if ids.is_empty() || (ids == [1] && first_setup_cut()) {
                return as_it_is();
            }
            return Err(refused("is missing or empty, though there are accounts"));
        }
        // (only where every line was read: else a file with no account is what shows that one was lost)
        Condition::Whole if !torn && !good.unread => {
            return Ok(Found::Kept { unlisted: files.unlisted_aside(&good.by_id, now) });
        }
        Condition::Whole | Condition::Empty => return as_it_is(),
        // (too short for a whole line with a damaged length: an append that never ended, cut off as it is opened)
        Condition::Short { room, .. } if room < line_len(&IndexEvent::Remove { id: 1 })? => return as_it_is(),
        Condition::Short { .. } if !same_accounts(files, &good)? => {
            return Err(refused("is damaged at its end, and does not hold the same accounts as there are files of"));
        }
        Condition::Short { end, .. } => {
            return Ok(Found::Cut(Mended { account: None, still_limited: false, kept: cut(end)? }));
        }
        Condition::Header => return Err(refused("is damaged at its start")),
        Condition::Middle => return Err(refused("is damaged in the middle, which a power cut does not do")),
        Condition::Tail { end, plain, .. } => (end, plain),
    };
    let proven = match lost {
        Some(lost) => proven_line(files, &good, lost, torn)?,
        None => None,
    };
    let Some((account, still_limited)) = proven else {
        return Err(refused("is damaged at its end, and the account files do not prove what the damaged part said"));
    };
    Ok(Found::Cut(Mended { account: Some(account), still_limited, kept: cut(end)? }))
}

/// Whether the index has the accounts that have a file, and no other.
fn same_accounts(files: &Files, index: &Replay) -> Result<bool> {
    let ids = files.ids()?;
    Ok(ids.len() == index.by_id.len() && ids.iter().all(|id| index.by_id.contains_key(id)))
}

/// The account a lost index line of `lost` bytes was about, as its files have it ([`mend_index`]). `torn`: a cut line
/// comes before it, so it started with a newline.
///
/// An account whose cars file is missing is no difference by itself, as each start leaves it so. Where nothing else
/// differs, a lost line as long as one that gives such an account every car is taken for that one (versions that
/// deleted the file then left this). A missing file proves no such right, so the account comes back as the index has
/// it, limited, and `true` says so.
fn proven_line(files: &Files, good: &Replay, lost: u64, torn: bool) -> Result<Option<(Summary, bool)>> {
    if !same_accounts(files, good)? {
        return Ok(None);
    }
    let as_long = |s: &Summary| -> Result<bool> {
        let line = line_len(&IndexEvent::Put(s.clone()))?;
        Ok(lost == line + u64::from(torn))
    };
    let (mut changed, mut still_limited) = (None, None);
    for s in good.by_id.values() {
        let l = match files.load(s.id, s.cars) {
            Ok(Some(l)) => l,
            Ok(None) => return Ok(None),
            Err(e) if e.is_damage() => return Ok(None),
            Err(e) => return Err(e),
        };
        let now = s.as_its_files_say(&l);
        if now != *s && changed.replace(now).is_some() {
            return Ok(None);
        }
        if l.cars == Cars::Missing && as_long(&Summary { cars: None, ..s.clone() })? {
            still_limited = Some(s.clone());
        }
    }
    match changed {
        Some(s) => Ok(as_long(&s)?.then_some((s, false))),
        None => Ok(still_limited.map(|s| (s, true))),
    }
}

/// Sets the index right by the accounts' own files, which are written first: a crash or a failed write in between leaves
/// them apart, and [`mend_index`] takes a difference for the line that was lost. An account whose files can't be read is
/// left as it is, and one whose cars file is missing stays limited: the index is then all that says so.
pub(crate) fn follow_the_files(index: &mut Index, files: &Files, vault: &Vault) -> Result<()> {
    let mut all: Vec<Summary> = index.by_id.values().cloned().collect();
    all.sort_by_key(|s| s.id);
    for s in all {
        let Ok(Some(l)) = files.load(s.id, s.cars) else { continue };
        let now = s.as_its_files_say(&l);
        if now != s {
            index.put(vault, now)?;
        }
    }
    Ok(())
}

/// Takes `car` out of every account's list of cars, with nothing open on the folder ([`crate::forget_car`]). How many
/// lists had it.
///
/// Each account's file is written and then its index line at once, one account after the other: [`mend_index`] takes one
/// account whose file says something else than the index for a line that was lost, never two. So an index that would
/// have to be mended first is refused, and nothing is changed.
pub(crate) fn forget_car(dir: &Path, vault: &Arc<Vault>, car: model::CarId) -> Result<usize> {
    let path = dir.join("index.journal");
    if !path.try_exists()? {
        return Ok(0);
    }
    let (found, _) = journal::examine(vault, &path, INDEX, |_| {})?;
    if matches!(found, Condition::Empty) {
        return Ok(0);
    }
    if !matches!(found, Condition::Whole) {
        return Err(corrupt(format!(
            "{}, the list of accounts, is damaged: nothing in it was changed",
            path.display()
        )));
    }
    let files = Files::new(dir.to_path_buf(), vault.clone());
    let mut index = Index::open(vault, &path)?;
    let mut all: Vec<Summary> = index.by_id.values().cloned().collect();
    all.sort_by_key(|s| s.id);
    let mut had = 0;
    for s in all {
        let set = match files.load_cars(s.id, s.cars) {
            Ok(Cars::Known(CarAccess::Only(set))) => set,
            // every car, or a list that is gone: neither names a car
            Ok(_) => continue,
            // a list that does not read names no car to anyone, and a new one would have to guess the others
            Err(e) if e.is_damage() || matches!(e, Error::Corrupt(_)) => continue,
            Err(e) => return Err(e),
        };
        let left: Vec<model::CarId> = set.iter().copied().filter(|c| *c != car).collect();
        // (an empty list is no car at all, never every car)
        let left = CarAccess::from_list(Some(left));
        if set.contains(&car) {
            files.save_cars(s.id, &left, s.cars)?;
            had += 1;
        }
        // (also what a stop between an earlier file and its line left)
        let count = left.count().map(|n| n as u64);
        if count != s.cars {
            index.put(vault, Summary { cars: count, ..s })?;
        }
    }
    Ok(had)
}

pub(crate) struct Index {
    pub by_id: HashMap<AccountId, Summary>,
    pub by_key: BTreeMap<String, AccountId>,
    pub admins: usize,
    pub next_id: AccountId,
    journal: Journal,
}

impl Index {
    pub(crate) fn open(vault: &Vault, path: &Path) -> Result<Index> {
        let mut all = Replay::new();
        let journal = Journal::open(vault, path, INDEX, |line| all.take(line))?;
        let Replay { by_id, next_id, .. } = all;
        let by_key = by_id.values().map(|s| (s.key.clone(), s.id)).collect();
        let admins = by_id.values().filter(|s| s.role == Role::Admin).count();
        Ok(Index { by_id, by_key, admins, next_id, journal })
    }

    pub(crate) fn find(&self, key: &str) -> Option<&Summary> {
        self.by_key.get(key).and_then(|id| self.by_id.get(id))
    }

    /// Refuses a change of `s` (as it is now) that would leave no admin, or none who sees every car: whether it stays
    /// an admin and sees every car after it (neither: it is removed). One whose password is still needed can't sign
    /// in, so it is not counted as the one who stays. Asked under the same index lock the change is then made under.
    pub(crate) fn admins_stay(&self, s: &Summary, admin: bool, every_car: bool) -> Result<()> {
        if s.role == Role::Admin && !admin && self.admins <= 1 {
            return Err(Error::LastAdmin);
        }
        let full = |x: &Summary| x.role == Role::Admin && x.cars.is_none();
        if full(s)
            && !(admin && every_car)
            && !self.by_id.values().any(|x| x.id != s.id && full(x) && !x.password_needed)
        {
            return Err(Error::LastFullAdmin);
        }
        Ok(())
    }

    fn compact_if_due(&mut self, vault: &Vault) -> Result<()> {
        if !self.journal.wants_compaction(self.by_id.len()) {
            return Ok(());
        }
        let mut all = vec![IndexEvent::Next { id: self.next_id }];
        all.extend(self.by_id.values().cloned().map(IndexEvent::Put));
        self.journal.rewrite(vault, &all)
    }

    /// Adds or changes an account (written before it is taken in).
    pub(crate) fn put(&mut self, vault: &Vault, s: Summary) -> Result<()> {
        let mut events = Vec::with_capacity(2);
        if s.id >= self.next_id {
            events.push(IndexEvent::Next { id: s.id + 1 });
        }
        events.push(IndexEvent::Put(s.clone()));
        self.journal.append(vault, &events)?;
        self.next_id = self.next_id.max(s.id + 1);
        if let Some(old) = self.by_id.get(&s.id) {
            if old.role == Role::Admin {
                self.admins -= 1;
            }
            if old.key != s.key {
                self.by_key.remove(&old.key);
            }
        }
        if s.role == Role::Admin {
            self.admins += 1;
        }
        self.by_key.insert(s.key.clone(), s.id);
        self.by_id.insert(s.id, s);
        self.compact_if_due(vault)
    }

    pub(crate) fn remove(&mut self, vault: &Vault, id: AccountId) -> Result<()> {
        if !self.by_id.contains_key(&id) {
            return Ok(());
        }
        self.journal.append(vault, &[IndexEvent::Remove { id }])?;
        if let Some(old) = self.by_id.remove(&id) {
            self.by_key.remove(&old.key);
            if old.role == Role::Admin {
                self.admins -= 1;
            }
        }
        self.compact_if_due(vault)
    }
}

/// An account's two-step secret, once it is on.
#[derive(Clone, serde::Serialize, serde::Deserialize, Zeroize)]
pub(crate) struct TotpState {
    /// Base32, as the phone was given it.
    pub secret: String,
    /// The last step a code was accepted for: that one and those before it are never accepted again.
    pub last_step: u64,
    pub since_ms: u64,
}

/// A two-step setup waiting for its first code.
#[derive(Clone, serde::Serialize, serde::Deserialize, Zeroize)]
pub(crate) struct TotpSetup {
    pub secret: String,
    pub started_ms: u64,
}

/// An account's secrets (`account-<id>.sealed`); wiped from memory when dropped.
#[derive(Clone, serde::Serialize, serde::Deserialize, Zeroize, ZeroizeOnDrop)]
pub(crate) struct Secrets {
    /// Argon2id PHC string.
    pub password: String,
    pub password_changed_ms: u64,
    pub totp: Option<TotpState>,
    pub totp_setup: Option<TotpSetup>,
    /// Hex; recovery code hashes are salted with it.
    pub recovery_salt: String,
    /// SHA-256 (hex) of each unused recovery code.
    pub recovery: Vec<String>,
}

/// What an account's cars file says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cars {
    Known(CarAccess),
    /// The index says that the account is limited, but the file is not there: which cars is not known.
    Missing,
}

impl Cars {
    /// The cars the account may see: none while they are not known.
    pub(crate) fn access(&self) -> CarAccess {
        match self {
            Cars::Known(c) => c.clone(),
            Cars::Missing => CarAccess::from_list(Some(Vec::new())),
        }
    }

    /// The count for the index (`None`: all cars), which stays as `listed` there while the cars are not known.
    pub(crate) fn count(&self, listed: Option<u64>) -> Option<u64> {
        match self {
            Cars::Known(c) => c.count().map(|n| n as u64),
            Cars::Missing => listed,
        }
    }
}

/// An account as loaded: its secrets and its cars.
pub(crate) struct Loaded {
    pub secrets: Secrets,
    pub cars: Cars,
}

pub(crate) enum SlotState {
    Unloaded,
    Loaded(Loaded),
    /// Removed: nothing may be written for it any more.
    Gone,
}

/// One account's place in the cache, with its lock.
pub(crate) struct Slot {
    pub state: Mutex<SlotState>,
}

/// The account a file of the accounts folder is of: `<kind><id>.sealed`.
fn id_in(name: &str, kind: &str) -> Option<AccountId> {
    name.strip_prefix(kind)?.strip_suffix(".sealed")?.parse().ok()
}

/// The per-account files.
pub(crate) struct Files {
    dir: PathBuf,
    vault: Arc<Vault>,
}

impl Files {
    pub(crate) fn new(dir: PathBuf, vault: Arc<Vault>) -> Files {
        Files { dir, vault }
    }

    fn secrets_path(&self, id: AccountId) -> PathBuf {
        self.dir.join(format!("account-{id}.sealed"))
    }

    fn cars_path(&self, id: AccountId) -> PathBuf {
        self.dir.join(format!("cars-{id}.sealed"))
    }

    /// The accounts that have a file here.
    fn ids(&self) -> Result<Vec<AccountId>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(&self.dir)? {
            let name = e?.file_name();
            out.extend(name.to_str().and_then(|n| id_in(n, "account-")));
        }
        Ok(out)
    }

    /// Moves the files of accounts that are not `listed` aside, never deleting one (an index that reads whole may still
    /// be an older copy, and the file then the only one). Their new names; what can't be moved is tried again by the
    /// next start.
    fn unlisted_aside(&self, listed: &HashMap<AccountId, Summary>, now: u64) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut names: Vec<String> = dir
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| {
                let id = id_in(n, "account-").or_else(|| id_in(n, "cars-"));
                id.is_some_and(|id| !listed.contains_key(&id))
            })
            .collect();
        names.sort();
        names
            .iter()
            .filter_map(|n| journal::move_aside(&self.dir.join(n), UNLISTED, now).ok())
            .filter_map(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .collect()
    }

    /// The accounts that have a cars file here.
    pub(crate) fn with_cars_file(&self) -> Result<HashSet<AccountId>> {
        let mut out = HashSet::new();
        for e in std::fs::read_dir(&self.dir)? {
            let name = e?.file_name();
            out.extend(name.to_str().and_then(|n| id_in(n, "cars-")));
        }
        Ok(out)
    }

    /// The account's files, or `None` if it has none (removed, or never was). `listed`: how many cars the index says it
    /// is limited to ([`Files::load_cars`]).
    pub(crate) fn load(&self, id: AccountId, listed: Option<u64>) -> Result<Option<Loaded>> {
        let Some(raw) = self.vault.read_file(&self.secrets_path(id), &format!("accounts/{id}"))? else {
            return Ok(None);
        };
        let secrets: Secrets = serde_json::from_slice(&raw).map_err(corrupt)?;
        Ok(Some(Loaded { secrets, cars: self.load_cars(id, listed)? }))
    }

    /// The account's cars. No file is every car only where the index does not say that the account is limited
    /// (`listed`, its count there): no file is ever deleted to give an account every car.
    pub(crate) fn load_cars(&self, id: AccountId, listed: Option<u64>) -> Result<Cars> {
        Ok(match self.vault.read_file(&self.cars_path(id), &format!("accounts/{id}/cars"))? {
            None if listed.is_some() => Cars::Missing,
            None => Cars::Known(CarAccess::All),
            Some(raw) => Cars::Known(CarAccess::from_list(serde_json::from_slice(&raw).map_err(corrupt)?)),
        })
    }

    pub(crate) fn save_secrets(&self, id: AccountId, s: &Secrets) -> Result<()> {
        let plain = zeroize::Zeroizing::new(serde_json::to_vec(s).map_err(corrupt)?);
        Ok(self.vault.write_file(&self.secrets_path(id), &format!("accounts/{id}"), &plain)?)
    }

    /// Writes the account's cars, every car as `null`. An account that sees every car, and that the index did not say
    /// was limited (`listed`, its count there so far), gets no file unless it has one.
    pub(crate) fn save_cars(&self, id: AccountId, cars: &CarAccess, listed: Option<u64>) -> Result<()> {
        let path = self.cars_path(id);
        let list = cars.to_list();
        if list.is_none() && listed.is_none() && !path.try_exists()? {
            return Ok(());
        }
        let plain = serde_json::to_vec(&list).map_err(corrupt)?;
        Ok(self.vault.write_file(&path, &format!("accounts/{id}/cars"), &plain)?)
    }

    pub(crate) fn delete(&self, id: AccountId) -> Result<()> {
        remove_if_there(&self.secrets_path(id))?;
        remove_if_there(&self.cars_path(id))
    }
}

pub(crate) fn remove_if_there(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// The recently used accounts (least recently used dropped first, never one in use).
pub(crate) struct Cache {
    cap: usize,
    tick: u64,
    map: HashMap<AccountId, (Arc<Slot>, u64)>,
    order: BTreeMap<u64, AccountId>,
}

impl Cache {
    pub(crate) fn new(cap: usize) -> Cache {
        Cache { cap: cap.max(1), tick: 0, map: HashMap::new(), order: BTreeMap::new() }
    }

    /// The account's slot (a new, unloaded one if it isn't cached).
    pub(crate) fn get(&mut self, id: AccountId) -> Arc<Slot> {
        self.tick += 1;
        let tick = self.tick;
        if let Some((slot, used)) = self.map.get_mut(&id) {
            self.order.remove(used);
            *used = tick;
            self.order.insert(tick, id);
            return slot.clone();
        }
        let slot = Arc::new(Slot { state: Mutex::new(SlotState::Unloaded) });
        self.map.insert(id, (slot.clone(), tick));
        self.order.insert(tick, id);
        if self.map.len() > self.cap {
            self.evict();
        }
        slot
    }

    fn evict(&mut self) {
        // the oldest that nobody holds (only the cache has it)
        let mut victims = Vec::new();
        let mut over = self.map.len() - self.cap;
        for (&t, id) in &self.order {
            if over == 0 {
                break;
            }
            if self.map.get(id).is_some_and(|(s, _)| Arc::strong_count(s) == 1) {
                victims.push((t, *id));
                over -= 1;
            }
        }
        for (t, id) in victims {
            self.order.remove(&t);
            self.map.remove(&id);
        }
    }

    /// Forgets an account (removed).
    pub(crate) fn forget(&mut self, id: AccountId) {
        if let Some((_, t)) = self.map.remove(&id) {
            self.order.remove(&t);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;

    #[test]
    fn the_cache_is_bounded_and_never_drops_a_slot_in_use() {
        let mut c = Cache::new(8);
        let held = c.get(1);
        for id in 2..1000 {
            let _ = c.get(id);
            assert!(c.len() <= 9, "{}", c.len());
        }
        // the slot in use is still the cached one: one lock per account
        assert!(Arc::ptr_eq(&held, &c.get(1)));
        // recently used ones stay
        let _ = c.get(500);
        for id in 1000..1006 {
            let _ = c.get(id);
        }
        assert!(c.map.contains_key(&500));
        c.forget(1);
        assert!(!Arc::ptr_eq(&held, &c.get(1)));
    }

    #[test]
    fn a_line_that_says_nothing_known_leaves_the_files_of_unlisted_accounts() {
        let (_t, data, v) = crate::journal::tests::vault();
        let v = Arc::new(v);
        let path = data.join("index.journal");
        let files = Files::new(data.clone(), v.clone());
        let mut idx = Index::open(&v, &path).unwrap();
        let owner = Summary {
            id: 1,
            name: "Owner".into(),
            key: "owner".into(),
            role: Role::Admin,
            two_step: false,
            ui_pack: None,
            cars: None,
            created_ms: 0,
            password_needed: false,
        };
        idx.put(&v, owner).unwrap();
        // (what a newer version might write of an account)
        idx.journal.append(&v, &[serde_json::json!({ "e": "made-up", "id": 9 })]).unwrap();
        drop(idx);
        let stray = data.join("account-9.sealed");
        std::fs::write(&stray, "made up").unwrap();
        let found = mend_index(&v, &files, &path, 5, || false).unwrap();
        assert!(matches!(found, Found::Kept { unlisted } if unlisted.is_empty()));
        assert!(stray.exists());
    }

    #[test]
    fn the_index_survives_reopening_and_compacts() {
        let (_t, data, v) = crate::journal::tests::vault();
        let path = data.join("index.journal");
        let mut idx = Index::open(&v, &path).unwrap();
        let s = |id: AccountId, role| Summary {
            id,
            name: format!("Person{id}"),
            key: format!("person{id}"),
            role,
            two_step: false,
            ui_pack: None,
            cars: None,
            created_ms: 0,
            password_needed: false,
        };
        idx.put(&v, s(1, Role::Admin)).unwrap();
        idx.put(&v, s(2, Role::WatchOnly)).unwrap();
        idx.put(&v, s(3, Role::Admin)).unwrap();
        idx.remove(&v, 3).unwrap();
        // many changes to one account: the journal is compacted, not grown for ever
        for i in 0..3000u64 {
            let mut p = s(2, Role::WatchOnly);
            p.cars = Some(i);
            idx.put(&v, p).unwrap();
        }
        assert!(idx.journal.lines() < 1100, "{}", idx.journal.lines());
        drop(idx);
        let idx = Index::open(&v, &path).unwrap();
        assert_eq!(idx.by_id.len(), 2);
        assert_eq!(idx.admins, 1);
        assert_eq!(idx.next_id, 4, "a removed account's id is never given again");
        assert_eq!(idx.find("person2").unwrap().cars, Some(2999));
        assert!(idx.find("person3").is_none());
    }
}
