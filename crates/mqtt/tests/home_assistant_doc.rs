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

/// The guide on unknown values as the configs make them: the sensors that read an empty message as unknown (their
/// `value_template`) are named, never the claim that Home Assistant ignores an empty message on any sensor (a text
/// sensor takes it); and the charger's current and voltage are 0 once a charge ends, not only there while charging.
#[test]
fn the_guide_says_how_values_turn_unknown_and_what_a_finished_charge_leaves() {
    let doc = doc();
    // what the guide says: every text, choice or time sensor reads an empty message as None, the place excepted; a
    // number or an on/off sensor needs no template
    let unknown = doc
        .split("\n\n")
        .find(|p| p.starts_with("**Unknown is a value that stopped being known.**"))
        .expect("the guide's paragraph on unknown values")
        .replace('\n', " ");
    for claim in [
        "every text, choice or time sensor reads an empty message as `None` too (its `value_template`)",
        "a number or an on/off sensor needs no template",
        "The place is the one exception",
    ] {
        assert!(unknown.contains(claim), "the guide no longer says {claim:?}");
    }
    // and the configs so: a sensor has the template unless it is a number (a state class) or the place; a binary
    // sensor never has one
    let mut templated = 0;
    for m in configs() {
        let c: serde_json::Value = serde_json::from_str(&m.payload).unwrap();
        let has = c.get("value_template").is_some();
        templated += usize::from(has);
        let place = m.topic.ends_with("/place/config");
        if m.topic.starts_with("homeassistant/sensor/") {
            assert_eq!(has, c.get("state_class").is_none() && !place, "{}", m.topic);
        } else if m.topic.starts_with("homeassistant/binary_sensor/") {
            assert!(!has, "{}", m.topic);
        }
    }
    assert!(templated > 0);
    assert!(!doc.contains("Home Assistant ignores an empty message"), "a text sensor takes an empty message");
    for key in ["charger_current", "charger_voltage"] {
        let id = format!("`sensor.sentry_mate_c1_{key}`");
        let row = doc.lines().filter_map(cells).find(|c| c[0] == id).unwrap_or_else(|| panic!("no row for {id}"));
        let note = row.last().unwrap();
        assert!(!note.contains("Only while charging") && note.contains("0 once the charge ends"), "{key}: {note}");
    }
}
