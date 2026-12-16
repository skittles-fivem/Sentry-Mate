//! The cells of a 16 V lithium low-voltage battery from made-up frames: what they read, and every rule that must hold
//! before they are believed.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;

use common::{Bench, T0};
use timeline::lv_cells::LV_NAMES;

/// What the car sends around one cell frame.
#[derive(Clone, Copy)]
struct Round {
    cells: [u64; 4],
    /// Bits 21 to 23 and 63 of the cell frame.
    stray: (u64, u64),
    sum: Option<u64>,
    high: u64,
    low: Option<u64>,
    battery_v: Option<f64>,
    temp: Option<u64>,
    target: Option<u64>,
}

const GOOD: Round = Round {
    cells: [3_942, 3_938, 3_951, 3_945],
    stray: (0, 0),
    sum: Some(15_770),
    high: 3,
    low: Some(2),
    battery_v: Some(15.7),
    temp: Some(119),
    target: Some(1_580),
};

fn bytes(page: u64, fields: &[(u32, u64)]) -> [u8; 8] {
    fields.iter().fold(page, |v, (start, raw)| v | raw << start).to_le_bytes()
}

impl Round {
    fn send(self, b: &mut Bench, t: f64) {
        if let Some(v) = self.battery_v {
            b.send_bytes(t - 0.5, 0, 0x261, &bytes(1, &[(32, (v / 0.005_443_68).round() as u64)]));
        }
        if let Some(raw) = self.target {
            b.send_bytes(t - 0.4, 0, 0x261, &bytes(2, &[(3, raw)]));
        }
        if let Some(sum) = self.sum {
            b.send_bytes(t - 0.3, 0, 0x677, &bytes(1, &[(8, sum), (24, 3_951), (40, self.high)]));
        }
        if let Some(low) = self.low {
            b.send_bytes(t - 0.2, 0, 0x677, &bytes(4, &[(24, 3_944), (40, 3_938), (56, low)]));
        }
        if let Some(raw) = self.temp {
            b.send_bytes(t - 0.1, 0, 0x677, &bytes(0, &[(41, raw)]));
        }
        let [c1, c2, c3, c4] = self.cells;
        let (low, top) = self.stray;
        b.send_bytes(t, 0, 0x73A, &bytes(0, &[(8, c1), (21, low), (24, c2), (37, c3), (50, c4), (63, top)]));
        // (its other pages hold no cells)
        b.send_bytes(t + 0.1, 0, 0x73A, &bytes(1, &[(8, 0x1234)]));
    }
}

/// The details a log of these rounds, three seconds apart, leaves: each value and its second, `None` for a word that
/// says the car has none.
type Word = Option<([Option<f64>; 7], u64)>;

fn word(rounds: &[Round]) -> Word {
    let mut b = Bench::new();
    b.send(0.1, 0, 0x00C, &[("UI_displayOn", 1.0)]);
    for (i, r) in rounds.iter().enumerate() {
        r.send(&mut b, 3.0 * (i + 1) as f64);
    }
    b.send(3.0 * rounds.len() as f64 + 2.0, 0, 0x00C, &[("UI_displayOn", 1.0)]);
    let samples = b.finish();
    let t = samples.values().last().unwrap().extra.thermal.clone()?;
    let words: Vec<_> = LV_NAMES.iter().filter_map(|n| t.word(n)).collect();
    if words.is_empty() {
        return None;
    }
    assert!(words.len() == 7 && words.iter().all(|(_, at)| *at == words[0].1), "all of one frame: {words:?}");
    let v: Vec<Option<f64>> = words.iter().map(|(v, _)| *v).collect();
    Some((v.try_into().unwrap(), (words[0].1 - T0) / 1000))
}

#[test]
fn the_cells_are_there_once_three_frames_in_a_row_agreed() {
    assert_eq!(word(&[GOOD]), None);
    assert_eq!(word(&[GOOD; 2]), None, "no word yet, so an older log's stays");
    let want = [3.942, 3.938, 3.951, 3.945, 0.013, 9.5, 15.8].map(Some);
    assert_eq!(word(&[GOOD; 3]), Some((want, 9)));
    assert_eq!(word(&[GOOD; 5]), Some((want, 15)));
}

#[test]
fn each_rule_that_fails_alone_leaves_none() {
    let bad = [
        ("a bit that is always 0", Round { stray: (1, 0), ..GOOD }),
        ("the last bit", Round { stray: (0, 1), ..GOOD }),
        ("a cell too low", Round { cells: [2_499, 4_300, 4_300, 4_300], sum: Some(15_399), ..GOOD }),
        ("a cell too high", Round { cells: [4_401, 3_800, 3_800, 3_800], sum: Some(15_801), ..GOOD }),
        ("not the 12 V system's voltage", Round { battery_v: Some(14.9), ..GOOD }),
        ("the other message's sum", Round { sum: Some(15_400), ..GOOD }),
        ("a highest cell that is none of the four", Round { high: 5, ..GOOD }),
        ("a lowest cell that is none of the four", Round { low: Some(0), ..GOOD }),
    ];
    for (why, r) in bad {
        assert_eq!(word(&[r; 4]), Some(([None; 7], 12)), "{why}");
        // after good ones: none at once, and only three good ones in a row bring them back
        let t = word(&[GOOD, GOOD, GOOD, r]);
        assert_eq!(t, Some(([None; 7], 12)), "{why}");
        assert_eq!(word(&[GOOD, GOOD, GOOD, r, GOOD, GOOD]), Some(([None; 7], 12)), "{why}");
        assert_eq!(word(&[GOOD, GOOD, GOOD, r, GOOD, GOOD, GOOD]).unwrap().1, 21, "{why}");
    }
    // the other two messages missing: none once they had time to come
    for (why, r) in [
        ("no voltage", Round { battery_v: None, ..GOOD }),
        ("no sum", Round { sum: None, ..GOOD }),
        ("no lowest cell", Round { low: None, ..GOOD }),
    ] {
        assert_eq!(word(&[r; 3]), None, "{why}: not judged yet");
        assert_eq!(word(&[r; 6]), Some(([None; 7], 18)), "{why}");
        // (what they said last counts for ten seconds)
        assert!(word(&[GOOD, GOOD, GOOD, r, r, r]).unwrap().0[0].is_some(), "{why}");
        assert_eq!(word(&[GOOD, GOOD, GOOD, r, r, r, r]), Some(([None; 7], 21)), "{why}");
    }
}

#[test]
fn a_car_without_the_cell_message_has_no_word_of_them() {
    // a lead-acid battery: the 12 V system's own message, and one of the others meaning something else
    let mut b = Bench::new();
    for s in 0..40 {
        b.send_bytes(f64::from(s), 0, 0x261, &bytes(1, &[(32, 2_500)]));
        b.send_bytes(f64::from(s) + 0.5, 0, 0x677, &bytes(1, &[(8, 12_345)]));
        // (on the chassis bus the number is another message)
        b.send_bytes(f64::from(s) + 0.6, 1, 0x73A, &bytes(0, &[(8, 3_900), (24, 3_900), (37, 3_900), (50, 3_900)]));
    }
    let samples = b.finish();
    let last = samples.values().last().unwrap();
    assert!(last.extra.thermal.is_none() && last.lv_voltage_v.is_some(), "its voltage is read as ever");
}

#[test]
fn the_temperature_and_the_target_are_none_alone() {
    let of = |r: Round| {
        let (v, _) = word(&[r; 4]).unwrap();
        assert_eq!(v[0], Some(3.942));
        (v[5], v[6])
    };
    assert_eq!(of(Round { temp: None, target: None, ..GOOD }), (None, None));
    assert_eq!(of(Round { temp: Some(281), target: Some(1_701), ..GOOD }), (None, None), "above 90 °C and 17 V");
    assert_eq!(of(Round { temp: Some(19), target: Some(1_199), ..GOOD }), (None, None), "under -40 °C and 12 V");
    assert_eq!(of(Round { temp: Some(64), target: Some(1_350), ..GOOD }), (Some(-18.0), Some(13.5)));
}

#[test]
fn the_imbalance_is_the_median_of_the_last_five_frames() {
    let spread = |mv: u64| Round { cells: [3_900, 3_900, 3_900, 3_900 + mv], sum: Some(15_600), ..GOOD };
    let of = |mv: &[u64]| word(&mv.iter().map(|m| spread(*m)).collect::<Vec<_>>()).unwrap().0[4].unwrap();
    assert_eq!(of(&[10, 120, 12]), 0.012);
    assert_eq!(of(&[10, 120, 12, 14]), 0.013, "the middle two of four");
    assert_eq!(of(&[10, 120, 12, 14, 130]), 0.014);
    assert_eq!(of(&[10, 120, 130, 12, 14, 16]), 0.016, "the first is out");
}

#[test]
fn a_cell_frame_sent_again_or_late_is_not_counted_again() {
    let mut b = Bench::new();
    GOOD.send(&mut b, 3.0);
    GOOD.send(&mut b, 6.0);
    for _ in 0..3 {
        GOOD.send(&mut b, 6.0);
        GOOD.send(&mut b, 5.0);
    }
    let none = b.finish().values().last().and_then(|s| s.extra.thermal.clone());
    assert!(none.is_none_or(|t| t.word(LV_NAMES[0]).is_none()));
}
