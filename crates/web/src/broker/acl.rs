//! What a login may do, checked on every SUBSCRIBE and PUBLISH (and on a CONNECT's will).
//!
//! - **Publish and read under its prefix** ([`Access::Bridge`], the CAN Bridge app): PUBLISH and SUBSCRIBE only on
//!   its prefix and under it; its will too.
//! - **Read only** ([`Access::Read`], Sentry USB): SUBSCRIBE only under one of its prefixes; it publishes nothing
//!   (a will it gives is dropped).
//! - Never anyone: `$` topics (`$SYS`...), and a filter that starts with a wildcard (`#`, `+/...`): a login never
//!   reads more than its prefixes, whatever other logins publish.
//!
//! Sentry Mate's own topics ([`super::Broker::publish_internal`]) are published without a login.

use super::topic::{filter_within, name_within};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    Bridge { prefix: String },
    Read { prefixes: Vec<String> },
}

impl Access {
    pub fn word(&self) -> &'static str {
        match self {
            Access::Bridge { .. } => "bridge",
            Access::Read { .. } => "read",
        }
    }

    /// Whether it may publish on `topic` (a valid name).
    pub fn may_publish(&self, topic: &str) -> bool {
        match self {
            Access::Bridge { prefix } => !topic.starts_with('$') && name_within(topic, prefix),
            Access::Read { .. } => false,
        }
    }

    /// Whether it may subscribe to `filter` (a valid filter).
    pub fn may_subscribe(&self, filter: &str) -> bool {
        if filter.starts_with(['$', '+', '#']) {
            return false;
        }
        match self {
            Access::Bridge { prefix } => filter_within(filter, prefix),
            Access::Read { prefixes } => prefixes.iter().any(|p| filter_within(filter, p)),
        }
    }

    /// Whether a will on `topic` is kept: `Some(true)` kept, `Some(false)` refused (CONNACK 5), `None` dropped.
    pub fn will(&self, topic: &str) -> Option<bool> {
        match self {
            Access::Bridge { .. } => Some(self.may_publish(topic)),
            Access::Read { .. } => None,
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
        assert_eq!(a.will("screenmate/status"), Some(true));
        assert_eq!(a.will("other/status"), Some(false));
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
        assert_eq!(a.will("screenmate/status"), None);
    }
}
