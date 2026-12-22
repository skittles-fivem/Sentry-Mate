//! The columns of the two kinds of points kept in segments. Tags never change meaning; a new field gets a new tag
//! (and the format version goes up, so an older program says so instead of dropping it).

use super::columns::{Col, Derived, Point};
use model::{ChargeKind, ChargePoint, Gear, Sample, SocBasis};

macro_rules! f64_col {
    ($tag:expr, $name:expr, $t:ty, $($field:tt)+) => {
        Col::F64 {
            tag: $tag,
            name: $name,
            get: |p: &$t| p.$($field)+,
            set: |p: &mut $t, v| p.$($field)+ = Some(v),
            derived: None,
        }
    };
}

/// Battery power as the timeline works it out: `battery_voltage_v * battery_current_a / 1000.0`, in that order. A
/// day where every power is exactly that stores no power at all.
fn power_from_v_i(s: &Sample) -> Option<f64> {
    Some(s.battery_voltage_v? * s.battery_current_a? / 1000.0)
}

fn gear_code(g: Gear) -> u8 {
    match g {
        Gear::P => 1,
        Gear::R => 2,
        Gear::N => 3,
        Gear::D => 4,
    }
}

fn set_gear(s: &mut Sample, c: u8) -> bool {
    s.gear = Some(match c {
        1 => Gear::P,
        2 => Gear::R,
        3 => Gear::N,
        4 => Gear::D,
        _ => return false,
    });
    true
}

fn kind_code(k: ChargeKind) -> u8 {
    match k {
        ChargeKind::Ac => 1,
        ChargeKind::Dc => 2,
    }
}

fn set_kind(s: &mut Sample, c: u8) -> bool {
    s.charge_kind = Some(match c {
        1 => ChargeKind::Ac,
        2 => ChargeKind::Dc,
        _ => return false,
    });
    true
}

fn set_charging(s: &mut Sample, c: u8) -> bool {
    s.charging = Some(match c {
        0 => false,
        1 => true,
        _ => return false,
    });
    true
}

fn set_some(slot: &mut Option<u8>, c: u8) -> bool {
    *slot = Some(c);
    true
}

fn flag_of(c: u8) -> Option<bool> {
    match c {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn set_keep_warm(s: &mut Sample, c: u8) -> bool {
    s.extra.keep_warm = flag_of(c);
    s.extra.keep_warm.is_some()
}

fn set_heating(s: &mut Sample, c: u8) -> bool {
    s.extra.battery_heating_active = flag_of(c);
    s.extra.battery_heating_active.is_some()
}

/// The charge status words a sample can hold, by code: as the BMS numbers them (0 disconnected ... 5 stopped). A word
/// not among them is not kept.
const CHARGE_STATUSES: [&str; 6] = ["disconnected", "no_power", "about_to_charge", "charging", "complete", "stopped"];

fn charge_status_code(s: &Sample) -> Option<u8> {
    let w = s.extra.charge_status.as_deref()?;
    CHARGE_STATUSES.iter().position(|x| *x == w).and_then(|i| u8::try_from(i).ok())
}

fn set_charge_status(s: &mut Sample, c: u8) -> bool {
    s.extra.charge_status = CHARGE_STATUSES.get(usize::from(c)).map(|w| (*w).to_string());
    s.extra.charge_status.is_some()
}

fn basis_code(b: SocBasis) -> u8 {
    match b {
        SocBasis::Screen => 1,
        SocBasis::BmsEnergy => 2,
        SocBasis::RatedRange => 3,
    }
}

/// The basis of a battery % by its column's code, as [`crate::Db::read_fields`] gives it (`soc_basis`).
pub fn soc_basis_of(code: f64) -> Option<SocBasis> {
    match code {
        1.0 => Some(SocBasis::Screen),
        2.0 => Some(SocBasis::BmsEnergy),
        3.0 => Some(SocBasis::RatedRange),
        _ => None,
    }
}

fn set_basis(s: &mut Sample, c: u8) -> bool {
    s.soc_basis = soc_basis_of(f64::from(c));
    s.soc_basis.is_some()
}

fn set_plugged_in(s: &mut Sample, c: u8) -> bool {
    s.extra.plugged_in = flag_of(c);
    s.extra.plugged_in.is_some()
}

static SAMPLE_COLUMNS: [Col<Sample>; 44] = [
    f64_col!(1, "lat", Sample, lat),
    f64_col!(2, "lon", Sample, lon),
    f64_col!(3, "gps_accuracy_m", Sample, gps_accuracy_m),
    f64_col!(4, "elevation_m", Sample, elevation_m),
    f64_col!(5, "speed_kmh", Sample, speed_kmh),
    Col::U8 { tag: 6, name: "gear", get: |s: &Sample| s.gear.map(gear_code), set: set_gear },
    f64_col!(7, "odometer_km", Sample, odometer_km),
    f64_col!(8, "soc", Sample, soc),
    f64_col!(9, "soc_bms", Sample, soc_bms),
    f64_col!(10, "range_km", Sample, range_km),
    f64_col!(11, "ideal_range_km", Sample, ideal_range_km),
    f64_col!(12, "energy_remaining_kwh", Sample, energy_remaining_kwh),
    f64_col!(13, "battery_voltage_v", Sample, battery_voltage_v),
    f64_col!(14, "battery_current_a", Sample, battery_current_a),
    Col::F64 {
        tag: 15,
        name: "battery_power_kw",
        get: |s: &Sample| s.battery_power_kw,
        set: |s: &mut Sample, v| s.battery_power_kw = Some(v),
        derived: Some(Derived { derive: power_from_v_i, from: &[13, 14] }),
    },
    f64_col!(16, "battery_temp_c", Sample, battery_temp_c),
    f64_col!(17, "outside_temp_c", Sample, outside_temp_c),
    f64_col!(18, "inside_temp_c", Sample, inside_temp_c),
    Col::U8 { tag: 19, name: "charging", get: |s: &Sample| s.charging.map(u8::from), set: set_charging },
    Col::U8 { tag: 20, name: "charge_kind", get: |s: &Sample| s.charge_kind.map(kind_code), set: set_kind },
    f64_col!(21, "charge_power_kw", Sample, charge_power_kw),
    f64_col!(22, "charger_voltage_v", Sample, charger_voltage_v),
    f64_col!(23, "charger_current_a", Sample, charger_current_a),
    f64_col!(24, "total_charge_kwh", Sample, total_charge_kwh),
    f64_col!(25, "total_discharge_kwh", Sample, total_discharge_kwh),
    f64_col!(26, "lv_voltage_v", Sample, lv_voltage_v),
    f64_col!(27, "tpms_fl_bar", Sample, tpms_bar[0]),
    f64_col!(28, "tpms_fr_bar", Sample, tpms_bar[1]),
    f64_col!(29, "tpms_rl_bar", Sample, tpms_bar[2]),
    f64_col!(30, "tpms_rr_bar", Sample, tpms_bar[3]),
    // the values the battery health test is told by (of a sample's `extra`, these, a charge's time to full and its
    // status are all that are kept; points stored before have none of these columns and read without them)
    f64_col!(31, "full_pack_kwh", Sample, extra.full_pack_kwh),
    Col::U8 {
        tag: 32,
        name: "bms_state",
        get: |s: &Sample| s.extra.bms_state,
        set: |s, c| set_some(&mut s.extra.bms_state, c),
    },
    Col::U8 {
        tag: 33,
        name: "bms_hv_state",
        get: |s: &Sample| s.extra.bms_hv_state,
        set: |s, c| set_some(&mut s.extra.bms_hv_state, c),
    },
    Col::U8 {
        tag: 34,
        name: "bms_charge_status",
        get: |s: &Sample| s.extra.bms_charge_status,
        set: |s, c| set_some(&mut s.extra.bms_charge_status, c),
    },
    Col::U8 { tag: 35, name: "keep_warm", get: |s: &Sample| s.extra.keep_warm.map(u8::from), set: set_keep_warm },
    f64_col!(36, "ptc_kw", Sample, extra.ptc_kw),
    Col::U8 { tag: 37, name: "plugged_in", get: |s: &Sample| s.extra.plugged_in.map(u8::from), set: set_plugged_in },
    f64_col!(38, "charge_limit_pct", Sample, extra.charge_limit_pct),
    Col::U8 {
        tag: 39,
        name: "battery_heating_active",
        get: |s: &Sample| s.extra.battery_heating_active.map(u8::from),
        set: set_heating,
    },
    Col::U8 {
        tag: 40,
        name: "waste_heat_type",
        get: |s: &Sample| s.extra.waste_heat_type,
        set: |s, c| set_some(&mut s.extra.waste_heat_type, c),
    },
    // the time to full a charging second gives, which says how long the charge goes on while the buses sleep (the
    // timeline's states)
    f64_col!(41, "time_to_full_min", Sample, extra.time_to_full_min),
    f64_col!(42, "energy_to_charge_kwh", Sample, extra.energy_to_charge_kwh),
    // the charge status word, which says whether the car charges, has stopped or is done (the timeline's states)
    Col::U8 { tag: 43, name: "charge_status", get: charge_status_code, set: set_charge_status },
    // what the battery % rests on: the car's figure (the screen's) or Sentry Mate's estimate, which a chart's battery
    // line never shows (points stored before have no such column: their % reads as the car's)
    Col::U8 { tag: 44, name: "soc_basis", get: |s: &Sample| s.soc_basis.map(basis_code), set: set_basis },
];

impl Point for Sample {
    const SERIES: &'static str = "samples";
    fn t_ms(&self) -> u64 {
        self.t_ms
    }
    fn set_t_ms(&mut self, t: u64) {
        self.t_ms = t;
    }
    fn columns() -> &'static [Col<Self>] {
        &SAMPLE_COLUMNS
    }
}

static CHARGE_COLUMNS: [Col<ChargePoint>; 6] = [
    f64_col!(1, "power_kw", ChargePoint, power_kw),
    f64_col!(2, "voltage_v", ChargePoint, voltage_v),
    f64_col!(3, "current_a", ChargePoint, current_a),
    f64_col!(4, "soc", ChargePoint, soc),
    f64_col!(5, "battery_temp_c", ChargePoint, battery_temp_c),
    f64_col!(6, "range_km", ChargePoint, range_km),
];

impl Point for ChargePoint {
    const SERIES: &'static str = "charge";
    fn t_ms(&self) -> u64 {
        self.t_ms
    }
    fn set_t_ms(&mut self, t: u64) {
        self.t_ms = t;
    }
    fn columns() -> &'static [Col<Self>] {
        &CHARGE_COLUMNS
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::super::columns::{decode, decode_fields, encode};
    use super::*;

    #[test]
    fn every_sample_field_round_trips() {
        let full = |t: u64| Sample {
            extra: model::SampleExtra {
                full_pack_kwh: Some(1.0 / 3.0 + 70.0),
                bms_state: Some(8),
                bms_hv_state: Some(4),
                bms_charge_status: Some(4),
                keep_warm: Some(true),
                ptc_kw: Some(2.5),
                plugged_in: Some(true),
                charge_limit_pct: Some(90.0),
                battery_heating_active: Some(true),
                waste_heat_type: Some(2),
                time_to_full_min: Some(61.0),
                energy_to_charge_kwh: Some(7.1),
                charge_status: Some("stopped".into()),
                ..Default::default()
            },
            t_ms: t,
            lat: Some(10.123_456),
            lon: Some(-20.5),
            gps_accuracy_m: Some(3.2),
            elevation_m: Some(250.0),
            speed_kmh: Some(4014.0 * 0.08 - 40.0),
            gear: Some(Gear::R),
            odometer_km: Some(12_345.678),
            soc: Some(71.0),
            soc_basis: Some(SocBasis::BmsEnergy),
            soc_bms: Some(996.0 * 0.1),
            range_km: Some(256.0 * 1.609_344),
            ideal_range_km: Some(1.0 / 3.0),
            energy_remaining_kwh: Some(67.86),
            battery_voltage_v: Some(401.39),
            battery_current_a: Some(-0.4),
            battery_power_kw: Some(401.39 * -0.4 / 1000.0),
            battery_temp_c: Some(21.5),
            outside_temp_c: Some(-1.5),
            inside_temp_c: Some(23.5),
            charging: Some(true),
            charge_kind: Some(ChargeKind::Dc),
            charge_power_kw: Some(150.2),
            charger_voltage_v: Some(7466.0 * 0.0333),
            charger_current_a: Some(-3.0),
            total_charge_kwh: Some(25_597.77),
            total_discharge_kwh: Some(24_715.038),
            lv_voltage_v: Some(28_859.0 * 0.000_544),
            tpms_bar: [Some(2.9), Some(116.0 * 0.025), None, Some(3.0)],
        };
        let mut pts = vec![Sample { t_ms: 5, ..Sample::default() }, full(1000), full(2000), full(2001)];
        pts[2].gear = Some(Gear::D);
        pts[2].charging = Some(false);
        pts[2].charge_kind = Some(ChargeKind::Ac);
        pts[2].extra.keep_warm = Some(false);
        pts[2].extra.plugged_in = None;
        pts[2].extra.bms_state = None;
        pts[3].gear = Some(Gear::N);
        pts[3].lat = Some(f64::MIN_POSITIVE);
        let back: Vec<Sample> = decode(&encode(&pts)).unwrap();
        assert_eq!(back.len(), pts.len());
        for (a, b) in back.iter().zip(&pts) {
            // bit for bit: compare the JSON with every float spelled out exactly
            assert_eq!(format!("{a:?}"), format!("{b:?}"));
        }
        let none: Vec<Sample> = decode(&encode::<Sample>(&[])).unwrap();
        assert!(none.is_empty());
        // odd floats come back bit for bit too
        let odd: Vec<Sample> = [-0.0, 0.0, f64::NAN, f64::INFINITY, 1e-300, -2.5]
            .iter()
            .enumerate()
            .map(|(i, &v)| Sample { t_ms: i as u64, soc: Some(v), lat: Some(-0.0), ..Sample::default() })
            .collect();
        let back: Vec<Sample> = decode(&encode(&odd)).unwrap();
        for (a, b) in back.iter().zip(&odd) {
            assert_eq!(a.soc.map(f64::to_bits), b.soc.map(f64::to_bits));
            assert_eq!(a.lat.map(f64::to_bits), b.lat.map(f64::to_bits));
        }
    }

    #[test]
    fn power_worked_out_from_v_and_i_costs_nothing() {
        let day = |exact: bool| -> Vec<Sample> {
            (0..1000u64)
                .map(|i| {
                    let v = 400.0 + (i % 7) as f64 * 0.01;
                    let a = (i % 50) as f64 * 0.1 - 2.0;
                    let p = if exact || i != 500 { v * a / 1000.0 } else { 1.0 };
                    Sample {
                        t_ms: i * 1000,
                        battery_voltage_v: Some(v),
                        battery_current_a: Some(a),
                        battery_power_kw: Some(p),
                        ..Sample::default()
                    }
                })
                .collect()
        };
        let (exact, not) = (encode(&day(true)), encode(&day(false)));
        assert!(exact.len() + 4000 < not.len(), "{} vs {}", exact.len(), not.len());
        assert_eq!(decode::<Sample>(&exact).unwrap(), day(true));
        assert_eq!(decode::<Sample>(&not).unwrap(), day(false));
        // asked for alone, it is still worked out
        let f = decode_fields::<Sample>(&exact, &["battery_power_kw", "gear"]).unwrap();
        assert_eq!(f.t_ms.len(), 1000);
        assert_eq!(f.values[0].1[10], day(true)[10].battery_power_kw);
        assert_eq!(f.values[1].1[10], None);
        assert!(decode_fields::<Sample>(&exact, &["no_such_field"]).is_err());
    }

    #[test]
    fn some_columns_alone_are_those_of_the_whole_points() {
        // values that come and go from one second to the next, each at its own pace
        let some = |i: u64, n: u64, v: f64| (!i.is_multiple_of(n)).then_some(v);
        let pts: Vec<Sample> = (0..500u64)
            .map(|i| {
                let (v, a) = (some(i, 4, 400.0 + (i % 9) as f64), some(i, 6, (i % 50) as f64 * 0.1 - 2.0));
                Sample {
                    t_ms: i * 1000,
                    soc: some(i, 3, 80.0 - (i / 60) as f64),
                    speed_kmh: some(i, 2, (i % 130) as f64),
                    gear: (i % 5 < 2).then_some(Gear::D),
                    charging: i.is_multiple_of(7).then_some(i % 4 < 2),
                    battery_voltage_v: v,
                    battery_current_a: a,
                    battery_power_kw: v.zip(a).map(|(v, a)| v * a / 1000.0),
                    ..Sample::default()
                }
            })
            .collect();
        let body = encode(&pts);
        assert_eq!(decode::<Sample>(&body).unwrap(), pts);
        let same = |names: &[&str]| {
            let f = decode_fields::<Sample>(&body, names).unwrap();
            assert_eq!(f.t_ms, pts.iter().map(|p| p.t_ms).collect::<Vec<_>>());
            assert_eq!(f.values.len(), names.len());
            for (name, got) in &f.values {
                let c = Sample::columns().iter().find(|c| c.name() == name).unwrap();
                assert_eq!(*got, pts.iter().map(|p| c.value(p)).collect::<Vec<_>>(), "{name} of {names:?}");
            }
        };
        let every: Vec<&str> = Sample::columns().iter().map(|c| c.name()).collect();
        same(&every);
        for name in &every {
            same(&[*name]);
        }
        same(&["battery_power_kw", "gear"]);
        // no field: the times alone, of a day with none too, and of a damaged day an error as ever
        same(&[]);
        assert!(decode_fields::<Sample>(&encode::<Sample>(&[]), &[]).unwrap().is_empty());
        for cut in 0..body.len() {
            assert!(decode_fields::<Sample>(&body[..cut], &[]).is_err(), "cut at {cut}");
        }
    }

    #[test]
    fn damaged_columns_are_refused() {
        let pts: Vec<ChargePoint> = (0..50)
            .map(|i| ChargePoint { t_ms: 1000 * i, power_kw: Some(i as f64 * 0.1), ..ChargePoint::default() })
            .collect();
        let body = encode(&pts);
        for cut in 0..body.len() {
            assert!(decode::<ChargePoint>(&body[..cut]).is_err(), "cut at {cut}");
        }
        let mut big = body.clone();
        big[0] = 0xff;
        big[1] = 0xff;
        assert!(decode::<ChargePoint>(&big).is_err());
    }
}
