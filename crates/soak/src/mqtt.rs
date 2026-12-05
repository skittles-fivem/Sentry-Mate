//! A made-up local TeslaMate: an MQTT broker on 127.0.0.1 (MQTT 3.1.1, the little the server's read-only subscriber
//! uses: CONNECT, SUBSCRIBE, PINGREQ, DISCONNECT, and PUBLISH at QoS 0 to every subscriber), publishing made-up
//! `teslamate/cars/<n>/<value>` topics for TeslaMate cars 1 to n, each matched to a measured car through the HTTP API
//! as an admin matches them (`PUT /integrations/teslamate`, `PUT /integrations/teslamate/cars`).
//!
//! So the cars' stored API data grows all along, as the owner's did: in a full rebuild the API data that arrives
//! while it runs is noted and rebuilt at its switch. The values come every 5 s, and every second while a full rebuild
//! is working (the heaviest then). A car's values: online, parked in the made-up town in the open sea (0.30 N, 0.20
//! E) or driving near it, its battery going down and charging again, its odometer going up.

use crate::http::Web;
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

/// The local TeslaMate added on the server (the broker on 127.0.0.1, plain TCP, no password: nothing to seal) and
/// TeslaMate car `k` matched to `cars[k - 1]`, once the server has seen them all.
pub async fn add(web: &Web, port: u16, cars: &[String], stop: &mut Stop) -> Res<()> {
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
    let seen = loop {
        let j = web.get("/api/v1/integrations/teslamate/cars").await?.json();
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
    let items: Vec<Value> =
        cars.iter().enumerate().map(|(i, car)| json!({ "teslamate_car": (i + 1).to_string(), "match": car })).collect();
    let r = web
        .send("PUT", "/api/v1/integrations/teslamate/cars", json!({ "version": seen["version"], "items": items }))
        .await?;
    if !r.ok() {
        return Err(format!("matching the TeslaMate cars: {} {} {}", r.status, r.code(), r.short()));
    }
    Ok(())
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
}
