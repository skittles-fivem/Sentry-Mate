//! A made-up local TeslaMate: an MQTT broker on 127.0.0.1 (MQTT 3.1.1, the little the server's read-only subscriber
//! uses: CONNECT, SUBSCRIBE, PINGREQ, DISCONNECT, and PUBLISH at QoS 0 to every subscriber), publishing made-up
//! `teslamate/cars/<n>/<value>` topics for TeslaMate cars 1 to n, each matched to a measured car through the HTTP API
//! as an admin matches them (`PUT /integrations/teslamate`, `PUT /integrations/teslamate/cars`).
//!
//! So the cars' stored API data grows all along, as the owner's did: in a full rebuild the API data that arrives
//! while it runs is noted and rebuilt at its switch. The values come every 5 s, and every second while a full rebuild
//! is working (the heaviest then). A car's values: online, parked in the made-up town in the open sea (0.30 N, 0.20
//! E) or driving near it, its battery going down and charging again, its odometer going up.

use crate::http::{Resp, Web};
use crate::state::{S, with};
use crate::util::{Res, Rng, Stop, nap, now_ms};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc};

/// TeslaMate's topic prefix.
pub const PREFIX: &str = "teslamate";

pub struct Broker {
    pub port: u16,
    tx: broadcast::Sender<Arc<Vec<u8>>>,
}

/// An MQTT PUBLISH at QoS 0 of `payload` to `topic`.
pub fn publish_packet(topic: &str, payload: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(topic.len() + payload.len() + 2);
    body.extend_from_slice(&(topic.len() as u16).to_be_bytes());
    body.extend_from_slice(topic.as_bytes());
    body.extend_from_slice(payload.as_bytes());
    let mut out = vec![0x30];
    let mut n = body.len();
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
    out.extend(body);
    out
}

async fn read_packet(r: &mut tokio::net::tcp::OwnedReadHalf) -> Option<(u8, Vec<u8>)> {
    let first = r.read_u8().await.ok()?;
    let (mut len, mut mul) = (0usize, 1usize);
    for _ in 0..4 {
        let b = r.read_u8().await.ok()?;
        len += usize::from(b & 0x7f) * mul;
        if b & 0x80 == 0 {
            break;
        }
        mul *= 128;
    }
    if len > 1 << 20 {
        return None;
    }
    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await.ok()?;
    Some((first, body))
}

impl Broker {
    /// A broker on 127.0.0.1 (a free port), taking any client.
    pub async fn start(s: S) -> Res<Arc<Broker>> {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.map_err(|e| e.to_string())?;
        let port = l.local_addr().map_err(|e| e.to_string())?.port();
        let (tx, _) = broadcast::channel(4096);
        let b = Arc::new(Broker { port, tx: tx.clone() });
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let _ = c.set_nodelay(true);
                with(&s, |sh| *sh.mqtt.entry("connections".into()).or_default() += 1);
                tokio::spawn(client(c, tx.subscribe(), s.clone()));
            }
        });
        Ok(b)
    }

    pub fn publish(&self, topic: &str, payload: &str) {
        let _ = self.tx.send(Arc::new(publish_packet(topic, payload)));
    }
}

/// One client: its packets read on one side, its answers and the values written on the other.
async fn client(c: tokio::net::TcpStream, mut values: broadcast::Receiver<Arc<Vec<u8>>>, s: S) {
    let (mut r, mut w) = c.into_split();
    let (answer, mut answers) = mpsc::channel::<Vec<u8>>(16);
    let reader = tokio::spawn(async move {
        let mut subscribed = false;
        while let Some((first, body)) = read_packet(&mut r).await {
            let reply = match first >> 4 {
                // CONNECT: accepted
                1 => vec![0x20, 0x02, 0x00, 0x00],
                // SUBSCRIBE: granted at QoS 0
                8 if body.len() >= 2 => {
                    subscribed = true;
                    vec![0x90, 0x03, body[0], body[1], 0x00]
                }
                12 => vec![0xd0, 0x00],
                14 => break,
                _ => continue,
            };
            if answer.send(reply).await.is_err() {
                break;
            }
            if subscribed {
                // (the writer starts sending values after the SUBACK)
                let _ = answer.send(Vec::new()).await;
                subscribed = false;
            }
        }
    });
    let mut live = false;
    loop {
        tokio::select! {
            a = answers.recv() => match a {
                Some(a) if a.is_empty() => live = true,
                Some(a) => if w.write_all(&a).await.is_err() { break },
                None => break,
            },
            v = values.recv() => match v {
                Ok(p) if live => {
                    if w.write_all(&p).await.is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    with(&s, |sh| *sh.mqtt.entry("lagged".into()).or_default() += n);
                }
                Err(_) => break,
            },
        }
    }
    reader.abort();
    with(&s, |sh| *sh.mqtt.entry("disconnects".into()).or_default() += 1);
}

/// A made-up TeslaMate car's values as they go.
struct Car {
    soc: f64,
    odo: f64,
    lat: f64,
    lon: f64,
    heading: f64,
    driving_until: u64,
    charging: bool,
    outside: f64,
}

/// Publishes TeslaMate cars 1 to `cars`' values until the run stops: every 5 s, every second while a full rebuild
/// is working.
pub async fn feed(b: Arc<Broker>, cars: u32, s: S, mut rng: Rng, mut stop: Stop) {
    let mut st: Vec<Car> = (0..cars)
        .map(|i| Car {
            soc: 55.0 + f64::from(i % 30),
            odo: 20_000.0 + f64::from(i) * 1_234.5,
            lat: 0.30,
            lon: 0.20,
            heading: 0.0,
            driving_until: 0,
            charging: false,
            outside: 12.0 + f64::from(i % 7),
        })
        .collect();
    let mut tick = 0u64;
    while !nap(&mut stop, Duration::from_secs(1)).await {
        tick += 1;
        let heavy = with(&s, |sh| sh.full.working);
        let now = now_ms();
        let mut sent = 0u64;
        for (i, c) in st.iter_mut().enumerate() {
            // (the cars spread over the 5 s)
            if !heavy && !(tick + i as u64).is_multiple_of(5) {
                continue;
            }
            let driving = now < c.driving_until;
            if !driving && !c.charging && rng.chance(0.003) {
                c.driving_until = now + 60_000 * (5 + rng.below(20));
            }
            if c.soc < 30.0 {
                c.charging = true;
            }
            if c.charging && c.soc > 80.0 {
                c.charging = false;
            }
            let speed = if driving { 30.0 + rng.unit() * 60.0 } else { 0.0 };
            if driving {
                c.heading = (c.heading + rng.unit() * 20.0 - 10.0).rem_euclid(360.0);
                let step = speed / 3600.0 * 5.0 / 111.0;
                c.lat += step * c.heading.to_radians().cos();
                c.lon += step * c.heading.to_radians().sin();
                c.odo += speed / 3600.0 * 5.0;
                c.soc -= 0.01;
            } else if c.charging {
                c.soc += 0.02;
            }
            let n = i + 1;
            let power = if driving {
                (speed * 0.2).round()
            } else if c.charging {
                -11.0
            } else {
                0.0
            };
            let values: [(&str, String); 21] = [
                ("display_name", format!("Made-up car {n}")),
                (
                    "state",
                    if c.charging {
                        "charging".into()
                    } else if driving {
                        "driving".into()
                    } else {
                        "online".into()
                    },
                ),
                ("latitude", format!("{:.6}", c.lat)),
                ("longitude", format!("{:.6}", c.lon)),
                ("heading", format!("{:.0}", c.heading)),
                ("speed", format!("{speed:.0}")),
                ("power", format!("{power:.0}")),
                ("shift_state", if driving { "D".into() } else { "P".into() }),
                ("odometer", format!("{:.2}", c.odo)),
                ("battery_level", format!("{:.0}", c.soc)),
                ("usable_battery_level", format!("{:.0}", c.soc - 1.0)),
                ("rated_battery_range_km", format!("{:.1}", c.soc * 4.4)),
                ("est_battery_range_km", format!("{:.1}", c.soc * 3.9)),
                ("plugged_in", c.charging.to_string()),
                ("charger_power", if c.charging { "11".into() } else { "0".into() }),
                ("charge_limit_soc", "80".into()),
                ("inside_temp", format!("{:.1}", 20.0 + rng.unit())),
                ("outside_temp", format!("{:.1}", c.outside)),
                ("locked", (!driving).to_string()),
                ("sentry_mode", "false".into()),
                ("tpms_pressure_fl", format!("{:.2}", 2.9 + rng.unit() * 0.05)),
            ];
            for (name, v) in values {
                b.publish(&format!("{PREFIX}/cars/{n}/{name}"), &v);
                sent += 1;
            }
        }
        with(&s, |sh| {
            *sh.mqtt.entry("published".into()).or_default() += sent;
            if heavy {
                *sh.mqtt.entry("seconds_at_the_full_rebuild_rate".into()).or_default() += 1;
            }
        });
    }
}

/// The most PUTs of the cars' match [`add`] sends (each `409 stale_version` answered by a fresh GET), and the wait
/// between two.
pub const PUT_TRIES: u32 = 20;
pub const PUT_GAP: Duration = Duration::from_millis(500);

/// How long [`add`] waits, once the server has seen every car, for the listing's `version` to hold still and every car
/// to have its display name: the server bumps the version for each new car and for each display name it saves, and
/// the names keep arriving after the cars are all seen.
const SETTLE_LIMIT: Duration = Duration::from_secs(120);

/// How the cars' match went: the PUTs it took and whether the listing held still before the first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Added {
    pub put_tries: u32,
    pub settled: bool,
}

/// Every car of the listing (`GET /integrations/teslamate/cars`), at least `n` of them, has a display name.
fn all_named(listing: &Value, n: usize) -> bool {
    let items = listing["items"].as_array().map_or(&[][..], Vec::as_slice);
    items.len() >= n && items.iter().all(|i| i["display_name"].as_str().is_some_and(|s| !s.trim().is_empty()))
}

/// Sends the cars' match until the server takes it: `put` gets the newest listing `get` gave (its `version`) and
/// sends the match with it. A `409 stale_version` (the version moved on since the GET: a car seen or a display name
/// saved) GETs again and PUTs again, at most `tries` PUTs `gap` apart; any other answer or error fails at once. Ok is
/// the PUTs it took.
pub async fn put_with_retry<G, GF, P, PF>(mut get: G, mut put: P, tries: u32, gap: Duration) -> Res<u32>
where
    G: FnMut() -> GF,
    GF: Future<Output = Res<Value>>,
    P: FnMut(Value) -> PF,
    PF: Future<Output = Res<Resp>>,
{
    let mut last = String::new();
    for n in 1..=tries {
        let listing = get().await?;
        let r = put(listing).await?;
        if r.ok() {
            return Ok(n);
        }
        if r.status != 409 || r.code() != "stale_version" {
            return Err(format!("matching the TeslaMate cars: {} {} {}", r.status, r.code(), r.short()));
        }
        last = r.short();
        if n < tries {
            tokio::time::sleep(gap).await;
        }
    }
    Err(format!("matching the TeslaMate cars: still 409 stale_version after {tries} tries: {last}"))
}

/// The local TeslaMate added on the server (the broker on 127.0.0.1, plain TCP, no password: nothing to seal) and
/// TeslaMate car `k` matched to `cars[k - 1]`, once the server has seen them all and (for at most [`SETTLE_LIMIT`])
/// its listing holds still with every car named; a version that still moves is met by [`put_with_retry`].
pub async fn add(web: &Web, port: u16, cars: &[String], stop: &mut Stop) -> Res<Added> {
    let body = json!({
        "version": 0,
        "mqtt": { "host": "127.0.0.1", "port": port, "tls": false, "prefix": PREFIX },
        "confirm_password": web.password(),
    });
    let r = web.send("PUT", "/api/v1/integrations/teslamate", body).await?;
    if !r.ok() {
        return Err(format!("adding the local TeslaMate: {} {} {}", r.status, r.code(), r.short()));
    }
    let t0 = tokio::time::Instant::now();
    const CARS: &str = "/api/v1/integrations/teslamate/cars";
    let mut seen = loop {
        let j = web.get(CARS).await?.json();
        let n = j["items"].as_array().map_or(0, Vec::len);
        if n >= cars.len() {
            break j;
        }
        if t0.elapsed() > Duration::from_secs(120) {
            return Err(format!("the server saw {n} of {} TeslaMate cars in 120 s: {j}", cars.len()));
        }
        if nap(stop, Duration::from_secs(1)).await {
            return Err("stopped".into());
        }
    };
    // (two looks a second apart with the same version and every car named: the names have arrived)
    let t1 = tokio::time::Instant::now();
    let settled = loop {
        if nap(stop, Duration::from_secs(1)).await {
            return Err("stopped".into());
        }
        let j = web.get(CARS).await?.json();
        let still = j["version"] == seen["version"] && all_named(&j, cars.len());
        seen = j;
        if still {
            break true;
        }
        if t1.elapsed() > SETTLE_LIMIT {
            break false;
        }
    };
    let items: Vec<Value> =
        cars.iter().enumerate().map(|(i, car)| json!({ "teslamate_car": (i + 1).to_string(), "match": car })).collect();
    let mut first = Some(seen);
    let get = || {
        let fresh = first.take();
        async move {
            match fresh {
                Some(j) => Ok(j),
                None => Ok(web.get(CARS).await?.json()),
            }
        }
    };
    let put = |listing: Value| {
        let body = json!({ "version": listing["version"], "items": items.clone() });
        async move { web.send("PUT", CARS, body).await }
    };
    let put_tries = put_with_retry(get, put, PUT_TRIES, PUT_GAP).await?;
    Ok(Added { put_tries, settled })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_publish_has_a_two_byte_length() {
        let p = publish_packet("teslamate/cars/1/display_name", &"x".repeat(200));
        assert_eq!(p[0], 0x30);
        let len = usize::from(p[1] & 0x7f) + usize::from(p[2]) * 128;
        assert_eq!(p[1] & 0x80, 0x80);
        assert_eq!(len, p.len() - 3);
        let short = publish_packet("t", "1");
        assert_eq!(short, vec![0x30, 4, 0, 1, b't', b'1']);
    }

    fn answer(status: u16, code: &str) -> Resp {
        let body = if code.is_empty() { json!({ "items": [] }) } else { json!({ "error": { "code": code } }) };
        Resp { status, headers: Vec::new(), body: body.to_string().into_bytes() }
    }

    /// A stubbed client: each GET's listing has the next version; the PUTs answer `answers` in turn. Returns what
    /// `put_with_retry` gave, the GETs, and the versions the PUTs were sent with.
    async fn stubbed(answers: Vec<Resp>, tries: u32) -> (Res<u32>, u32, Vec<Value>) {
        let gets = std::cell::Cell::new(0u32);
        let sent = std::cell::RefCell::new(Vec::new());
        let answers = std::cell::RefCell::new(answers.into_iter());
        let get = || {
            gets.set(gets.get() + 1);
            let v = gets.get();
            async move { Ok(json!({ "version": v, "items": [] })) }
        };
        let put = |listing: Value| {
            sent.borrow_mut().push(listing["version"].clone());
            let r = answers.borrow_mut().next().ok_or_else(|| "no answer left".to_string());
            async move { r }
        };
        let got = put_with_retry(get, put, tries, Duration::ZERO).await;
        (got, gets.get(), sent.into_inner())
    }

    #[tokio::test]
    async fn a_stale_version_gets_the_listing_again_and_puts_with_the_new_version() {
        let (got, gets, sent) =
            stubbed(vec![answer(409, "stale_version"), answer(409, "stale_version"), answer(200, "")], PUT_TRIES).await;
        assert_eq!(got, Ok(3));
        assert_eq!(gets, 3);
        assert_eq!(sent, vec![json!(1), json!(2), json!(3)]);
    }

    #[tokio::test]
    async fn a_version_that_never_holds_still_fails_after_the_last_try() {
        let all_stale = (0..PUT_TRIES).map(|_| answer(409, "stale_version")).collect();
        let (got, gets, sent) = stubbed(all_stale, PUT_TRIES).await;
        let e = got.unwrap_err();
        assert!(e.contains("still 409 stale_version after 20 tries"), "{e}");
        assert_eq!((gets, sent.len()), (PUT_TRIES, PUT_TRIES as usize));
    }

    #[tokio::test]
    async fn any_other_refusal_fails_at_once_without_a_retry() {
        let (got, gets, sent) = stubbed(vec![answer(500, "internal"), answer(200, "")], PUT_TRIES).await;
        let e = got.unwrap_err();
        assert!(e.starts_with("matching the TeslaMate cars: 500 internal"), "{e}");
        assert_eq!((gets, sent.len()), (1, 1));
        // (a 409 of another kind is no stale version either)
        let (got, gets, _) = stubbed(vec![answer(409, "conflict"), answer(200, "")], PUT_TRIES).await;
        assert!(got.is_err());
        assert_eq!(gets, 1);
    }

    #[test]
    fn the_listing_holds_still_only_with_every_car_named() {
        let l = |names: &[Option<&str>]| {
            let items: Vec<Value> = names.iter().map(|n| json!({ "display_name": n })).collect();
            json!({ "version": 4, "items": items })
        };
        assert!(all_named(&l(&[Some("Made-up car 1"), Some("Made-up car 2")]), 2));
        assert!(!all_named(&l(&[Some("Made-up car 1"), None]), 2));
        assert!(!all_named(&l(&[Some("Made-up car 1"), Some(" ")]), 2));
        assert!(!all_named(&l(&[Some("Made-up car 1")]), 2));
    }
}
