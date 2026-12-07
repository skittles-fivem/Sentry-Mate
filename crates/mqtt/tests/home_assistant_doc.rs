//! docs/home-assistant.md against the code, so the guide can't drift: every entity a car gets is in its table, by
//! the id Sentry Mate asks Home Assistant for and by its name, and no row is left of one that is gone; every value
//! topic, event type and test error code is named; and the guide's addresses are made-up ones (the repo is public).

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use mqtt::{CarInfo, Event, Field, Settings};
use std::collections::{BTreeMap, BTreeSet};

fn doc() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/home-assistant.md")).unwrap()
}

/// The cells of a Markdown table row, trimmed; `None` for a line that is not one.
fn cells(line: &str) -> Option<Vec<&str>> {
    let inner = line.trim().strip_prefix('|')?.strip_suffix('|')?;
    Some(inner.split('|').map(str::trim).collect())
}

/// The entity table's rows, by the entity id in their first cell (`sensor.sentry_mate_c1_soc`), with their name.
fn entity_rows(doc: &str) -> BTreeMap<String, String> {
    let mut rows = BTreeMap::new();
    for line in doc.lines() {
        let Some(c) = cells(line) else { continue };
        let Some(id) = c[0].strip_prefix('`').and_then(|s| s.strip_suffix('`')) else { continue };
        if id.contains(".sentry_mate_c1_") {
            assert!(rows.insert(id.to_string(), c[1].to_string()).is_none(), "{id} is in the table twice");
        }
    }
    rows
}

/// What car 1 sends with discovery and location publishing on: every config there is, the tracker's included.
fn configs() -> Vec<mqtt::Message> {
    let settings = Settings { discovery: true, publish_location: true, ..Settings::default() };
    let layout = mqtt::Layout::new(&settings).unwrap();
    mqtt::discovery::configs(&layout, 1, &CarInfo::default())
}

#[test]
fn every_entity_is_in_the_guide() {
    let doc = doc();
    let rows = entity_rows(&doc);
    let mut sent = BTreeSet::new();
    for m in configs() {
        let v: serde_json::Value = serde_json::from_str(&m.payload).unwrap();
        let id = v["default_entity_id"].as_str().unwrap();
        let name = v["name"].as_str().unwrap();
        let row = rows.get(id).unwrap_or_else(|| panic!("{id} ({name}) is not in docs/home-assistant.md"));
        assert_eq!(row, name, "{id}: the guide's name is not the one Home Assistant gets");
        sent.insert(id.to_string());
    }
    let stale: Vec<_> = rows.keys().filter(|id| !sent.contains(*id)).collect();
    assert!(stale.is_empty(), "the guide lists entities no car gets: {stale:?}");
}

#[test]
fn every_topic_event_type_and_error_code_is_named() {
    let doc = doc();
    for f in Field::ALL {
        let key = f.key();
        assert!(
            doc.contains(&format!("_c1_{key}`")) || doc.contains(&format!("`{key}`")),
            "the value topic {key} is not in docs/home-assistant.md"
        );
    }
    for t in Event::TYPES {
        assert!(doc.contains(&format!("`{t}`")), "the event type {t} is not in docs/home-assistant.md");
    }
    // the test's codes: each has a row in the troubleshooting table
    for code in mqtt::probe::CODES {
        assert!(
            doc.lines().any(|l| cells(l).is_some_and(|c| c[0] == format!("`{code}`"))),
            "the error code {code} has no row in docs/home-assistant.md"
        );
    }
}

#[test]
fn only_made_up_addresses() {
    let doc = doc();
    for (at, _) in doc.match_indices("://") {
        let host: String =
            doc[at + 3..].chars().take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')).collect();
        assert!(
            host.ends_with(".example") || host.starts_with("192.0.2."),
            "{host:?} in docs/home-assistant.md is not a made-up address"
        );
    }
}
