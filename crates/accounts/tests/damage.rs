//! What a power cut or a disk fault leaves of the audit log, the sessions and the list of accounts: a last record or a
//! header of full length with other contents. Signing in goes on where nothing is lost by it, and nothing is lost
//! without a word where it would be.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use accounts::{Accounts, Audit, Error, Hashing, NewAccount, Options, Role, SignIn};
use common::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use vault::records::HEADER;

/// Where each record of a records file starts, and where the last ends.
fn records(path: &Path) -> Vec<usize> {
    let b = std::fs::read(path).unwrap();
    let mut at = vec![HEADER];
    while let Some(l) = b.get(at[at.len() - 1]..at[at.len() - 1] + 4) {
        at.push(at[at.len() - 1] + 4 + u32::from_be_bytes(l.try_into().unwrap()) as usize);
    }
    assert_eq!(at.last(), Some(&b.len()));
    at
}

fn change(path: &Path, f: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut b = std::fs::read(path).unwrap();
    f(&mut b);
    std::fs::write(path, &b).unwrap();
    b
}

/// Damages the contents of record `i` (negative: from the end). The file as it is then.
fn damage(path: &Path, i: isize) -> Vec<u8> {
    let at = records(path);
    let i = if i < 0 { at.len() - 1 - i.unsigned_abs() } else { i as usize };
    change(path, |b| b[at[i] + 40] ^= 1)
}

/// Damages the contents of the last record, and its length: it now says more than what is left of the file, as that of a
/// record cut short does.
fn lengthen(path: &Path) -> Vec<u8> {
    let at = records(path);
    let last = at[at.len() - 2];
    change(path, |b| {
        b[last + 2] = 7;
        b[last + 40] ^= 1;
    })
}

fn zero_the_last(path: &Path) -> Vec<u8> {
    let at = records(path);
    change(path, |b| b[at[at.len() - 2]..].fill(0))
}

fn file(env: &Env, name: &str) -> PathBuf {
    env.data.join("accounts").join(name)
}

/// The files kept aside in the accounts folder, with their bytes.
fn kept(env: &Env) -> Vec<(String, Vec<u8>)> {
    let all = env.acc.kept_aside().unwrap();
    all.into_iter().map(|k| (k.file.clone(), std::fs::read(env.data.join(&k.file)).unwrap())).collect()
}

/// Opens the accounts as a start does; the error in words when it does not.
fn start(env: &Env) -> Result<Accounts, String> {
    let t = env.time.clone();
    let clock: accounts::Clock = Arc::new(move || t.load(Ordering::SeqCst));
    let audit = Arc::new(Audit::open(env.data.join("audit"), env.vault.clone(), clock.clone()).unwrap());
    let options = Options { hashing: Hashing::FAST_FOR_TESTS, clock, ..Options::default() };
    Accounts::open(env.data.join("accounts"), env.vault.clone(), audit, options).map_err(|e| e.to_string())
}

fn signed_in(acc: &Accounts, token: &str) -> bool {
    match acc.authenticate(token, &client(HOME)) {
        Ok(_) => true,
        Err(Error::NotSignedIn) => false,
        Err(e) => panic!("{e}"),
    }
}

// ---- the audit log

#[test]
fn a_damaged_part_of_the_audit_log_keeps_nobody_out() {
    type Damage = fn(&Path) -> Vec<u8>;
    // (how it is damaged, what is said of it, how many of the five entries still read)
    let ways: [(&str, Damage, &str, usize); 6] = [
        ("the last record", |p| damage(p, -1), "its end does not read", 4),
        ("the last record and its length", lengthen, "its last entry is cut short", 4),
        ("zeros at the end", |p| change(p, |b| b.resize(b.len() + 150, 0)), "its end does not read", 5),
        ("a record in the middle", |p| damage(p, 1), "an entry before its end does not read", 4),
        ("the header", |p| change(p, |b| b[..HEADER].fill(0)), "its start is not that of a file of this server", 0),
        ("the file's id", |p| change(p, |b| b[HEADER - 1] ^= 1), "its end does not read", 0),
    ];
    for (way, damaged, why, left) in ways {
        let mut env = Env::new();
        env.owner();
        for _ in 0..3 {
            env.sign_in("owner", OWNER_PASSWORD, HOME);
        }
        assert_eq!(env.audit.list(100, None).unwrap().entries.len(), 5, "{way}");
        let first = env.data.join("audit/2026-11.0001.log");
        let bytes = damaged(&first);
        env.reopen();
        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        env.audit.on_damage(move |d| t.lock().unwrap().push(d.clone()));

        // signing in works at once, and is written in the next part
        env.sign_in("owner", OWNER_PASSWORD, HOME);
        env.sign_in("owner", OWNER_PASSWORD, HOME);
        assert!(env.data.join("audit/2026-11.0002.log").exists(), "{way}");
        assert!(!env.data.join("audit/2026-11.0003.log").exists(), "{way}");
        assert_eq!(std::fs::read(&first).unwrap(), bytes, "{way}: the damaged part was changed");
        // what reads is listed, a page at a time too
        let all = env.audit.list(100, None).unwrap().entries;
        assert_eq!(all.len(), 2 + left, "{way}");
        let (mut paged, mut next): (Vec<accounts::Entry>, Option<String>) = (Vec::new(), None);
        loop {
            let p = env.audit.list(2, next.as_deref()).unwrap();
            paged.extend(p.entries);
            next = p.next;
            if next.is_none() {
                break;
            }
        }
        assert_eq!(paged, all, "{way}");
        // told once, and by every later start
        let said = env.audit.damaged().unwrap();
        assert_eq!((said.len(), said[0].file.as_str(), said[0].why), (1, "audit/2026-11.0001.log", why), "{way}");
        assert_eq!(*told.lock().unwrap(), said, "{way}");
        env.reopen();
        assert_eq!(env.audit.damaged().unwrap(), said, "{way}: after a restart");
        env.sign_in("owner", OWNER_PASSWORD, HOME);
        assert!(!env.data.join("audit/2026-11.0003.log").exists(), "{way}: it carries on in the second part");
    }
}

#[test]
fn an_audit_log_that_can_not_be_written_still_lets_nobody_in() {
    let mut env = Env::new();
    env.owner();
    // (a folder where the newest part should be: it can be neither read nor written, whoever runs the test)
    std::fs::create_dir(env.data.join("audit/2026-11.0002.log")).unwrap();
    env.reopen();
    let r = env.acc.sign_in("owner", OWNER_PASSWORD, &client(HOME));
    assert!(matches!(r, Err(Error::Io(_) | Error::Vault(vault::Error::Io(_)))));
    assert!(!matches!(env.audit.damaged(), Ok(d) if !d.is_empty()), "a disk that does not answer is not damage");
}

#[test]
fn a_part_the_disk_does_not_give_hides_no_damaged_one() {
    let env = Env::new();
    // (a folder in the place of a newer part: it can't be read as a file)
    std::fs::create_dir(env.data.join("audit/2026-10.0001.log")).unwrap();
    assert!(env.audit.damaged().is_err(), "an error while no damaged part is known");
    std::fs::write(env.data.join("audit/2020-01.0001.log"), "made up, and long enough for a header").unwrap();
    for _ in 0..2 {
        let said = env.audit.damaged().unwrap();
        assert_eq!((said.len(), said[0].file.as_str()), (1, "audit/2020-01.0001.log"));
    }
}

// ---- the sessions

#[test]
fn sessions_damaged_at_the_end_keep_those_before_when_no_end_can_be_lost() {
    let mut env = Env::new();
    let (first, _) = env.owner();
    let (ended, _) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.acc.sign_out(&ended.token, &client(HOME)).unwrap();
    let (last, _) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    let bytes = damage(&file(&env, "sessions.journal"), -1);
    env.reopen();
    assert!(signed_in(&env.acc, &first.token));
    assert!(!signed_in(&env.acc, &ended.token), "a session that was ended came back");
    assert!(!signed_in(&env.acc, &last.token));
    let kept = kept(&env);
    assert_eq!((kept.len(), &kept[0].1), (1, &bytes), "the damaged file is kept as it was");
    assert!(kept[0].0.starts_with("accounts/sessions.journal.damaged-"), "{}", kept[0].0);
    assert_eq!(env.acc.mended().len(), 1);
    // it goes on from there, and the next start finds nothing wrong
    let (again, _) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.reopen();
    assert!(signed_in(&env.acc, &first.token) && signed_in(&env.acc, &again.token));
    assert!(env.acc.mended().is_empty());
    assert_eq!(env.acc.kept_aside().unwrap().len(), 1, "kept until the owner deletes it");
}

#[test]
fn a_session_line_cut_too_short_to_be_an_end_signs_nobody_out() {
    let mut env = Env::new();
    let (first, _) = env.owner();
    let (last, _) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    let path = file(&env, "sessions.journal");
    let at = records(&path);
    change(&path, |b| b.truncate(at[at.len() - 2] + 100));
    env.reopen();
    assert!(signed_in(&env.acc, &first.token) && !signed_in(&env.acc, &last.token));
    assert!(env.acc.mended().is_empty() && env.acc.kept_aside().unwrap().is_empty());
}

#[test]
fn a_lost_session_line_whose_length_is_lost_too_ends_them_all() {
    type Damage = fn(&Path) -> Vec<u8>;
    // (it was a sign-in, but nothing says so for sure: ends could be in it)
    let ways: [(&str, Damage); 2] = [("zeros", zero_the_last), ("its contents and its length", lengthen)];
    for (way, damaged) in ways {
        let mut env = Env::new();
        let (first, _) = env.owner();
        env.sign_in("owner", OWNER_PASSWORD, HOME);
        let bytes = damaged(&file(&env, "sessions.journal"));
        env.reopen();
        assert!(!signed_in(&env.acc, &first.token), "{way}");
        assert_eq!(env.acc.live_sessions(), 0, "{way}");
        assert_eq!(kept(&env)[0].1, bytes, "{way}");
    }
}

#[test]
fn a_lost_line_that_may_have_ended_a_session_ends_them_all() {
    type Damage = fn(&Path) -> Vec<u8>;
    let ways: [(&str, Damage); 5] = [
        ("the end's contents", |p| damage(p, -1)),
        ("its contents and its length", lengthen),
        ("zeros", zero_the_last),
        ("the last two records", |p| {
            let at = records(p);
            change(p, |b| b[at[at.len() - 3]..].fill(0))
        }),
        ("the header", |p| change(p, |b| b[..HEADER].fill(0))),
    ];
    for (way, damaged) in ways {
        let mut env = Env::new();
        let (first, _) = env.owner();
        let (ended, _) = env.sign_in("owner", OWNER_PASSWORD, HOME);
        env.acc.sign_out(&ended.token, &client(HOME)).unwrap();
        let bytes = damaged(&file(&env, "sessions.journal"));
        env.reopen();
        assert!(!signed_in(&env.acc, &ended.token), "{way}: a session that was ended came back");
        assert!(!signed_in(&env.acc, &first.token), "{way}");
        assert_eq!(env.acc.live_sessions(), 0, "{way}");
        assert_eq!(kept(&env)[0].1, bytes, "{way}");
        let (again, _) = env.sign_in("owner", OWNER_PASSWORD, HOME);
        env.reopen();
        assert!(signed_in(&env.acc, &again.token), "{way}");
    }
}

#[test]
fn sessions_damaged_in_the_middle_are_an_error() {
    let env = Env::new();
    env.owner();
    env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.sign_in("owner", OWNER_PASSWORD, HOME);
    let path = file(&env, "sessions.journal");
    let bytes = damage(&path, 1);
    let e = start(&env).err().expect("the server started");
    assert!(e.contains("sessions.journal") && e.contains("in the middle"), "{e}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    // what it says to do
    std::fs::remove_file(&path).unwrap();
    assert!(matches!(start(&env).unwrap().sign_in("owner", OWNER_PASSWORD, &client(HOME)), Ok(SignIn::Done(_))));
}

// ---- the list of accounts

/// The owner, and a second account that sees car 1.
fn two(env: &Env) -> (accounts::SignedIn, accounts::AccountId) {
    let (_, owner) = env.owner();
    let n = NewAccount { name: "kid", password: "young ones passphrase", role: Role::WatchOnly, cars: Some(vec![1]) };
    let kid = env.acc.create_account(&owner, OWNER_PASSWORD, n).unwrap().id;
    (owner, kid)
}

#[test]
fn a_lost_line_the_account_files_prove_is_written_again() {
    // two-step sign-in turned on
    let mut env = Env::new();
    let (_, kid) = two(&env);
    let (_, me) = env.sign_in("kid", "young ones passphrase", HOME);
    let secret = env.acc.start_two_step(&me).unwrap().secret.to_string();
    env.acc.confirm_two_step(&me, "young ones passphrase", &code_at(&secret, env.now())).unwrap();
    let bytes = damage(&file(&env, "index.journal"), -1);
    env.reopen();
    assert!(env.acc.account(kid).unwrap().two_step, "two-step sign-in is off again");
    let r = env.acc.sign_in("kid", "young ones passphrase", &client(HOME));
    assert!(matches!(r, Ok(SignIn::NeedCode { .. })));
    let kept = kept(&env);
    assert_eq!((kept.len(), &kept[0].1), (1, &bytes));
    assert!(kept[0].0.starts_with("accounts/index.journal.damaged-"));
    assert_eq!((env.acc.count(), env.acc.mended().len()), (2, 1));
    env.reopen();
    assert!(env.acc.mended().is_empty() && env.acc.account(kid).unwrap().two_step);

    // its cars changed, all of the line zeros
    let mut env = Env::new();
    let (owner, kid) = two(&env);
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, None).unwrap();
    zero_the_last(&file(&env, "index.journal"));
    env.reopen();
    assert_eq!(env.acc.account(kid).unwrap().cars, None);
    assert_eq!(env.acc.count(), 2);
}

#[test]
fn a_list_of_accounts_that_can_not_be_known_whole_is_refused_and_left_as_it_is() {
    type Change = fn(&Env, &accounts::SignedIn, accounts::AccountId);
    type Damage = fn(&Path) -> Vec<u8>;
    let last: Damage = |p| damage(p, -1);
    let nothing: Change = |_, _, _| ();
    let ways: [(&str, Change, Damage); 8] = [
        ("an account made", nothing, last),
        ("a role", |env, by, kid| env.acc.set_role(by, OWNER_PASSWORD, kid, Role::Admin).unwrap(), last),
        ("an account removed", |env, by, kid| env.acc.remove_account(by, OWNER_PASSWORD, kid).unwrap(), last),
        ("a design", |env, by, _| env.acc.set_ui_pack(by, Some("plain")).unwrap(), last),
        ("the middle", |env, by, _| env.acc.set_ui_pack(by, Some("plain")).unwrap(), |p| damage(p, 1)),
        ("the header", nothing, |p| change(p, |b| b[..HEADER].fill(0))),
        ("the file's id", nothing, |p| change(p, |b| b[HEADER - 1] ^= 1)),
        ("nothing in it", nothing, |p| change(p, |b| b.clear())),
    ];
    for (way, f, damaged) in ways {
        let env = Env::new();
        let (owner, kid) = two(&env);
        f(&env, &owner, kid);
        let path = file(&env, "index.journal");
        let bytes = damaged(&path);
        for _ in 0..2 {
            let Err(e) = start(&env) else { panic!("{way}: the server started") };
            assert!(e.contains("index.journal") && e.contains("from a backup"), "{way}: {e}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{way}: the file was changed");
        }
        // nor is it set up again when the file is gone
        std::fs::remove_file(&path).unwrap();
        assert!(start(&env).is_err_and(|e| e.contains("index.journal")), "{way}");
        assert!(!path.exists(), "{way}");
        assert!(unlisted(&env).is_empty(), "{way}: an account's file was moved");
    }
}

/// The files of the accounts folder moved aside because no account in the list is theirs.
fn unlisted(env: &Env) -> Vec<String> {
    let dir = std::fs::read_dir(env.data.join("accounts")).unwrap();
    let mut names: Vec<String> = dir.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.retain(|n| n.contains(".unlisted-"));
    names.sort();
    names
}

/// Files left of an account that is not in the list (its index line was never written, or its removal was cut off) are
/// moved aside by the next start, so a line lost later is still mended.
#[test]
fn files_left_of_no_account_do_not_stop_a_later_mending() {
    let left = |env: &mut Env| {
        for f in ["account-9.sealed", "cars-9.sealed"] {
            std::fs::write(file(env, f), format!("made up {f}")).unwrap();
        }
        let at = env.now();
        env.reopen();
        let moved = [format!("account-9.sealed.unlisted-{at}"), format!("cars-9.sealed.unlisted-{at}")];
        assert_eq!(unlisted(env), moved);
        for (new, old) in moved.iter().zip(["account-9.sealed", "cars-9.sealed"]) {
            assert_eq!(std::fs::read(file(env, new)).unwrap(), format!("made up {old}").into_bytes());
            assert!(!file(env, old).exists());
        }
        assert!(env.acc.kept_aside().unwrap().is_empty(), "nothing is damaged");
        assert_eq!((env.acc.count(), env.acc.mended().len()), (2, 1));
        assert!(env.acc.mended()[0].contains(&moved[0]) && env.acc.mended()[0].contains(&moved[1]));
    };

    // the last line's contents lost: the kid's cars
    let mut env = Env::new();
    let (_, kid) = two(&env);
    left(&mut env);
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, Some(vec![1, 2])).unwrap();
    damage(&file(&env, "index.journal"), -1);
    env.reopen();
    assert_eq!(env.acc.account(kid).unwrap().cars, Some(2));
    assert_eq!((env.acc.count(), env.acc.mended().len()), (2, 1));

    // the last line cut short: a role
    let mut env = Env::new();
    let (_, kid) = two(&env);
    left(&mut env);
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.acc.set_role(&owner, OWNER_PASSWORD, kid, Role::Admin).unwrap();
    lengthen(&file(&env, "index.journal"));
    env.reopen();
    assert_eq!(env.acc.account(kid).unwrap().role, Role::WatchOnly);
    assert!(env.acc.mended()[0].contains("look at its role"));
    // moved once: the next start has nothing to say
    env.reopen();
    assert!(env.acc.mended().is_empty());
    assert_eq!(unlisted(&env).len(), 2);
}

/// The one record of a server with one account, cut or damaged: never a server that nobody has set up.
#[test]
fn a_list_that_lost_its_only_account_is_never_set_up_again() {
    type Damage = fn(&Path) -> Vec<u8>;
    let ways: [(&str, Damage); 5] = [
        ("the header alone", |p| change(p, |b| b.truncate(HEADER))),
        ("the length cut", |p| change(p, |b| b.truncate(HEADER + 2))),
        ("the record cut", |p| change(p, |b| b.truncate(HEADER + 30))),
        ("all but its last byte", |p| change(p, |b| b.truncate(b.len() - 1))),
        ("its length and contents", lengthen),
    ];
    for (way, damaged) in ways {
        let env = Env::new();
        env.owner();
        let path = file(&env, "index.journal");
        let bytes = damaged(&path);
        let refused = |what: &str| {
            let Err(e) = start(&env) else { panic!("{way}, {what}: the server started") };
            assert!(e.contains("index.journal") && e.contains("from a backup"), "{way}, {what}: {e}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes, "{way}, {what}: the file was changed");
        };
        refused("as it is");
        // the audit log alone says that there was an account; then nothing says that there was none
        std::fs::remove_file(file(&env, "sessions.journal")).unwrap();
        refused("no sessions");
        std::fs::remove_file(env.data.join("audit/2026-11.0001.log")).unwrap();
        refused("no audit log");
    }
}

#[test]
fn a_first_setup_cut_off_before_its_index_line_can_be_done_again() {
    for cut in [HEADER, HEADER + 30] {
        let mut env = Env::new();
        env.acc.start_setup(&env.keys.join("SETUP-CODE.txt")).unwrap();
        std::fs::write(file(&env, "account-1.sealed"), "made up").unwrap();
        // (the line's first bytes: a length, and some of what follows)
        change(&file(&env, "index.journal"), |b| {
            b.extend_from_slice(&300u32.to_be_bytes());
            b.resize(HEADER + 40, 5);
            b.truncate(cut);
        });
        env.reopen();
        assert!(env.acc.needs_setup());
        env.owner();
        env.reopen();
        assert_eq!(env.acc.count(), 1);
        env.sign_in("owner", OWNER_PASSWORD, HOME);
    }
}

#[test]
fn an_index_line_cut_short_is_left_out_and_told_while_the_accounts_are_all_there() {
    // a role
    let mut env = Env::new();
    let (owner, kid) = two(&env);
    env.acc.set_role(&owner, OWNER_PASSWORD, kid, Role::Admin).unwrap();
    let bytes = lengthen(&file(&env, "index.journal"));
    env.reopen();
    assert_eq!(env.acc.account(kid).unwrap().role, Role::WatchOnly);
    assert_eq!((env.acc.count(), env.acc.mended().len()), (2, 1));
    assert!(env.acc.mended()[0].contains("look at its role"));
    assert_eq!(kept(&env)[0].1, bytes);
    env.reopen();
    assert!(env.acc.mended().is_empty());

    // an account made, and one removed
    for remove in [false, true] {
        let env = Env::new();
        let (owner, kid) = two(&env);
        if remove {
            env.acc.remove_account(&owner, OWNER_PASSWORD, kid).unwrap();
        }
        let path = file(&env, "index.journal");
        let bytes = lengthen(&path);
        let Err(e) = start(&env) else { panic!("removed {remove}: the server started") };
        assert!(e.contains("index.journal") && e.contains("from a backup"), "removed {remove}: {e}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "removed {remove}");
        assert!(unlisted(&env).is_empty(), "removed {remove}: an account's file was moved");
    }
}

/// An older difference between an account's files and the index is set right by each start, so it is not taken for the
/// line that is lost later.
#[test]
fn an_older_difference_proves_no_lost_line() {
    let mut env = Env::new();
    let (owner, kid) = two(&env);
    let n = NewAccount { name: "nan", password: "young ones passphrase", role: Role::Admin, cars: Some(vec![1]) };
    let nan = env.acc.create_account(&owner, OWNER_PASSWORD, n).unwrap().id;
    // what a crash between the kid's cars and its index line leaves
    env.vault
        .write_file(&file(&env, &format!("cars-{kid}.sealed")), &format!("accounts/{kid}/cars"), b"[1,2]")
        .unwrap();
    env.reopen();
    assert_eq!(env.acc.account(kid).unwrap().cars, Some(2));
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.acc.set_role(&owner, OWNER_PASSWORD, nan, Role::WatchOnly).unwrap();
    damage(&file(&env, "index.journal"), -1);
    assert!(start(&env).is_err_and(|e| e.contains("do not prove")));
}

#[test]
fn a_new_servers_empty_list_of_accounts_starts() {
    let env = Env::new();
    std::fs::write(file(&env, "index.journal"), b"").unwrap();
    assert!(start(&env).unwrap().needs_setup());
}

// ---- the lists of cars

/// The accounts told of as having no list of cars, by id.
fn no_list(env: &Env) -> Vec<accounts::AccountId> {
    env.acc.cars_missing().unwrap().into_iter().map(|a| a.id).collect()
}

#[test]
fn an_account_whose_list_of_cars_is_missing_stays_limited_and_is_told() {
    let mut env = Env::new();
    let (_, kid) = two(&env);
    assert!(no_list(&env).is_empty());
    let cars = file(&env, &format!("cars-{kid}.sealed"));
    std::fs::remove_file(&cars).unwrap();
    for _ in 0..2 {
        env.reopen();
        assert_eq!(env.acc.car_access(kid).unwrap().to_list(), Some(vec![]));
        assert_eq!(env.acc.cars_known(kid).unwrap(), None, "not known, which is not the same as no car");
        assert_eq!(env.acc.account(kid).unwrap().cars, Some(1), "the index still says that it is limited");
        assert_eq!(no_list(&env), [kid]);
        assert_eq!(env.acc.mended().len(), 1, "{:?}", env.acc.mended());
        assert!(env.acc.mended()[0].contains(&format!("cars-{kid}.sealed")));
    }
    let (_, me) = env.sign_in("kid", "young ones passphrase", HOME);
    assert!(!me.sees(1) && !me.sees(2));
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, Some(vec![1, 2])).unwrap();
    assert!(no_list(&env).is_empty());
    assert_eq!(env.acc.cars_known(kid).unwrap().and_then(|c| c.to_list()), Some(vec![1, 2]));
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, Some(vec![])).unwrap();
    assert_eq!(env.acc.cars_known(kid).unwrap().and_then(|c| c.to_list()), Some(vec![]));
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, Some(vec![1, 2])).unwrap();
    env.reopen();
    assert!(no_list(&env).is_empty() && env.acc.mended().is_empty());
    assert_eq!(env.acc.car_access(kid).unwrap().to_list(), Some(vec![1, 2]));
}

#[test]
fn a_list_of_cars_that_goes_missing_while_the_server_runs_gives_no_car() {
    // (one account in memory at a time)
    let env = Env::with(Hashing::FAST_FOR_TESTS, 1);
    let (owner, kid) = two(&env);
    assert_eq!(env.acc.car_access(kid).unwrap().to_list(), Some(vec![1]));
    env.acc.car_access(owner.account.id).unwrap();
    std::fs::remove_file(file(&env, &format!("cars-{kid}.sealed"))).unwrap();
    assert_eq!(env.acc.car_access(kid).unwrap().to_list(), Some(vec![]));
    assert_eq!(no_list(&env), [kid]);
}

#[test]
fn an_account_given_every_car_keeps_a_file_that_says_so() {
    let mut env = Env::new();
    let (owner, kid) = two(&env);
    let n = NewAccount { name: "nan", password: "young ones passphrase", role: Role::WatchOnly, cars: None };
    let nan = env.acc.create_account(&owner, OWNER_PASSWORD, n).unwrap().id;
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, None).unwrap();
    env.reopen();
    for id in [kid, nan] {
        assert_eq!(env.acc.car_access(id).unwrap().to_list(), None);
        assert_eq!(env.acc.account(id).unwrap().cars, None);
    }
    assert!(file(&env, &format!("cars-{kid}.sealed")).exists());
    assert!(!file(&env, &format!("cars-{nan}.sealed")).exists(), "it never was limited");
    assert!(no_list(&env).is_empty() && env.acc.mended().is_empty());
}

/// The lost index line gave the account every car, and its cars file is missing: the server starts, and the account
/// stays limited.
#[test]
fn a_lost_line_about_a_missing_list_of_cars_gives_no_car() {
    let mut env = Env::new();
    let (owner, kid) = two(&env);
    env.acc.set_cars(&owner, OWNER_PASSWORD, kid, None).unwrap();
    std::fs::remove_file(file(&env, &format!("cars-{kid}.sealed"))).unwrap();
    let bytes = damage(&file(&env, "index.journal"), -1);
    env.reopen();
    assert_eq!(kept(&env)[0].1, bytes);
    assert!(env.acc.mended()[0].contains("stays limited"), "{:?}", env.acc.mended());
    for _ in 0..2 {
        assert_eq!(env.acc.count(), 2);
        assert_eq!(env.acc.account(kid).unwrap().cars, Some(1));
        assert_eq!(env.acc.car_access(kid).unwrap().to_list(), Some(vec![]));
        assert_eq!(no_list(&env), [kid]);
        env.reopen();
    }

    // a missing list from before does not keep another account's lost line from being written again
    let (_, owner) = env.sign_in("owner", OWNER_PASSWORD, HOME);
    let secret = env.acc.start_two_step(&owner).unwrap().secret.to_string();
    env.acc.confirm_two_step(&owner, OWNER_PASSWORD, &code_at(&secret, env.now())).unwrap();
    damage(&file(&env, "index.journal"), -1);
    env.reopen();
    assert!(env.acc.account(owner.account.id).unwrap().two_step);
    assert_eq!((env.acc.account(kid).unwrap().cars, no_list(&env)), (Some(1), vec![kid]));
}
