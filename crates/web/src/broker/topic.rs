//! Topic names and filters: what the broker takes ([`valid_name`], [`valid_filter`]), how a filter matches a name
//! ([`matches`]), and whether a name or a filter stays under a prefix ([`name_within`], [`filter_within`]), for the
//! logins' access ([`super::acl`]).
//!
//! Tighter than the standard: at most [`MAX_TOPIC`] bytes and [`MAX_LEVELS`] levels. As the standard says, a filter
//! that starts with a wildcard never matches a name that starts with `$`.

/// Bytes of a topic name or filter, at most.
pub const MAX_TOPIC: usize = 256;
/// Levels of a topic name or filter, at most.
pub const MAX_LEVELS: usize = 16;

fn sized(t: &str) -> bool {
    !t.is_empty() && t.len() <= MAX_TOPIC && t.split('/').count() <= MAX_LEVELS && !t.contains('\0')
}

/// A topic a message may be published on: no wildcard, within the sizes.
pub fn valid_name(t: &str) -> bool {
    sized(t) && !t.contains(['+', '#'])
}

/// A filter a client may subscribe to: `+` only as a whole level, `#` only as the whole last level.
pub fn valid_filter(f: &str) -> bool {
    if !sized(f) {
        return false;
    }
    let levels: Vec<&str> = f.split('/').collect();
    let last = levels.len() - 1;
    levels.iter().enumerate().all(|(i, l)| match *l {
        "#" => i == last,
        "+" => true,
        l => !l.contains(['+', '#']),
    })
}

/// Whether `filter` matches the topic `name` (both valid).
pub fn matches(filter: &str, name: &str) -> bool {
    if name.starts_with('$') && (filter.starts_with('+') || filter.starts_with('#')) {
        return false;
    }
    let mut f = filter.split('/');
    let mut n = name.split('/');
    loop {
        match (f.next(), n.next()) {
            (Some("#"), _) => return true,
            (Some("+"), Some(_)) => {}
            (Some(a), Some(b)) if a == b => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

/// Whether the topic `name` is `prefix` or under it.
pub fn name_within(name: &str, prefix: &str) -> bool {
    name == prefix || name.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'))
}

/// Whether every topic `filter` can match is `prefix` or under it: its first levels are the prefix's, word for word
/// (no wildcard among them).
pub fn filter_within(filter: &str, prefix: &str) -> bool {
    let mut f = filter.split('/');
    for p in prefix.split('/') {
        match f.next() {
            Some(l) if l == p => {}
            _ => return false,
        }
    }
    true
}

/// Whether two prefixes share topics (one is the other or under it).
pub fn overlap(a: &str, b: &str) -> bool {
    name_within(a, b) || name_within(b, a)
}

/// A topic prefix as Sentry USB takes one (and the broker's logins): 1 to 64 characters of `A-Z a-z 0-9 _ - /`, not
/// starting or ending with `/`, no empty level.
pub fn valid_prefix(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 64
        && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/'))
        && !p.starts_with('/')
        && !p.ends_with('/')
        && !p.contains("//")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_filters() {
        assert!(valid_name("screenmate/json/BMSminPackTemperature"));
        assert!(!valid_name("a/+/b") && !valid_name("a/#") && !valid_name(""));
        assert!(!valid_name(&"x".repeat(MAX_TOPIC + 1)));
        assert!(!valid_name(&["a"; MAX_LEVELS + 1].join("/")));
        assert!(valid_name(&["a"; MAX_LEVELS].join("/")));
        for f in ["#", "+", "a/#", "a/+/c", "+/+", "a//b", "/a"] {
            assert!(valid_filter(f), "{f}");
        }
        for f in ["a/#/b", "a#", "a/b+", "#/a", ""] {
            assert!(!valid_filter(f), "{f}");
        }
    }

    #[test]
    fn matching() {
        assert!(matches("a/+/c", "a/b/c"));
        assert!(!matches("a/+/c", "a/b/c/d"));
        assert!(matches("a/#", "a"));
        assert!(matches("a/#", "a/b/c"));
        assert!(matches("#", "a/b"));
        assert!(!matches("#", "$SYS/x"), "a $ topic is never matched by a leading wildcard");
        assert!(!matches("+/x", "$SYS/x"));
        assert!(matches("$SYS/#", "$SYS/x"));
        assert!(matches("a/b", "a/b"));
        assert!(!matches("a/b", "a/bc"));
        assert!(matches("+", "a") && !matches("+", "a/b"));
    }

    #[test]
    fn within_a_prefix() {
        assert!(name_within("screenmate/status", "screenmate"));
        assert!(name_within("screenmate", "screenmate"));
        assert!(!name_within("screenmate2/status", "screenmate"));
        assert!(filter_within("screenmate/#", "screenmate"));
        assert!(filter_within("screenmate/json/+", "screenmate"));
        assert!(filter_within("car/sm/status", "car/sm"));
        assert!(!filter_within("+/json/x", "screenmate"));
        assert!(!filter_within("#", "screenmate"));
        assert!(!filter_within("car/+/status", "car/sm"));
        assert!(!filter_within("car", "car/sm"));
        assert!(overlap("sentrymate", "sentrymate/red") && !overlap("screenmate", "sentrymate"));
    }

    #[test]
    fn prefixes_as_sentry_usb_takes_them() {
        for p in ["screenmate", "sentrymate/red-car", "car/sm", "A_b-9"] {
            assert!(valid_prefix(p), "{p}");
        }
        for p in ["", "/a", "a/", "a//b", "a b", "a+", "a#", "ä", &"x".repeat(65)] {
            assert!(!valid_prefix(p), "{p}");
        }
    }
}
