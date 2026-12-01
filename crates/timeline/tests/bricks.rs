//! The pack's bricks (0x401's voltages, 0x332's coolest and warmest sensor) from made-up frames built from the Model
//! 3/Y DBC set: each brick's newest voltage with its time, on the log's last sample.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use common::{Bench, T0};
use model::Sample;
use std::collections::BTreeMap;

/// The raw voltage (0.1 mV) of the made-up brick `n` (0 for the first).
fn raw(n: usize) -> u16 {
    39_000 + n as u16
}

fn volts_of(n: usize) -> f64 {
    f64::from(raw(n)) / 10_000.0
}

/// One page of 0x401 at `t_s`: the three bricks of `page`, each as `volts` says (V).
fn page(b: &mut Bench, t_s: f64, page: usize, volts: impl Fn(usize) -> f64) {
    let names: Vec<String> = (0..3).map(|i| format!("Brick{}", 3 * page + i)).collect();
    let values: Vec<(&str, f64)> = names.iter().enumerate().map(|(i, n)| (n.as_str(), volts(3 * page + i))).collect();
    b.send(t_s, 0, 0x401, &values);
}

/// A log of `seconds` + 1 seconds, each with a frame of its own (so each has a sample); `frames` sends what the log
/// has in second `s`, in time order.
fn log(seconds: u32, mut frames: impl FnMut(&mut Bench, u32)) -> BTreeMap<u64, Sample> {
    let mut b = Bench::new();
    for s in 0..=seconds {
        frames(&mut b, s);
        b.send(f64::from(s) + 0.95, 0, 0x00C, &[("UI_displayOn", 1.0)]);
    }
    b.finish()
}

fn page0(min: f64, max: f64, min_n: f64, max_n: f64) -> [(&'static str, f64); 4] {
    [
        ("BattBrickTempMin332", min),
        ("BattBrickTempMax332", max),
        ("BattBrickTempMinNum332", min_n),
        ("BattBrickempMaxNum332", max_n),
    ]
}

#[test]
fn a_logs_brick_pages_give_each_brick_its_newest_voltage_and_time() {
    let samples = log(10, |b, s| match s {
        1 => (0..32).for_each(|p| page(b, 1.5, p, volts_of)),
        // the first page again, later, 1 mV higher
        8 => page(b, 8.5, 0, |n| volts_of(n) + 0.001),
        _ => {}
    });
    let last = samples.values().last().unwrap();
    let k = last.extra.bricks.as_deref().expect("the last sample has the bricks");
    assert_eq!(k.count, 96);
    assert_eq!(k.v.len(), 96);
    // page m lands on bricks 3m to 3m + 2 (series order, brick 1 first)
    assert_eq!(k.v[0], Some((raw(0) + 10, T0 + 8_500)));
    assert_eq!(k.v[2], Some((raw(2) + 10, T0 + 8_500)));
    assert_eq!(k.v[3], Some((raw(3), T0 + 1_500)));
    assert_eq!(k.v[95], Some((raw(95), T0 + 1_500)));
    assert_eq!(k.newest_ms(), Some(T0 + 8_500));
}

#[test]
fn a_zero_or_sna_brick_is_no_reading() {
    let samples = log(4, |b, s| {
        if s == 1 {
            // raw 0, raw 65535 (6.5535 V) and 0.5 V are no cell's voltage; the next page is fine
            b.send(1.5, 0, 0x401, &[("Brick0", 0.0), ("Brick1", 6.5535), ("Brick2", 0.5)]);
            page(b, 1.6, 1, volts_of);
        }
    });
    let k = samples.values().last().unwrap().extra.bricks.as_deref().unwrap();
    assert_eq!(k.v[..3], [Some((0, T0 + 1_500)); 3], "no reading, at the time it was said");
    assert_eq!(k.v[3], Some((raw(3), T0 + 1_600)));
    assert_eq!(k.count, 6, "the bricks that said nothing do not make the pack smaller");
}

#[test]
fn a_page_past_36_is_ignored() {
    let samples = log(4, |b, s| {
        if s == 1 {
            page(b, 1.5, 0, volts_of);
            b.send(1.6, 0, 0x401, &[("MultiplexSelector", 37.0)]);
            b.send(1.7, 0, 0x401, &[("MultiplexSelector", 200.0)]);
            // the last page there is
            page(b, 1.8, 36, volts_of);
        }
    });
    let k = samples.values().last().unwrap().extra.bricks.as_deref().unwrap();
    assert_eq!(k.v.len(), 111);
    assert_eq!(k.v[0], Some((raw(0), T0 + 1_500)));
    assert_eq!(k.v[110], Some((raw(110), T0 + 1_800)));
    assert!(k.v[3..108].iter().all(Option::is_none), "no brick made up from a page that is not there");
}

#[test]
fn only_the_last_sample_carries_the_bricks() {
    let samples = log(8, |b, s| match s {
        2 => page(b, 2.5, 0, volts_of),
        5 => page(b, 5.5, 1, volts_of),
        _ => {}
    });
    let with: Vec<u64> = samples.iter().filter(|(_, s)| s.extra.bricks.is_some()).map(|(t, _)| *t).collect();
    assert_eq!(with, vec![8]);
    let k = samples[&8].extra.bricks.as_deref().unwrap();
    assert_eq!((k.v[0].map(|v| v.1), k.v[3].map(|v| v.1)), (Some(T0 + 2_500), Some(T0 + 5_500)));
}

#[test]
fn a_log_without_0x401_has_no_bricks() {
    let samples = log(5, |b, s| {
        if s == 2 {
            // page 1 of 0x332 is the extreme bricks' voltages, not a temperature
            let v = [
                ("BattBrickVoltageMax332", 3.912),
                ("BattBrickVoltageMin332", 3.9),
                ("BattBrickVoltageMaxNum332", 7.0),
            ];
            b.send(2.5, 0, 0x332, &v);
        }
    });
    assert!(!samples.is_empty());
    assert!(samples.values().all(|s| s.extra.bricks.is_none()));
}

#[test]
fn the_coolest_and_warmest_sensor_come_from_0x332_page_0() {
    let samples = log(9, |b, s| match s {
        2 => b.send(2.5, 0, 0x332, &page0(24.0, 26.5, 3.0, 11.0)),
        7 => b.send(7.5, 0, 0x332, &page0(23.5, 27.0, 4.0, 12.0)),
        // the other page does not touch them
        8 => b.send(8.5, 0, 0x332, &[("BattBrickVoltageMax332", 3.912), ("BattBrickVoltageMin332", 3.9)]),
        _ => {}
    });
    let last = samples.values().last().unwrap();
    let k = last.extra.bricks.as_deref().expect("temperatures alone make a record");
    assert_eq!(k.count, 0);
    assert!(k.v.is_empty());
    let min = k.temp_min.unwrap();
    let max = k.temp_max.unwrap();
    assert_eq!((min.c, min.sensor, min.at_ms), (Some(23.5), Some(4), T0 + 7_500));
    assert_eq!((max.c, max.sensor, max.at_ms), (Some(27.0), Some(12), T0 + 7_500));
    // the sample's own battery temperature is their mean, as before
    assert_eq!(last.battery_temp_c, Some(25.25));
}
