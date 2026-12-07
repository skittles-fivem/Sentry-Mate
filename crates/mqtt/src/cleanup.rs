//! Clearing what an earlier layout left on the broker, after a saved change of the settings: Home Assistant discovery
//! turned off, or its prefix or the topic prefix changed, or cars taken out of the set that publishes. Everything the
//! publisher sends is retained, so without this the broker would keep the old discovery configs (Home Assistant keeps
//! the old devices) and the old values, of a car the owner chose to keep out of it too.
//!
//! One connection of its own with the earlier settings (client id `<client id>-cleanup`, no last will), empty retained
//! messages on the old topics, every one acknowledged, then a clean disconnect. Bounded in time: the connect timeout
//! plus a few seconds per thousand messages.

use crate::discovery;
use crate::error::Error;
use crate::render::{self, Layout, Message};
use crate::settings::Settings;
use model::CarId;
use rumqttc::{AsyncClient, NetworkOptions, Packet, QoS};
use std::time::Duration;

/// What an earlier layout left that the new one no longer covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leftovers {
    /// The values (and the connection's status) under the old topic prefix.
    pub values: bool,
    /// The Home Assistant discovery configs under the old prefixes.
    pub discovery: bool,
}

/// What publishing with `old` left that `new` does not take over (`None`: nothing). Turning publishing off leaves
/// everything (Home Assistant shows the cars as unavailable); so does a change of broker.
pub fn leftovers(old: &Settings, new: &Settings) -> Option<Leftovers> {
    if !old.enabled || !new.enabled || old.broker != new.broker {
        return None;
    }
    let values = old.prefix != new.prefix;
    // the device ids come from the topic prefix, so a new one makes new devices
    let discovery = old.discovery && (!new.discovery || old.discovery_prefix != new.discovery_prefix || values);
    (values || discovery).then_some(Leftovers { values, discovery })
}

/// The empty retained messages that clear `what` of `cars` under `old`'s layout.
pub fn messages(old: &Settings, cars: &[CarId], what: Leftovers) -> Result<Vec<Message>, Error> {
    let layout = Layout::new(old)?;
    let mut out = Vec::new();
    for &car in cars {
        if what.discovery {
            out.extend(discovery::removals(&layout, car));
        }
        if what.values {
            out.extend(render::clear_messages(&layout, car));
        }
    }
    if what.values {
        out.push(Message { topic: layout.topics.status(), payload: String::new(), retain: true, car: None });
    }
    Ok(out)
}

/// The cars of `all` that `old` published and `new` no longer does (taken out of the chosen set, or every car before
/// and a list now): their values and Home Assistant devices stay on the broker otherwise. None when publishing was
/// turned off or the broker changed, as [`leftovers`]: nothing is cleared on a broker that is not used any more.
pub fn dropped_cars(old: &Settings, new: &Settings, all: &[CarId]) -> Vec<CarId> {
    if !old.enabled || !new.enabled || old.broker != new.broker {
        return Vec::new();
    }
    all.iter().copied().filter(|&car| old.includes(car) && !new.includes(car)).collect()
}

/// The empty retained messages that clear `cars` under `old`'s layout: their values, and with `discovery` their Home
/// Assistant devices. Never the connection's status topic, as [`messages`] does: the cars still published share it,
/// and Home Assistant would show every one of them unavailable.
pub fn messages_for_cars(old: &Settings, cars: &[CarId], discovery: bool) -> Result<Vec<Message>, Error> {
    let layout = Layout::new(old)?;
    let mut out = Vec::new();
    for &car in cars {
        if discovery {
            out.extend(discovery::removals(&layout, car));
        }
        out.extend(render::clear_messages(&layout, car));
    }
    Ok(out)
}

/// Everything a saved change from `old` to `new` leaves to clear for the server's cars (`all`), each topic once: what
/// [`leftovers`] finds, for every car, and the cars dropped from the set ([`dropped_cars`]) under the old layout.
pub fn after_change(old: &Settings, new: &Settings, all: &[CarId]) -> Result<Vec<Message>, Error> {
    let what = leftovers(old, new);
    let mut out = match what {
        Some(w) => messages(old, all, w)?,
        None => Vec::new(),
    };
    // a new topic prefix clears every car's values already, and its devices with discovery on before
    if what.is_some_and(|w| w.values) {
        return Ok(out);
    }
    let discovery = old.discovery && !what.is_some_and(|w| w.discovery);
    out.extend(messages_for_cars(old, &dropped_cars(old, new, all), discovery)?);
    Ok(out)
}

/// Sends `msgs` with the connection settings of `old` and waits until the broker has acknowledged every one. The
/// number sent, or why it failed (a code as [`crate::probe::Probe::error`] gives them, and words).
pub async fn clear(old: &Settings, msgs: Vec<Message>) -> Result<usize, (&'static str, String)> {
    let total = msgs.len();
    if total == 0 {
        return Ok(0);
    }
    let (options, broker, _) = crate::probe::options(old, "-cleanup").map_err(|(code, why, _)| (code, why))?;
    let (client, mut eventloop) = AsyncClient::new(options, 64);
    let mut net = NetworkOptions::new();
    let connect_s = u64::from(old.limits.connect_timeout_s.max(1));
    net.set_connection_timeout(connect_s);
    eventloop.set_network_options(net);
    let within = Duration::from_secs(connect_s + 5 + 5 * (total as u64).div_ceil(1000));
    let mut sender: Option<tokio::task::JoinHandle<()>> = None;
    let mut waiting = Some(msgs);
    let run = async {
        let mut acked = 0usize;
        loop {
            match eventloop.poll().await {
                Ok(rumqttc::Event::Incoming(Packet::ConnAck(_))) => {
                    if let Some(msgs) = waiting.take() {
                        let c = client.clone();
                        sender = Some(tokio::spawn(async move {
                            for m in msgs {
                                if c.publish(m.topic, QoS::AtLeastOnce, m.retain, m.payload).await.is_err() {
                                    return;
                                }
                            }
                        }));
                    }
                }
                Ok(rumqttc::Event::Incoming(Packet::PubAck(_))) => {
                    acked += 1;
                    if acked >= total {
                        let _ = client.try_disconnect();
                        let _ = tokio::time::timeout(Duration::from_secs(1), eventloop.poll()).await;
                        return Ok(acked);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    return Err((crate::probe::classify(&e), format!("{broker}: {}", crate::worker::explain(&e))));
                }
            }
        }
    };
    let r = match tokio::time::timeout(within, run).await {
        Ok(r) => r,
        Err(_) => Err(("timeout", format!("{broker} did not take the clean-up within {} s.", within.as_secs()))),
    };
    if let Some(s) = sender {
        s.abort();
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> Settings {
        Settings { enabled: true, broker: "mqtts://broker.lan".into(), discovery: true, ..Settings::default() }
    }

    #[test]
    fn what_a_change_leaves() {
        let old = on();
        assert_eq!(leftovers(&old, &old), None, "nothing changed");
        let off = Settings { discovery: false, ..on() };
        assert_eq!(leftovers(&old, &off), Some(Leftovers { values: false, discovery: true }));
        assert_eq!(leftovers(&off, &old), None, "turning discovery on leaves nothing");
        let renamed = Settings { prefix: "cars2".into(), ..on() };
        assert_eq!(leftovers(&old, &renamed), Some(Leftovers { values: true, discovery: true }));
        assert_eq!(
            leftovers(&off, &Settings { prefix: "cars2".into(), ..off.clone() }),
            Some(Leftovers { values: true, discovery: false })
        );
        let ha = Settings { discovery_prefix: "ha".into(), ..on() };
        assert_eq!(leftovers(&old, &ha), Some(Leftovers { values: false, discovery: true }));
        assert_eq!(leftovers(&old, &Settings { enabled: false, discovery: false, ..on() }), None, "publishing off");
        assert_eq!(leftovers(&Settings { enabled: false, ..on() }, &off), None, "nothing was published");
    }

    #[test]
    fn the_messages_are_empty_and_retained_on_the_old_topics() {
        let old = on();
        let m = messages(&old, &[1, 2], Leftovers { values: true, discovery: true }).unwrap();
        assert!(m.iter().all(|m| m.retain && m.payload.is_empty()));
        assert!(m.iter().any(|m| m.topic == "homeassistant/sensor/sentry-mate_c2/soc/config"));
        assert!(m.iter().any(|m| m.topic == "sentry-mate/cars/c1/soc"));
        assert_eq!(m.last().map(|m| m.topic.as_str()), Some("sentry-mate/status"));
        let only = messages(&old, &[1], Leftovers { values: false, discovery: true }).unwrap();
        assert!(only.iter().all(|m| m.topic.starts_with("homeassistant/")));
    }

    fn only(cars: &[CarId]) -> Settings {
        Settings { cars: Some(cars.iter().copied().collect()), ..on() }
    }

    #[test]
    fn the_cars_dropped_from_the_set() {
        let all = [1, 2, 3];
        // narrowed: every car, then a list; a list, then a shorter one; an empty list publishes none
        assert_eq!(dropped_cars(&on(), &only(&[2]), &all), vec![1, 3]);
        assert_eq!(dropped_cars(&only(&[1, 2]), &only(&[2]), &all), vec![1]);
        assert_eq!(dropped_cars(&only(&[1, 2]), &only(&[]), &all), vec![1, 2]);
        // widened or the same: nothing to clear
        assert_eq!(dropped_cars(&only(&[2]), &on(), &all), Vec::<CarId>::new());
        assert_eq!(dropped_cars(&only(&[2]), &only(&[1, 2]), &all), Vec::<CarId>::new());
        assert_eq!(dropped_cars(&only(&[2]), &only(&[2]), &all), Vec::<CarId>::new());
        assert_eq!(dropped_cars(&on(), &on(), &all), Vec::<CarId>::new());
        // a car the server no longer has is not cleared again
        assert_eq!(dropped_cars(&only(&[1, 9]), &only(&[]), &all), vec![1]);
        // another broker, or publishing off: the old one is not touched, as for the layout
        let moved = Settings { broker: "mqtts://broker2.example".into(), ..only(&[2]) };
        assert_eq!(dropped_cars(&on(), &moved, &all), Vec::<CarId>::new());
        let off = Settings { enabled: false, ..only(&[2]) };
        assert_eq!(dropped_cars(&on(), &off, &all), Vec::<CarId>::new());
        assert_eq!(dropped_cars(&Settings { enabled: false, ..on() }, &only(&[2]), &all), Vec::<CarId>::new());
    }

    #[test]
    fn a_dropped_car_is_cleared_without_the_status_topic() {
        let m = messages_for_cars(&on(), &[1], true).unwrap();
        assert!(m.iter().all(|m| m.retain && m.payload.is_empty() && m.car == Some(1)));
        assert!(m.iter().any(|m| m.topic == "homeassistant/sensor/sentry-mate_c1/soc/config"));
        assert!(m.iter().any(|m| m.topic == "homeassistant/device_tracker/sentry-mate_c1/location/config"));
        assert!(m.iter().any(|m| m.topic == "sentry-mate/cars/c1/soc"));
        assert!(!m.iter().any(|m| m.topic == "sentry-mate/status"), "the other cars stay available");
        let values = messages_for_cars(&on(), &[1], false).unwrap();
        assert!(values.iter().all(|m| m.topic.starts_with("sentry-mate/cars/c1/")));
    }

    #[test]
    fn after_a_change_each_topic_is_cleared_once() {
        let topics = |old: &Settings, new: &Settings| -> Vec<String> {
            after_change(old, new, &[1, 2]).unwrap().into_iter().map(|m| m.topic).collect()
        };
        // narrowed alone: car 1's values and device, nothing of car 2, never the status
        let t = topics(&on(), &only(&[2]));
        assert!(t.contains(&"sentry-mate/cars/c1/soc".to_string()));
        assert!(t.contains(&"homeassistant/sensor/sentry-mate_c1/soc/config".to_string()));
        assert!(!t.iter().any(|t| t.contains("/c2/") || t.contains("_c2/") || t == "sentry-mate/status"), "{t:?}");
        // the same set or a wider one: nothing
        assert!(topics(&only(&[2]), &on()).is_empty());
        assert!(topics(&on(), &on()).is_empty());
        // narrowed with discovery turned off: every device goes, and car 1's values; once each
        let t = topics(&on(), &Settings { discovery: false, ..only(&[2]) });
        let mut once = t.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), t.len(), "no topic twice");
        assert!(t.contains(&"homeassistant/sensor/sentry-mate_c2/soc/config".to_string()));
        assert!(t.contains(&"sentry-mate/cars/c1/soc".to_string()));
        assert!(!t.contains(&"sentry-mate/cars/c2/soc".to_string()));
        // narrowed with a new topic prefix: every car's old values, devices and the old status, once each
        let t = topics(&on(), &Settings { prefix: "cars2".into(), ..only(&[2]) });
        let mut once = t.clone();
        once.sort();
        once.dedup();
        assert_eq!(once.len(), t.len(), "no topic twice");
        assert!(t.contains(&"sentry-mate/status".to_string()), "the old prefix's status goes with the layout");
        // narrowed with discovery off before: values alone
        let plain = Settings { discovery: false, ..on() };
        let t = topics(&plain, &Settings { cars: Some([2].into_iter().collect()), ..plain.clone() });
        assert!(!t.is_empty() && t.iter().all(|t| t.starts_with("sentry-mate/cars/c1/")), "{t:?}");
        // another broker: nothing
        assert!(topics(&on(), &Settings { broker: "mqtts://broker2.example".into(), ..only(&[2]) }).is_empty());
    }
}
