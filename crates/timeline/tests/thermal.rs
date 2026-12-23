//! The thermal readings from made-up frames: every layout on its page, what is no reading, and the log's newest on
//! its last sample.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use common::{Bench, T0};
use model::Thermal;
use timeline::thermal::THERMAL_NAMES;

/// Eight bytes with `raw` put at `len` bits from `start` (little-endian), each, after the page byte.
fn bytes(page: u8, fields: &[(u32, u32, u64)]) -> [u8; 8] {
    let mut v = u64::from(page);
    for &(start, len, raw) in fields {
        assert!(raw < 1 << len, "{raw} fits {len} bits");
        v |= raw << start;
    }
    v.to_le_bytes()
}

/// The log's thermal readings from `frames` (seconds after its start, id, payload). A last frame ends the log at
/// second 10.
fn read_on(bus: u8, frames: &[(f64, u32, &[u8])]) -> Option<Thermal> {
    let mut b = Bench::new();
    b.send(0.1, 0, 0x00C, &[("UI_displayOn", 1.0)]);
    for (t, id, data) in frames {
        b.send_bytes(*t, bus, *id, data);
    }
    b.send(10.0, 0, 0x00C, &[("UI_displayOn", 1.0)]);
    let samples = b.finish();
    let (last, rest) = samples.values().collect::<Vec<_>>().split_last().map(|(l, r)| (*l, r.to_vec())).unwrap();
    assert!(rest.iter().all(|s| s.extra.thermal.is_none()), "only the log's last sample has them");
    last.extra.thermal.as_deref().cloned()
}

fn read(frames: &[(f64, u32, &[u8])]) -> Thermal {
    read_on(0, frames).unwrap_or_default()
}

fn value(t: &Thermal, name: &str) -> Option<f64> {
    t.get(name).map(|(v, _)| v)
}

#[test]
fn every_reading_is_read_from_its_place_and_page() {
    let t = read(&[
        (1.0, 0x2BF, &bytes(0x02, &[(48, 8, 100), (56, 8, 27)])),
        // (the page is the low bits: the rest of the byte varies)
        (1.1, 0x2BF, &bytes(0xA5, &[(56, 8, 110)])),
        (1.2, 0x2BF, &bytes(0x01, &[(40, 2, 2), (49, 9, 256)])),
        (1.3, 0x2BF, &bytes(0x06, &[(8, 8, 41), (16, 8, 2), (24, 8, 20), (32, 8, 0), (40, 8, 200), (48, 8, 199)])),
        (2.0, 0x241, &bytes(0, &[(0, 9, 87), (22, 9, 301)])[..7]),
        (2.1, 0x321, &bytes(0, &[(0, 10, 400), (10, 11, 1100), (21, 1, 1), (22, 2, 2), (32, 2, 1), (40, 8, 95)])),
        (2.15, 0x321, &bytes(0, &[(0, 10, 400), (10, 11, 1100), (21, 1, 1), (22, 2, 2), (32, 2, 1), (40, 8, 95)])),
        // (signed, 40 °C at 0: -205 is 19.5 °C, 31 is 43.1 °C)
        (2.2, 0x2A4, &bytes(0, &[(0, 11, 2048 - 205), (33, 11, 31)])),
        (2.3, 0x353, &bytes(0, &[(56, 8, 256 - 19)])),
        (2.4, 0x332, &bytes(0, &[(16, 8, 101), (24, 8, 98)])[..6]),
        (2.5, 0x315, &bytes(1, &[(16, 8, 71)])),
        (2.6, 0x376, &bytes(1, &[(16, 8, 69)])),
        (2.7, 0x2E1, &bytes(2, &[(32, 8, 20), (40, 9, 300)])),
        (3.0, 0x381, &bytes(1, &[(25, 8, 90)])),
        (3.1, 0x381, &bytes(21, &[(16, 11, 800)])),
        (3.2, 0x381, &bytes(14, &[(45, 11, 700)])),
        (3.25, 0x381, &bytes(15, &[(34, 7, 29)])),
        (3.3, 0x2A1, &bytes(0, &[(0, 16, 123)])),
        (3.4, 0x2C1, &bytes(2, &[(16, 8, 125)])),
        (3.5, 0x2C1, &bytes(1, &[(46, 4, 10)])),
        (3.6, 0x395, &bytes(0x09, &[(16, 8, 50), (24, 8, 70)])),
        (3.7, 0x396, &bytes(0x01, &[(16, 8, 20), (24, 8, 52)])),
        // (the page is the low three bits)
        (3.8, 0x243, &bytes(0x58, &[(41, 3, 6), (44, 4, 7), (51, 3, 1)])),
        (3.9, 0x2F3, &bytes(0x0D, &[(24, 2, 2)])[..5]),
    ]);
    let want = [
        ("powertrain_pump_rpm", 3000.0),
        ("battery_pump_rpm", 3300.0),
        ("fan_rpm", 1080.0),
        ("radiator_w_per_c", 232.0),
        ("liquid_kpa", 2000.0),
        ("lcc_solenoid", 2.0),
        ("chiller_pct", 20.5),
        ("evaporator_pct", 1.0),
        ("recirc_pct", 10.0),
        ("lcc_pct", 0.0),
        ("cabin_left_pct", 100.0),
        ("cabin_right_pct", 99.5),
        ("battery_flow_lpm", 8.7),
        ("powertrain_flow_lpm", 30.1),
        ("battery_inlet_c", 10.0),
        ("powertrain_inlet_c", 97.5),
        ("outside_c", 7.5),
        ("charger_c", 19.5),
        ("dcdc_c", 43.1),
        ("infotainment_c", 21.0),
        ("battery_max_c", 10.5),
        ("battery_min_c", 9.0),
        ("rear_inverter_c", 31.0),
        ("front_inverter_c", 29.0),
        ("suction_kpa", 250.0),
        ("discharge_kpa", 2343.75),
        ("suction_c", 5.0),
        ("discharge_c", 60.0),
        ("liquid_c", 47.5),
        ("compressor_on", 123.0),
        // (123 x 11 = 1353, cut down to whole tens)
        ("compressor_rpm", 1350.0),
        ("octovalve_deg", 125.0),
        ("heat_pump_mode", 10.0),
        ("rear_oil_c", 30.0),
        ("rear_oil_sure", 1.0),
        ("rear_oil_flow_lpm", 3.0),
        ("front_oil_c", 12.0),
        ("front_oil_sure", 0.0),
        ("front_oil_flow_lpm", 1.2),
        // (the raw words: 1 a filled coolant bottle, 2 normal, 1 low)
        ("coolant_ok", 1.0),
        ("brake_fluid_ok", 2.0),
        ("washer_fluid_ok", 1.0),
        ("climate_on", 1.0),
        ("cabin_air", 6.0),
        ("cabin_fan_level", 7.0),
        ("defrost", 2.0),
    ];
    for (name, v) in want {
        let got = value(&t, name).unwrap_or_else(|| panic!("{name} is not there"));
        assert!((got - v).abs() < 1e-6, "{name}: {got}, not {v}");
    }
    assert_eq!(t.get("compressor_rpm").unwrap().1, T0 + 3_300, "each with its own time");
    for name in THERMAL_NAMES.iter().filter(|n| !want.iter().any(|(w, _)| w == *n)) {
        assert_eq!(*name, "autopilot_c", "{name} has no test here");
    }
}

/// The Autopilot computer's is the one reading of the chassis bus, and the same number on the vehicle bus is not it.
#[test]
fn the_autopilot_computers_temperature_is_read_from_the_chassis_bus_alone() {
    let of = |bus: u8, raw: u64| {
        value(&read_on(bus, &[(1.0, 0x3FC, &bytes(0, &[(0, 8, raw)]))]).unwrap_or_default(), "autopilot_c")
    };
    assert_eq!((of(1, 128 + 37), of(0, 128 + 37)), (Some(37.0), None));
    // without its top bit it says nothing, nor does the filler
    assert_eq!((of(1, 37), of(1, 255)), (None, None));
}

/// The readings the Now gives too come out the same as by the DBC set.
#[test]
fn the_readings_the_dbc_names_too_agree_with_it() {
    let mut b = Bench::new();
    b.send(0.1, 0, 0x00C, &[("UI_displayOn", 1.0)]);
    b.send(
        1.0,
        0,
        0x321,
        &[
            ("VCFRONT_tempCoolantBatInlet", 12.5),
            ("VCFRONT_tempCoolantPTInlet", 14.25),
            ("VCFRONT_tempAmbientFiltered", 3.0),
        ],
    );
    b.send(1.1, 0, 0x332, &[("BattBrickTempMax332", 16.5), ("BattBrickTempMin332", 15.0)]);
    let t = b.finish().values().last().unwrap().extra.thermal.clone().unwrap();
    let got = ["battery_inlet_c", "powertrain_inlet_c", "outside_c", "battery_max_c", "battery_min_c"];
    assert_eq!(got.map(|n| value(&t, n)), [Some(12.5), Some(14.25), Some(3.0), Some(16.5), Some(15.0)]);
}

#[test]
fn filler_and_values_no_sensor_has_are_no_reading_and_clear_the_one_before() {
    let ff = [0xFFu8; 8];
    for (name, id, good, bad) in [
        // (the filler of a page: its number, the rest all ones)
        ("powertrain_pump_rpm", 0x2BF, bytes(2, &[(48, 8, 100)]), bytes(2, &[(8, 56, (1 << 56) - 1)])),
        ("octovalve_deg", 0x2C1, bytes(2, &[(16, 8, 5)]), bytes(2, &[(16, 8, 255)])),
        ("suction_c", 0x381, bytes(1, &[(25, 8, 90)]), bytes(1, &[(25, 8, 255)])),
        ("rear_inverter_c", 0x315, bytes(1, &[(16, 8, 70)]), bytes(1, &[(16, 8, 255)])),
        ("front_inverter_c", 0x376, bytes(1, &[(16, 8, 70)]), bytes(1, &[])),
        ("lcc_pct", 0x2BF, bytes(6, &[(32, 8, 9)]), bytes(6, &[(32, 8, 201)])),
        ("compressor_rpm", 0x2A1, bytes(0, &[(0, 16, 300)]), ff),
        ("compressor_on", 0x2A1, bytes(0, &[(0, 16, 300)]), ff),
        ("battery_flow_lpm", 0x241, bytes(0, &[(0, 9, 90)]), ff),
        // (signed: all ones are -1, a reading, but a frame of nothing else is filler)
        ("dcdc_c", 0x2A4, bytes(0, &[(33, 11, 2047)]), ff),
        ("fan_rpm", 0x2BF, bytes(2, &[(56, 8, 0)]), bytes(2, &[(56, 8, 255)])),
        ("radiator_w_per_c", 0x381, bytes(15, &[]), bytes(15, &[(34, 7, 127)])),
        // (neither open nor closed)
        ("lcc_solenoid", 0x2BF, bytes(1, &[(40, 2, 1)]), bytes(1, &[])),
        ("lcc_solenoid", 0x2BF, bytes(1, &[(40, 2, 1)]), bytes(1, &[(40, 2, 3)])),
        // (a mode whose meaning is not known)
        ("heat_pump_mode", 0x2C1, bytes(1, &[(46, 4, 3)]), bytes(1, &[(46, 4, 7)])),
        // (11 is only ever asked for, never the fan's level)
        ("cabin_fan_level", 0x243, bytes(0, &[(44, 4, 10), (51, 3, 1)]), bytes(0, &[(44, 4, 11), (51, 3, 1)])),
        ("climate_on", 0x243, bytes(0, &[(16, 14, 8191), (51, 3, 0)]), bytes(0, &[])),
        ("defrost", 0x2F3, bytes(0, &[(24, 2, 1)]), bytes(0, &[(24, 2, 3)])),
    ] {
        assert!(value(&read(&[(1.0, id, &good)]), name).is_some(), "{name}");
        let t = read(&[(1.0, id, &good), (2.0, id, &bad)]);
        assert_eq!(t.get(name), None, "{name}");
        assert!(!t.is_empty(), "{name}: that the car has none is kept");
    }
}

#[test]
fn another_page_a_short_frame_or_another_bus_says_nothing() {
    let good = bytes(2, &[(16, 8, 95)]);
    for (id, other) in [(0x2C1, bytes(0, &[(16, 8, 5)])), (0x2C1, bytes(3, &[(16, 8, 5)]))] {
        assert_eq!(value(&read(&[(1.0, id, &good), (2.0, id, &other)]), "octovalve_deg"), Some(95.0));
    }
    // a frame that ends before the reading
    assert_eq!(value(&read(&[(1.0, 0x2C1, &good), (2.0, 0x2C1, &[2, 0])]), "octovalve_deg"), Some(95.0));
    // the same numbers mean other messages on the chassis bus, and the car's other interfaces
    for bus in [1, 3] {
        assert_eq!(read_on(bus, &[(1.0, 0x2C1, &good)]), None, "can{bus}");
    }
}

/// The climate's three readings (on, direction, fan level) after `frames` of 0x243.
fn climate(frames: &[[u8; 8]]) -> [Option<f64>; 3] {
    let frames: Vec<(f64, u32, &[u8])> =
        frames.iter().enumerate().map(|(i, b)| (1.0 + i as f64, 0x243, &b[..])).collect();
    let t = read(&frames);
    ["climate_on", "cabin_air", "cabin_fan_level"].map(|n| value(&t, n))
}

#[test]
fn the_cabins_air_goes_eight_ways_and_nowhere_while_the_climate_is_off() {
    let words = [
        "none",
        "floor",
        "vents",
        "vents_floor",
        "windshield",
        "windshield_floor",
        "windshield_vents",
        "windshield_vents_floor",
    ];
    let timeline::thermal::ThermalKind::Word(named) = timeline::thermal::thermal_kind("cabin_air") else {
        panic!("a word");
    };
    let page = |way: u64, fan: u64, power: u64| bytes(0, &[(16, 14, 8191), (41, 3, way), (44, 4, fan), (51, 3, power)]);
    for (way, word) in (0u32..).zip(words) {
        let raw = f64::from(way);
        assert!(named.contains(&(way, word)), "{word}");
        for power in 1..=4 {
            assert_eq!(climate(&[page(way.into(), 3, power)]), [Some(f64::from(power as u32)), Some(raw), Some(3.0)]);
        }
        // off: what the frame still says of before is not said, whatever it is
        assert_eq!(climate(&[page(way.into(), 10, 0)]), [Some(0.0); 3], "{word}");
        assert_eq!(climate(&[page(way.into(), 10, 1), page(way.into(), 10, 0)]), [Some(0.0); 3], "{word}");
    }
    assert_eq!(climate(&[page(2, 11, 0)]), [Some(0.0); 3]);
}

/// The DBC's base file has the page in two bits, where page 4 looks like page 0.
#[test]
fn page_4_of_the_climate_is_not_read_as_page_0() {
    let on = bytes(0, &[(41, 3, 2), (44, 4, 5), (51, 3, 1)]);
    let was = [Some(1.0), Some(2.0), Some(5.0)];
    for page in 1..=7 {
        let other = bytes(page, &[(41, 3, 4), (44, 4, 10), (51, 3, 2)]);
        assert_eq!(climate(&[other]), [None; 3], "page {page}");
        assert_eq!(climate(&[on, other]), was, "page {page}");
    }
    // nor a frame that ends before the climate's power
    assert_eq!(read(&[(1.0, 0x243, &on[..6])]).get("cabin_air"), None);
}

#[test]
fn defog_and_defrost_are_told_apart_and_a_third_word_is_none() {
    let of = |asked: u64| {
        let t = read(&[(1.0, 0x2F3, &bytes(0x0D, &[(8, 5, 13), (24, 2, asked)])[..5])]);
        value(&t, "defrost")
    };
    assert_eq!([0, 1, 2, 3].map(of), [Some(0.0), Some(1.0), Some(2.0), None]);
    let timeline::thermal::ThermalKind::Word(named) = timeline::thermal::thermal_kind("defrost") else {
        panic!("a word");
    };
    assert_eq!(named, [(0, "off"), (1, "defog"), (2, "defrost")]);
}

#[test]
fn an_inverters_zero_at_a_wake_is_believed_only_once_repeated() {
    let zero = bytes(1, &[(16, 8, 40)]);
    let warm = bytes(1, &[(16, 8, 52)]);
    assert!(read(&[(1.0, 0x315, &zero), (1.5, 0x315, &zero)]).is_empty(), "the first frames after a wake");
    let t = read(&[(1.0, 0x315, &zero), (1.5, 0x315, &zero), (2.0, 0x315, &warm)]);
    assert_eq!(t.get("rear_inverter_c"), Some((12.0, T0 + 2_000)));
    let t = read(&[(1.0, 0x315, &zero), (1.5, 0x315, &zero), (2.0, 0x315, &zero)]);
    assert_eq!(t.get("rear_inverter_c"), Some((0.0, T0 + 2_000)), "a drive unit that is at 0 °C");
}

#[test]
fn the_compressor_is_off_at_zero() {
    let t = read(&[(1.0, 0x2A1, &bytes(0, &[(16, 16, 15_000)]))]);
    assert_eq!((value(&t, "compressor_on"), value(&t, "compressor_rpm")), (Some(0.0), Some(0.0)));
}

#[test]
fn the_legacy_set_has_none() {
    let p = dbc::Profile::TeslaSxLegacy;
    let mut b = timeline::SampleBuilder::new(p, timeline::SampleParams::default());
    let mut d = dbc::Decoder::new(p, &serde_json::json!({}));
    let mut data = [0u8; 64];
    data[..8].copy_from_slice(&bytes(0, &[(0, 16, 300)]));
    for s in 0..3 {
        let time_us = T0 * 1000 + s * 1_000_000;
        b.feed(&mut d, &logfmt::Frame { time_us, bus: 0, id: 0x2A1, extended: false, len: 8, data });
    }
    assert!(b.thermal_live(T0 * 1000 + 2_000_000, 0).is_empty());
    assert!(b.finish().0.iter().all(|s| s.extra.thermal.is_none()));
    // and its live stream asks for no more than before
    assert_eq!(timeline::live_message_ids(p).len(), 12);
}

#[test]
fn the_bridge_is_asked_for_every_message_of_them_within_its_limit() {
    let ids = timeline::live_message_ids(dbc::Profile::Tesla3Y);
    assert_eq!(ids.len(), 67);
    assert!(ids.len() <= timeline::MAX_LIVE_MESSAGES && ids.windows(2).all(|w| w[0].0 < w[1].0));
    for id in [0x243, 0x261, 0x2BF, 0x2C1, 0x2E1, 0x315, 0x332, 0x376, 0x381, 0x677, 0x73A] {
        assert!(ids.contains(&(id, true)), "{id:x} has pages: {ids:x?}");
    }
    for id in [0x241, 0x2A1, 0x2A4, 0x2F3, 0x321, 0x343, 0x353, 0x395, 0x396, 0x3FC] {
        assert!(ids.contains(&(id, false)), "{id:x} has none: {ids:x?}");
    }
    assert_eq!(ids.iter().filter(|(_, p)| *p).count(), 17, "{ids:x?}");
}

fn hex(s: &str) -> [u8; 8] {
    let v: Vec<u8> = (0..8).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap()).collect();
    v.try_into().unwrap()
}

/// An oil pump's frames from a wake to the pump's stop: those without a reading are left out whole, so the last good
/// one keeps its three values and its time.
#[test]
fn an_oil_pumps_frames_without_a_reading_are_left_out_whole() {
    for (id, side) in [(0x395, "rear"), (0x396, "front")] {
        let of = |t: &Thermal| ["oil_c", "oil_sure", "oil_flow_lpm"].map(|n| t.get(&format!("{side}_{n}")));
        let empty =
            ["f707ffffffff007d", "070fffffffff007d", "000f0040ff00007c", "f01e0029ff00137d", "060f112f1a28187d"];
        for frame in empty {
            assert!(read(&[(1.0, id, &hex(frame))]).is_empty(), "{frame}");
        }
        let good = hex("090f09510000057d");
        let mut frames = vec![(1.0, id, good)];
        frames.extend(empty.iter().enumerate().map(|(i, f)| (2.0 + i as f64, id, hex(f))));
        let frames: Vec<(f64, u32, &[u8])> = frames.iter().map(|(t, i, f)| (*t, *i, &f[..])).collect();
        let t = read(&frames);
        let at = T0 + 1_000;
        let [c, sure, flow] = of(&t);
        assert_eq!((c, sure), (Some((41.0, at)), Some((1.0, at))));
        assert!((flow.unwrap().0 - 0.54).abs() < 1e-9 && flow.unwrap().1 == at, "{flow:?}");
        // not sure yet, and a flow of 0: a reading, as the pump has not started
        let t = read(&[(1.0, id, &good), (2.0, id, &hex("010f00360000057d"))]);
        assert_eq!(of(&t), [Some((14.0, at + 1_000)), Some((0.0, at + 1_000)), Some((0.0, at + 1_000))]);
        // the same number on the chassis bus is a counter
        assert_eq!(read_on(1, &[(1.0, id, &good)]), None);
    }
}

#[test]
fn a_fluids_flag_changes_only_when_two_frames_in_a_row_say_so() {
    let f = |coolant: u64, brake: u64, washer: u64| {
        bytes(0, &[(0, 10, 400), (21, 1, coolant), (22, 2, brake), (32, 2, washer)])
    };
    let (ok, low) = (f(1, 2, 2), f(0, 1, 1));
    let names = ["coolant_ok", "brake_fluid_ok", "washer_fluid_ok"];
    let of = |frames: &[(f64, [u8; 8])]| {
        let frames: Vec<(f64, u32, &[u8])> = frames.iter().map(|(t, b)| (*t, 0x321, &b[..])).collect();
        let t = read(&frames);
        names.map(|n| t.word(n).map(|(v, at)| (v, at - T0)))
    };
    assert_eq!(of(&[(1.0, ok)]), [None; 3], "one frame says nothing");
    let is = |c: f64, b: f64, w: f64, at: u64| [c, b, w].map(|v| Some((Some(v), at)));
    assert_eq!(of(&[(1.0, ok), (2.0, ok)]), is(1.0, 2.0, 2.0, 2_000));
    // one that flickers changes nothing, and the time stays that of the newest frame that agrees
    assert_eq!(of(&[(1.0, ok), (2.0, ok), (3.0, low)]), is(1.0, 2.0, 2.0, 2_000));
    assert_eq!(of(&[(1.0, ok), (2.0, ok), (3.0, low), (4.0, ok), (5.0, low)]), is(1.0, 2.0, 2.0, 4_000));
    assert_eq!(of(&[(1.0, ok), (2.0, ok), (3.0, low), (4.0, low)]), is(0.0, 1.0, 1.0, 4_000));
    // a frame sent again with its own time, or an older one, is no second one
    assert_eq!(of(&[(1.0, ok), (2.0, ok), (3.0, low), (3.0, low)]), is(1.0, 2.0, 2.0, 2_000));
    assert_eq!(of(&[(1.0, ok), (2.0, ok), (3.0, low), (2.5, low)]), is(1.0, 2.0, 2.0, 2_000));
    // codes that say neither: none, by the same rule; so is a frame of nothing but zeros, whose coolant bit is 0 too
    let none = f(1, 0, 3);
    let got = of(&[(1.0, ok), (2.0, ok), (3.0, none), (4.0, none)]);
    assert_eq!(got, [Some((Some(1.0), 4_000)), Some((None, 4_000)), Some((None, 4_000))]);
    assert_eq!(of(&[(1.0, ok), (2.0, ok), (3.0, [0; 8]), (4.0, [0; 8])]), [Some((None, 4_000)); 3]);
}
