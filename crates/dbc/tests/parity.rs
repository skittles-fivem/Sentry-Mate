#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! The decoder gives exactly what Sentry Six Manager's decoder gives (expected files made by
//! `expected-from-sentry-manager.js` from its own code): per series, count, first, last, min, max and sum.

use dbc::{Decoder, Profile};
use logfmt::{Limits, Line};
use std::collections::BTreeMap;

fn decode_all(xz: &[u8], sidecar: &serde_json::Value) -> BTreeMap<String, [f64; 6]> {
    let mut d = Decoder::new(Profile::Tesla3Y, sidecar);
    let mut out: BTreeMap<String, [f64; 6]> = BTreeMap::new();
    logfmt::read_log(xz, Limits::default(), |l| {
        let Line::Frame(f) = Line::parse(l) else { return };
        for (sig, v) in d.decode(&f) {
            let s = out.entry(sig.series.clone()).or_insert([0.0, v, v, v, v, 0.0]);
            s[0] += 1.0;
            s[2] = v;
            if v < s[3] {
                s[3] = v;
            }
            if v > s[4] {
                s[4] = v;
            }
            s[5] += v;
        }
    })
    .unwrap();
    out
}

fn expected(json: &str) -> BTreeMap<String, [f64; 6]> {
    let v: BTreeMap<String, Vec<f64>> = serde_json::from_str(json).unwrap();
    v.into_iter().map(|(k, a)| (k, [a[0], a[1], a[2], a[3], a[4], a[5]])).collect()
}

/// Signals this decoder's override has and Sentry Six Manager's does not: 0x219's tyre temperatures and sensor
/// batteries on pages 0-3 (Sentry's override.dbc gives 0x219 its pressures only, so its expected files never have
/// them). Only allowed as extra: one of them missing is still a difference. Their values are checked by
/// `the_tyre_sensors_decode_from_0x219_pages_0_to_3` below. And Service Mode Plus (0x284, bit 36), which Sentry does
/// not read: checked by `service_mode_plus_decodes_from_bit_36_of_0x284` below.
const OURS_ONLY: [&str; 9] = [
    "VCSEC_TPMSTemperature0",
    "VCSEC_TPMSTemperature1",
    "VCSEC_TPMSTemperature2",
    "VCSEC_TPMSTemperature3",
    "VCSEC_TPMSBatVoltage0",
    "VCSEC_TPMSBatVoltage1",
    "VCSEC_TPMSBatVoltage2",
    "VCSEC_TPMSBatVoltage3",
    "UIserviceModePlus284",
];

/// Signals this decoder reads otherwise than Sentry Six Manager on purpose: the drive units' power (0x266, 0x2E5) from
/// bit 41, where a current Model Y sends it (docs/rebuilds.md#rules-11), and those messages' power limit and excess
/// heat fields, which the power and its sign take up there, left out. Checked by
/// `the_drive_units_power_decodes_from_bit_41` below. And the wheel of each of 0x219's tyre sensors, from bit 40 (where
/// Sentry reads it, bit 32, is the sensor's battery: docs/rebuilds.md#rules-12).
const OURS_DIFFER: [&str; 10] = [
    "RearPower266",
    "FrontPower2E5",
    "RearPowerLimit266",
    "FrontPowerLimit2E5",
    "RearExcessHeatCmd",
    "FrontExcessHeatCmd",
    "VCSEC_TPMSLocation0",
    "VCSEC_TPMSLocation1",
    "VCSEC_TPMSLocation2",
    "VCSEC_TPMSLocation3",
];

fn compare(got: &BTreeMap<String, [f64; 6]>, want: &BTreeMap<String, [f64; 6]>) {
    let differ = |k: &str| OURS_DIFFER.contains(&k);
    let missing: Vec<_> = want.keys().filter(|k| !got.contains_key(*k) && !differ(k)).take(10).collect();
    let extra: Vec<_> = got
        .keys()
        .filter(|k| !want.contains_key(*k) && !OURS_ONLY.contains(&k.as_str()) && !differ(k))
        .take(10)
        .collect();
    assert!(missing.is_empty() && extra.is_empty(), "missing {missing:?}, extra {extra:?}");
    for (k, w) in want.iter().filter(|(k, _)| !differ(k)) {
        assert_eq!(&got[k], w, "{k}: [count, first, last, min, max, sum]");
    }
}

#[test]
fn every_message_of_the_model_3_y_set_decodes_as_sentry_manager_does() {
    let side: serde_json::Value = serde_json::from_str(include_str!("fixtures/synthetic.sidecar.json")).unwrap();
    let got = decode_all(include_bytes!("fixtures/synthetic.candump.xz"), &side);
    let want = expected(include_str!("fixtures/synthetic.expected.json"));
    assert!(want.len() > 1500);
    compare(&got, &want);
    // the Screenmate's GPS: decoded while no car bus sends 0x04F, and only its three signals
    assert_eq!(got["GPSLatitude04F"][0], 12.0);
}

#[test]
fn the_columns_fixture_decodes_as_sentry_manager_does() {
    let got = decode_all(include_bytes!("../../logfmt/tests/fixtures/columns-sample.log.xz"), &serde_json::Value::Null);
    compare(&got, &expected(include_str!("fixtures/columns-sample.expected.json")));
}

#[test]
fn bus_maps_follow_the_sidecar() {
    let side = serde_json::json!({ "bus": { "can0": "chassis", "can1": "vehicle (inferred)", "can3": "screenmate-internal" } });
    let m = dbc::bus_map(&side, Profile::Tesla3Y);
    assert_eq!(m.get("can0").map(String::as_str), Some("ChassisBus"));
    assert_eq!(m.get("can1").map(String::as_str), Some("VehicleBus"));
    assert!(!m.contains_key("can3"));
    assert_eq!(dbc::internal_buses(&side), vec!["can3".to_string()]);
    assert_eq!(
        dbc::bus_map(&serde_json::Value::Null, Profile::TeslaSxLegacy).get("can0").map(String::as_str),
        Some("PowertrainBus")
    );
}

#[test]
fn series_names_are_unique_and_the_legacy_set_parses() {
    let d = Profile::Tesla3Y.dbc();
    let mut seen = std::collections::HashSet::new();
    for m in d.messages.values() {
        for s in &m.signals {
            assert!(seen.insert(s.series.clone()), "{} twice", s.series);
        }
    }
    assert!(d.messages.get(&0x257).is_some_and(|m| m.signals.iter().any(|s| s.name == "DI_vehicleSpeed")));
    let legacy = Profile::TeslaSxLegacy.dbc();
    assert!(
        legacy.messages.len() > 50
            && legacy.messages.values().all(|m| m.bus == "ChassisBus" || m.bus == "PowertrainBus" || !m.bus.is_empty())
    );
}

/// A real log, when given (never committed: real logs hold the car's position):
/// `PARITY_LOG=x.log.xz PARITY_EXPECTED=x.expected.json cargo test -p dbc real_log` (the sidecar next to the log).
#[test]
fn a_real_log_decodes_as_sentry_manager_does_when_given() {
    let (Ok(log), Ok(exp)) = (std::env::var("PARITY_LOG"), std::env::var("PARITY_EXPECTED")) else { return };
    let side: serde_json::Value = serde_json::from_slice(&std::fs::read(format!("{log}.json")).unwrap()).unwrap();
    let got = decode_all(&std::fs::read(&log).unwrap(), &side);
    let want = expected(&std::fs::read_to_string(exp).unwrap());
    compare(&got, &want);
    eprintln!("real log: {} series, {} values, all equal", want.len(), want.values().map(|v| v[0]).sum::<f64>());
}

/// 0x219's tyre sensors (made-up figures): page `i` (bits 0-2 of byte 0) carries sensor `i`'s temperature in byte 3 (raw
/// value minus 40), its battery in byte 4 (0.01 V from 1.5 V) and its wheel in bits 40-42, among other bits set.
#[test]
fn the_tyre_sensors_decode_from_0x219_pages_0_to_3() {
    let d = Profile::Tesla3Y.dbc();
    let msg = &d.messages[&0x219];
    for (page, temp, volt, wheel) in [(0u8, 50u8, 151u8, 2u8), (1, 48, 143, 0), (2, 56, 139, 1), (3, 51, 113, 4)] {
        let bytes = [0xE0 | page, 0x80, 0x4D, temp, volt, 0xD8 | wheel, 0x04, 0];
        let mut got: Vec<(String, f64)> = dbc::decode_frame(msg, &bytes)
            .into_iter()
            .map(|(s, v)| (s.name.clone(), (v * 100.0).round() / 100.0))
            .collect();
        got.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            got,
            [
                (format!("VCSEC_TPMSBatVoltage{page}"), (f64::from(volt) + 150.0) / 100.0),
                ("VCSEC_TPMSDataIndex".to_string(), f64::from(page)),
                (format!("VCSEC_TPMSLocation{page}"), f64::from(wheel)),
                (format!("VCSEC_TPMSTemperature{page}"), f64::from(temp) - 40.0),
            ],
            "page {page} carries its own sensor alone"
        );
    }
}

/// 0x284 (made-up frames, 8 bytes as newer software sends it): service mode is bit 3, Service Mode Plus bit 36; bit 35
/// is neither. A frame that ends before bit 36 says nothing of it.
#[test]
fn service_mode_plus_decodes_from_bit_36_of_0x284() {
    let msg = &Profile::Tesla3Y.dbc().messages[&0x284];
    let modes = |bytes: &[u8]| {
        let got = dbc::decode_frame(msg, bytes);
        let of = |name: &str| got.iter().find(|(s, _)| s.name == name).map(|(_, v)| *v);
        (of("UIserviceMode284"), of("UIserviceModePlus284"))
    };
    assert_eq!(modes(&[0x10, 0, 0, 0, 0x40, 0, 0, 0]), (Some(0.0), Some(0.0)));
    assert_eq!(modes(&[0x18, 0, 0, 0, 0x48, 0, 0, 0]), (Some(1.0), Some(0.0)));
    assert_eq!(modes(&[0x18, 0, 0, 0, 0x58, 0, 0, 0]), (Some(1.0), Some(1.0)));
    assert_eq!(modes(&[0x18, 0, 0, 0]), (Some(1.0), None), "too short for bit 36");
}

/// The drive units' power: 11 bits signed from bit 41, 0.5 kW a bit (made-up frames). Bit 40 (a flag of the rear
/// unit's) and bits 0-10 (read as 320 kW from bit 0) are not part of it; bits 48-51 carry its sign.
#[test]
fn the_drive_units_power_decodes_from_bit_41() {
    let d = Profile::Tesla3Y.dbc();
    for (id, name, bytes, kw) in [
        (0x266, "RearPower266", [0x80, 0x02, 0, 0, 0, 0x5B, 0x00, 0], 22.5),
        (0x2E5, "FrontPower2E5", [0x80, 0x02, 0, 0, 0, 0xE2, 0x0F, 0], -7.5),
        (0x266, "RearPower266", [0, 0, 0, 0, 0, 0x01, 0x00, 0], 0.0),
    ] {
        let got = dbc::decode_frame(&d.messages[&id], &bytes);
        let v = got.iter().find(|(s, _)| s.name == name).map(|(_, v)| *v);
        assert_eq!(v, Some(kw), "{name} {bytes:02x?}");
        assert!(!got.iter().any(|(s, _)| s.name.contains("PowerLimit") || s.name.contains("ExcessHeat")));
    }
}
