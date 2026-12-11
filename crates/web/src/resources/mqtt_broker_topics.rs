//! Sentry Mate's own CAN topics on its built-in MQTT broker, in the CAN Bridge app's layout (its `MqttBridge.kt` and
//! `Json.kt`), so what reads the bridge's topics (Sentry USB's winter preconditioning) reads Sentry Mate's the same
//! way. Per car chosen (`topics.cars`, under its prefix: `sentrymate/<car>` by default), while the broker and the
//! topics are on and the car's live stream sends frames:
//!
//! - `<prefix>/signal/<Name>`: the value's DBC name (`VAL_`) if it has one, else the value (a whole number without
//!   `.0`);
//! - `<prefix>/json/<Name>`: `{"name","message","bus","value","unit","label","ts"}` in that order (`value` null when
//!   not a number, `label` null without one, `ts` the frame's time in ms);
//!
//!   every CAN signal of the messages the car's live stream carries ([`engine::Engine::live_can_named`]), and the
//!   pack's lowest and highest temperatures under the bridge's names `BMSminPackTemperature` and
//!   `BMSmaxPackTemperature` ([`ALIASES`]: Sentry Mate reads them from 0x332), each
//!   when it changes and at most every [`MIN_GAP`] (2 Hz), as the bridge sends them, and again every
//!   [`REFRESH_EVERY`] while frames come even when unchanged (a subscriber that judges a value by its age keeps it);
//!   retained here (unlike the bridge), so a client that subscribes gets the values now, and cleared when the stream
//!   stops, so a value it holds is never an old one;
//! - `<prefix>/status`, retained, every [`STATUS_EVERY`] while frames come: the bridge's fields, `totalFrames` the
//!   frames the stream gave since it began (it only rises: Sentry USB's "CAN live" check); `offline` once frames
//!   stopped for [`STALE_MS`] (and the signals' topics cleared), and as the broker is turned off or the server stops
//!   ([`super::mqtt_broker::BrokerService::apply`], [`super::mqtt_broker::BrokerService::shut_down`]: the clients
//!   get it before their connections close).
//!
//! Only CAN signals, by their DBC names: nothing from the Tesla API or TeslaFi is published here (the battery's
//! temperatures come from CAN alone). Memory only: nothing is written.

use super::mqtt_broker::BrokerService;
use crate::WeakAppState;
use bytes::Bytes;
use engine::Engine;
use engine::live_can::{LiveCanNamed, NamedNow};
use model::CarId;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// A signal goes out at most this often (the bridge's 2 Hz).
pub const MIN_GAP: Duration = Duration::from_millis(500);
/// The status goes out this often while frames come (the bridge's 10 s).
pub const STATUS_EVERY: Duration = Duration::from_secs(10);
/// A signal goes out again this often while frames come even when it did not change: retained alone, a subscriber
/// that already holds it never hears it again, and one that judges a value by its age (Sentry USB) would take a
/// steady one for a lost one.
pub const REFRESH_EVERY: Duration = Duration::from_secs(30);
/// A car whose newest frame is older than this is offline (ms).
pub const STALE_MS: u64 = 15_000;
/// The status of a car whose stream stopped (and as the broker is turned off or the server stops).
pub const OFFLINE: &[u8] = b"offline";
/// How often the cars are looked at.
const TICK: Duration = Duration::from_millis(250);

/// What publishes: on (the broker and the topics), and the cars with their prefixes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    pub on: bool,
    pub cars: Vec<(CarId, String)>,
}

/// A whole number as one (`21`, not `21.0`), as the bridge's JSON and text give it; not a number: `None`.
fn number(v: f64) -> Option<String> {
    if !v.is_finite() {
        return None;
    }
    if v.fract() == 0.0 && v.abs() < 9.0e15 {
        return Some(format!("{}", v as i64));
    }
    Some(format!("{v}"))
}

fn text(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// `<prefix>/signal/<Name>`'s payload.
pub fn signal_text(s: &NamedNow) -> String {
    match s.label {
        Some(l) => l.to_string(),
        None => number(s.value).unwrap_or_else(|| "NaN".to_string()),
    }
}

/// `<prefix>/json/<Name>`'s payload, the bridge's keys in its order.
pub fn signal_json(s: &NamedNow) -> String {
    format!(
        "{{\"name\":{},\"message\":{},\"bus\":{},\"value\":{},\"unit\":{},\"label\":{},\"ts\":{}}}",
        text(s.name),
        text(s.message),
        s.bus,
        number(s.value).unwrap_or_else(|| "null".to_string()),
        text(s.unit),
        s.label.map_or_else(|| "null".to_string(), text),
        s.ts_ms
    )
}

/// `<prefix>/status`'s payload while frames come, the bridge's keys in its order.
pub fn status_json(n: &LiveCanNamed, now_ms: u64) -> String {
    format!(
        "{{\"source\":\"sentry-mate live stream\",\"framing\":\"live\",\"totalFrames\":{},\"decodedFrames\":{},\
         \"lastFrameMs\":{},\"uptimeMs\":{},\"dbcMessages\":{},\"dbcSignals\":{},\"capturing\":false,\"readOnly\":true}}",
        n.frames,
        n.frames,
        n.newest_frame_ms,
        now_ms.saturating_sub(n.began_ms),
        n.dbc_messages,
        n.dbc_signals
    )
}

/// The bridge's names Sentry Mate's DBC reads elsewhere: `(the bridge's name, Sentry Mate's signal)`. The pack's
/// lowest and highest temperatures are 0x312's `BMSmin/maxPackTemperature` in the bridge's DBC; Sentry Mate's has no
/// signals in 0x312 (on newer firmware it sends two kinds of frame, and read flat its temperatures flip between
/// plausible and -25 C: `crates/dbc/files/override.dbc`), and reads the pack's coolest and warmest sensor from 0x332
/// page 0 instead. Those go out under the bridge's names too (Sentry USB subscribes to them), unless the car's own
/// set has the name (then that wins).
pub const ALIASES: &[(&str, &str)] =
    &[("BMSminPackTemperature", "BattBrickTempMin332"), ("BMSmaxPackTemperature", "BattBrickTempMax332")];

/// The signals to publish: the car's, and the bridge's names of [`ALIASES`] (a copy of the signal they come from).
pub fn with_aliases(mut signals: Vec<NamedNow>) -> Vec<NamedNow> {
    for (alias, from) in ALIASES {
        if signals.iter().any(|s| s.name == *alias) {
            continue;
        }
        if let Some(s) = signals.iter().find(|s| s.name == *from) {
            signals.push(NamedNow { name: alias, ..s.clone() });
        }
    }
    signals
}

/// A topic level of a signal's name: DBC names are `A-Z a-z 0-9 _`; anything else is not published.
fn level_ok(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Default)]
struct Sent {
    at: Option<Instant>,
    value: u64,
    label: Option<&'static str>,
}

/// One car's publishing.
struct Car {
    prefix: String,
    live: bool,
    sent: HashMap<&'static str, Sent>,
    /// Retained topics published under the prefix (cleared when it stops).
    topics: HashSet<String>,
    status_at: Option<Instant>,
}

impl Car {
    fn new(prefix: String) -> Car {
        Car { prefix, live: false, sent: HashMap::new(), topics: HashSet::new(), status_at: None }
    }

    /// Clears what it published: a live status `offline`, the signals' retained topics emptied, and the status emptied
    /// too when `gone` (the car no longer publishes under this prefix: taken out, or moved to another prefix).
    fn stop(&mut self, b: &crate::broker::Broker, gone: bool) {
        let status = format!("{}/status", self.prefix);
        if self.live {
            b.publish_internal(&status, Bytes::from_static(OFFLINE), true);
        }
        for t in self.topics.drain() {
            b.publish_internal(&t, Bytes::new(), true);
        }
        if gone {
            b.publish_internal(&status, Bytes::new(), true);
        }
        self.sent.clear();
        self.live = false;
        self.status_at = None;
    }

    fn step(&mut self, b: &crate::broker::Broker, named: Option<LiveCanNamed>, now: Instant, now_ms: u64) {
        let Some(n) = named.filter(|n| n.age_ms <= STALE_MS) else {
            if self.live {
                self.stop(b, false);
            }
            return;
        };
        if !self.live {
            self.live = true;
            self.status_at = None;
        }
        // the status first, so a client sees the stream live before its values
        if self.status_at.is_none_or(|t| now.duration_since(t) >= STATUS_EVERY) {
            b.publish_internal(&format!("{}/status", self.prefix), Bytes::from(status_json(&n, now_ms)), true);
            self.status_at = Some(now);
        }
        for s in &with_aliases(n.signals) {
            if !level_ok(s.name) {
                continue;
            }
            let prev = self.sent.entry(s.name).or_default();
            let since = prev.at.map(|t| now.duration_since(t));
            let changed = prev.value != s.value.to_bits() || prev.label != s.label;
            let due = match since {
                None => true,
                Some(d) => (changed && d >= MIN_GAP) || d >= REFRESH_EVERY,
            };
            if !due {
                continue;
            }
            *prev = Sent { at: Some(now), value: s.value.to_bits(), label: s.label };
            let signal = format!("{}/signal/{}", self.prefix, s.name);
            let json = format!("{}/json/{}", self.prefix, s.name);
            b.publish_internal(&signal, Bytes::from(signal_text(s)), true);
            b.publish_internal(&json, Bytes::from(signal_json(s)), true);
            self.topics.insert(signal);
            self.topics.insert(json);
        }
    }
}

/// Publishes until the app goes ([`super::mqtt_broker::spawn`] runs it, and ends it when the data moved away).
pub async fn run(app: WeakAppState, e: Arc<Engine>, svc: Arc<BrokerService>) {
    let b = svc.broker();
    let mut cars: HashMap<CarId, Car> = HashMap::new();
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            () = svc.changed.notified() => {}
        }
        let Some(app) = app.upgrade() else { return };
        let cfg = svc.topics.read().unwrap_or_else(|p| p.into_inner()).clone();
        let wanted: HashMap<CarId, String> =
            if cfg.on && b.enabled() { cfg.cars.iter().cloned().collect() } else { HashMap::new() };
        e.set_live_can_named(wanted.keys().copied());
        // cars no longer published (or moved to another prefix): what they left is cleared
        let gone: Vec<CarId> =
            cars.iter().filter(|(c, st)| wanted.get(c) != Some(&st.prefix)).map(|(c, _)| *c).collect();
        for c in gone {
            if let Some(mut st) = cars.remove(&c) {
                // (the broker turned off forgot its retained messages already)
                if b.enabled() {
                    st.stop(&b, true);
                }
            }
        }
        let now = Instant::now();
        let now_ms = app.now();
        drop(app);
        for (car, prefix) in wanted {
            let st = cars.entry(car).or_insert_with(|| Car::new(prefix));
            st.step(&b, e.live_can_named(car), now, now_ms);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::broker::Broker;
    use serde_json::Value;

    fn sig(name: &'static str, value: f64, label: Option<&'static str>) -> NamedNow {
        NamedNow { name, message: "ID332BattBrickMinMax", unit: "C", bus: 0, value, label, ts_ms: 1_790_000_000_123 }
    }

    #[test]
    fn the_bridges_shapes() {
        let s = sig("BMSminPackTemperature", 21.0, None);
        assert_eq!(
            signal_json(&s),
            r#"{"name":"BMSminPackTemperature","message":"ID332BattBrickMinMax","bus":0,"value":21,"unit":"C","label":null,"ts":1790000000123}"#
        );
        assert_eq!(signal_text(&s), "21");
        let s = sig("BMSmaxPackTemperature", 21.25, None);
        assert!(signal_json(&s).contains(r#""value":21.25,"#));
        assert_eq!(signal_text(&s), "21.25");
        let s = sig("DI_gear", 4.0, Some("DI_GEAR_D"));
        assert!(signal_json(&s).contains(r#""value":4,"unit":"C","label":"DI_GEAR_D","#));
        assert_eq!(signal_text(&s), "DI_GEAR_D");
        let s = sig("X", f64::NAN, None);
        assert!(signal_json(&s).contains(r#""value":null"#));
        assert_eq!(number(-2.0).as_deref(), Some("-2"));
        assert!(!level_ok("a/b") && !level_ok("a+") && level_ok("BMS_x9"));
    }

    #[test]
    fn the_packs_temperatures_go_out_under_the_bridges_names() {
        let mut min = sig("BattBrickTempMin332", 4.5, None);
        min.message = "ID332BattBrickMinMax";
        let max = sig("BattBrickTempMax332", 9.0, None);
        let out = with_aliases(vec![min, max]);
        let names: Vec<&str> = out.iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            ["BattBrickTempMin332", "BattBrickTempMax332", "BMSminPackTemperature", "BMSmaxPackTemperature"]
        );
        assert_eq!(out[2].value, 4.5);
        assert_eq!(out[3].value, 9.0);
        // the car's own name wins
        let own = sig("BMSminPackTemperature", 7.0, None);
        let out = with_aliases(vec![own, sig("BattBrickTempMin332", 4.5, None)]);
        assert_eq!(
            out.iter().filter(|s| s.name == "BMSminPackTemperature").map(|s| s.value).collect::<Vec<_>>(),
            [7.0]
        );
    }

    fn named(frames: u64, age_ms: u64, signals: Vec<NamedNow>) -> LiveCanNamed {
        LiveCanNamed {
            frames,
            arrived_ms: 1_790_000_000_000,
            age_ms,
            newest_frame_ms: 1_790_000_000_000,
            began_ms: 1_789_999_990_000,
            dbc_messages: 10,
            dbc_signals: 100,
            signals,
        }
    }

    fn gear(v: f64) -> NamedNow {
        let label = if v < 2.0 { "DI_GEAR_P" } else { "DI_GEAR_D" };
        NamedNow { message: "ID118DriveSystemStatus", unit: "", ..sig("DI_gear", v, Some(label)) }
    }

    fn sent(b: &Broker) -> u64 {
        b.snapshot().messages_in
    }

    const P: &str = "sentrymate/red-car";

    #[test]
    fn signals_go_out_on_change_at_most_2_hz_and_again_every_30_s_and_the_status_every_10_s() {
        let b = Broker::new(crate::broker::Limits::default());
        b.set_enabled(true);
        let mut car = Car::new(P.into());
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let min = |v| sig("BattBrickTempMin332", v, None);
        // the status, the pack's coolest sensor (and its bridge name), the gear: each signal and json
        car.step(&b, Some(named(2, 0, vec![min(4.5), gear(1.0)])), t0, 0);
        assert_eq!(sent(&b), 1 + 2 * 3);
        let status =
            |b: &Broker| -> Value { serde_json::from_slice(&b.retained(&format!("{P}/status")).unwrap()).unwrap() };
        assert_eq!(status(&b)["totalFrames"], 2);
        for t in ["json/BMSminPackTemperature", "json/BattBrickTempMin332", "json/DI_gear", "signal/DI_gear"] {
            assert!(b.retained(&format!("{P}/{t}")).is_some(), "{t} retained");
        }
        // unchanged: nothing
        car.step(&b, Some(named(3, 0, vec![min(4.5), gear(1.0)])), ms(250), 250);
        assert_eq!(sent(&b), 7);
        // a change within 500 ms of the last: held until then
        car.step(&b, Some(named(4, 0, vec![min(4.5), gear(4.0)])), ms(300), 300);
        assert_eq!(sent(&b), 7);
        car.step(&b, Some(named(5, 0, vec![min(4.5), gear(4.0)])), ms(500), 500);
        assert_eq!(sent(&b), 9);
        assert_eq!(&b.retained(&format!("{P}/signal/DI_gear")).unwrap()[..], b"DI_GEAR_D");
        // the status every 10 s, its totalFrames risen
        car.step(&b, Some(named(40, 0, vec![min(4.5), gear(4.0)])), ms(9_900), 9_900);
        assert_eq!(sent(&b), 9);
        car.step(&b, Some(named(41, 0, vec![min(4.5), gear(4.0)])), ms(10_000), 10_000);
        assert_eq!(sent(&b), 10);
        assert_eq!(status(&b)["totalFrames"], 41);
        car.step(&b, Some(named(80, 0, vec![min(4.5), gear(4.0)])), ms(20_000), 20_000);
        assert_eq!(sent(&b), 11);
        // unchanged values go out again 30 s after they last went (a subscriber's age check keeps them)
        car.step(&b, Some(named(90, 0, vec![min(4.5), gear(4.0)])), ms(29_999), 29_999);
        assert_eq!(sent(&b), 11);
        car.step(&b, Some(named(91, 0, vec![min(4.5), gear(4.0)])), ms(30_000), 30_000);
        assert_eq!(sent(&b), 11 + 1 + 2 * 2, "the status, and the temperature under both its names");
        car.step(&b, Some(named(92, 0, vec![min(4.5), gear(4.0)])), ms(30_500), 30_500);
        assert_eq!(sent(&b), 18, "the gear 30 s after its change");
        car.step(&b, Some(named(93, 0, vec![min(4.5), gear(4.0)])), ms(60_000), 60_000);
        assert_eq!(sent(&b), 18 + 1 + 4, "the status, and the temperature again 30 s on");
        // frames stop: offline once the newest is 15 s old, retained; the signals' topics cleared
        car.step(&b, Some(named(500, STALE_MS, vec![min(4.5), gear(4.0)])), ms(140_000), 140_000);
        assert!(b.retained(&format!("{P}/status")).is_some_and(|s| &s[..] != OFFLINE));
        car.step(&b, Some(named(500, STALE_MS + 1, vec![min(4.5), gear(4.0)])), ms(140_250), 140_250);
        assert_eq!(&b.retained(&format!("{P}/status")).unwrap()[..], OFFLINE);
        assert_eq!(b.retained(&format!("{P}/json/BMSminPackTemperature")), None);
        assert_eq!(b.retained(&format!("{P}/signal/DI_gear")), None);
        // (the stream let go altogether: the same)
        car.step(&b, Some(named(501, 0, vec![min(4.5)])), ms(141_000), 141_000);
        assert!(b.retained(&format!("{P}/json/BMSminPackTemperature")).is_some(), "live again: sent at once");
        car.step(&b, None, ms(141_250), 141_250);
        assert_eq!(&b.retained(&format!("{P}/status")).unwrap()[..], OFFLINE);
    }

    #[test]
    fn a_car_leaving_its_prefix_says_offline_then_clears_everything_under_it() {
        let b = Broker::new(crate::broker::Limits::default());
        b.set_enabled(true);
        let mut car = Car::new(P.into());
        car.step(&b, Some(named(2, 0, vec![gear(1.0)])), Instant::now(), 0);
        let before = sent(&b);
        car.stop(&b, true);
        // `offline`, the gear's two topics emptied, the status emptied
        assert_eq!(sent(&b), before + 4);
        for t in ["status", "json/DI_gear", "signal/DI_gear"] {
            assert_eq!(b.retained(&format!("{P}/{t}")), None, "{t}");
        }
        // one not live (already offline): its status emptied only
        let mut other = Car::new("garage/blue".into());
        b.publish_internal("garage/blue/status", Bytes::from_static(OFFLINE), true);
        let before = sent(&b);
        other.stop(&b, true);
        assert_eq!(sent(&b), before + 1);
        assert_eq!(b.retained("garage/blue/status"), None);
    }

    #[test]
    fn turned_off_a_live_status_goes_offline_first_and_one_already_offline_is_left() {
        let svc = BrokerService::new();
        let b = svc.broker();
        svc.apply(Some(&super::super::mqtt_broker::Stored { enabled: true, ..Default::default() }), true);
        assert!(b.enabled());
        *svc.topics.write().unwrap() =
            Config { on: true, cars: vec![(1, P.to_string()), (2, "sentrymate/blue-car".to_string())] };
        b.publish_internal(&format!("{P}/status"), Bytes::from_static(br#"{"totalFrames":3}"#), true);
        b.publish_internal("sentrymate/blue-car/status", Bytes::from_static(OFFLINE), true);
        let before = sent(&b);
        svc.apply(None, true);
        assert!(!b.enabled());
        assert_eq!(sent(&b), before + 1, "only the live one");
        // (a broker already off: nothing)
        svc.apply(None, true);
        assert_eq!(sent(&b), before + 1);
    }
}
