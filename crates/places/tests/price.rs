#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use chrono::{TimeZone, Utc};
use chrono_tz::Tz;
use model::{ChargePoint, PricePlan, Rate};
use places::price::{MAX_RATES, parse_time_zone};
use places::{CostOptions, PriceError, Tariff, validate_plan};
use std::time::Instant;

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> u64 {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap().timestamp_millis() as u64
}

fn local(tz: Tz, y: i32, mo: u32, d: u32, h: u32, mi: u32) -> u64 {
    tz.with_ymd_and_hms(y, mo, d, h, mi, 0).single().unwrap().timestamp_millis() as u64
}

/// Constant power from `start` to `end`, a point every `step` ms (both ends included).
fn flat(start: u64, end: u64, step: u64, kw: f64) -> Vec<ChargePoint> {
    (0..=(end - start) / step).map(|i| point(start + i * step, kw)).collect()
}

fn point(t_ms: u64, kw: f64) -> ChargePoint {
    ChargePoint { t_ms, power_kw: Some(kw), ..ChargePoint::default() }
}

fn rate(name: &str, per_kwh: f64, days: &[u8], from: &str, to: &str) -> Rate {
    Rate { name: name.into(), per_kwh, days: days.to_vec(), from: from.into(), to: to.into() }
}

fn plan(per_kwh: f64, rates: Vec<Rate>) -> PricePlan {
    PricePlan { currency: "USD".into(), per_kwh, rates, session_fee: None }
}

const ALL: &[u8] = &[0, 1, 2, 3, 4, 5, 6];
const HOUR: u64 = 3_600_000;

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-6
}

#[test]
fn one_price() {
    let t = Tariff::new(&plan(0.25, vec![]), "America/Chicago").unwrap();
    let start = utc(2026, 11, 16, 1, 0);
    let c = t.charge_cost(&flat(start, start + 2 * HOUR, 1000, 11.0), &CostOptions::default());
    assert!(close(c.kwh, 22.0), "{}", c.kwh);
    assert!(close(c.total, 5.5));
    assert_eq!(c.parts.len(), 1);
    assert_eq!(c.parts[0].rate, None);
    assert_eq!(c.currency, "USD");
    assert_eq!(c.gap_ms, 0);
    assert_eq!(t.rate_name_at(start), None);
    assert_eq!(t.price_at(start), 0.25);
}

#[test]
fn energy_is_split_exactly_at_a_rate_change() {
    // Day rate from 07:00; power ramps from 0 to 12 kW between 06:59 and 07:01 (one stretch, no point at 07:00).
    let t = Tariff::new(&plan(0.10, vec![rate("Day", 0.30, ALL, "07:00", "19:00")]), "UTC").unwrap();
    let pts = [point(utc(2026, 11, 16, 6, 59), 0.0), point(utc(2026, 11, 16, 7, 1), 12.0)];
    let c = t.charge_cost(&pts, &CostOptions::default());
    let day = c.parts.iter().find(|p| p.rate.as_deref() == Some("Day")).unwrap();
    let other = c.parts.iter().find(|p| p.rate.is_none()).unwrap();
    // Before 07:00 the average is 3 kW for a minute, after it 9 kW for a minute.
    assert!(close(other.kwh, 0.05), "{}", other.kwh);
    assert!(close(day.kwh, 0.15), "{}", day.kwh);
    assert!(close(c.total, 0.05 * 0.10 + 0.15 * 0.30));
    // The parts come in plan order, the plan's own price last.
    assert_eq!(c.parts[0].rate.as_deref(), Some("Day"));
}

#[test]
fn a_night_rate_runs_past_midnight_and_belongs_to_the_day_it_starts() {
    // Monday nights only: Monday 21:00 to Tuesday 07:00. 2026-11-16 is a Monday.
    let t = Tariff::new(&plan(0.20, vec![rate("Night", 0.08, &[0], "21:00", "07:00")]), "UTC").unwrap();
    assert_eq!(t.rate_name_at(utc(2026, 11, 16, 21, 0)), Some("Night"));
    assert_eq!(t.rate_name_at(utc(2026, 11, 17, 3, 0)), Some("Night")); // Tuesday early: Monday's night
    assert_eq!(t.rate_name_at(utc(2026, 11, 17, 7, 0)), None);
    assert_eq!(t.rate_name_at(utc(2026, 11, 17, 22, 0)), None); // Tuesday night isn't on the plan
    assert_eq!(t.rate_name_at(utc(2026, 11, 16, 3, 0)), None); // Monday early is Sunday's night
    let c =
        t.charge_cost(&flat(utc(2026, 11, 16, 20, 0), utc(2026, 11, 17, 8, 0), 1000, 10.0), &CostOptions::default());
    assert!(close(c.kwh, 120.0));
    assert!(close(c.parts[0].kwh, 100.0) && close(c.parts[1].kwh, 20.0));
    assert!(close(c.total, 100.0 * 0.08 + 20.0 * 0.20), "{}", c.total);
}

#[test]
fn first_matching_rate_wins() {
    let p =
        plan(0.30, vec![rate("Weekend", 0.12, &[5, 6], "00:00", "23:59"), rate("Night", 0.15, ALL, "22:00", "06:00")]);
    let t = Tariff::new(&p, "UTC").unwrap();
    // Saturday 2026-11-21 23:00: both match, the first listed wins.
    assert_eq!(t.rate_name_at(utc(2026, 11, 21, 23, 0)), Some("Weekend"));
    assert_eq!(t.rate_name_at(utc(2026, 11, 20, 23, 0)), Some("Night"));
    assert_eq!(t.price_at(utc(2026, 11, 20, 12, 0)), 0.30);
}

/// Chicago, spring forward (2026-03-08, 02:00 → 03:00): the night rate 00:00-06:00 lasts five real hours.
#[test]
fn dst_spring_forward_in_chicago() {
    let tz: Tz = "America/Chicago".parse().unwrap();
    let t = Tariff::with_tz(&plan(0.20, vec![rate("Night", 0.10, ALL, "00:00", "06:00")]), tz).unwrap();
    let start = local(tz, 2026, 3, 7, 22, 0);
    let end = local(tz, 2026, 3, 8, 8, 0);
    assert_eq!((start, end), (utc(2026, 3, 8, 4, 0), utc(2026, 3, 8, 13, 0)));
    let c = t.charge_cost(&flat(start, end, 1000, 6.0), &CostOptions::default());
    assert!(close(c.kwh, 54.0), "{}", c.kwh);
    assert!(close(c.parts[0].kwh, 30.0), "night {}", c.parts[0].kwh);
    assert!(close(c.parts[1].kwh, 24.0));
    assert!(close(c.total, 3.0 + 4.8));
    assert_eq!(t.rate_name_at(utc(2026, 3, 8, 10, 59)), Some("Night")); // 05:59 CDT
    assert_eq!(t.rate_name_at(utc(2026, 3, 8, 11, 0)), None); // 06:00 CDT
}

/// Chicago, fall back (2026-11-01, 02:00 → 01:00): the night rate lasts seven real hours.
#[test]
fn dst_fall_back_in_chicago() {
    let tz: Tz = "America/Chicago".parse().unwrap();
    let t = Tariff::with_tz(&plan(0.20, vec![rate("Night", 0.10, ALL, "00:00", "06:00")]), tz).unwrap();
    let start = local(tz, 2026, 10, 31, 22, 0);
    assert_eq!(start, utc(2026, 11, 1, 3, 0));
    let end = utc(2026, 11, 1, 14, 0); // 08:00 CST
    let c = t.charge_cost(&flat(start, end, 1000, 6.0), &CostOptions::default());
    assert!(close(c.kwh, 66.0));
    assert!(close(c.parts[0].kwh, 42.0), "night {}", c.parts[0].kwh);
    assert!(close(c.total, 4.2 + 4.8));
}

/// Berlin: a rate for 02:00-03:00 never happens on the spring day (clocks jump from 02:00 to 03:00) and happens
/// twice on the autumn day (03:00 back to 02:00).
#[test]
fn dst_in_berlin_skipped_and_repeated_hours() {
    let tz: Tz = "Europe/Berlin".parse().unwrap();
    let t = Tariff::with_tz(&plan(0.30, vec![rate("Late", 0.50, ALL, "02:00", "03:00")]), tz).unwrap();
    // 2026-03-29, 01:00 CET to 04:00 CEST: two real hours, none of them 02:xx.
    let spring =
        t.charge_cost(&flat(utc(2026, 3, 29, 0, 0), utc(2026, 3, 29, 2, 0), 1000, 3.0), &CostOptions::default());
    assert!(close(spring.kwh, 6.0));
    assert_eq!(spring.parts.len(), 1);
    assert!(close(spring.total, 1.8));
    // 2026-10-25, 01:00 CEST to 04:00 CET: four real hours, two of them 02:xx.
    let start = local(tz, 2026, 10, 25, 1, 0);
    assert_eq!(start, utc(2026, 10, 24, 23, 0));
    let autumn = t.charge_cost(&flat(start, utc(2026, 10, 25, 3, 0), 1000, 3.0), &CostOptions::default());
    assert!(close(autumn.kwh, 12.0));
    assert!(close(autumn.parts[0].kwh, 6.0), "late {}", autumn.parts[0].kwh);
    assert!(close(autumn.total, 3.0 + 1.8));
}

#[test]
fn session_fee_is_added_once() {
    let mut p = plan(0.40, vec![]);
    p.session_fee = Some(2.5);
    let t = Tariff::new(&p, "Europe/Berlin").unwrap();
    let start = utc(2026, 6, 1, 12, 0);
    let c = t.charge_cost(&flat(start, start + HOUR / 2, 1000, 100.0), &CostOptions::default());
    assert!(close(c.energy_cost, 20.0));
    assert!(close(c.session_fee, 2.5));
    assert!(close(c.total, 22.5));
    let none = t.charge_cost(&[], &CostOptions::default());
    assert!(close(none.total, 2.5) && none.kwh == 0.0 && none.parts.is_empty());
    assert!(close(t.cost_of(10.0, start), 4.0));
}

#[test]
fn grid_energy_is_shared_out_by_the_curve() {
    let t = Tariff::new(&plan(0.10, vec![rate("Day", 0.30, ALL, "07:00", "19:00")]), "UTC").unwrap();
    // 5 kWh before 07:00 and 5 kWh after; the grid gave 11 kWh (10 % losses).
    let pts = flat(utc(2026, 11, 16, 6, 0), utc(2026, 11, 16, 8, 0), 1000, 5.0);
    let c = t.charge_cost(&pts, &CostOptions { grid_kwh: Some(11.0), ..CostOptions::default() });
    assert!(close(c.curve_kwh, 10.0));
    assert!(close(c.kwh, 11.0));
    assert!(close(c.parts[0].kwh, 5.5) && close(c.parts[1].kwh, 5.5));
    assert!(close(c.total, 5.5 * 0.30 + 5.5 * 0.10));
}

#[test]
fn gaps_unsorted_points_and_odd_values() {
    let t = Tariff::new(&plan(1.0, vec![]), "UTC").unwrap();
    let s = utc(2026, 11, 16, 0, 0);
    let mut pts = flat(s, s + HOUR, 60_000, 6.0);
    // A 20-minute hole, then another hour.
    pts.extend(flat(s + HOUR + 20 * 60_000, s + 2 * HOUR + 20 * 60_000, 60_000, 6.0));
    let c = t.charge_cost(&pts, &CostOptions::default());
    assert_eq!(c.gap_ms, 20 * 60_000);
    assert!(close(c.kwh, 12.0), "{}", c.kwh);
    // Order doesn't matter.
    let mut shuffled = pts.clone();
    shuffled.reverse();
    shuffled.swap(3, 40);
    assert_eq!(t.charge_cost(&shuffled, &CostOptions::default()), c);
    // Points without power are skipped; negative power (the pack giving power) costs nothing; of two points at
    // the same moment the later one counts.
    let pts = vec![
        point(s, 6.0),
        ChargePoint { t_ms: s + 30_000, power_kw: None, ..ChargePoint::default() },
        point(s + 60_000, 6.0),
        point(s + 120_000, -2.0),
        point(s + 180_000, 0.0),
        point(s + 180_000, 6.0),
        ChargePoint { t_ms: s + 240_000, power_kw: Some(f64::NAN), ..ChargePoint::default() },
    ];
    let c = t.charge_cost(&pts, &CostOptions::default());
    // 6 kW for a minute (0.1 kWh), a ramp 6 → 0 (0.05 kWh), then a ramp 0 → 6 kW (0.05 kWh).
    assert!(close(c.kwh, 0.1 + 0.05 + 0.05), "{}", c.kwh);
}

/// `model`'s convention is battery power, positive out of the pack: a curve taken from it is negative while charging.
/// It must cost the same as the same curve given as charge power (it used to cost nothing).
#[test]
fn a_curve_with_no_energy_under_it_prices_the_known_grid_energy() {
    let t =
        Tariff::new(&plan(0.30, vec![rate("Night", 0.10, &[0, 1, 2, 3, 4, 5, 6], "22:00", "06:00")]), "UTC").unwrap();
    let s = utc(2026, 11, 16, 12, 0);
    // every point further from the next than the longest stretch counted (polls far apart)
    let sparse: Vec<ChargePoint> = (0..11).map(|i| point(s + i * 6 * 60_000, 10.0)).collect();
    let c = t.charge_cost(&sparse, &CostOptions { grid_kwh: Some(10.0), ..CostOptions::default() });
    assert!(close(c.total, 3.0), "{}", c.total);
    assert!(close(c.kwh, 10.0) && c.curve_kwh == 0.0 && c.curve_kwh.is_sign_positive(), "{c:?}");
    assert_eq!(c.gap_ms, HOUR);
    assert_eq!(c.parts.len(), 1);
    // every point at 0 kW (an API's whole kW of a slow charge)
    let zero = flat(s, s + HOUR, 60_000, 0.0);
    let c = t.charge_cost(&zero, &CostOptions { grid_kwh: Some(5.0), ..CostOptions::default() });
    assert!(close(c.total, 1.5), "{}", c.total);
    // at the price of the curve's start: the night rate
    let night = flat(utc(2026, 11, 16, 23, 0), utc(2026, 11, 17, 0, 0), 60_000, 0.0);
    let c = t.charge_cost(&night, &CostOptions { grid_kwh: Some(5.0), ..CostOptions::default() });
    assert!(close(c.total, 0.5), "{}", c.total);
    // with no grid energy known there is nothing to price, and the energy is a plain 0 (not -0)
    let c = t.charge_cost(&sparse, &CostOptions::default());
    assert!(c.total == 0.0 && c.kwh == 0.0 && c.kwh.is_sign_positive(), "{c:?}");
    assert_eq!(serde_json::to_string(&c.kwh).unwrap(), "0.0");
    // a curve with one hole still follows its own shape
    let mut holed = flat(s, s + 30 * 60_000, 60_000, 10.0);
    holed.extend(flat(s + 36 * 60_000, s + HOUR, 60_000, 10.0));
    let c = t.charge_cost(&holed, &CostOptions { grid_kwh: Some(10.0), ..CostOptions::default() });
    assert!(close(c.total, 3.0) && c.curve_kwh > 8.9, "{c:?}");
}

#[test]
fn a_curve_in_battery_convention_costs_the_same() {
    let t = Tariff::new(&plan(0.10, vec![rate("Day", 0.30, ALL, "07:00", "19:00")]), "UTC").unwrap();
    let s = utc(2026, 11, 16, 6, 0);
    let charge: Vec<ChargePoint> = flat(s, s + 2 * HOUR, 1000, 5.0);
    let battery: Vec<ChargePoint> =
        charge.iter().map(|p| ChargePoint { power_kw: p.power_kw.map(|w| -w), ..p.clone() }).collect();
    let opts = CostOptions { grid_kwh: Some(11.0), ..CostOptions::default() };
    let (a, b) = (t.charge_cost(&charge, &opts), t.charge_cost(&battery, &opts));
    assert!(close(b.curve_kwh, 10.0) && close(b.kwh, 11.0), "{} {}", b.curve_kwh, b.kwh);
    assert_eq!(a, b);
    // In battery convention a moment of the pack giving power (positive) costs nothing.
    let mut blip = battery.clone();
    blip[600].power_kw = Some(3.0);
    let c = t.charge_cost(&blip, &CostOptions::default());
    assert!(c.curve_kwh < 10.0 && c.curve_kwh > 9.99, "{}", c.curve_kwh);
}

#[test]
fn plans_are_checked_and_tidied() {
    let p = PricePlan {
        currency: " eur ".into(),
        per_kwh: 0.123_456_789,
        rates: vec![
            rate("", 0.2, &[3, 1, 1], "22:00", "06:00"),
            rate("A very long name for a rate indeed", 0.1, &[0], "00:00", "05:00"),
        ],
        session_fee: Some(1.234_567_8),
    };
    let ok = validate_plan(&p).unwrap();
    assert_eq!(ok.currency, "EUR");
    assert_eq!(ok.per_kwh, 0.12346);
    assert_eq!(ok.rates[0].name, "Rate 1");
    assert_eq!(ok.rates[0].days, vec![1, 3]);
    assert_eq!(ok.rates[1].name.chars().count(), 24);
    assert_eq!(ok.session_fee, Some(1.23457));

    let with = |f: &dyn Fn(&mut PricePlan)| {
        let mut p = plan(0.2, vec![rate("Peak", 0.4, ALL, "16:00", "21:00")]);
        f(&mut p);
        validate_plan(&p)
    };
    assert_eq!(with(&|_| {}).map(|_| ()), Ok(()));
    assert_eq!(with(&|p| p.currency = "US".into()), Err(PriceError::Currency));
    assert_eq!(with(&|p| p.currency = "U$D".into()), Err(PriceError::Currency));
    assert!(matches!(with(&|p| p.per_kwh = 100_000.5), Err(PriceError::Price { .. })));
    assert!(matches!(with(&|p| p.per_kwh = -0.01), Err(PriceError::Price { .. })));
    assert!(matches!(with(&|p| p.per_kwh = f64::NAN), Err(PriceError::Price { .. })));
    assert_eq!(with(&|p| p.per_kwh = 2500.0).map(|p| p.per_kwh), Ok(2500.0));
    assert!(matches!(with(&|p| p.rates[0].per_kwh = 100_100.0), Err(PriceError::Price { what }) if what == "Peak"));
    assert_eq!(
        with(&|p| p.rates = vec![rate("R", 0.1, ALL, "01:00", "02:00"); MAX_RATES + 1]),
        Err(PriceError::TooManyRates)
    );
    assert!(with(&|p| p.rates = vec![rate("R", 0.1, ALL, "01:00", "02:00"); MAX_RATES]).is_ok());
    for (from, to) in [("7:00", "09:00"), ("24:00", "01:00"), ("07:00", "07:60"), ("07.00", "08:00")] {
        assert_eq!(
            with(&|p| {
                p.rates[0].from = from.into();
                p.rates[0].to = to.into();
            }),
            Err(PriceError::Time { rate: "Peak".into() }),
            "{from}-{to}"
        );
    }
    assert_eq!(with(&|p| p.rates[0].to = "16:00".into()), Err(PriceError::SameTimes { rate: "Peak".into() }));
    assert_eq!(with(&|p| p.rates[0].days = vec![]), Err(PriceError::Days { rate: "Peak".into() }));
    assert_eq!(with(&|p| p.rates[0].days = vec![1, 7]), Err(PriceError::Days { rate: "Peak".into() }));
    assert!(matches!(with(&|p| p.rates[0].name = "<b>x</b>".into()), Err(PriceError::Name { .. })));
    assert_eq!(with(&|p| p.session_fee = Some(-1.0)), Err(PriceError::SessionFee));
    assert_eq!(with(&|p| p.session_fee = Some(1000.5)), Err(PriceError::SessionFee));
    assert!(matches!(Tariff::new(&plan(0.2, vec![]), "Mars/Olympus"), Err(PriceError::TimeZone(_))));
    assert!(parse_time_zone(" Europe/Berlin ").is_ok());
    // Errors read as sentences for the settings form.
    assert_eq!(PriceError::Time { rate: "Peak".into() }.to_string(), "Peak: times are HH:MM, like 07:00 and 21:30.");
}

/// Many cars charging at once, each in its own time zone, priced with tariffs shared between threads.
#[test]
fn two_thousand_cars_priced_in_parallel() {
    let zones = ["America/Chicago", "Europe/Berlin", "Asia/Kathmandu", "Australia/Adelaide", "Pacific/Chatham", "UTC"];
    let p = plan(
        0.25,
        vec![rate("Night", 0.09, ALL, "23:00", "06:00"), rate("Peak", 0.45, &[0, 1, 2, 3, 4], "16:00", "21:00")],
    );
    let tariffs: Vec<Tariff> = zones.iter().map(|z| Tariff::new(&p, z).unwrap()).collect();
    let t0 = Instant::now();
    let totals: Vec<f64> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..8u64)
            .map(|w| {
                let tariffs = &tariffs;
                s.spawn(move || {
                    let mut sum = 0.0;
                    for car in (w..2_000).step_by(8) {
                        let start = utc(2026, 11, 2, 0, 0) + car * 7 * 60_000;
                        let pts = flat(start, start + 3 * HOUR, 10_000, 7.0 + (car % 5) as f64);
                        let c = tariffs[car as usize % tariffs.len()].charge_cost(&pts, &CostOptions::default());
                        assert!(close(c.kwh, 3.0 * (7.0 + (car % 5) as f64)));
                        sum += c.total;
                    }
                    sum
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let took = t0.elapsed();
    println!("2,000 charges (3 h, a point every 10 s) priced in {took:?}");
    assert!(totals.iter().all(|t| *t > 0.0));
    assert!(took.as_secs() < 30);
}

// ---- tiered (block) prices, made-up numbers: up to 1,000 kWh at 0.16, 1,000 to 2,000 at 0.10, above 2,000 at 0.05

fn steps(cycle_day: u8, base_kwh: f64) -> places::Tiers {
    places::Tiers {
        steps: vec![
            places::Tier { from_kwh: 0.0, per_kwh: 0.16 },
            places::Tier { from_kwh: 1000.0, per_kwh: 0.10 },
            places::Tier { from_kwh: 2000.0, per_kwh: 0.05 },
        ],
        cycle_day,
        base_kwh,
    }
}

fn tiered(rates: Vec<Rate>, fee: Option<f64>, tiers: places::Tiers, tz: &str) -> Tariff {
    let p = PricePlan { currency: "USD".into(), per_kwh: 0.16, rates, session_fee: fee };
    Tariff::new(&p, tz).unwrap().with_tiers(&tiers).unwrap()
}

fn step_kwh(c: &places::ChargeCost) -> Vec<(String, f64, f64)> {
    c.parts.iter().map(|p| (p.rate.clone().unwrap_or_default(), (p.kwh * 1000.0).round() / 1000.0, p.per_kwh)).collect()
}

#[test]
fn a_cycle_crossing_two_steps_pays_each_part_at_its_price() {
    let t = tiered(vec![], None, steps(1, 0.0), "UTC");
    // 900 kWh used earlier this cycle, then 1,200 more: 100 at 0.16, 1,000 at 0.10, 100 at 0.05
    let c = t.energy_cost(1200.0, utc(2026, 11, 20, 1, 0), 900.0);
    assert_eq!(
        step_kwh(&c),
        vec![("Step 1".into(), 100.0, 0.16), ("Step 2".into(), 1000.0, 0.10), ("Step 3".into(), 100.0, 0.05)]
    );
    assert!(close(c.total, 16.0 + 100.0 + 5.0), "{}", c.total);
    assert_eq!(c.tier_start_kwh, Some(900.0));
    assert_eq!((c.parts[1].from_kwh, c.parts[1].to_kwh), (Some(1000.0), Some(2000.0)));
    assert_eq!((c.parts[2].from_kwh, c.parts[2].to_kwh), (Some(2000.0), None));
    // the whole of a cycle charge by charge comes to the same as in one go
    let (a, b) = (t.energy_cost(700.0, 0, 900.0), t.energy_cost(500.0, 0, 1600.0));
    assert!(close(a.total + b.total, c.total));
}

#[test]
fn a_charge_from_its_curve_is_split_where_it_crosses_a_step() {
    let t = tiered(vec![], None, steps(1, 0.0), "America/Chicago");
    // 13 kW for 50 h is 650 kWh under the curve; 388 kWh used before it: 612 kWh at 0.16 and 38 kWh at 0.10
    let start = utc(2026, 11, 2, 6, 0);
    let pts = flat(start, start + 50 * HOUR, 60_000, 13.0);
    let c = t.charge_cost_after(&pts, &CostOptions::default(), 388.0);
    assert_eq!(step_kwh(&c), vec![("Step 1".into(), 612.0, 0.16), ("Step 2".into(), 38.0, 0.10)]);
    assert!(close(c.total, 612.0 * 0.16 + 38.0 * 0.10));
    // with the grid's energy known (losses), the steps follow the grid kWh
    let g = t.charge_cost_after(&pts, &CostOptions { grid_kwh: Some(700.0), ..CostOptions::default() }, 388.0);
    assert_eq!(step_kwh(&g), vec![("Step 1".into(), 612.0, 0.16), ("Step 2".into(), 88.0, 0.10)]);
    // nothing before it: all in the first step, as charge_cost
    assert_eq!(step_kwh(&t.charge_cost(&pts, &CostOptions::default())), vec![("Step 1".into(), 650.0, 0.16)]);
}

#[test]
fn the_cycle_starts_again_at_midnight_on_its_start_day() {
    let tz: Tz = "America/Chicago".parse().unwrap();
    let t = tiered(vec![], None, steps(15, 0.0), "America/Chicago");
    let before = local(tz, 2026, 11, 14, 23, 59);
    let on = local(tz, 2026, 11, 15, 0, 0);
    assert_eq!(t.cycle_of(before), Some((local(tz, 2026, 10, 15, 0, 0), on)));
    assert_eq!(t.cycle_of(on), Some((on, local(tz, 2026, 12, 15, 0, 0))));
    // early January belongs to the cycle that started in December
    assert_eq!(
        t.cycle_of(local(tz, 2027, 1, 3, 12, 0)),
        Some((local(tz, 2026, 12, 15, 0, 0), local(tz, 2027, 1, 15, 0, 0)))
    );
    // day 1 is the calendar month
    let m = tiered(vec![], None, steps(1, 0.0), "Europe/Berlin");
    let bz: Tz = "Europe/Berlin".parse().unwrap();
    assert_eq!(
        m.cycle_of(local(bz, 2026, 3, 31, 23, 0)),
        Some((local(bz, 2026, 3, 1, 0, 0), local(bz, 2026, 4, 1, 0, 0)))
    );
    // no tiers, no cycle
    assert_eq!(Tariff::new(&plan(0.2, vec![]), "UTC").unwrap().cycle_of(on), None);
}

#[test]
fn household_use_is_counted_before_the_charges() {
    // the house on the same meter uses 800 kWh a cycle: the car's first 300 kWh are 200 at 0.16 and 100 at 0.10
    let t = tiered(vec![], None, steps(1, 800.0), "UTC");
    let c = t.energy_cost(300.0, utc(2026, 11, 1, 3, 0), 0.0);
    assert_eq!(step_kwh(&c), vec![("Step 1".into(), 200.0, 0.16), ("Step 2".into(), 100.0, 0.10)]);
    assert_eq!(c.tier_start_kwh, Some(800.0));
    assert!(close(c.total, 32.0 + 10.0));
    // and an earlier charge of 1,500 kWh puts the next one past 2,000
    let c = t.energy_cost(10.0, utc(2026, 11, 9, 3, 0), 1500.0);
    assert_eq!(step_kwh(&c), vec![("Step 3".into(), 10.0, 0.05)]);
}

#[test]
fn time_of_use_rates_win_their_hours_and_the_session_fee_is_added_once() {
    // Night 00:00 to 06:00 at 0.07; a 1.50 fee. 10 kW from 22:00 to 01:00 with 990 kWh used before:
    // 22-23 h: 10 kWh, at 0.16 to 1,000; 23-24 h: 10 kWh at 0.10; 00-01 h: 10 kWh at Night (0.07), counted too.
    let t = tiered(vec![rate("Night", 0.07, ALL, "00:00", "06:00")], Some(1.5), steps(1, 0.0), "UTC");
    let start = utc(2026, 11, 10, 22, 0);
    let c = t.charge_cost_after(&flat(start, start + 3 * HOUR, 60_000, 10.0), &CostOptions::default(), 990.0);
    assert_eq!(
        step_kwh(&c),
        vec![("Night".into(), 10.0, 0.07), ("Step 1".into(), 10.0, 0.16), ("Step 2".into(), 10.0, 0.10)]
    );
    assert!(close(c.energy_cost, 0.7 + 1.6 + 1.0), "{}", c.energy_cost);
    assert!(close(c.total, 0.7 + 1.6 + 1.0 + 1.5), "{}", c.total);
    // a charge wholly in the night rate still moves the cycle on but pays the rate
    let n = t.energy_cost(5.0, utc(2026, 11, 11, 2, 0), 2500.0);
    assert_eq!(step_kwh(&n), vec![("Night".into(), 5.0, 0.07)]);
}

#[test]
fn the_steps_price_the_hours_of_a_rate_without_a_price_per_kwh() {
    // Peak 16:00 to 21:00 has a price per minute alone: its kWh are at the steps, across the 1,000 kWh one too
    let rates = vec![rate("Peak", 0.16, ALL, "16:00", "21:00"), rate("Night", 0.07, ALL, "00:00", "06:00")];
    let t = tiered(rates, None, steps(1, 0.0), "UTC").with_steps_in(|i| i == 0);
    let start = utc(2026, 11, 10, 17, 0);
    let want = vec![("Step 1".to_string(), 10.0, 0.16), ("Step 2".to_string(), 30.0, 0.10)];
    let c = t.charge_cost_after(&flat(start, start + 2 * HOUR, 60_000, 20.0), &CostOptions::default(), 990.0);
    assert_eq!(step_kwh(&c), want);
    assert_eq!(step_kwh(&t.energy_cost(40.0, start, 990.0)), want, "without a curve too");
    // a rate with its own price keeps its hours
    let n = t.energy_cost(5.0, utc(2026, 11, 11, 2, 0), 2500.0);
    assert_eq!(step_kwh(&n), vec![("Night".into(), 5.0, 0.07)]);
}

#[test]
fn tiers_are_checked() {
    use places::price::{MAX_TIERS, validate_tiers};
    let with = |f: &dyn Fn(&mut places::Tiers)| {
        let mut t = steps(1, 0.0);
        f(&mut t);
        validate_tiers(&t)
    };
    assert!(with(&|_| {}).is_ok());
    assert_eq!(with(&|t| t.steps.clear()), Err(PriceError::TierCount));
    assert_eq!(
        with(&|t| t.steps = vec![places::Tier { from_kwh: 0.0, per_kwh: 0.1 }; MAX_TIERS + 1]),
        Err(PriceError::TierCount)
    );
    assert_eq!(with(&|t| t.steps[0].from_kwh = 5.0), Err(PriceError::TierFrom { step: 1 }));
    assert_eq!(with(&|t| t.steps[2].from_kwh = 1000.0), Err(PriceError::TierFrom { step: 3 }));
    assert_eq!(with(&|t| t.steps[1].from_kwh = f64::NAN), Err(PriceError::TierFrom { step: 2 }));
    assert!(matches!(with(&|t| t.steps[1].per_kwh = 100_012.0), Err(PriceError::Price { what }) if what == "Step 2"));
    assert_eq!(with(&|t| t.cycle_day = 0), Err(PriceError::CycleDay));
    assert_eq!(with(&|t| t.cycle_day = 29), Err(PriceError::CycleDay));
    assert_eq!(with(&|t| t.base_kwh = -1.0), Err(PriceError::BaseUse));
    assert_eq!(with(&|t| t.steps[1].per_kwh = 0.123_456_7).unwrap().steps[1].per_kwh, 0.12346);
}
