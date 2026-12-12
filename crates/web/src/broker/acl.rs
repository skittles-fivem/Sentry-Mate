//! What a login may do, checked on every SUBSCRIBE and PUBLISH (and on a CONNECT's will).
//!
//! - **Publish and read under its prefix** ([`Access::Bridge`], the CAN Bridge app): PUBLISH and SUBSCRIBE only on
//!   its prefix and under it; its will too.
//! - **Read only** ([`Access::Read`], Sentry USB): SUBSCRIBE only under one of its prefixes; it publishes nothing
//!   (a will it gives is dropped).
//! - **A car's control link** ([`Access::CarLink`], the Pi of a paired Sentry USB; docs/car-control.md C.2):
//!   SUBSCRIBE only to `sentrymate-cmd/<car>/req`; PUBLISH only on its `res`, `status`, `log` and `sched`, retained
//!   only on `sched`; its will only on `will`, not retained. Anything else closes its connection.
//! - Never another login: anything under [`CMD_ROOT`], whatever its prefixes say.
//! - Never anyone: `$` topics (`$SYS`...), and a filter that starts with a wildcard (`#`, `+/...`): a login never
//!   reads more than its prefixes, whatever other logins publish.
//!
//! Sentry Mate's own topics ([`super::Broker::publish_internal`]) are published without a login.

use super::topic::{filter_within, name_within};

/// The first level of the car-control topics (`sentrymate-cmd/<car>/...`): the control links' and Sentry Mate's only.
pub const CMD_ROOT: &str = "sentrymate-cmd";

/// Whether a topic, a filter or a prefix is [`CMD_ROOT`] or under it (its first level is).
pub fn is_cmd(topic: &str) -> bool {
    topic.split('/').next() == Some(CMD_ROOT)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Bridge {
        prefix: String,
    },
    Read {
        prefixes: Vec<String>,
    },
    /// A car's control link: `car` is its slug (`c1`).
    CarLink {
        car: String,
    },
}

impl Access {
    pub fn word(&self) -> &'static str {
        match self {
            Access::Bridge { .. } => "bridge",
            Access::Read { .. } => "read",
            Access::CarLink { .. } => "carlink",
        }
    }

    /// The car of a control link's login.
    pub fn car(&self) -> Option<&str> {
        match self {
            Access::CarLink { car } => Some(car),
            _ => None,
        }
    }

    /// The last level of `topic` when the rest is this control link's own root (`sentrymate-cmd/<car>`).
    fn own_leaf<'a>(&self, topic: &'a str) -> Option<&'a str> {
        let (root, leaf) = topic.rsplit_once('/')?;
        let (cmd, car) = root.split_once('/')?;
        (cmd == CMD_ROOT && self.car() == Some(car)).then_some(leaf)
    }

    /// Whether it may publish on `topic` (a valid name) with this QoS and retain flag. Only a control link is held to
    /// the flags here (the broker closes a QoS 2 publish of any login).
    pub fn may_publish_with(&self, topic: &str, qos: u8, retain: bool) -> bool {
        match self {
            Access::CarLink { .. } => {
                self.may_publish(topic) && qos <= 1 && (!retain || self.own_leaf(topic) == Some("sched"))
            }
            _ => self.may_publish(topic),
        }
    }

    /// Whether it may publish on `topic` (a valid name).
    pub fn may_publish(&self, topic: &str) -> bool {
        match self {
            Access::Bridge { prefix } => !topic.starts_with('$') && !is_cmd(topic) && name_within(topic, prefix),
            Access::Read { .. } => false,
            Access::CarLink { .. } => {
                self.own_leaf(topic).is_some_and(|l| ["res", "status", "log", "sched"].contains(&l))
            }
        }
    }

    /// Whether it may subscribe to `filter` (a valid filter).
    pub fn may_subscribe(&self, filter: &str) -> bool {
        if filter.starts_with(['$', '+', '#']) {
            return false;
        }
        match self {
            Access::CarLink { .. } => self.own_leaf(filter) == Some("req"),
            _ if is_cmd(filter) => false,
            Access::Bridge { prefix } => filter_within(filter, prefix),
            Access::Read { prefixes } => prefixes.iter().any(|p| filter_within(filter, p)),
        }
    }

    /// Whether a will on `topic` (with its retain flag) is kept: `Some(true)` kept, `Some(false)` refused (CONNACK 5), `None` dropped.
    pub fn will(&self, topic: &str, retain: bool) -> Option<bool> {
        match self {
            Access::Bridge { .. } => Some(self.may_publish(topic)),
            Access::Read { .. } => None,
            Access::CarLink { .. } => Some(!retain && self.own_leaf(topic) == Some("will")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bridge_stays_under_its_prefix() {
        let a = Access::Bridge { prefix: "screenmate".into() };
        assert!(a.may_publish("screenmate/status") && a.may_publish("screenmate/json/X"));
        assert!(!a.may_publish("screenmate2/status") && !a.may_publish("sentrymate/red/status"));
        assert!(a.may_subscribe("screenmate/#") && !a.may_subscribe("#") && !a.may_subscribe("+/status"));
        assert_eq!(a.will("screenmate/status", true), Some(true));
        assert_eq!(a.will("other/status", true), Some(false));
    }

    #[test]
    fn a_reader_reads_only_its_prefixes_and_publishes_nothing() {
        let a = Access::Read { prefixes: vec!["screenmate".into(), "sentrymate".into()] };
        assert!(!a.may_publish("screenmate/status"));
        assert!(a.may_subscribe("screenmate/json/BMSminPackTemperature"));
        assert!(a.may_subscribe("sentrymate/red/status"));
        for f in ["#", "+/status", "$SYS/#", "other/x", "screenmat/x"] {
            assert!(!a.may_subscribe(f), "{f}");
        }
        assert_eq!(a.will("screenmate/status", true), None);
    }

    #[test]
    fn a_car_link_reads_its_commands_and_publishes_its_own_four_topics() {
        let a = Access::CarLink { car: "c1".into() };
        assert_eq!((a.word(), a.car()), ("carlink", Some("c1")));
        assert!(a.may_subscribe("sentrymate-cmd/c1/req"));
        for f in [
            "#",
            "+/c1/req",
            "sentrymate-cmd/#",
            "sentrymate-cmd/+/req",
            "sentrymate-cmd/c1",
            "sentrymate-cmd/c1/#",
            "sentrymate-cmd/c1/+",
            "sentrymate-cmd/c1/req/#",
            "sentrymate-cmd/c1/req/x",
            "sentrymate-cmd/c1/res",
            "sentrymate-cmd/c1/sched",
            "sentrymate-cmd/c2/req",
            "sentrymate-cmd/c11/req",
            "sentrymate-cmd/x/c1/req",
            "sentrymate/red/status",
            "$SYS/#",
            "req",
        ] {
            assert!(!a.may_subscribe(f), "{f}");
        }
        for leaf in ["res", "status", "log", "sched"] {
            let t = format!("sentrymate-cmd/c1/{leaf}");
            assert!(a.may_publish_with(&t, 0, false) && a.may_publish_with(&t, 1, false), "{t}");
            assert!(!a.may_publish_with(&t, 2, false), "{t} at QoS 2");
            assert_eq!(a.may_publish_with(&t, 1, true), leaf == "sched", "{t} retained");
            assert!(!a.may_publish_with(&format!("sentrymate-cmd/c2/{leaf}"), 1, false), "another car's {leaf}");
        }
        for t in [
            "sentrymate-cmd/c1/req",
            "sentrymate-cmd/c1/will",
            "sentrymate-cmd/c1",
            "sentrymate-cmd/c1/res/x",
            "sentrymate/red/status",
            "canbridge/status",
        ] {
            assert!(!a.may_publish_with(t, 1, false), "{t}");
        }
        assert_eq!(a.will("sentrymate-cmd/c1/will", false), Some(true));
        for (t, retain) in [
            ("sentrymate-cmd/c1/will", true),
            ("sentrymate-cmd/c2/will", false),
            ("sentrymate-cmd/c1/status", false),
            ("other/will", false),
        ] {
            assert_eq!(a.will(t, retain), Some(false), "{t} {retain}");
        }
    }

    #[test]
    fn no_other_login_gets_near_the_car_control_topics() {
        let a = Access::Read { prefixes: vec!["sentrymate".into()] };
        assert!(!a.may_subscribe("sentrymate-cmd/#") && a.may_subscribe("sentrymate/#"));
        // even one stored with such a prefix
        let r = Access::Read { prefixes: vec!["sentrymate-cmd".into(), "sentrymate-cmd/c1".into()] };
        let b = Access::Bridge { prefix: "sentrymate-cmd".into() };
        for f in ["sentrymate-cmd", "sentrymate-cmd/#", "sentrymate-cmd/c1/req", "sentrymate-cmd/+/sched"] {
            assert!(!r.may_subscribe(f) && !b.may_subscribe(f), "{f}");
        }
        assert!(!b.may_publish_with("sentrymate-cmd/c1/sched", 1, true));
        assert!(!b.may_publish("sentrymate-cmd/c1/res"));
        assert_eq!(b.will("sentrymate-cmd/c1/will", false), Some(false));
        // a name that only begins the same is anyone's
        assert!(Access::Bridge { prefix: "sentrymate-cmd2".into() }.may_publish("sentrymate-cmd2/x"));
    }
}
