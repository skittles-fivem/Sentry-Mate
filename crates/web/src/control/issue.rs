//! A command from its request to its `202`: the checks of docs/car-control.md G.2 in their order, for both routes and
//! for Sentry Mate's own schedules. Use it through [`super::service`].

use super::confirm;
use super::limits;
use super::pairing::PairState;
use super::perm;
use super::service::{Link, St, UNKNOWN_HOLD_MS, answer_by, is_schedule_verb, kept, named};
use super::settings::{self, Person};
use super::store::{Origin, Row};
use crate::ctx::{Viewer, audit_details, target};
use crate::{ApiError, ApiResult, AppState, ids};
use accounts::AccountId;
use carlink::msg::Cc;
use carlink::registry::{self, Verb};
use engine::Engine;
use model::CarId;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use zeroize::Zeroizing;

/// A CAN gear this fresh can refuse a command (E.2).
const GEAR_MS: u64 = 5000;
/// The most `set-charging-amps` takes while the car does not say (E.3).
const AMPS: u64 = 48;

/// Whose command it is.
pub enum By {
    Person(Viewer),
    /// One of Sentry Mate's own schedules (J.10), by the rights of the account that made it. [`Ask::key`] is
    /// `sched-<id>-<fire time>` ([`carlink::keys::scheduler_key`]).
    Schedule {
        id: u64,
        account: AccountId,
        name: String,
    },
}

impl By {
    pub(super) fn account(&self) -> AccountId {
        match self {
            By::Person(v) => v.id(),
            By::Schedule { account, .. } => *account,
        }
    }
}

/// Which of the two routes asks: each has its own verbs (G.2 step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Commands,
    Schedules,
}

/// More checks for right before a command is signed, from blocking work.
pub type Gates = Arc<dyn Fn(&AppState) -> ApiResult<()> + Send + Sync>;

pub struct Ask {
    pub by: By,
    pub car: CarId,
    pub route: Route,
    /// `{ verb, args, confirm?, car_code? }`, as it came.
    pub body: Map<String, Value>,
    /// The `Idempotency-Key`.
    pub key: Option<String>,
    /// The schedules' own checks (G.2 step 7); a verb of that route without them is `sched_sharing_off`.
    pub gates: Option<Gates>,
}

/// What is kept of an answered request, for the same `Idempotency-Key` again.
#[derive(Debug, Clone)]
pub(super) struct Answer {
    /// Hashes of the body: exactly as it came (with a key of this process), and of what is kept of it.
    exact: Option<[u8; 32]>,
    plain: String,
    body: Value,
}

impl Answer {
    /// The answer a command kept before a restart got.
    pub fn kept(row: &Row) -> Option<(String, Answer)> {
        Some((row.idem.clone()?, Answer { exact: None, plain: row.ask.clone()?, body: answer(row) }))
    }
}

pub(super) fn bad_args(field: &str, why: &str) -> ApiError {
    ApiError::new(400, "bad_args", format!("The command's \"{field}\" can't be sent ({why})."))
        .with("field", field)
        .with("why", why)
        .with("fields", json!({ field: why }))
}

fn unknown_verb() -> ApiError {
    ApiError::new(400, "unknown_verb", "There is no such command.")
}

fn refused(code: &'static str, why: &str) -> ApiError {
    ApiError::new(403, code, why)
}

/// A command with its values checked (G.2 step 3).
struct Wanted {
    verb: &'static Verb,
    args: Map<String, Value>,
    password: Option<Zeroizing<String>>,
    code: Option<Zeroizing<String>>,
    car_code: Option<Value>,
}

fn wanted(app: &AppState, ask: &Ask) -> ApiResult<Wanted> {
    let body = &ask.body;
    let name = body.get("verb").and_then(Value::as_str).ok_or_else(unknown_verb)?;
    let verb = perm::command(name).ok_or_else(unknown_verb)?;
    if is_schedule_verb(name) != (ask.route == Route::Schedules) {
        return Err(unknown_verb());
    }
    // (a car code's slot among them: it is never the request's to name)
    if let Some(k) = body.keys().find(|k| !["verb", "args", "confirm", "car_code"].contains(&k.as_str())) {
        return Err(bad_args(k, "unknown_field"));
    }
    // (a key with `null` is one that is not there, D.1)
    let args: Map<String, Value> = match body.get("args") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect(),
        Some(_) => return Err(bad_args("args", "not_an_object")),
    };
    registry::validate_args(verb, &args).map_err(|e| bad_args(&e.field, e.why))?;
    if verb.name == "set-charging-amps" {
        let most = confirm::amps_max(app, ask.car).unwrap_or(AMPS);
        if args.get("amps").and_then(Value::as_u64).is_some_and(|a| a > most) {
            return Err(bad_args("amps", &format!("at most {most} in this car now")));
        }
    }
    let given = |k: &str| body.get(k).filter(|v| !v.is_null());
    if registry::tier(verb, &args) < 2
        && let Some(k) = ["confirm", "car_code"].into_iter().find(|k| given(k).is_some())
    {
        return Err(bad_args(k, "not_for_this_command"));
    }
    let (mut password, mut code) = (None, None);
    if let Some(c) = given("confirm") {
        for (k, v) in c.as_object().ok_or_else(|| bad_args("confirm", "not_an_object"))? {
            let to = match k.as_str() {
                "password" => &mut password,
                "code" => &mut code,
                _ => return Err(bad_args(&format!("confirm.{k}"), "unknown_field")),
            };
            *to = match v {
                Value::Null => None,
                Value::String(s) => Some(Zeroizing::new(s.clone())).filter(|s| !s.is_empty()),
                _ => return Err(bad_args(&format!("confirm.{k}"), "not_text")),
            };
        }
    }
    // (the code alone, as text: which slot it is of is the server's to say)
    let car_code = given("car_code").cloned();
    if car_code.as_ref().is_some_and(|c| !c.is_string()) {
        return Err(bad_args("car_code", "six digits, as text"));
    }
    Ok(Wanted { verb, args, password, code, car_code })
}

/// The hashes of what was asked ([`Answer`]).
fn hashes(app: &AppState, route: Route, body: &Map<String, Value>) -> ([u8; 32], String) {
    let route = if route == Route::Schedules { "s" } else { "c" };
    let mut exact = Sha256::new();
    exact.update(app.cursor_key);
    exact.update(json!([route, body]).to_string());
    let verb = body.get("verb").and_then(Value::as_str).unwrap_or_default();
    let args = body.get("args").and_then(Value::as_object).cloned().unwrap_or_default();
    let args = registry::row(verb).map(|v| kept(v, &args)).unwrap_or_default();
    let plain = Sha256::digest(json!([route, verb, args]).to_string());
    (exact.finalize().into(), carlink::enc::hex_lower(&plain))
}

fn answer(row: &Row) -> Value {
    json!({
        "id": row.id, "status": "queued", "verb": row.verb, "tier": row.tier, "waiting": row.waiting,
        "exec_deadline_ms": row.exec_deadline_ms, "answer_by_ms": answer_by(row), "replayed": false,
    })
}

/// A press that was taken, with all that is needed to send it once the command before it ended. Never kept anywhere:
/// its args may hold a PIN, and `cc` is a code.
pub(super) struct Pressed {
    pub(super) ask: Ask,
    w: Wanted,
    asked: perm::Asked,
    taken: bool,
    pub cc: Option<Cc>,
    pub counts: Vec<limits::Key>,
}

impl Pressed {
    pub fn verb(&self) -> &'static Verb {
        self.w.verb
    }

    pub fn args(&self) -> &Map<String, Value> {
        &self.w.args
    }

    /// Whether it may go out now, looked at right before it is signed. The car code to send along.
    pub fn ready(&self, app: &AppState, st: &mut St) -> ApiResult<Option<Cc>> {
        let (ask, w, asked) = (&self.ask, &self.w, &self.asked);
        if let By::Person(v) = &ask.by {
            settings::signed_in_still(app, v)?;
        }
        let now_asked = allowed(app, st, ask, w)?;
        let more = |now: bool, then: bool| now && !then;
        let code_too = self.taken && more(now_asked.car_code, self.cc.is_some());
        if more(now_asked.password, asked.password) || more(now_asked.code, asked.code) || code_too {
            let said = "What this command asks for changed just now. Try again.";
            return Err(ApiError::conflict("changed_meanwhile", said));
        }
        let cc = match registry::tier(w.verb, &w.args) {
            _ if self.taken => self.cc.clone(),
            2.. => steps_given(app, st, ask, w, &now_asked)?,
            _ => None,
        };
        early(app, st, ask, w)?;
        Ok(cc)
    }

    /// It is taken: what was typed for it was checked, and is not needed any more.
    fn take(&mut self, cc: Option<Cc>) {
        (self.cc, self.taken) = (cc, true);
        (self.w.password, self.w.code, self.w.car_code) = (None, None, None);
        self.ask.body = Map::new();
    }
}

fn idem_of(account: AccountId, car: CarId, key: Option<&str>) -> ApiResult<String> {
    const FORM: &str = "Send a header of 16 to 64 letters, digits, \"-\" or \"_\", new for each action.";
    let key = key.filter(|k| carlink::enc::is_idempotency_key(k));
    let key = key.ok_or_else(|| ApiError::bad_input("Idempotency-Key", FORM))?;
    Ok(carlink::keys::idem(account, &ids::car(car), key))
}

/// G.2 step 2: the stored answer of an `Idempotency-Key` used before (`replayed`), `None` for a new one.
pub async fn seen(
    app: &AppState,
    account: AccountId,
    car: CarId,
    route: Route,
    key: Option<&str>,
    body: &Map<String, Value>,
) -> ApiResult<Option<Value>> {
    let idem = idem_of(account, car, key)?;
    let a = app.blocking(move |app| Ok(app.control.with(app, |st| st.answers.get(&idem, app.now())))).await?;
    let Some(a) = a else { return Ok(None) };
    let (exact, plain) = hashes(app, route, body);
    if a.exact.map_or(a.plain != plain, |e| e != exact) {
        return Err(ApiError::conflict("idempotency_mismatch", "This Idempotency-Key was used for another command."));
    }
    let mut body = a.body;
    body["replayed"] = json!(true);
    Ok(Some(body))
}

fn rate_limited(wait_s: u64) -> ApiError {
    ApiError::new(429, "rate_limited", format!("Too many commands: wait {wait_s} s and try again."))
        .with("retry_after_s", wait_s)
        .header(http::header::RETRY_AFTER, &wait_s.to_string())
}

/// Step 4 with the settings as they are now, and what the command then asks for.
fn allowed(app: &AppState, st: &mut St, ask: &Ask, w: &Wanted) -> ApiResult<perm::Asked> {
    let (car, slug, now) = (ask.car, ids::car(ask.car), app.now());
    let s = settings::load(&*app.service::<Engine>()?)?;
    let p = Person::of(app, ask.by.account()).ok_or_else(ApiError::not_signed_in)?;
    let who = p.who(car);
    let hidden = ask.route == Route::Schedules && !perm::may_view_sched(&s, who, &slug, now);
    if !who.sees || !app.car_exists(car) || hidden {
        return Err(ApiError::no_such_car());
    }
    let verified = st.link(app, car)?.is_some_and(|l| l.paired.state == PairState::Verified);
    let no = |why: &str| ApiError::not_allowed().with("reason", why);
    perm::may(&s, who, &slug, verified, w.verb.name, &w.args, now).map_err(|why| {
        // (this one command is turned off for the car, not all of it)
        let off = s.cars.get(&slug).is_some_and(|c| c.on() && c.verbs_off.contains(w.verb.name));
        no(if off && why == perm::Refused::CarOff { "verb_off" } else { why.reason() })
    })?;
    if matches!(ask.by, By::Schedule { .. }) {
        // (J.10: never a risky command, and only where the car's own switch for schedules is on)
        if registry::tier(w.verb, &w.args) >= 2 {
            return Err(no("t2_not_granted"));
        }
        if !s.cars.get(&slug).is_some_and(|c| c.schedules) {
            return Err(no("car_off"));
        }
    }
    let status = st.links.get(&car).and_then(|l| l.status.as_ref());
    Ok(perm::steps(&s, who, &slug, w.verb, &w.args, status.is_some_and(|s| s.bool("car_code_required"))))
}

/// Step 6 without checking what was typed: what is missing, or can't be given. The car code to send along.
fn steps_given(app: &AppState, st: &St, ask: &Ask, w: &Wanted, asked: &perm::Asked) -> ApiResult<Option<Cc>> {
    let account = ask.by.account();
    if let Some(until) = st.failures.locked(account, app.now()) {
        let said = "Too many wrong passwords or codes: risky commands are blocked for your account for an hour.";
        return Err(refused("t2_locked", said).with("until_ms", until));
    }
    if asked.code && !app.accounts.account(account).is_some_and(|a| a.two_step) {
        let said = "This command asks for a two-step code, and your account has no two-step sign-in yet.";
        return Err(refused("two_step_needed", said));
    }
    if asked.car_code && asked.slot.is_none() {
        let said = "This car asks for a car code, and your account has none for it.";
        return Err(refused("no_car_code_slot", said));
    }
    let empty = |v: &Value| v.as_str().is_some_and(str::is_empty);
    let steps = [
        ("password", asked.password, w.password.is_some()),
        ("code", asked.code, w.code.is_some()),
        ("car_code", asked.car_code, w.car_code.as_ref().is_some_and(|c| !empty(c))),
    ];
    if steps.iter().any(|(_, on, given)| *on && !given) {
        let needs: Vec<&str> = steps.iter().filter(|(_, on, _)| *on).map(|(k, ..)| *k).collect();
        return Err(refused("step_needed", "This command asks for more before it is sent.").with("needs", json!(needs)));
    }
    let (Some(slot), true) = (asked.slot.clone(), asked.car_code) else { return Ok(None) };
    // (before the password and the code are checked: a slip here must not use up a code)
    let code = w.car_code.as_ref().and_then(Value::as_str).filter(|c| carlink::enc::is_digits(c, 6));
    let code = code.ok_or_else(|| bad_args("car_code", "six digits, as text"))?;
    Ok(Some(Cc { slot, code: code.to_string() }))
}

/// Step 6, the password and the code. A wrong one is counted, and said without which.
async fn check_steps(app: &AppState, ask: &Ask, w: &Wanted, asked: &perm::Asked) -> ApiResult<()> {
    let By::Person(v) = &ask.by else { return Ok(()) };
    let password = w.password.clone().filter(|_| asked.password);
    let code = w.code.clone().filter(|_| asked.code);
    if password.is_none() && code.is_none() {
        return Ok(());
    }
    let by = v.clone();
    let right = app
        .blocking_writes(move |app| {
            use accounts::Error::{TwoStepOff, WrongCode, WrongPassword};
            // (the password first: a wrong one must not use up the code)
            let password = password.map_or(Ok(()), |p| app.accounts.confirm_password_only(by.signed_in(), &p));
            let code = || code.map_or(Ok(()), |c| app.accounts.confirm_code_only(by.signed_in(), &c));
            match password.and_then(|()| code()) {
                Ok(()) => Ok(true),
                Err(WrongPassword | WrongCode | TwoStepOff) => Ok(false),
                Err(e) => Err(e.into()),
            }
        })
        .await?;
    if right {
        return Ok(());
    }
    let id = v.id();
    let count = move |app: &AppState| Ok(app.control.with(app, |st| st.failures.failed(id, app.now())));
    let (left, until) = app.blocking(count).await?;
    let car = ask.car;
    let name = app.car_name_now(car).await;
    let more = if until.is_some() {
        format!(" That was the {}th in an hour: risky commands are blocked for an hour.", limits::MAX_FAILURES)
    } else {
        String::new()
    };
    let said = format!("Gave a wrong password or code for {} on {name}: it was not sent.{more}", w.verb.name);
    v.audit(app, "car-command-step-failed", Some(&target("car", Some(car), "")), &said).await?;
    let wrong =
        refused("step_failed", "The password or the code is wrong. The command was not sent.").with("left", left);
    Err(match until {
        Some(until) => wrong.with("until_ms", until),
        None => wrong,
    })
}

fn offline() -> ApiError {
    ApiError::conflict("pi_offline", "The Sentry USB in the car is offline.")
}

/// Whether the limits let one more go.
fn limited(app: &AppState, st: &St, car: CarId, w: &Wanted, counts: &[limits::Key]) -> ApiResult<()> {
    let now = app.now();
    st.buckets.check(counts, now).map_err(rate_limited)?;
    let (left, next) = st.room(app, car);
    if left == 0 && !limits::first(w.verb.name, &w.args) {
        return Err(rate_limited(next.saturating_sub(now).div_ceil(1000).max(1)));
    }
    Ok(())
}

/// Step 7.
fn early(app: &AppState, st: &St, ask: &Ask, w: &Wanted) -> ApiResult<()> {
    let (car, now) = (ask.car, app.now());
    let no = |code, said: &str| Err(ApiError::conflict(code, said));
    // (H.2: before anything that comes and goes by itself, as this one waits for an admin)
    if st.links.get(&car).is_some_and(|l| l.rec.bad_signature_ms.is_some()) {
        let said = "Something came over this car's link that its Sentry USB did not sign. Nothing new is sent until an \
                    admin has checked it on the car's Controls tab.";
        return Err(ApiError::conflict("bad_signature", said));
    }
    let s = st.fresh(car, now).filter(|_| st.reachable(app, car)).ok_or_else(offline)?;
    if !s.bool("control_on") {
        return no("pi_control_off", "Control is off on the Sentry USB itself.");
    }
    let pi_only = registry::pi_only(w.verb, &w.args);
    let waking = w.verb.name == "wake";
    let ble = match s.str("ble") {
        _ if pi_only => None,
        "connected" => None,
        // (it tries the car as it wakes it)
        "connecting" if waking => None,
        "no_key" => Some("The Sentry USB has no key to this car yet. Add one at the Sentry USB, with a key card."),
        "adapter_off" => Some("The Bluetooth of the Sentry USB is turned off."),
        "error" => Some(match s.ble_why() {
            Some("telemetry_off") => {
                "Bluetooth to the car is turned off on the Sentry USB. Turn on \"Bluetooth car data\" there."
            }
            Some("no_answer_yet") => {
                "The car has not answered the Sentry USB over Bluetooth yet. It goes on trying by itself."
            }
            Some("repair_required") => {
                "The car does not accept the Bluetooth key of the Sentry USB any more. Pair it with the car again at the \
                 Sentry USB, with a key card."
            }
            Some("paused") => "The Sentry USB uses its Bluetooth to keep the car awake now. Try again when it is done.",
            Some("reconnecting") => {
                "The Sentry USB lost the Bluetooth link to the car and is connecting again by itself."
            }
            _ => "The Sentry USB has no Bluetooth link to the car right now. It goes on trying by itself.",
        }),
        _ => Some("The Sentry USB has no Bluetooth link to the car right now."),
    };
    if let Some(said) = ble {
        let down = ApiError::conflict("ble_down", said).with("ble", s.str("ble"));
        return Err(match s.ble_why() {
            Some(why) => down.with("ble_why", why),
            None => down,
        });
    }
    if !s.bool("clock_synced") {
        return no("clock_skew", "The Sentry USB's clock is not synced yet.");
    }
    if let Some(ms) = st.links.get(&car).and_then(Link::skewed) {
        let said = format!("The Sentry USB's clock is off by {} s.", (ms as f64 / 1000.0).abs().round());
        return Err(ApiError::conflict("clock_skew", said).with("skew_ms", ms));
    }
    if app.service::<super::service::ServerClock>().is_ok_and(|c| (c.0)() == Some(false)) {
        return no("server_clock", "This server's own clock is not synced: a command would carry a wrong time.");
    }
    if !registry::park_exempt(w.verb, &w.args)
        && let Some((gear, _)) = confirm::gear(app, car).filter(|(g, age)| *age <= GEAR_MS && *g != "P")
    {
        return Err(ApiError::conflict("not_in_park", format!("The car is in {gear}.")).with("gear", gear));
    }
    if ask.route == Route::Schedules {
        match &ask.gates {
            Some(g) => g(app)?,
            None => return no("sched_sharing_off", "The Sentry USB does not share its schedules now."),
        }
    }
    let slug = ids::car(car);
    if st.live.values().any(|r| r.car == slug && r.in_flight() && r.verb == "rotate-key") {
        return no("busy", "The key of this car's Sentry USB is being changed.");
    }
    // (a second lock or stop does no harm, and may be what is needed)
    let held =
        st.unknown.get(&(car, w.verb.name.to_string())).is_some_and(|at| now.saturating_sub(*at) < UNKNOWN_HOLD_MS);
    if held && !limits::first(w.verb.name, &w.args) {
        return no("pending_unknown", "The last one got no answer and may still have happened. Look at the car first.");
    }
    Ok(())
}

/// Sends a command for a person or a schedule: G.2 from step 2 on. The body of its `202`.
pub async fn issue(app: &AppState, ask: Ask) -> ApiResult<Value> {
    let account = ask.by.account();
    let idem = idem_of(account, ask.car, ask.key.as_deref())?;
    let one = app.control.one_key(&idem);
    let _one = one.lock().await;
    if let Some(a) = seen(app, account, ask.car, ask.route, ask.key.as_deref(), &ask.body).await? {
        if let By::Person(v) = &ask.by {
            v.mark_audited();
        }
        return Ok(a);
    }
    let w = wanted(app, &ask)?;
    let tier = registry::tier(w.verb, &w.args);
    let who = match &ask.by {
        By::Person(_) => format!("a{account}"),
        By::Schedule { id, .. } => format!("sched-{id}"),
    };
    let scheduled = matches!(ask.by, By::Schedule { .. });
    let counts = limits::keys(&ids::car(ask.car), &who, scheduled, w.verb, &w.args, tier);
    let (ask, w, counts, asked) = app
        .blocking(move |app| {
            let asked = app.control.with(app, |st| {
                let asked = allowed(app, st, &ask, &w)?;
                limited(app, st, ask.car, &w, &counts)?;
                if tier >= 2 {
                    steps_given(app, st, &ask, &w, &asked)?;
                }
                // (a two-step code works once: it is not used up for a command that can't go)
                early(app, st, &ask, &w)?;
                st.may_wait(app, &ask, w.verb, &w.args)?;
                Ok::<_, ApiError>(asked)
            })?;
            Ok((ask, w, counts, asked))
        })
        .await?;
    if tier >= 2 {
        check_steps(app, &ask, &w, &asked).await?;
    }

    let (car, by) = (
        ask.car,
        match &ask.by {
            By::Person(v) => Ok(v.clone()),
            By::Schedule { name, .. } => Err(name.clone()),
        },
    );
    let row = app
        .blocking(move |app| {
            app.control.with(app, |st| {
                let (exact, plain) = hashes(app, ask.route, &ask.body);
                let mut pressed = Pressed { ask, w, asked, taken: false, cc: None, counts };
                // (as it is now: something may have changed while the password was checked)
                let cc = pressed.ready(app, st)?;
                limited(app, st, car, &pressed.w, &pressed.counts)?;
                pressed.take(cc);
                let mut row = Row {
                    verb: pressed.w.verb.name.into(),
                    args: kept(pressed.w.verb, &pressed.w.args),
                    account: Some(account),
                    idem: Some(idem.clone()),
                    ask: Some(plain.clone()),
                    ..Row::default()
                };
                match &pressed.ask.by {
                    By::Person(_) => row.actor = app.control_keys.actor(account)?,
                    By::Schedule { id, name, .. } => {
                        (row.origin, row.schedule) = (Origin::Schedule, Some(name.clone()));
                        row.actor = format!("sched-{id}");
                    }
                }
                let counts = pressed.counts.clone();
                let row = st.press(app, car, row, pressed)?.ok_or_else(offline)?;
                let now = app.now();
                st.buckets.take(&counts, now);
                st.answers.put(idem, Answer { exact: Some(exact), plain, body: answer(&row) }, now, now);
                Ok(row)
            })
        })
        .await?;

    let said = named(&row);
    let name = app.car_name_now(car).await;
    let (at, code) = (target("car", Some(car), ""), "car-command-sent");
    let waits = if row.waiting { " It waits for the command before it." } else { "" };
    let wrote = match &by {
        Ok(v) => v.audit(app, code, Some(&at), &format!("Sent {said} to {name}.{waits}")).await,
        Err(of) => {
            let details = audit_details(Some(&at), &format!("The schedule \"{of}\" sent {said} to {name}.{waits}"));
            app.blocking_writes(move |app| Ok(app.accounts.audit().record(None, None, code, &details)?)).await
        }
    };
    // (it is on its way: an error here would have it sent again)
    if let Err(e) = wrote {
        tracing::error!("car control: a command that was sent could not be written to the audit log: {e:?}");
    }
    Ok(answer(&row))
}
