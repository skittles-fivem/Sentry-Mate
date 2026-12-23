//! The last look at what an answer shows from old stored data: a row a file import or an older server wrote, a charge's
//! curve, a car's stored Now. A value no car can have is none there ([`timeline::guard`]'s bounds), as it is in the
//! stored samples ([`Engine::points_read`], [`Engine::fields_read`]), so no page shows it and no sum counts it.
//! What is stored stays as it is: rows are cleaned where the queries read them ([`Engine::row_read`], which puts an
//! import's right by its samples instead), never where they are written.
//!
//! [`Engine::points_read`]: crate::Engine::points_read
//! [`Engine::fields_read`]: crate::Engine::fields_read
//! [`Engine::row_read`]: crate::Engine::row_read

use db::FleetEntry;
use model::{Charge, ChargePoint, Drive, Now, Position};
use std::any::Any;
use timeline::MAX_FIX_KMH;
use timeline::guard::{MAX_RANGE_KM, false_zero, possible};

/// Two odometers may differ by this (km) beside what was driven between them: another rounding, a reading a little late.
const SLACK_KM: f64 = 5.0;
/// The most power (kW, either way) a charge or a pack has.
const MOST_KW: f64 = 1_500.0;
/// A range and a battery % this far apart in time (ms) are not of one moment.
const ONE_MOMENT_MS: u64 = 600_000;

/// How far a car came (km) between its odometer readings `start` and `end`, `ms` apart. `None`: no car goes so far in
/// that time, or back.
pub(crate) fn driven(start: f64, end: f64, ms: u64) -> Option<f64> {
    let km = end - start;
    (-SLACK_KM..=most_km(ms)).contains(&km).then(|| km.max(0.0))
}

/// The furthest a car goes in `ms` (km), with some slack.
fn most_km(ms: u64) -> f64 {
    SLACK_KM + MAX_FIX_KMH * ms as f64 / 3_600_000.0
}

/// The range (km) at 100 % by a range and a battery % read at `at_ms` (each one's time, where it is known): none where
/// they are not of one moment, or give more than any car has.
pub(crate) fn full_range(range_km: f64, soc: f64, at_ms: [Option<u64>; 2]) -> Option<f64> {
    if let [Some(a), Some(b)] = at_ms
        && a.abs_diff(b) > ONE_MOMENT_MS
    {
        return None;
    }
    Some(range_km / soc * 100.0).filter(|full| (0.0..=MAX_RANGE_KM).contains(full))
}

/// `row` without the values no car can have in a drive or a charge. (The answers read rows with
/// [`crate::Engine::row_read`].)
pub(crate) fn row<T: db::Item>(mut row: T) -> T {
    let any: &mut dyn Any = &mut row;
    if let Some(d) = any.downcast_mut::<Drive>() {
        clean_drive(d);
    } else if let Some(c) = any.downcast_mut::<Charge>() {
        clean_charge(c);
    }
    row
}

/// Takes `v` out where it is past what the samples' field `field` can be.
fn keep(field: &str, v: &mut Option<f64>) {
    *v = possible(field, *v);
}

/// Takes a 0 out of a row's two figures of `field`, read at `at` (ms), where the other one says it was none.
fn keep_ends(field: &str, at: (u64, u64), start: &mut Option<f64>, end: &mut Option<f64>) {
    let Some((a, b)) = start.zip(*end) else { return };
    if false_zero(field, (at.0, a), (at.1, b)) {
        *start = None;
    } else if false_zero(field, (at.1, b), (at.0, a)) {
        *end = None;
    }
}

fn clean_drive(d: &mut Drive) {
    let ms = d.end_ms.saturating_sub(d.start_ms);
    for p in [&mut d.start, &mut d.end] {
        clean_position(p);
    }
    for (field, v) in [
        ("odometer_km", &mut d.start_odometer_km),
        ("odometer_km", &mut d.end_odometer_km),
        ("speed_kmh", &mut d.speed_max_kmh),
        ("battery_power_kw", &mut d.power_max_kw),
        ("battery_power_kw", &mut d.power_min_kw),
        ("soc", &mut d.start_soc),
        ("soc", &mut d.end_soc),
        ("range_km", &mut d.start_range_km),
        ("range_km", &mut d.end_range_km),
        ("outside_temp_c", &mut d.outside_temp_avg_c),
        ("inside_temp_c", &mut d.inside_temp_avg_c),
    ] {
        keep(field, v);
    }
    let at = (d.start_ms, d.end_ms);
    keep_ends("odometer_km", at, &mut d.start_odometer_km, &mut d.end_odometer_km);
    keep_ends("soc", at, &mut d.start_soc, &mut d.end_soc);
    keep_ends("range_km", at, &mut d.start_range_km, &mut d.end_range_km);
    d.distance_km = d.distance_km.filter(|km| (0.0..=most_km(ms)).contains(km));
}

fn clean_charge(c: &mut Charge) {
    clean_position(&mut c.position);
    for (field, v) in [
        ("charger_voltage_v", &mut c.charger_voltage_max_v),
        ("soc", &mut c.start_soc),
        ("soc", &mut c.end_soc),
        ("range_km", &mut c.start_range_km),
        ("range_km", &mut c.end_range_km),
        ("outside_temp_c", &mut c.outside_temp_avg_c),
        ("battery_temp_c", &mut c.battery_temp_avg_c),
    ] {
        keep(field, v);
    }
    let at = (c.start_ms, c.end_ms);
    keep_ends("soc", at, &mut c.start_soc, &mut c.end_soc);
    keep_ends("range_km", at, &mut c.start_range_km, &mut c.end_range_km);
    c.power_max_kw = c.power_max_kw.filter(|kw| kw.abs() <= MOST_KW);
}

/// A row's place is none where it is no place at all; its other values are looked at each by itself.
fn clean_position(at: &mut Option<Position>) {
    *at = at.take().filter(|p| timeline::real_fix(p.lat, p.lon));
    let Some(p) = at else { return };
    for (field, v) in [
        ("elevation_m", &mut p.elevation_m),
        ("speed_kmh", &mut p.speed_kmh),
        ("battery_power_kw", &mut p.power_kw),
        ("soc", &mut p.soc),
        ("odometer_km", &mut p.odometer_km),
        ("range_km", &mut p.range_km),
        ("outside_temp_c", &mut p.outside_temp_c),
        ("inside_temp_c", &mut p.inside_temp_c),
    ] {
        keep(field, v);
    }
}

/// The points of a charge's curve without the values no charge can have, or that jump away and come back.
pub(crate) fn curve(points: &mut [ChargePoint]) {
    let t_ms: Vec<u64> = points.iter().map(|p| p.t_ms).collect();
    let col = |name: &str, f: fn(&ChargePoint) -> Option<f64>| -> (String, Vec<Option<f64>>) {
        (name.to_string(), points.iter().map(f).collect())
    };
    let mut columns = vec![
        col("soc", |p| p.soc),
        col("range_km", |p| p.range_km),
        col("battery_temp_c", |p| p.battery_temp_c),
        col("charger_voltage_v", |p| p.voltage_v),
        col("charger_current_a", |p| p.current_a),
    ];
    timeline::guard::settle_columns(&t_ms, &mut columns, false);
    for (i, p) in points.iter_mut().enumerate() {
        let slots = [&mut p.soc, &mut p.range_km, &mut p.battery_temp_c, &mut p.voltage_v, &mut p.current_a];
        for (slot, (_, col)) in slots.into_iter().zip(&columns) {
            *slot = col[i];
        }
        p.power_kw = p.power_kw.filter(|kw| kw.abs() <= MOST_KW);
    }
}

/// The car's stored Now as every answer shows it: without a value no car can have, or that a waking car's computers
/// send before they have written any (an older server may have stored them, and a car asleep keeps its Now for weeks).
pub(crate) fn now_of(x: FleetEntry) -> Option<Now> {
    entry(x).summary.now
}

/// [`now_of`] of a car's whole fleet entry.
pub(crate) fn entry(mut x: FleetEntry) -> FleetEntry {
    if let Some(n) = &mut x.summary.now {
        clean_now(n);
    }
    x
}

/// What [`now_of`] takes out of a stored Now.
pub(crate) fn clean_now(n: &mut Now) {
    // (its values are of different moments: each is looked at by itself)
    timeline::guard::drop_out_of_bounds(&mut n.sample);
    timeline::guard::drop_empty(&mut n.sample);
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::charges::{self, ChargesQuery};
    use super::super::dayparts::tests::{a_car, engine};
    use super::super::drives::{self, DrivesQuery};
    use super::super::now::now_view;
    use super::super::vehicle::BuildRead;
    use super::super::{Paging, battery};
    use super::*;
    use model::{CarId, ChargeKind, Inputs, Sample, Source, State};

    const T: u64 = 1_780_000_000_000;
    const MIN: u64 = 60_000;

    fn a_charge(car: CarId, id: u64) -> Charge {
        Charge {
            id,
            car,
            start_ms: T,
            end_ms: T + 60 * MIN,
            position: None,
            place: None,
            address: None,
            kind: Some(ChargeKind::Dc),
            charger_phases_max: None,
            charger_voltage_max_v: Some(400.0),
            energy_added_kwh: Some(40.0),
            energy_used_kwh: None,
            energy_spans: None,
            start_soc: Some(0.0),
            end_soc: Some(60.0),
            start_range_km: Some(0.0),
            end_range_km: Some(300.0),
            power_max_kw: Some(250.0),
            outside_temp_avg_c: Some(-40.5),
            battery_temp_avg_c: Some(31.0),
            cost: Some(12.0),
            source: Source::Teslamate,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    fn drive(car: CarId, id: u64, start_ms: u64) -> Drive {
        // made up, on the open sea
        let at = |t_ms: u64, lat: f64| Some(Position { t_ms, lat, lon: -20.0, ..Position::default() });
        Drive {
            id,
            car,
            start_ms,
            end_ms: start_ms + 20 * MIN,
            start: at(start_ms, 40.0),
            end: at(start_ms + 20 * MIN, 40.1),
            start_place: None,
            end_place: None,
            start_address: None,
            end_address: None,
            start_odometer_km: Some(1000.0),
            end_odometer_km: Some(1012.0),
            distance_km: Some(12.0),
            speed_max_kmh: Some(90.0),
            power_max_kw: Some(80.0),
            power_min_kw: Some(-40.0),
            energy_used_kwh: Some(2.0),
            start_soc: Some(80.0),
            end_soc: Some(77.0),
            start_range_km: Some(400.0),
            end_range_km: Some(385.0),
            outside_temp_avg_c: Some(9.0),
            inside_temp_avg_c: Some(20.0),
            ascent_m: None,
            descent_m: None,
            source: Source::Teslamate,
            inputs: Inputs::NONE,
            rules_version: 0,
        }
    }

    #[test]
    fn a_row_loses_only_what_no_car_can_have() {
        let good = drive(1, 1, T);
        assert_eq!(row(good.clone()), good);
        // a downhill drive that gave energy back, on a trailer's odometer that stood still, in deep cold
        let odd = Drive {
            energy_used_kwh: Some(-1.5),
            distance_km: Some(0.0),
            outside_temp_avg_c: Some(-45.0),
            start_soc: Some(0.0),
            ..good.clone()
        };
        assert_eq!(row(odd.clone()), odd);
        let mut bad = Drive {
            end_range_km: Some(-57.0),
            speed_max_kmh: Some(999.0),
            distance_km: Some(-12.0),
            start_odometer_km: Some(4_294_967.0),
            inside_temp_avg_c: Some(700.0),
            power_max_kw: Some(65_535.0),
            end_soc: Some(255.0),
            ..good.clone()
        };
        bad.end = bad.end.map(|p| Position { lat: 0.0, lon: 0.0, ..p });
        let got = row(bad);
        assert_eq!((got.end_range_km, got.speed_max_kmh, got.distance_km), (None, None, None));
        assert_eq!((got.start_odometer_km, got.inside_temp_avg_c, got.power_max_kw), (None, None, None));
        assert_eq!((got.end_soc, got.end), (None, None));
        assert_eq!((got.start_soc, got.start_range_km), (good.start_soc, good.start_range_km));
        assert_eq!(got.start, good.start);
        // a 0 of a waking car at one end, and a battery that did run flat
        let woke = Drive { start_odometer_km: Some(0.0), ..good.clone() };
        assert_eq!(row(woke), Drive { start_odometer_km: None, ..good.clone() });
        let flat = Drive { start_range_km: Some(30.0), end_range_km: Some(0.0), ..good.clone() };
        assert_eq!(row(flat.clone()), flat);
        let late = Drive { end_ms: T + 5 * MIN, distance_km: Some(4.0), end_soc: Some(0.0), ..good.clone() };
        assert_eq!((row(late.clone()).end_soc, row(late).start_soc), (None, good.start_soc));
        // 40,000 km in 20 minutes
        assert_eq!(row(Drive { distance_km: Some(40_000.0), ..drive(1, 1, T) }).distance_km, None);
    }

    #[test]
    fn the_way_come_is_never_back_nor_further_than_a_car_goes() {
        assert_eq!(driven(1000.0, 1012.0, 20 * MIN), Some(12.0));
        assert_eq!(driven(1000.0, 999.9, 20 * MIN), Some(0.0), "another rounding");
        assert_eq!(driven(1000.0, 900.0, 20 * MIN), None);
        assert_eq!(driven(0.0, 40_000.0, 20 * MIN), None, "an odometer of 0 at wake");
    }

    #[test]
    fn the_range_at_100_percent_is_of_one_moment() {
        assert_eq!(full_range(200.0, 50.0, [Some(T), Some(T + MIN)]), Some(400.0));
        assert_eq!(full_range(200.0, 50.0, [None, Some(T)]), Some(400.0));
        assert_eq!(full_range(200.0, 20.0, [Some(T), Some(T + 60 * MIN)]), None, "a charge lay between");
        assert_eq!(full_range(400.0, 5.0, [Some(T), Some(T)]), None);
    }

    #[test]
    fn a_curve_loses_a_point_s_impossible_values_alone() {
        let p = |i: u64| ChargePoint {
            t_ms: T + i * MIN / 6,
            power_kw: Some(-120.0),
            voltage_v: Some(400.0),
            current_a: Some(-300.0),
            soc: Some(40.0 + i as f64 / 6.0),
            battery_temp_c: Some(30.0),
            range_km: Some(200.0 + i as f64),
        };
        let good: Vec<ChargePoint> = (0..60).map(p).collect();
        let mut v = good.clone();
        curve(&mut v);
        assert_eq!(v, good);
        (v[10].soc, v[11].power_kw, v[12].range_km) = (Some(0.0), Some(65_535.0), Some(-57.0));
        curve(&mut v);
        assert_eq!((v[10].soc, v[11].power_kw, v[12].range_km), (None, None, None));
        assert_eq!((v[10].power_kw, v[11].soc, &v[13..]), (good[10].power_kw, good[11].soc, &good[13..]));
    }

    /// Rows and a Now as an older server or a file import stored them: the list, the drive's page, the Now and the
    /// Battery page show none of what can't be, and what is stored stays.
    #[test]
    fn old_stored_rows_and_a_stored_now_show_nothing_impossible() {
        let (_dir, e) = engine();
        // (a runtime for the queries, as a started engine has)
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        *crate::lock(&e.inner.handle) = Some(rt.handle().clone());
        let car = a_car(&e);
        let bad = Drive {
            speed_max_kmh: Some(999.0),
            end_range_km: Some(-57.0),
            distance_km: Some(-3.0),
            ..drive(car, 7, T)
        };
        e.db().upsert(car, std::slice::from_ref(&bad)).unwrap();
        let shown = drives::drives(&e, car, &DrivesQuery::default(), &Paging::first(10)).unwrap().body.items;
        assert_eq!(shown.len(), 1);
        // (an import's distance no car can have is its odometer's)
        assert_eq!((shown[0].speed_max_kph, shown[0].end_range_km, shown[0].distance_km), (None, None, Some(12.0)));
        assert_eq!(shown[0].start_range_km, Some(400.0));
        let one = drives::drive(&e, car, 7, None).unwrap();
        assert_eq!((one.drive.speed_max_kph, one.drive.end_range_km), (None, None));
        assert_eq!(e.db().get::<Drive>(car, 7).unwrap().unwrap(), bad, "what is stored stays");

        let sample = Sample {
            t_ms: T,
            soc: Some(60.0),
            range_km: Some(-57.0),
            odometer_km: Some(4_294_967.0),
            lat: Some(88.0),
            lon: Some(400.0),
            outside_temp_c: Some(700.0),
            tpms_bar: [Some(42.0), Some(2.9), Some(2.9), Some(2.9)],
            ..Sample::default()
        };
        e.db().set_now(Now { car, at_ms: T, state: Some(State::Online), sample, ..Now::default() }).unwrap();
        let n = now_view(&e, car, BuildRead::Kept).unwrap();
        assert_eq!(n.soc_pct.map(|v| v.value), Some(60.0));
        assert!(n.range_km.is_none() && n.odometer_km.is_none() && n.location.is_none());
        assert_eq!(e.inner.position_of(car), Some(Some((40.1, -20.0))), "where its newest drive ended");
        let b = battery::battery(&e, car).unwrap().body;
        assert!(b.range["full_now_km"].is_null(), "{:?}", b.range);

        // the list of charges, and a charge's own page
        let bad = Charge { end_soc: Some(-3.0), end_range_km: Some(-57.0), ..a_charge(car, 9) };
        e.db().upsert(car, std::slice::from_ref(&bad)).unwrap();
        let shown = charges::car_charges(&e, car, &ChargesQuery::default(), &Paging::first(10)).unwrap().items;
        assert_eq!(shown.len(), 1);
        assert_eq!((shown[0].start_soc_pct, shown[0].end_soc_pct, shown[0].end_range_km), (Some(0.0), None, None));
        assert_eq!(charges::charge(&e, car, 9).unwrap().charge.end_range_km, None);
    }

    #[test]
    fn a_charge_row_loses_only_what_no_car_can_have() {
        let good = a_charge(1, 1);
        assert_eq!(row(good.clone()), good);
        let bad = Charge { end_soc: Some(-4.0), power_max_kw: Some(9_999.0), ..good.clone() };
        assert_eq!(row(bad), Charge { end_soc: None, power_max_kw: None, ..good });
    }
}
