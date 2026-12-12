//! The fake Pi's schedules (docs/car-control.md, S and I.9): its own battery-heat schedules and warm-up, its copy of
//! the simulated car's lists ([`World::car_list`]), the list it signs of both, and what it does with an S verb.

use super::pi::{Out, World};
use bytes::Bytes;
use carlink::enc::ItemId;
use carlink::envelope::Kind;
use carlink::keys;
use carlink::registry::{self, Group};
use serde_json::{Map, Value, json};

type Fields = Map<String, Value>;

/// The keys of an item beside its type's fields.
const COMMON: [&str; 5] = ["id", "type", "ver", "origin", "at_ms"];

pub struct Scheds {
    pub n: u64,
    pub ver: u64,
    origin: &'static str,
    at_ms: u64,
    /// As published, in the order of S.2.
    items: Vec<Fields>,
    /// `ok`, `asleep`, `failed`; `never` before the first read.
    read: &'static str,
    ok_ms: Option<u64>,
    next_id: u64,
    /// The read after a write fails.
    pub read_back_fails: bool,
    /// A write of the car that no read has shown yet: its item.
    unseen: Option<String>,
    /// The warm-up heats, by a test or (`false`) by itself.
    pub heating: Option<bool>,
    /// A Stop holds the automatic heating back (until the next window, which no test here waits for).
    pub held: bool,
    pub pack_dc: (i64, i64),
    /// More that the Pi says with its list (`list`: at the top, `read`: in `car_read`) and of the warm-up (`warmup`).
    pub more: Map<String, Value>,
}

fn fields(v: Value) -> Fields {
    v.as_object().unwrap().clone()
}

/// A charge schedule's fields.
pub fn charge(name: &str, start: u64) -> Value {
    json!({ "name": name, "days": 62, "start": start, "end": 360, "one_time": false, "enabled": true,
            "lat": 37_000_000, "lon": -122_000_000 })
}

/// A battery-heat schedule's fields.
pub fn heat(name: &str, start: u64) -> Value {
    json!({ "name": name, "days": 127, "start": start, "one_time": false, "enabled": true })
}

/// The warm-up's settings.
pub fn warmup(on: bool, low_dc: i64) -> Value {
    json!({ "on": on, "mode": "range", "low_dc": low_dc, "high_dc": 211, "target_dc": 156, "how": "manual",
            "start": 300, "end": 480, "days": 127 })
}

/// `what` with more keys, as an edit of the list at `base`.
pub fn args(base: u64, what: Value, more: Value) -> Value {
    let mut v = fields(what);
    v.insert("base_version".into(), json!(base));
    v.extend(fields(more));
    Value::Object(v)
}

impl Scheds {
    pub fn new() -> Scheds {
        let mut s = Scheds {
            n: 0,
            ver: 1,
            origin: "pi",
            at_ms: 1,
            items: Vec::new(),
            read: "never",
            ok_ms: None,
            next_id: 1_790_000_100,
            read_back_fails: false,
            unseen: None,
            heating: None,
            held: false,
            pack_dc: (-31, 12),
            more: Map::new(),
        };
        s.put("wu", warmup(false, 44), "pi", 1);
        s
    }

    /// Paired: the numbers start again, the schedules stay.
    pub fn paired(&mut self) {
        (self.n, self.ver) = (0, 1);
        for i in &mut self.items {
            i.insert("ver".into(), json!(1));
        }
    }

    pub fn item(&self, id: &str) -> Option<Value> {
        self.items.iter().find(|i| i["id"] == id).map(|i| Value::Object(i.clone()))
    }

    /// Adds [`Scheds::more`] of `part`.
    fn say(&self, part: &str, to: &mut Value) {
        let more = self.more.get(part).and_then(Value::as_object);
        to.as_object_mut().unwrap().extend(more.into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())));
    }

    /// An item of the version there is.
    fn put(&mut self, id: &str, v: Value, origin: &'static str, at_ms: u64) {
        let mut item = fields(v);
        let kind = ItemId::parse(id).unwrap().item_type();
        for (k, v) in COMMON.iter().zip([json!(id), json!(kind), json!(self.ver), json!(origin), json!(at_ms)]) {
            item.insert((*k).into(), v);
        }
        self.items.retain(|i| i["id"] != id);
        self.items.push(item);
        self.items.sort_by_key(|i| ItemId::parse(i["id"].as_str().unwrap()));
    }

    /// S.3: the item is gone, or changed after `base`.
    fn conflicts(&self, id: &str, base: u64) -> bool {
        self.item(id).is_none_or(|i| i["ver"].as_u64().unwrap() > base)
    }
}

/// Whether it is the car's (not the Pi's own).
fn of_car(id: &str) -> bool {
    !ItemId::parse(id).unwrap().pi_only()
}

/// The fields of an S verb's args.
fn of_args(args: &Fields) -> Value {
    let own = |k: &str| !["base_version", "item", "type"].contains(&k);
    Value::Object(args.iter().filter(|(k, _)| own(k)).map(|(k, v)| (k.clone(), v.clone())).collect())
}

impl World {
    /// S.2: only while the Pi takes commands and its `schedules` group is on.
    pub fn shares(&self) -> bool {
        self.control_on && self.allow.contains(&Group::Schedules)
    }

    /// The list as the Pi signs it now, with the next `n`.
    pub fn sched(&mut self) -> (Kind, Bytes) {
        self.scheds.n += 1;
        let (now, shared, s) = (self.now(), self.shares(), &self.scheds);
        let mut v = json!({
            "v": 1, "car": self.slug, "vin_h": self.vin_h, "pi_kid": keys::kid(&self.public()), "n": s.n,
            "ver": s.ver, "pi_ms": now, "origin": s.origin, "at_ms": s.at_ms, "shared": shared, "tz": "Etc/UTC",
            "items": if shared { json!(s.items) } else { json!([]) },
        });
        if shared {
            v["car_read"] = json!({ "state": s.read });
            if let Some(t) = s.ok_ms {
                v["car_read"]["ok_ms"] = json!(t);
            }
            s.say("read", &mut v["car_read"]);
            s.say("list", &mut v);
        }
        (Kind::Sched, self.seal(Kind::Sched, &v))
    }

    /// A new version: what `change` does to the list, its log entry, and the list published.
    fn version(&mut self, origin: &'static str, ids: &[&str], change: impl FnOnce(&mut Scheds, u64)) -> Out {
        let now = self.now();
        let s = &mut self.scheds;
        (s.ver, s.origin, s.at_ms) = (s.ver + 1, origin, now);
        change(s, now);
        let line = self.note("sched", json!({ "ver": self.scheds.ver, "origin": origin, "items_changed": ids }));
        vec![line, self.sched()]
    }

    /// The Pi's own page saves an item, a car's among them.
    pub fn page_puts(&mut self, id: &str, v: Value) -> Out {
        if of_car(id) {
            self.car_list.insert(id.into(), v.clone());
        }
        self.version("pi", &[id], |s, now| s.put(id, v, "pi", now))
    }

    /// The Pi's own page deletes an item.
    pub fn page_removes(&mut self, id: &str) -> Out {
        self.car_list.remove(id);
        self.version("pi", &[id], |s, _| s.items.retain(|i| i["id"] != id))
    }

    /// The switch of the Pi's `schedules` group.
    pub fn share(&mut self, on: bool) -> Out {
        self.allow.retain(|g| *g != Group::Schedules);
        if on {
            self.allow.push(Group::Schedules);
        }
        self.version("pi", &[], |_, _| {})
    }

    /// A read of the car's lists when one is due (never waking it), and the list published after it. What it finds is
    /// the car's change, but for a write nobody had read back yet.
    pub fn read_car(&mut self) -> Out {
        if self.state["asleep"] == true {
            self.scheds.read = "asleep";
            return vec![self.sched()];
        }
        let unseen = self.scheds.unseen.take();
        let car = self.car_list.clone();
        let known: Vec<String> = self.scheds.items.iter().map(|i| i["id"].as_str().unwrap().to_string()).collect();
        let differs = |s: &Scheds, id: &str, v: &Value| {
            s.item(id).is_none_or(|i| {
                let mut i = fields(i);
                i.retain(|k, _| !COMMON.contains(&k.as_str()));
                Value::Object(i) != *v
            })
        };
        let new: Vec<(String, Value)> =
            car.iter().filter(|(id, v)| differs(&self.scheds, id, v)).map(|(id, v)| (id.clone(), v.clone())).collect();
        let gone: Vec<String> = known.into_iter().filter(|id| of_car(id) && !car.contains_key(id)).collect();
        (self.scheds.read, self.scheds.ok_ms) = ("ok", Some(self.now()));
        let ids: Vec<&str> = new.iter().map(|(id, _)| id.as_str()).chain(gone.iter().map(String::as_str)).collect();
        if ids.is_empty() {
            return vec![self.sched()];
        }
        let ours = unseen.is_some_and(|id| ids == [id.as_str()]);
        let origin = if ours { "sm" } else { "car" };
        self.version(origin, &ids, |s, now| {
            s.items.retain(|i| !gone.iter().any(|g| i["id"] == **g));
            new.iter().for_each(|(id, v)| s.put(id, v.clone(), origin, now));
        })
    }

    /// An accepted S verb, as S.3 "Order on the Pi" says: what is published, the list before the final.
    pub fn run_sched(&mut self, req: &Value) -> Out {
        let verb = registry::row(req["verb"].as_str().unwrap()).unwrap();
        let args = fields(req["args"].clone());
        if verb.name.starts_with("warmup-test-") {
            return self.run_test(req, verb.name == "warmup-test-start");
        }
        let base = args["base_version"].as_u64().unwrap();
        let add = verb.name == "sched-add";
        let id = match verb.name {
            "warmup-set" => "wu".to_string(),
            "sched-add" => {
                self.scheds.next_id += 1;
                let letters = match args["type"].as_str().unwrap() {
                    "charge" => "ch",
                    "precond" => "pc",
                    _ => "bh",
                };
                format!("{letters}-{}", self.scheds.next_id)
            }
            _ => args["item"].as_str().unwrap().to_string(),
        };
        let at = |ver: u64| json!({ "ver": ver, "item": id });
        if base > self.scheds.ver {
            return self.end(req, "refused", "bad_args", "", Default::default(), None);
        }
        if !add && self.scheds.conflicts(&id, base) {
            let said = at(self.scheds.ver);
            return self.end(req, "refused", "changed_on_pi", "", Default::default(), Some(said));
        }
        let heats = self.scheds.items.iter().filter(|i| i["type"] == "battery_heat").count();
        if add && args["type"] == "battery_heat" && heats >= carlink::sched::MAX_BATTERY_HEAT {
            return self.end(req, "refused", "precondition", "Too many schedules", Default::default(), None);
        }
        let delete = verb.name == "sched-delete";
        let wanted = of_args(&args);
        let mut out = Out::new();
        if of_car(&id) {
            // (asleep, it is woken for the write)
            self.state.insert("asleep".into(), json!(false));
            if let Err(code) = self.gate(verb, &args) {
                return self.end(req, "refused", code, "", Default::default(), None);
            }
            // a fresh read first: what it finds is a version of its own
            let before = self.scheds.ver;
            let read = self.read_car();
            if self.scheds.ver > before {
                out.extend(read);
            }
            if !add && self.scheds.conflicts(&id, base) {
                let said = at(self.scheds.ver);
                out.extend(self.end(req, "refused", "changed_on_pi", "", Default::default(), Some(said)));
                return out;
            }
            self.sends.push((verb.name.into(), self.now()));
            match delete {
                true => drop(self.car_list.remove(&id)),
                false => drop(self.car_list.insert(id.clone(), wanted.clone())),
            }
            if self.scheds.read_back_fails {
                self.scheds.unseen = Some(id.clone());
                let mut said = at(self.scheds.ver);
                said["read_back"] = json!(false);
                let msg = "Sent; not read back yet";
                out.extend(self.end(req, "done", "ok", msg, Default::default(), Some(said)));
                return out;
            }
            self.scheds.ok_ms = Some(self.now());
        }
        out.extend(self.version("sm", &[&id], |s, now| match delete {
            true => s.items.retain(|i| i["id"] != *id),
            false => s.put(&id, wanted, "sm", now),
        }));
        let said = at(self.scheds.ver);
        out.extend(self.end(req, "done", "ok", "", Default::default(), Some(said)));
        out
    }

    fn run_test(&mut self, req: &Value, start: bool) -> Out {
        let word = |h: Option<bool>| if h.is_some() { "heating" } else { "off" };
        let state = |h: Option<bool>| fields(json!({ "warmup_state": word(h) }));
        let was = self.scheds.heating;
        // (S.3: the Stop holds before anything is checked or sent, when there is heating on record)
        self.scheds.held |= !start && was.is_some();
        if was.is_some() == start {
            // (heating that is held back becomes this test's, Q117 and Q119; else automatic heating stays automatic)
            if start && self.scheds.held {
                self.scheds.heating = Some(true);
            }
            return self.end(req, "done", "already", "", [state(was), state(was)], None);
        }
        let verb = registry::row(req["verb"].as_str().unwrap()).unwrap();
        if let Err(code) = self.gate(verb, &Map::new()) {
            return self.end(req, "refused", code, "", [state(was), state(was)], None);
        }
        self.sends.push((verb.name.into(), self.now()));
        self.scheds.heating = start.then_some(true);
        self.end(req, "done", "ok", "", [state(was), state(self.scheds.heating)], None)
    }

    /// S.5, in a status while the Pi shares.
    pub fn warmup_status(&self) -> Value {
        let s = &self.scheds;
        let wu = s.item("wu").unwrap();
        let mut v = json!({
            "state": "off", "test": s.heating == Some(true), "pack_min_dc": s.pack_dc.0, "pack_max_dc": s.pack_dc.1,
            "in_window": true, "plugged_in": true, "since_ms": self.now(), "age_ms": 40_000,
        });
        if s.heating.is_some() {
            (v["state"], v["how"]) = (json!("heating"), wu["how"].clone());
        } else if wu["on"] == true {
            v["state"] = json!("waiting");
        }
        if s.held {
            v["held"] = json!(true);
        }
        s.say("warmup", &mut v);
        v
    }
}
