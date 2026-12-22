//! The less frequent values of a sample (`model::SampleExtra`), from made-up frames built from the Model 3/Y DBC set.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use common::Bench;

#[test]
fn body_and_configuration() {
    let mut b = Bench::new();
    // the configuration once: held long after the other values would have gone
    b.send(0.2, 0, 0x7FF, &[("GTW_exteriorColor", 6.0), ("GTW_spoilerType", 0.0), ("GTW_roofType", 1.0)]);
    b.send(0.3, 0, 0x7FF, &[("GTW_wheelType", 7.0)]); // no value name: code_7
    b.send(0.4, 0, 0x7FF, &[("GTW_rightHandDrive", 1.0)]);
    for s in 0..30 {
        let t = s as f64 + 0.5;
        b.send(t, 1, 0x3D9, &[("UI_gpsVehicleHeading", if s < 20 { 123.5 } else { 400.0 })]);
        b.send(t, 0, 0x284, &[("UIsentryMode284", 1.0), ("UIserviceMode284", 0.0)]);
        b.send(t, 0, 0x00C, &[("UI_displayOn", 1.0)]);
        b.send(t, 0, 0x2F3, &[("UI_hvacReqKeepClimateOn", 2.0)]); // DOG
        // left: front LATCH_OPENED, rear LATCH_CLOSED
        b.send(t, 0, 0x102, &[("VCLEFT_frontLatchStatus", 1.0), ("VCLEFT_rearLatchStatus", 2.0)]);
        // right: front LATCH_AJAR, rear LATCH_SNA; the trunk LATCH_CLOSED, then LATCH_SNA (the liftgate decides)
        let trunk = if s < 20 { 2.0 } else { 0.0 };
        b.send(
            t,
            0,
            0x103,
            &[("VCRIGHT_frontLatchStatus", 5.0), ("VCRIGHT_rearLatchStatus", 0.0), ("VCRIGHT_trunkLatchStatus", trunk)],
        );
        b.send(t, 0, 0x142, &[("VCLEFT_liftgateState", 11.0)]); // PLG_STATE_END_OF_TRAVEL
        b.send(t, 0, 0x2E1, &[("VCFRONT_frunkLatchStatus", 4.0)]); // LATCH_OPENING
    }
    let s = b.finish();
    let x = &s[&15].extra;
    assert_eq!(x.paint.as_deref(), Some("pearl_white"));
    assert_eq!(x.wheels.as_deref(), Some("code_7"));
    assert_eq!(x.spoiler.as_deref(), Some("not_installed"));
    assert_eq!(x.roof.as_deref(), Some("fixed_glass"));
    assert_eq!(x.right_hand_drive, Some(true));
    assert_eq!(x.heading_deg, Some(123.5));
    assert_eq!((x.sentry_mode, x.service_mode, x.display_on), (Some(true), Some(false), Some(true)));
    assert_eq!(x.keep_climate.as_deref(), Some("dog"));
    assert_eq!((x.door_fl, x.door_rl, x.door_fr, x.door_rr), (Some(true), Some(false), Some(true), None));
    assert_eq!(x.trunk_open, Some(false), "the trunk latch first");
    assert_eq!(x.frunk_open, Some(true));
    let x = &s[&25].extra;
    assert_eq!(x.heading_deg, None, "past 360");
    assert_eq!(x.trunk_open, Some(true), "latch not available: the liftgate");
    assert_eq!(x.paint.as_deref(), Some("pearl_white"), "still held");
}

/// Service Mode Plus is bit 36 of 0x284, counted only in service mode (bit 3) and only from a frame long enough to have
/// it. Made-up frames.
#[test]
fn service_mode_plus_counts_only_in_service_mode_and_from_a_long_enough_frame() {
    let modes = |bytes: &[u8]| {
        let mut b = Bench::new();
        for s in 0..4 {
            b.send_bytes(f64::from(s) + 0.5, 0, 0x284, bytes);
        }
        let s = b.finish();
        (s[&2].extra.service_mode, s[&2].extra.service_mode_plus)
    };
    assert_eq!(modes(&[0x10, 0, 0, 0, 0x40, 0, 0, 0]), (Some(false), Some(false)), "neither");
    assert_eq!(modes(&[0x18, 0, 0, 0, 0x48, 0, 0, 0]), (Some(true), Some(false)), "plain service mode");
    assert_eq!(modes(&[0x18, 0, 0, 0, 0x58, 0, 0, 0]), (Some(true), Some(true)), "Service Mode Plus");
    assert_eq!(modes(&[0x18, 0, 0, 0, 0x58]), (Some(true), Some(true)), "5 bytes, as older software");
    assert_eq!(modes(&[0x10, 0, 0, 0, 0x50, 0, 0, 0]), (Some(false), Some(false)), "bit 36 without bit 3");
    assert_eq!(modes(&[0x18, 0, 0, 0]), (Some(true), None), "too short: no reading");
}

/// Some cars send the GPS heading (0x3D9) only as raw 0 or with every bit set (511.99°, past 360: no reading),
/// driving or not: their 0 is no heading, never due north. A car that does send headings has its 0 read as due north
/// while it has sent another heading within the last ten minutes. Made-up frames.
#[test]
fn a_heading_of_0_is_due_north_only_from_a_car_that_sends_other_headings() {
    // a car that sends only 0 and all bits set, driving in D at 50 km/h
    let mut b = Bench::new();
    for s in 0..12 {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
        b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 50.0)]);
        b.send(t, 1, 0x3D9, &[("UI_gpsVehicleHeading", if s % 3 == 0 { 511.992_187_5 } else { 0.0 })]);
    }
    let s = b.finish();
    for k in 1..12 {
        assert_eq!(s[&k].extra.heading_deg, None, "second {k}: 0 from a car that sends no other heading");
    }
    // a car that sends headings, turning through north: its 0 is due north
    let mut b = Bench::new();
    let headings = [358.5, 359.25, 0.0, 0.5, 0.0, 1.25, 0.0, 0.0];
    for (s, h) in headings.into_iter().enumerate() {
        b.send(s as f64 + 0.5, 1, 0x3D9, &[("UI_gpsVehicleHeading", h)]);
    }
    let s = b.finish();
    let got: Vec<_> = (1..8).map(|k| s[&k].extra.heading_deg).collect();
    let want: Vec<_> = headings[1..].iter().map(|h| Some(*h)).collect();
    assert_eq!(got, want, "0 is north beside other headings");
    // the same car pointed due north for more than ten minutes since its last other heading: its 0 vouched for
    // until then, then no heading
    let mut b = Bench::new();
    b.send(0.5, 1, 0x3D9, &[("UI_gpsVehicleHeading", 12.5)]);
    b.send(1.5, 1, 0x3D9, &[("UI_gpsVehicleHeading", 12.5)]);
    for s in 2..700 {
        b.send(f64::from(s) + 0.5, 1, 0x3D9, &[("UI_gpsVehicleHeading", 0.0)]);
    }
    let s = b.finish();
    assert_eq!(s[&1].extra.heading_deg, Some(12.5));
    assert_eq!(s[&100].extra.heading_deg, Some(0.0), "within ten minutes of another heading");
    assert_eq!(s[&600].extra.heading_deg, Some(0.0), "ten minutes after it");
    assert_eq!(s[&602].extra.heading_deg, None, "past ten minutes: no other heading vouches for it");
}

/// 0x204 of a line `grid` (0 not said, 1 one phase, 2 three phases) with the charger's legs `on`.
fn legs(grid: f64, on: [f64; 3]) -> [(&'static str, f64); 4] {
    [("PCS_gridConfig", grid), ("PCS_chgPHAEnable", on[0]), ("PCS_chgPHBEnable", on[1]), ("PCS_chgPHCEnable", on[2])]
}

/// A charger runs its own legs side by side on a line of one phase: the phases in use are the line's.
#[test]
fn the_legs_of_the_charger_on_a_line_of_one_phase_are_one_phase() {
    let phases = |grid: f64, on: [f64; 3]| {
        let mut b = Bench::new();
        for s in 0..12 {
            b.send(s as f64 + 0.5, 0, 0x204, &legs(grid, on));
        }
        b.finish()[&5].extra.charger_phases
    };
    assert_eq!(phases(1.0, [1.0; 3]), Some(1.0));
    assert_eq!(phases(1.0, [1.0, 1.0, 0.0]), Some(1.0));
    assert_eq!(phases(2.0, [1.0; 3]), Some(3.0));
    assert_eq!(phases(1.0, [0.0; 3]), Some(0.0));
    // the line not said: not known by the legs alone
    assert_eq!(phases(0.0, [1.0; 3]), None);
}

#[test]
fn charging() {
    let mut b = Bench::new();
    for s in 0..12 {
        let t = s as f64 + 0.5;
        let late = s >= 8;
        b.send(t, 0, 0x25D, &[("CP_chargeCableState", if late { 0.0 } else { 2.0 }), ("CP_chargeDoorOpen", 1.0)]);
        b.send(t, 0, 0x212, &[("BMS_uiChargeStatus", 3.0)]); // BMS_CHARGING
        b.send(t, 0, 0x333, &[("UI_chargeTerminationPct", 80.0), ("UI_acChargeCurrentLimit", 16.0)]);
        b.send(t, 0, 0x204, &legs(2.0, [1.0, 1.0, 0.0]));
        b.send(t, 0, 0x21D, &[("CP_pilotCurrent", 32.0), ("CP_cableCurrentLimit", 20.0)]);
        // the car's own limit: 0 (none given), then 13.5 A
        b.send(t, 0, 0x13D, &[("CP_acChargeCurrentLimit", if late { 13.5 } else { 0.0 })]);
        b.send(t, 0, 0x132, &[("ChargeHoursRemaining132", if late { 4095.0 } else { 95.0 })]);
        b.send(t, 0, 0x33A, &[("UI_uSOE", 72.0)]);
    }
    let s = b.finish();
    let x = &s[&5].extra;
    assert_eq!((x.plugged_in, x.charge_port_open), (Some(true), Some(true)));
    assert_eq!(x.charge_status.as_deref(), Some("charging"));
    assert_eq!(s[&5].charging, Some(true));
    assert_eq!((x.charge_limit_pct, x.charge_current_request_a), (Some(80.0), Some(16.0)));
    assert_eq!(x.charger_phases, Some(2.0));
    assert_eq!((x.charge_current_limit_a, x.charge_limit_source.as_deref()), (Some(20.0), Some("cable")));
    assert_eq!(x.time_to_full_min, Some(95.0));
    assert_eq!(x.usable_soc, Some(72.0));
    let x = &s[&10].extra;
    assert_eq!(x.plugged_in, None, "CHARGE_CABLE_UNKNOWN_SNA");
    assert_eq!((x.charge_current_limit_a, x.charge_limit_source.as_deref()), (Some(13.5), Some("car")));
    assert_eq!(x.time_to_full_min, None, "all bits set");
}

#[test]
fn climate_navigation_update_and_tyres() {
    let mut b = Bench::new();
    for s in 0..12 {
        let t = s as f64 + 0.5;
        let late = s >= 8;
        // PRECONDITION, then OFF
        b.send(t, 0, 0x243, &[("VCRIGHT_hvacPowerState", if late { 0.0 } else { 2.0 })]);
        b.send(t, 0, 0x3B3, &[("UI_userPresent", 1.0), ("UI_batteryPreconditioningRequest", 0.0)]);
        // 327.67 is TRIP_TOO_LONG
        let dest = if late { 327.67 } else { 12.34 };
        b.send(t, 0, 0x082, &[("UI_requestActiveBatteryHeating", 1.0), ("UI_energyAtDestination", dest)]);
        b.send(t, 1, 0x238, &[("UI_navRouteActive", 1.0)]);
        b.send(t, 0, 0x343, &[("VCRIGHT_OTAState", 1.0)]);
        // recommended 2.9 bar front and rear; the rear left at 2.5 bar (more than 10 % low), then 2.8
        b.send(t, 0, 0x219, &[("VCSEC_TPMSRecommendedPressure0", 2.9), ("VCSEC_TPMSRecommendedPressure1", 2.9)]);
        let rl = if late { 2.8 } else { 2.5 };
        let p = [("VCSEC_TPMSPressure0", 2.9), ("VCSEC_TPMSPressure1", 2.9), ("VCSEC_TPMSPressure2", rl)];
        b.send(t + 0.1, 0, 0x219, &[p[0], p[1], p[2], ("VCSEC_TPMSPressure3", 2.875)]);
    }
    let s = b.finish();
    let x = &s[&5].extra;
    assert_eq!((x.climate_on, x.preconditioning_cabin), (Some(true), Some(true)));
    assert_eq!(x.user_present, Some(true));
    assert_eq!(x.preconditioning_battery, Some(true), "the heating request");
    assert_eq!(x.energy_at_destination_kwh, Some(12.34));
    assert_eq!((x.navigating, x.update_installing), (Some(true), Some(true)));
    assert_eq!(s[&5].tpms_bar[2], Some(2.5));
    assert_eq!(x.tire_low, Some(true));
    let x = &s[&10].extra;
    assert_eq!((x.climate_on, x.preconditioning_cabin), (Some(false), Some(false)));
    assert_eq!(x.energy_at_destination_kwh, None, "TRIP_TOO_LONG");
    assert_eq!(x.tire_low, Some(false), "all within 10 %");
}

/// Pressures to 0.001 bar (the DBC's 0.025 bar steps are not exact in binary).
fn bar(p: [Option<f64>; 4]) -> [Option<f64>; 4] {
    p.map(|x| x.map(|x| (x * 1000.0).round() / 1000.0))
}

/// 0x219 (override.dbc): page 4 the recommended pressures, page 5 the four wheels' pressures, pages 0-3 each sensor's
/// wheel (`VCSEC_TPMSLocationN`: 0 FL, 1 FR, 2 RL, 3 RR, 4 LOCATION_UNKNOWN), once a second for `secs` seconds.
/// `locs`: the location of each sensor (`None`: that page is not sent).
fn tpms(b: &mut Bench, secs: u32, rec: (f64, f64), slots: [f64; 4], locs: [Option<f64>; 4]) {
    for s in 0..secs {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x219, &[("VCSEC_TPMSRecommendedPressure0", rec.0), ("VCSEC_TPMSRecommendedPressure1", rec.1)]);
        let p = ["VCSEC_TPMSPressure0", "VCSEC_TPMSPressure1", "VCSEC_TPMSPressure2", "VCSEC_TPMSPressure3"];
        b.send(t + 0.1, 0, 0x219, &[(p[0], slots[0]), (p[1], slots[1]), (p[2], slots[2]), (p[3], slots[3])]);
        let names = ["VCSEC_TPMSLocation0", "VCSEC_TPMSLocation1", "VCSEC_TPMSLocation2", "VCSEC_TPMSLocation3"];
        for (i, l) in locs.iter().enumerate() {
            if let Some(l) = l {
                b.send(t + 0.2 + 0.05 * i as f64, 0, 0x219, &[(names[i], *l)]);
            }
        }
    }
}

/// 0x219's page 5 is the wheels' pressures, front left to rear right, whatever wheels the four sensors say they are on.
#[test]
fn the_recommended_pressures_are_read_and_the_pressures_are_the_wheels_whatever_the_sensors_locations() {
    for locs in [
        [Some(3.0), Some(0.0), Some(2.0), Some(1.0)],
        [Some(0.0), Some(1.0), Some(3.0), Some(2.0)],
        [Some(4.0); 4],
        [Some(3.0), Some(0.0), Some(4.0), Some(1.0)],
        [None; 4],
    ] {
        let mut b = Bench::new();
        tpms(&mut b, 6, (2.5, 3.2), [2.5, 2.525, 3.2, 2.7], locs);
        let s = b.finish();
        let x = &s[&3];
        assert_eq!((x.extra.tire_recommended_front_bar, x.extra.tire_recommended_rear_bar), (Some(2.5), Some(3.2)));
        assert_eq!(x.extra.tires_mapped, Some(true), "{locs:?}");
        assert_eq!(bar(x.tpms_bar), [Some(2.5), Some(2.525), Some(3.2), Some(2.7)], "{locs:?}");
        // the rear right at 2.7 bar is more than 10 % under the rear's 3.2 (it would not be under the front's 2.5)
        assert_eq!(x.extra.tire_low, Some(true), "{locs:?}");
    }
}

/// 0x219 as a current Model Y sends it (made-up figures): one page a sensor with its wheel, temperature and battery,
/// the recommended pressures and the four wheels' pressures. The pressures are the wheels', although the low bits of
/// the sensors' battery bytes (where an older layout has the wheels) name each wheel once here.
#[test]
fn the_tyres_from_the_raw_bytes_of_0x219() {
    let mut b = Bench::new();
    let drive = |b: &mut Bench, from: u32, secs: u32, wheels: [u8; 4]| {
        for s in from..from + secs {
            let t = f64::from(s) + 0.5;
            // sensor 0-3: 10, 11, 12 and 13 °C; 2.99, 2.98, 2.97 and 2.96 V (raw 0x95, 0x94, 0x93, 0x92)
            for (i, w) in (0u8..4).zip(wheels) {
                let page = [0x80 | i, 0x00, 0x4D, 0x32 + i, 0x95 - i, 0xC0 | w, 0x04, 0x00];
                raw(b, t + 0.05 * f64::from(i), 0, 0x219, page);
            }
            raw(b, t + 0.3, 0, 0x219, [0x04, 0x00, 0x00, 0x74, 0x74, 0x00, 0x00, 0x00]);
            raw(b, t + 0.4, 0, 0x219, [0x05, 0x00, 0x74, 0x75, 0x70, 0x72, 0x00, 0x00]);
        }
    };
    // sensor 0 on the rear left, 1 on the front left, 2 on the front right, 3 on the rear right
    drive(&mut b, 0, 6, [2, 0, 1, 3]);
    // asleep: the sensors' pages with all bits set (their wheels still said), page 5 goes on
    for s in 6..16 {
        let t = f64::from(s) + 0.5;
        for (i, w) in (0u8..4).zip([2u8, 0, 1, 3]) {
            raw(&mut b, t + 0.05 * f64::from(i), 0, 0x219, [i, 0x80, 0xFF, 0xFF, 0xFF, 0xF8 | w, 0x0F, 0x00]);
        }
        raw(&mut b, t + 0.4, 0, 0x219, [0x05, 0x00, 0x74, 0x75, 0x70, 0x72, 0x00, 0x00]);
    }
    // the tyres changed: the car knows no sensor's wheel (4) and shows the sensors in their own order
    drive(&mut b, 16, 6, [4; 4]);
    let s = b.finish();
    let want = [2.9, 2.925, 2.8, 2.85].map(Some);
    let x = &s[&3];
    assert_eq!((bar(x.tpms_bar), x.extra.tires_mapped), (want, Some(true)));
    assert_eq!(x.extra.tire_temp_c, [Some(11.0), Some(12.0), Some(10.0), Some(13.0)], "by the sensors' wheels");
    assert_eq!(bar(x.extra.tire_battery_v), [Some(2.98), Some(2.97), Some(2.99), Some(2.96)]);
    let x = &s[&14];
    assert_eq!(bar(x.tpms_bar), want);
    assert_eq!((x.extra.tire_temp_c, x.extra.tire_battery_v), ([None; 4], [None; 4]), "the sensors are asleep");
    let x = &s[&19];
    assert_eq!(bar(x.tpms_bar), want);
    assert_eq!(x.extra.tire_temp_c, [Some(10.0), Some(11.0), Some(12.0), Some(13.0)], "in the sensors' own order");
    assert_eq!(bar(x.extra.tire_battery_v), [Some(2.99), Some(2.98), Some(2.97), Some(2.96)]);
}

/// A car with no recommended pressure to give sends 0x219's page 4 with both at raw 0: no reading (it was shown and
/// published as 0 bar), so no tyre is judged against it; a real figure after it is read again.
#[test]
fn recommended_pressures_of_raw_0_are_no_reading() {
    let mut b = Bench::new();
    tpms(&mut b, 6, (0.0, 0.0), [2.5, 2.525, 3.2, 2.7], [Some(3.0), Some(0.0), Some(2.0), Some(1.0)]);
    let s = b.finish();
    let x = &s[&3];
    assert_eq!((x.extra.tire_recommended_front_bar, x.extra.tire_recommended_rear_bar), (None, None));
    assert_eq!(x.extra.tire_low, None, "nothing to judge the tyres against");
    assert_eq!(bar(x.tpms_bar), [Some(2.5), Some(2.525), Some(3.2), Some(2.7)], "the pressures are still read");
    // a real figure, then raw 0 again: the 0 clears what was held, as an SNA does
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        let rec = if s < 4 { 3.2 } else { 0.0 };
        b.send(t, 0, 0x219, &[("VCSEC_TPMSRecommendedPressure0", rec), ("VCSEC_TPMSRecommendedPressure1", rec)]);
    }
    let s = b.finish();
    assert_eq!(s[&2].extra.tire_recommended_front_bar, Some(3.2));
    assert_eq!((s[&6].extra.tire_recommended_front_bar, s[&6].extra.tire_recommended_rear_bar), (None, None));
}

#[test]
fn the_chassis_bus_named_wheels_are_mapped() {
    let mut b = Bench::new();
    for s in 0..6 {
        let t = f64::from(s) + 0.5;
        b.send(
            t,
            1,
            0x31F,
            &[
                ("TPMSFLpressure31F", 2.9),
                ("TPMSFRpressure31F", 2.875),
                ("TPMSRLpressure31F", 2.85),
                ("TPMSRRpressure31F", 2.5),
            ],
        );
    }
    let s = b.finish();
    let x = &s[&3];
    assert_eq!(bar(x.tpms_bar), [Some(2.9), Some(2.875), Some(2.85), Some(2.5)]);
    assert_eq!(x.extra.tires_mapped, Some(true));
    // no recommended pressure sent: no judgment
    assert_eq!((x.extra.tire_recommended_front_bar, x.extra.tire_low), (None, None));
}

#[test]
fn the_pack_pages_give_the_buffer_and_the_energy_still_to_charge_and_sna_gives_none() {
    let mut b = Bench::new();
    for s in 0..6 {
        let t = f64::from(s) + 0.5;
        // 0x352 page 1: the buffer, the expected energy and what the pack still takes (65535 is SNA)
        let to_go = if s < 4 { 48.64 } else { 1310.7 };
        b.send(
            t,
            0,
            0x352,
            &[("BMS_energyStatusIndex", 1.0), ("BMS_energyBuffer", 3.4), ("BMS_energyToChargeComplete", to_go)],
        );
    }
    let s = b.finish();
    let x = &s[&2].extra;
    assert_eq!(x.buffer_kwh, Some(3.4));
    assert_eq!(x.energy_to_charge_kwh, Some(48.64));
    assert_eq!(s[&5].extra.energy_to_charge_kwh, None, "SNA is not a reading");
}

#[test]
fn the_power_state_is_the_right_body_controllers_else_the_left_ones() {
    let mut b = Bench::new();
    for s in 0..20 {
        let t = s as f64 + 0.5;
        // the left body controller says ACCESSORY throughout; the right one, read first, CONDITIONING from second 10
        b.send(t, 0, 0x242, &[("VCLEFT_vehiclePowerStateDBG", 2.0)]);
        if s >= 10 {
            b.send(t, 0, 0x225, &[("VCRIGHT_vehiclePowerStateDBG", 1.0)]);
        }
    }
    let s = b.finish();
    assert_eq!(s[&5].extra.power_state.as_deref(), Some("accessory"));
    assert_eq!(s[&15].extra.power_state.as_deref(), Some("conditioning"));
    // not the keep accessory power setting: that one is never sent here
    assert_eq!(s[&15].extra.accessory_power, None);
}

#[test]
fn display_accessory_power_and_parking_brake() {
    let mut b = Bench::new();
    for s in 0..30 {
        let t = s as f64 + 0.5;
        // a car that sends the older UI_status (0x353) and no 0x00C: its screen is still read
        b.send(t, 0, 0x353, &[("UI_displayOn", if s < 20 { 1.0 } else { 0.0 })]);
        b.send(t, 0, 0x273, &[("UI_accessoryPowerRequest", 1.0)]);
        // the left caliper: ParkEngaged (3), then Disengaging (10, on the move: not available), then DriveReleased (1)
        let left = if s < 10 {
            3.0
        } else if s < 20 {
            10.0
        } else {
            1.0
        };
        b.send(t, 0, 0x288, &[("EPBLunitStatus288", left)]);
        // the right one says engaged throughout: read only where the left one says nothing
        b.send(t, 0, 0x228, &[("EPBRunitStatus228", 3.0)]);
    }
    let s = b.finish();
    let x = &s[&5].extra;
    assert_eq!((x.display_on, x.accessory_power, x.parking_brake), (Some(true), Some(true), Some(true)));
    assert_eq!(s[&15].extra.parking_brake, Some(true), "the left one moving: the right one's");
    let x = &s[&25].extra;
    assert_eq!((x.display_on, x.parking_brake), (Some(false), Some(false)));
}

/// The outside lights (0x3E2 `VCLEFT_tailLightStatus`, bits 2-3) and the turn signals (0x3F5, bits 0-1 left and 2-3
/// right) from made-up raw frames. The other bits set say nothing: the lamp states of 0x3F5 are not read.
#[test]
fn the_lights_and_turn_signals_from_the_raw_bytes_of_0x3e2_and_0x3f5() {
    let mut b = Bench::new();
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    for s in 1..9u32 {
        let t = f64::from(s) + 0.5;
        // off with every other bit set, on, a fault, SNA
        let tail = match s {
            1 | 2 => 0xF3,
            3..=5 => 0x04,
            6 => 0x08,
            _ => 0x0C,
        };
        raw(&mut b, t, 0, 0x3E2, [tail, 0, 0, 0, 0, 0, 0, 0]);
        // off, left (its two halves of a blink), right, both
        let turn = match s {
            1 | 2 => 0x00,
            3 => 0x01,
            4 => 0x02,
            5 => 0x08,
            _ => 0x15,
        };
        raw(&mut b, t, 0, 0x3F5, [turn, 0, 0, 0x08, 0x84, 0x04, 0, 0]);
    }
    let s = b.finish();
    let got = |k: u32| {
        let x = &s[&u64::from(k)].extra;
        (x.lights_on, x.turn_left, x.turn_right)
    };
    assert_eq!(got(2), (Some(false), Some(false), Some(false)));
    assert_eq!(got(3), (Some(true), Some(true), Some(false)));
    assert_eq!(got(4), (Some(true), Some(true), Some(false)), "on through the blink");
    assert_eq!(got(5), (Some(true), Some(false), Some(true)));
    assert_eq!((got(6).1, got(6).2), (Some(false), Some(false)), "a moment of both: the flash as the car locks");
    assert_eq!((got(8).1, got(8).2), (Some(true), Some(true)), "the hazard lights");
}

/// Tow mode (0x293 `UI_trailerMode`, bit 12) and a trailer's wiring (0x3E2 `VCLEFT_trailerDetected`, bits 46-47)
/// from made-up raw frames: off and not connected, then a trailer plugged in, a fault, and SNA.
#[test]
fn tow_mode_and_the_trailer_from_the_raw_bytes_of_0x293_and_0x3e2() {
    let mut b = Bench::new();
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    for s in 1..9 {
        let t = f64::from(s) + 0.5;
        // bit 12 (byte 1, bit 4) from second 3 on; the other bytes all set, bit 12 alone cleared, before
        let tow = if s < 3 { [0xFF, 0xEF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF] } else { [0, 0x10, 0, 0, 0, 0, 0, 0] };
        raw(&mut b, t, 0, 0x293, tow);
        // byte 5's top two bits: 3 NOT_DETECTED, 2 DETECTED, 1 FAULT, 0 SNA
        let trailer = match s {
            1 | 2 => 0xC0,
            3..=5 => 0x80,
            6 => 0x40,
            _ => 0x00,
        };
        raw(&mut b, t, 0, 0x3E2, [0, 0, 0, 0, 0, trailer, 0, 0]);
    }
    let s = b.finish();
    let x = &s[&2].extra;
    assert_eq!((x.tow_mode, x.trailer.as_deref()), (Some(false), Some("not_connected")));
    let x = &s[&4].extra;
    assert_eq!((x.tow_mode, x.trailer.as_deref()), (Some(true), Some("connected")));
    assert_eq!(s[&6].extra.trailer.as_deref(), Some("fault"));
    let x = &s[&8].extra;
    assert_eq!((x.tow_mode, x.trailer.as_deref()), (Some(true), None), "SNA is not a reading");
}

#[test]
fn the_battery_coolant_inlet_and_sna_gives_none() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        // 0x321 VCFRONT_sensors: 0.125 °C a bit from -40 °C; 1023 (87.875 °C) is SNA
        let inlet = if s < 4 { 23.625 } else { 87.875 };
        b.send(t, 0, 0x321, &[("VCFRONT_tempCoolantBatInlet", inlet)]);
    }
    let s = b.finish();
    assert_eq!(s[&2].extra.battery_inlet_c, Some(23.625));
    assert_eq!(s[&7].extra.battery_inlet_c, None, "SNA is not a reading");
}

#[test]
fn the_drive_units_the_12_v_system_the_powertrain_coolant_and_the_speeds_as_sentry_six_manager_reads_them() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        // the powertrain's coolant inlet (2047, 215.875 °C, is SNA)
        let pt = if s < 4 { 31.5 } else { 215.875 };
        b.send(t, 0, 0x321, &[("VCFRONT_tempCoolantBatInlet", 23.625), ("VCFRONT_tempCoolantPTInlet", pt)]);
        // in D: the drive units' power is read (the front one regenerating)
        b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
        b.send(t, 0, 0x266, &[("RearPower266", 42.5)]);
        b.send(t, 0, 0x2E5, &[("FrontPower2E5", -7.5)]);
        // the drive units' debug page 72: the stator end windings
        b.send(t, 0, 0x7D5, &[("DIR_statorEndWindingTemp", 61.0)]);
        b.send(t, 0, 0x757, &[("DIF_statorEndWindingTemp", 48.0)]);
        b.send(t, 0, 0x2B4, &[("PCS_dcdcLvBusVolt", 14.25), ("PCS_dcdcLvOutputCurrent", 21.5)]);
        b.send(t, 0, 0x261, &[("v12vBattCurrent261", 1.25)]);
        // the set speed (4095 is SNA) and the speed limit in the car's units: miles here
        let set = if s < 4 { 104.6 } else { 409.5 };
        b.send(t, 1, 0x2B9, &[("DAS_setSpeed", set)]);
        b.send(t, 1, 0x399, &[("DAS_fusedSpeedLimit", 65.0)]);
        b.send(t, 0, 0x293, &[("UI_distanceUnits", 1.0)]);
    }
    let s = b.finish();
    let x = &s[&2].extra;
    assert_eq!(x.powertrain_inlet_c, Some(31.5));
    assert_eq!((x.rear_motor_kw, x.front_motor_kw), (Some(42.5), Some(-7.5)));
    assert_eq!((x.rear_motor_c, x.front_motor_c), (Some(61.0), Some(48.0)));
    assert_eq!((x.lv_dcdc_v, x.lv_dcdc_a, x.lv_battery_a), (Some(14.25), Some(21.5), Some(1.25)));
    assert!((x.set_speed_kph.unwrap() - 104.6).abs() < 1e-9);
    assert!((x.speed_limit_kph.unwrap() - 65.0 * 1.609_344).abs() < 1e-9, "65 mph");
    let x = &s[&7].extra;
    assert_eq!((x.powertrain_inlet_c, x.set_speed_kph), (None, None), "SNA is not a reading");
}

/// A parked car whose drive units are awake for other work (heating the pack while it charges) sends motor powers of
/// hundreds of kW that are not the motors' (made-up figures in their shape): no reading in P, nor with no gear known
/// while it stands still or charges. Driving (D, R or N, or moving and not charging with no gear known) the power and
/// the regeneration are read.
#[test]
fn the_drive_units_power_is_read_only_while_the_car_can_drive() {
    let mut b = Bench::new();
    for s in 0..30 {
        let t = f64::from(s) + 0.5;
        // P and charging for 8 s, then D (driving, then regenerating) for 8 s, then no gear known (SNA) for 8 s:
        // standing still for 4 s, then moving; then, still with no gear known, charging again for 6 s while the speed
        // jitters to 4 km/h
        let (gear, kmh) = match s {
            0..=7 => (1.0, 0.0),
            8..=15 => (4.0, 60.0),
            16..=19 => (7.0, 0.0),
            20..=23 => (7.0, 30.0),
            _ => (7.0, 4.0),
        };
        b.send(t, 0, 0x118, &[("DI_gear", gear)]);
        b.send(t, 0, 0x257, &[("DI_vehicleSpeed", kmh)]);
        b.send(t, 0, 0x212, &[("BMS_uiChargeStatus", if (8..24).contains(&s) { 0.0 } else { 3.0 })]);
        let (rear, front) = match s {
            0..=7 => (-384.0, 383.5),
            8..=11 => (55.5, 12.0),
            12..=15 => (-31.0, -8.5),
            16..=19 => (384.0, -384.0),
            20..=23 => (20.0, 4.5),
            _ => (-384.0, 384.0),
        };
        b.send(t, 0, 0x266, &[("RearPower266", rear)]);
        b.send(t, 0, 0x2E5, &[("FrontPower2E5", front)]);
    }
    let s = b.finish();
    let kw = |k: u64| (s[&k].extra.rear_motor_kw, s[&k].extra.front_motor_kw);
    for k in [2, 5, 7] {
        assert_eq!(kw(k), (None, None), "second {k}: in P, charging");
        // sent, saying no reading: a Now's held figure is cleared at once
        assert_eq!(sent_at(&s[&k], "rear_motor_kw"), Some(common::T0 + k * 1_000 + 500), "second {k}");
        assert_eq!(sent_at(&s[&k], "front_motor_kw"), Some(common::T0 + k * 1_000 + 500), "second {k}");
    }
    assert_eq!(kw(10), (Some(55.5), Some(12.0)), "driving");
    assert_eq!(kw(14), (Some(-31.0), Some(-8.5)), "regenerating");
    assert_eq!(kw(18), (None, None), "no gear known, standing still");
    assert_eq!(kw(22), (Some(20.0), Some(4.5)), "no gear known, moving");
    assert_eq!(kw(27), (None, None), "no gear known, charging: a km/h or two is not moving");
}

/// The drive units' power is the 11-bit signed field at bit 41 of 0x266 and 0x2E5 (0.5 kW a bit), not bits 0-10:
/// made-up raw frames with other bits set below it (bit 40, the rear unit's flag, and bits 0-10 that read 320 kW from
/// bit 0) give the power alone.
#[test]
fn the_drive_units_power_from_the_raw_bytes_of_0x266_and_0x2e5() {
    let mut b = Bench::new();
    for s in 0..4 {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
        b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 50.0)]);
        // rear +22.5 kW: raw 45 at bit 41 (byte 5 = 45 << 1 | the flag, byte 6 = 45 >> 7); bits 0-10 = 0x280
        raw(&mut b, t, 0, 0x266, [0x80, 0x02, 0, 0, 0, 0x5B, 0x00, 0]);
        // front -7.5 kW: raw -15, 2033 in 11 bits (byte 5 = (2033 & 0x7F) << 1, byte 6 = 2033 >> 7: the sign in
        // bits 48-51); bits 0-10 = 0x280
        raw(&mut b, t, 0, 0x2E5, [0x80, 0x02, 0, 0, 0, 0xE2, 0x0F, 0]);
    }
    let s = b.finish();
    assert_eq!((s[&2].extra.rear_motor_kw, s[&2].extra.front_motor_kw), (Some(22.5), Some(-7.5)));
}

/// Standing still in D or R the drive units turn no wheel: their power is a reading only as far as the pack's power
/// goes with it (made-up figures). The hundreds of kW of a wrong layout are no reading; the few kW of holding the car
/// are read. With no gear known, a GPS speed of a km/h or so is no moving; a drive unit speed or a real GPS speed is.
#[test]
fn the_drive_units_power_standing_in_d_and_with_only_a_gps_speed() {
    let mut b = Bench::new();
    for s in 0..24 {
        let t = f64::from(s) + 0.5;
        // the pack gives 1.4 kW (350 V, 4 A) throughout
        b.send(t, 0, 0x132, &[("BattVoltage132", 350.0), ("SmoothBattCurrent132", 4.0)]);
        // D standing for 8 s (a junk figure, then a real one), then no gear and no drive unit speed: the GPS reads
        // 1.05 km/h (raw 270) for 8 s, then 30 km/h
        if s < 8 {
            b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
            b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 0.0)]);
        } else {
            let gps = if s < 16 { 1.054_687_5 } else { 30.0 };
            b.send(t, 1, 0x3D9, &[("UI_gpsVehicleSpeed", gps), ("UI_userSpeedOffset", 0.0)]);
        }
        let (rear, front) = match s {
            0..=3 => (-382.5, 0.5),
            4..=7 => (1.5, 0.0),
            8..=15 => (3.0, 2.5),
            _ => (12.0, 1.5),
        };
        b.send(t, 0, 0x266, &[("RearPower266", rear)]);
        b.send(t, 0, 0x2E5, &[("FrontPower2E5", front)]);
    }
    let s = b.finish();
    let kw = |k: u64| (s[&k].extra.rear_motor_kw, s[&k].extra.front_motor_kw);
    assert_eq!(kw(2), (None, None), "standing in D: -382 kW with the pack at 1.4 kW is not the motors'");
    assert_eq!(sent_at(&s[&2], "rear_motor_kw"), Some(common::T0 + 2_500), "sent, saying no reading");
    assert_eq!(kw(6), (Some(1.5), Some(0.0)), "standing in D, with the pack");
    assert_eq!(kw(12), (None, None), "no gear, a GPS 1.05 km/h: not moving");
    assert_eq!((s[&12].speed_kmh, s[&20].speed_kmh), (Some(0.0), Some(30.0)), "standing, the GPS's wander is no speed");
    assert_eq!(kw(20), (Some(12.0), Some(1.5)), "no gear, a GPS 30 km/h: moving");
}

/// Newer software sends other figures in 0x3D9 (made-up ones here): read as the GPS speed they would be 255, 177 and 3
/// km/h of a car that stands. The message as the DBC set has it still gives its speed, but never to a car in P.
#[test]
fn the_other_layout_of_0x3d9_is_no_gps_speed() {
    let mut b = Bench::new();
    for s in 0..24u32 {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x132, &[("BattVoltage132", 350.0), ("SmoothBattCurrent132", 1.0)]);
        match s {
            0..=3 => raw(&mut b, t, 1, 0x3D9, [0xF4, 0xFF, 0xFF, 0xBF, 0xFF, 0xFF, 0xFF, 0x01]),
            4..=7 => raw(&mut b, t, 1, 0x3D9, [0x02, 0x00, 0x00, 0x20, 0xB1, 0xFF, 0xFF, 0x01]),
            8..=11 => raw(&mut b, t, 1, 0x3D9, [0x05, 0x00, 0x00, 0x30, 0x03, 0x00, 0x00, 0x00]),
            _ => {
                b.send(t, 1, 0x3D9, &[("UI_gpsVehicleSpeed", 30.0), ("UI_userSpeedOffset", 0.0)]);
                if s >= 18 {
                    b.send(t, 0, 0x118, &[("DI_gear", 1.0)]);
                }
            }
        }
    }
    let s = b.finish();
    let kmh = |k: u64| s[&k].speed_kmh;
    assert_eq!([kmh(2), kmh(6), kmh(10)], [None; 3], "no speed in it");
    assert_eq!((kmh(15), kmh(20)), (Some(30.0), Some(0.0)), "the GPS's own, and in P none");
}

/// Standing still, a real figure is read whether the pack gives more (the heating, while the motors hold the car) or
/// the motors take the pack's power (the second of a launch, the drive unit speed still 0); with the pack's power not
/// known only one near 0 is (made-up figures).
#[test]
fn the_drive_units_power_standing_while_heating_and_at_a_launch() {
    for pack_known in [true, false] {
        let mut b = Bench::new();
        for s in 0..8 {
            let t = f64::from(s) + 0.5;
            b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
            b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 0.0)]);
            // standing in D for 4 s, the pack giving 20 kW (400 V, 50 A) to the heating and the motors 0; then the
            // launch: the pack gives 80 kW (200 A) and the motors take 79.5, the drive unit speed still 0
            let (amps, rear, front) = if s < 4 { (50.0, 0.0, 0.0) } else { (200.0, 62.5, 17.0) };
            if pack_known {
                b.send(t, 0, 0x132, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
            }
            b.send(t, 0, 0x266, &[("RearPower266", rear)]);
            b.send(t, 0, 0x2E5, &[("FrontPower2E5", front)]);
        }
        let s = b.finish();
        let kw = |k: u64| (s[&k].extra.rear_motor_kw, s[&k].extra.front_motor_kw);
        assert_eq!(kw(2), (Some(0.0), Some(0.0)), "standing in D, the pack heating; pack known {pack_known}");
        let launch = if pack_known { (Some(62.5), Some(17.0)) } else { (None, None) };
        assert_eq!(kw(6), launch, "a launch's second; pack known {pack_known}");
    }
}

/// Moving, the drive units' power is a reading only as far as the pack's power goes with it (within 25 kW, or 30% of
/// the pack's): a frame of a firmware that still sends the power at bit 0 (made-up bytes: 30 kW at bits 0-10, a power
/// limit of 300 kW at 48|9), read at bit 41 as -256 kW, is no reading beside the pack's 60 kW; a frame with the power
/// at bit 41 that goes with the pack's power is read. With the pack's power not known, it is read as before.
#[test]
fn the_drive_units_power_while_moving_goes_with_the_packs() {
    let mut b = Bench::new();
    for s in 0..12 {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
        b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 50.0)]);
        // the pack: 60 kW (400 V, 150 A), then 15 kW (37.5 A), then 35 kW (87.5 A)
        let amps = match s {
            0..=3 => 150.0,
            4..=7 => 37.5,
            _ => 87.5,
        };
        b.send(t, 0, 0x132, &[("BattVoltage132", 400.0), ("SmoothBattCurrent132", amps)]);
        let (rear, front) = if s < 4 {
            // the old layout: 30 kW at bits 0-10, the power limit 300 kW (0x12C) at bits 48-56
            ([0x3C, 0x00, 0, 0, 0, 0x00, 0x2C, 0x01], [0x3C, 0x00, 0, 0, 0, 0x00, 0x2C, 0x01])
        } else {
            // rear +22.5 kW, front -7.5 kW at bit 41 (as the_drive_units_power_from_the_raw_bytes_of_0x266_and_0x2e5)
            ([0x80, 0x02, 0, 0, 0, 0x5B, 0x00, 0], [0x80, 0x02, 0, 0, 0, 0xE2, 0x0F, 0])
        };
        raw(&mut b, t, 0, 0x266, rear);
        raw(&mut b, t, 0, 0x2E5, front);
    }
    let s = b.finish();
    let kw = |k: u64| (s[&k].extra.rear_motor_kw, s[&k].extra.front_motor_kw);
    assert_eq!(kw(2), (None, None), "the old layout read at bit 41: -512 kW beside the pack's 60 kW");
    assert_eq!(sent_at(&s[&2], "rear_motor_kw"), Some(common::T0 + 2_500), "sent, saying no reading");
    assert_eq!(kw(6), (Some(22.5), Some(-7.5)), "15 kW with the pack's 15 kW");
    assert_eq!(kw(10), (Some(22.5), Some(-7.5)), "15 kW with the pack's 35 kW: within 25 kW");
    // the pack's power not known: read, the old layout's figure too (nothing to judge it by)
    let mut b = Bench::new();
    for s in 0..4 {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
        b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 50.0)]);
        raw(&mut b, t, 0, 0x266, [0x80, 0x02, 0, 0, 0, 0x5B, 0x00, 0]);
        raw(&mut b, t, 0, 0x2E5, [0x3C, 0x00, 0, 0, 0, 0x00, 0x2C, 0x01]);
    }
    let s = b.finish();
    assert_eq!(s[&2].battery_power_kw, None);
    assert_eq!((s[&2].extra.rear_motor_kw, s[&2].extra.front_motor_kw), (Some(22.5), Some(-256.0)));
}

/// A car that sends the GPS heading only as raw 0 and 1 (0° and 0.0078°) or all bits set, driving: none of it is a
/// heading, and its raw 1 does not vouch for its 0s (made-up frames).
#[test]
fn a_heading_of_raw_0_and_1_alone_is_no_heading() {
    let mut b = Bench::new();
    for s in 0..40 {
        let t = f64::from(s) + 0.5;
        b.send(t, 0, 0x118, &[("DI_gear", 4.0)]);
        b.send(t, 0, 0x257, &[("DI_vehicleSpeed", 50.0)]);
        let h = match s % 4 {
            0 => 0.007_812_5,
            1 => 511.992_187_5,
            _ => 0.0,
        };
        b.send(t, 1, 0x3D9, &[("UI_gpsVehicleHeading", h)]);
    }
    let s = b.finish();
    for k in 1..40 {
        assert_eq!(s[&k].extra.heading_deg, None, "second {k}");
    }
    // a car that does send headings: 0.0078° beside them is a heading
    let mut b = Bench::new();
    for (s, h) in [87.0, 45.0, 0.007_812_5, 0.0].into_iter().enumerate() {
        b.send(s as f64 + 0.5, 1, 0x3D9, &[("UI_gpsVehicleHeading", h)]);
    }
    let s = b.finish();
    assert_eq!((s[&2].extra.heading_deg, s[&3].extra.heading_deg), (Some(0.007_812_5), Some(0.0)));
    // a car that sets off northbound at the start of a log: a few tenths either side of north is a heading at once
    // (the first sample has seen nothing but 0.3°)
    let mut b = Bench::new();
    // (0.3° and 359.6° to the field's 0.0078125°: raw 38 and 46029)
    for (s, h) in [0.296_875, 0.296_875, 359.601_562_5, 0.296_875].into_iter().enumerate() {
        b.send(s as f64 + 0.5, 1, 0x3D9, &[("UI_gpsVehicleHeading", h)]);
    }
    let s = b.finish();
    let got: Vec<_> = (1..4).map(|k| s[&k].extra.heading_deg).collect();
    assert_eq!(got, [Some(0.296_875), Some(359.601_562_5), Some(0.296_875)]);
}

#[test]
fn a_speed_limit_waits_for_the_cars_units() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        b.send(t, 1, 0x399, &[("DAS_fusedSpeedLimit", 80.0)]);
        b.send(t, 0, 0x321, &[("VCFRONT_tempCoolantBatInlet", 23.625)]);
        if s >= 4 {
            b.send(t, 0, 0x293, &[("UI_distanceUnits", 0.0)]);
        }
    }
    let s = b.finish();
    assert_eq!(s[&2].extra.speed_limit_kph, None, "kph or mph: not known yet");
    assert_eq!(s[&6].extra.speed_limit_kph, Some(80.0));
}

/// A frame of raw bytes (not built from values) `t_s` seconds after T0, through the decoder and the sample builder.
fn raw(b: &mut Bench, t_s: f64, bus: u8, id: u32, bytes: [u8; 8]) {
    let mut data = [0u8; 64];
    data[..8].copy_from_slice(&bytes);
    let frame =
        logfmt::Frame { time_us: common::T0 * 1000 + (t_s * 1e6) as u64, bus, id, extended: false, len: 8, data };
    b.builder.feed(&mut b.decoder, &frame);
}

#[test]
fn the_battery_coolant_inlet_from_the_raw_bytes_of_0x321() {
    let mut b = Bench::new();
    // (the first second of a log is never a sample)
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    // 10 bits from bit 0, little endian, 0.125 °C a bit from -40 °C: 0x196 = 406 is 10.75 °C, 0x1F0 = 496 is 22 °C,
    // 0x3FF = 1023 is SNA
    raw(&mut b, 1.5, 0, 0x321, [0x96, 0x01, 0, 0, 0, 0, 0, 0]);
    raw(&mut b, 2.5, 0, 0x321, [0xF0, 0x01, 0, 0, 0, 0, 0, 0]);
    raw(&mut b, 3.5, 0, 0x321, [0xFF, 0x03, 0, 0, 0, 0, 0, 0]);
    raw(&mut b, 4.5, 0, 0x332, [0; 8]);
    let s = b.finish();
    assert_eq!(s[&1].extra.battery_inlet_c, Some(10.75));
    assert_eq!(s[&2].extra.battery_inlet_c, Some(22.0));
    assert_eq!(s[&3].extra.battery_inlet_c, None, "1023 is SNA, not a reading");
}

#[test]
fn the_battery_coolant_inlet_is_gone_after_its_hold_when_0x321_stops_while_0x332_goes_on() {
    let mut b = Bench::new();
    for s in 0..15 {
        let t = f64::from(s) + 0.5;
        // 0x321 for the first four seconds only; 0x332 (the pack's brick figures) every second
        if (1..4).contains(&s) {
            raw(&mut b, t, 0, 0x321, [0x96, 0x01, 0, 0, 0, 0, 0, 0]);
        }
        raw(&mut b, t, 0, 0x332, [0; 8]);
    }
    let s = b.finish();
    // the last 0x321 came at 3.5 s; a value is held 5 s (a sample is of the second's end)
    assert_eq!(s[&3].extra.battery_inlet_c, Some(10.75));
    assert_eq!(s[&7].extra.battery_inlet_c, Some(10.75), "still held");
    assert_eq!(s[&8].extra.battery_inlet_c, None, "past its hold");
    assert!(s.contains_key(&13), "the other frames went on making samples");
    assert_eq!(s[&13].extra.battery_inlet_c, None, "an old reading does not stay for good");
}

/// When the sample says the battery inlet's signal was last sent (ms), if it does.
fn inlet_sent(s: &model::Sample) -> Option<u64> {
    s.extra.signal_ms.get("battery_inlet_c").copied()
}

#[test]
fn the_battery_coolant_inlet_values_of_0x321_and_its_sna_seen_apart_from_not_sent() {
    let mut b = Bench::new();
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    // each second one 0x321: 496, 407, 406, SNA (1023), 320, an empty frame (every bit 0), 1
    let frames: [u16; 7] = [0x1F0, 0x197, 0x196, 0x3FF, 0x140, 0, 1];
    for (k, inlet) in frames.into_iter().enumerate() {
        let [lo, hi] = inlet.to_le_bytes();
        raw(&mut b, k as f64 + 1.5, 0, 0x321, [lo, hi, 0, 0, 0, 0, 0, 0]);
    }
    // then 0x332 alone, past the hold
    for k in 8..16 {
        raw(&mut b, f64::from(k) + 0.5, 0, 0x332, [0; 8]);
    }
    let s = b.finish();
    let got = |k: u64| (s[&k].extra.battery_inlet_c, inlet_sent(&s[&k]));
    let sent = |t_s: u64| Some(common::T0 + t_s * 1000 + 500);
    assert_eq!(got(1), (Some(22.0), sent(1)));
    assert_eq!(got(2), (Some(10.875), sent(2)));
    assert_eq!(got(3), (Some(10.75), sent(3)));
    assert_eq!(got(4), (None, sent(4)), "1023: the car sent it, saying SNA");
    assert_eq!(got(5), (Some(0.0), sent(5)));
    // raw 0 would be -40 °C: what a computer sends before it has written anything, so no reading, like the SNA
    assert_eq!(got(6), (None, sent(6)), "an empty frame: sent, with no reading");
    assert_eq!(got(7), (Some(-39.875), sent(7)), "raw 1, the coldest that is a reading");
    // held: the value with the time it was received, not the sample's
    assert_eq!(got(10), (Some(-39.875), sent(7)));
    // past the hold: not sent, which is not an SNA
    assert_eq!(got(14), (None, None));
    // the powertrain's inlet in the same frames, its bits 0 in every one of them: the same rule
    assert_eq!(s[&7].extra.powertrain_inlet_c, None);
    assert_eq!(s[&7].extra.signal_ms.get("powertrain_inlet_c").copied(), sent(7));
    // the first second of a log is never a sample, so there is no sample before the first 0x321 to look at
    assert!(!s.contains_key(&0));
}

#[test]
fn an_sna_is_held_as_long_as_a_value_and_a_new_value_replaces_it() {
    let mut b = Bench::new();
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    raw(&mut b, 1.5, 0, 0x321, [0xF0, 0x01, 0, 0, 0, 0, 0, 0]);
    raw(&mut b, 2.5, 0, 0x321, [0xFF, 0x03, 0, 0, 0, 0, 0, 0]);
    for k in 3..10 {
        raw(&mut b, f64::from(k) + 0.5, 0, 0x332, [0; 8]);
    }
    raw(&mut b, 10.5, 0, 0x321, [0x96, 0x01, 0, 0, 0, 0, 0, 0]);
    let s = b.finish();
    let sna = Some(common::T0 + 2_500);
    assert_eq!((s[&2].extra.battery_inlet_c, inlet_sent(&s[&2])), (None, sna));
    // the SNA came at 2.5 s and is held 5 s: second 6 (ending at 7.0 s) still has it, second 7 (8.0 s) does not
    assert_eq!((s[&6].extra.battery_inlet_c, inlet_sent(&s[&6])), (None, sna), "the SNA within its hold");
    assert_eq!(inlet_sent(&s[&7]), None, "past its hold");
    assert_eq!((s[&10].extra.battery_inlet_c, inlet_sent(&s[&10])), (Some(10.75), Some(common::T0 + 10_500)));
}

#[test]
fn one_0x321_with_the_battery_inlet_and_the_powertrain_inlets_sna() {
    let mut b = Bench::new();
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    // 32 bits 0x1FFFFD97: bits 0-9 0x197 (10.875 °C), bits 10-20 0x7FF (2047, the powertrain inlet's SNA)
    raw(&mut b, 1.5, 0, 0x321, [0x97, 0xFD, 0xFF, 0x1F, 0, 0, 0, 0]);
    raw(&mut b, 2.5, 0, 0x332, [0; 8]);
    let s = b.finish();
    let x = &s[&1].extra;
    assert_eq!((x.battery_inlet_c, x.powertrain_inlet_c), (Some(10.875), None));
    let t = Some(common::T0 + 1_500);
    assert_eq!((x.signal_ms.get("battery_inlet_c").copied(), x.signal_ms.get("powertrain_inlet_c").copied()), (t, t));
}

#[test]
fn the_same_0x321_on_the_chassis_bus_gives_nothing() {
    let mut b = Bench::new();
    raw(&mut b, 0.5, 0, 0x332, [0; 8]);
    // 0x321 is a vehicle-bus message: on can1 it is someone else's frame
    raw(&mut b, 1.5, 1, 0x321, [0x97, 0xFD, 0xFF, 0x1F, 0, 0, 0, 0]);
    raw(&mut b, 2.5, 1, 0x321, [0xF0, 0x01, 0, 0, 0, 0, 0, 0]);
    raw(&mut b, 3.5, 0, 0x332, [0; 8]);
    let s = b.finish();
    for k in [1, 2, 3] {
        let x = &s[&k].extra;
        assert_eq!((x.battery_inlet_c, x.powertrain_inlet_c), (None, None), "second {k}");
        assert!(x.signal_ms.is_empty(), "second {k}: {:?}", x.signal_ms);
    }
}

/// The pins' temperature for raw byte `raw` (0.803922 °C a bit from -55 °C), as the DBC reads it.
fn pin_c(raw: u8) -> f64 {
    f64::from(raw) * 0.803_922 - 55.0
}

/// When the sample says a CAN-only reading's signal was last sent (ms), if it does.
fn sent_at(s: &model::Sample, name: &str) -> Option<u64> {
    s.extra.signal_ms.get(name).copied()
}

#[test]
fn magnet_and_inverter_temps_with_their_times_and_sna() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        // the drive units' debug page 47 (0x7D5 rear, 0x757 front): the magnet estimates; raw 0 (-40 °C) is SNA, which
        // the rear one says from the fifth second on
        let rear_magnet = if s < 4 { 88.0 } else { -40.0 };
        b.send(t, 0, 0x7D5, &[("DIR_magnetTempEst", rear_magnet)]);
        b.send(t, 0, 0x757, &[("DIF_magnetTempEst", 51.0)]);
        // the inverters' IGBT junction temperatures (0x5D5 rear, 0x556 front, byte 4): the rear one says raw 255, SNA,
        // from the fifth second on
        if s < 4 {
            b.send(t, 0, 0x5D5, &[("DI_IGBTJunctTemp", 61.0)]);
        } else {
            raw(&mut b, t, 0, 0x5D5, [0, 0, 0, 0, 0xFF, 0, 0, 0]);
        }
        b.send(t, 0, 0x556, &[("DIF_IGBTJunctTemp", 44.0)]);
    }
    let s = b.finish();
    let sent = |t_s: u64| Some(common::T0 + t_s * 1000 + 500);
    let x = &s[&2].extra;
    assert_eq!((x.rear_magnet_c, x.front_magnet_c), (Some(88.0), Some(51.0)));
    assert_eq!((x.rear_inverter_c, x.front_inverter_c), (Some(61.0), Some(44.0)));
    assert_eq!(sent_at(&s[&2], "rear_magnet_c"), sent(2));
    assert_eq!(sent_at(&s[&2], "front_inverter_c"), sent(2));
    // SNA: no reading, but the car did send it (its time is there, which is not the same as not sent)
    let x = &s[&6].extra;
    assert_eq!((x.rear_magnet_c, x.rear_inverter_c), (None, None), "SNA is not a reading");
    assert_eq!((sent_at(&s[&6], "rear_magnet_c"), sent_at(&s[&6], "rear_inverter_c")), (sent(6), sent(6)));
    assert_eq!((x.front_magnet_c, x.front_inverter_c), (Some(51.0), Some(44.0)), "the front ones go on");
    // a car that sends none of them: nothing, and no time
    let mut b = Bench::new();
    for s in 0..4 {
        b.send(f64::from(s) + 0.5, 0, 0x321, &[("VCFRONT_tempCoolantBatInlet", 23.625)]);
    }
    let s = b.finish();
    let x = &s[&2].extra;
    assert_eq!((x.rear_magnet_c, x.front_magnet_c, x.rear_inverter_c, x.front_inverter_c), (None, None, None, None));
    assert_eq!(sent_at(&s[&2], "rear_magnet_c"), None, "never sent");
}

/// 0x219's four wheels' pressures, and each sensor's wheel (page 0-3's location) with its temperature and battery,
/// once a second.
fn tpms_with_sensors(b: &mut Bench, secs: u32, locs: [Option<f64>; 4], temps: [f64; 4], volts: [f64; 4]) {
    let p = ["VCSEC_TPMSPressure0", "VCSEC_TPMSPressure1", "VCSEC_TPMSPressure2", "VCSEC_TPMSPressure3"];
    let l = ["VCSEC_TPMSLocation0", "VCSEC_TPMSLocation1", "VCSEC_TPMSLocation2", "VCSEC_TPMSLocation3"];
    let c = ["VCSEC_TPMSTemperature0", "VCSEC_TPMSTemperature1", "VCSEC_TPMSTemperature2", "VCSEC_TPMSTemperature3"];
    let v = ["VCSEC_TPMSBatVoltage0", "VCSEC_TPMSBatVoltage1", "VCSEC_TPMSBatVoltage2", "VCSEC_TPMSBatVoltage3"];
    for s in 0..secs {
        let t = f64::from(s) + 0.5;
        b.send(t + 0.1, 0, 0x219, &[(p[0], 2.5), (p[1], 2.525), (p[2], 3.2), (p[3], 2.7)]);
        for i in 0..4 {
            if let Some(loc) = locs[i] {
                b.send(t + 0.2 + 0.05 * i as f64, 0, 0x219, &[(l[i], loc), (c[i], temps[i]), (v[i], volts[i])]);
            }
        }
    }
}

#[test]
fn the_sensors_readings_go_to_the_wheels_they_say_or_to_none() {
    // sensor 0 is on the rear right, 1 the front left, 2 the rear left, 3 the front right
    let (temps, volts) = ([44.0, 38.0, 46.0, 41.0], [2.91, 2.92, 2.93, 2.94]);
    let read = |locs: [Option<f64>; 4]| {
        let mut b = Bench::new();
        tpms_with_sensors(&mut b, 6, locs, temps, volts);
        let x = b.finish()[&3].clone();
        assert_eq!(x.extra.tires_mapped, Some(true), "{locs:?}");
        assert_eq!(bar(x.tpms_bar), [Some(2.5), Some(2.525), Some(3.2), Some(2.7)], "{locs:?}: the wheels' pressures");
        (x.extra.tire_temp_c, bar(x.extra.tire_battery_v))
    };
    assert_eq!(
        read([Some(3.0), Some(0.0), Some(2.0), Some(1.0)]),
        ([38.0, 41.0, 46.0, 44.0].map(Some), [2.92, 2.94, 2.93, 2.91].map(Some)),
        "front left, front right, rear left, rear right"
    );
    assert_eq!(read([Some(4.0); 4]), (temps.map(Some), volts.map(Some)), "none known: the sensors' own order");
    for (why, locs) in [
        ("sensor 3's page not sent", [Some(3.0), Some(0.0), Some(2.0), None]),
        ("one unknown beside three known", [Some(3.0), Some(0.0), Some(4.0), Some(1.0)]),
        ("two sensors say the front left", [Some(0.0), Some(0.0), Some(2.0), Some(1.0)]),
    ] {
        assert_eq!(read(locs), ([None; 4], [None; 4]), "{why}: on no wheel");
    }
    // 0x219 sending pressures only (no sensor's readings): none, never a made-up one
    let mut b = Bench::new();
    tpms(&mut b, 6, (2.5, 3.2), [2.5, 2.525, 3.2, 2.7], [Some(3.0), Some(0.0), Some(2.0), Some(1.0)]);
    let s = b.finish();
    assert_eq!((s[&3].extra.tire_temp_c, s[&3].extra.tire_battery_v), ([None; 4], [None; 4]));
}

#[test]
fn tyre_temps_come_only_from_0x219_never_from_the_chassis_bus_named_wheels() {
    let mut b = Bench::new();
    for s in 0..6 {
        let t = f64::from(s) + 0.5;
        b.send(
            t,
            1,
            0x31F,
            &[
                ("TPMSFLpressure31F", 2.9),
                ("TPMSFRpressure31F", 2.875),
                ("TPMSRLpressure31F", 2.85),
                ("TPMSRRpressure31F", 2.5),
            ],
        );
    }
    let s = b.finish();
    assert_eq!(s[&3].extra.tires_mapped, Some(true));
    assert_eq!(s[&3].extra.tire_temp_c, [None; 4], "0x31F has no temperature");
}

#[test]
fn charge_port_pins_when_sent() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        // 0x75D page 1: the three pins (raw 255 is SNA, from the fifth second on)
        if s < 4 {
            b.send(
                t,
                0,
                0x75D,
                &[
                    ("CP_pinTemperature1", pin_c(99)),
                    ("CP_pinTemperature2", pin_c(100)),
                    ("CP_pinTemperature3", pin_c(101)),
                ],
            );
        } else {
            raw(&mut b, t, 0, 0x75D, [1, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
        }
    }
    let s = b.finish();
    let x = &s[&2].extra;
    for (got, r) in [(x.charge_pin1_c, 99), (x.charge_pin2_c, 100), (x.charge_pin3_c, 101)] {
        assert!((got.unwrap() - pin_c(r)).abs() < 1e-9, "pin of raw {r}: {got:?}");
    }
    assert_eq!(sent_at(&s[&2], "charge_pin2_c"), Some(common::T0 + 2_500));
    let x = &s[&6].extra;
    assert_eq!((x.charge_pin1_c, x.charge_pin2_c, x.charge_pin3_c), (None, None, None), "raw 255: SNA");
    assert_eq!(sent_at(&s[&6], "charge_pin3_c"), Some(common::T0 + 6_500), "sent, saying SNA");
    // a car not charging sends no page 1: nothing, and no time
    let mut b = Bench::new();
    for s in 0..4 {
        b.send(f64::from(s) + 0.5, 0, 0x321, &[("VCFRONT_tempCoolantBatInlet", 23.625)]);
    }
    let s = b.finish();
    assert_eq!(s[&2].extra.charge_pin1_c, None);
    assert_eq!(sent_at(&s[&2], "charge_pin1_c"), None, "never sent");
}

/// The samples of a log whose 0x75D page 1 says raw 0 for the pins (-55 °C, which was shown as -67 °F)
/// carry no pin temperature: the car's word for no reading, which clears a pin it sent before, as raw 255 does. A
/// pin of raw 1 (-54.2 °C) is still a reading.
#[test]
fn charge_port_pins_of_raw_0_are_no_reading() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        match s {
            // two seconds of real pins, then the port's raw 0 on all three, then raw 1 on the first pin alone
            0 | 1 => raw(&mut b, t, 0, 0x75D, [1, 99, 100, 101, 0, 0, 0, 0]),
            2..=5 => raw(&mut b, t, 0, 0x75D, [1, 0, 0, 0, 0, 0, 0, 0]),
            _ => raw(&mut b, t, 0, 0x75D, [1, 1, 0, 0, 0, 0, 0, 0]),
        }
    }
    let s = b.finish();
    assert!((s[&1].extra.charge_pin1_c.unwrap() - pin_c(99)).abs() < 1e-9);
    for k in [3, 4, 5] {
        let x = &s[&k].extra;
        assert_eq!((x.charge_pin1_c, x.charge_pin2_c, x.charge_pin3_c), (None, None, None), "second {k}: raw 0");
        assert_eq!(sent_at(&s[&k], "charge_pin1_c"), Some(common::T0 + k * 1_000 + 500), "sent, saying no reading");
    }
    let x = &s[&7].extra;
    assert!((x.charge_pin1_c.unwrap() - pin_c(1)).abs() < 1e-9, "raw 1: {:?}", x.charge_pin1_c);
    assert_eq!((x.charge_pin2_c, x.charge_pin3_c), (None, None));
}

#[test]
fn setpoints_keep_lo_and_hi_ends() {
    let mut b = Bench::new();
    for s in 0..8 {
        let t = f64::from(s) + 0.5;
        match s {
            // LO on the driver's side (raw 0, 15 °C), HI on the passenger's (raw 26, 28 °C)
            0..=3 => {
                b.send(t, 0, 0x2F3, &[("UI_hvacReqTempSetpointLeft", 15.0), ("UI_hvacReqTempSetpointRight", 28.0)])
            }
            // then 21.5 °C (raw 13) on both
            4 | 5 => {
                b.send(t, 0, 0x2F3, &[("UI_hvacReqTempSetpointLeft", 21.5), ("UI_hvacReqTempSetpointRight", 21.5)])
            }
            // then the passenger's raw 27, past HI: no reading
            _ => raw(&mut b, t, 0, 0x2F3, [13, 27, 0, 0, 0, 0, 0, 0]),
        }
    }
    let s = b.finish();
    let x = &s[&2].extra;
    assert_eq!((x.setpoint_left_c, x.setpoint_right_c), (Some(15.0), Some(28.0)), "LO and HI are the ends");
    let x = &s[&5].extra;
    assert_eq!((x.setpoint_left_c, x.setpoint_right_c), (Some(21.5), Some(21.5)));
    let x = &s[&7].extra;
    assert_eq!((x.setpoint_left_c, x.setpoint_right_c), (Some(21.5), None), "raw 27 is past HI: no reading");
    assert_eq!(sent_at(&s[&7], "setpoint_right_c"), Some(common::T0 + 7_500), "sent, saying no reading");
}
