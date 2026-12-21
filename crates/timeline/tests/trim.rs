#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
//! An old log trimmed to the messages Sentry Mate can identify gives the same history as the whole one, whatever the
//! log looks like, and what can't be told apart for certain is left whole. Made-up logs only.

use dbc::Profile;
use serde_json::{Value, json};
use timeline::trim::{Trimmed, Whole, trim};
use timeline::{Identified, LogRead, SampleParams, read_log};

/// 2026-01-01T00:00:00Z in µs.
const T0: u64 = 1_767_225_600_000_000;
/// A message no set names and nothing reads, on the vehicle bus.
const UNKNOWN: u32 = 0x7F1;

fn side() -> Value {
    json!({ "format": "canbridge-candump-xz/1", "closed_because": "rotate", "start_wall_ms": T0 / 1000,
            "end_wall_ms": T0 / 1000 + 60_000, "bus": { "can0": "vehicle", "can1": "chassis", "can3": "internal" } })
}

fn line(t: u64, bus: u8, id: u32, data: u64) -> String {
    format!("({}.{:06}) can{bus} {id:03X}#{data:016X}\n", t / 1_000_000, t % 1_000_000)
}

/// Bytes that don't pack (so taking frames out always makes the log much smaller).
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// `n` unknown frames from `t` on, a millisecond apart.
fn unknown(text: &mut String, noise: &mut Noise, t: u64, n: u64) {
    for i in 0..n {
        text.push_str(&line(t + i * 1000, 0, UNKNOWN, noise.next()));
    }
}

fn candump(text: &str) -> Vec<u8> {
    logfmt::pack(text.as_bytes(), 6).unwrap()
}

fn columns(text: &str) -> Vec<u8> {
    logfmt::pack(&logfmt::columns::encode(text.lines().map(str::as_bytes)), 6).unwrap()
}

fn read(xz: &[u8], side: &Value) -> LogRead {
    read_log(xz, side, Profile::Tesla3Y, SampleParams::default()).unwrap()
}

fn cut(xz: &[u8], side: &Value) -> Result<Trimmed, Whole> {
    trim(xz, side, Profile::Tesla3Y, SampleParams::default(), None)
}

fn text(xz: &[u8]) -> Vec<String> {
    let (t, _) = logfmt::to_candump(xz, logfmt::Limits::default()).unwrap();
    String::from_utf8(t).unwrap().lines().map(str::to_string).collect()
}

/// Trims both formats of a log and checks what must hold for any: smaller, the same history, the lines the
/// original's in their order. Returns the lines of the candump one.
fn checked(log: &str, side: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for xz in [columns(log), candump(log)] {
        let t = cut(&xz, side).unwrap();
        assert!(t.xz.len() < xz.len() && t.frames_after < t.frames_before, "{} {}", t.frames_before, t.frames_after);
        assert_eq!(read(&t.xz, side), read(&xz, side));
        assert_eq!(logfmt::columns::is_columns(&unpacked(&t.xz)), logfmt::columns::is_columns(&unpacked(&xz)));
        let (was, is) = (text(&xz), text(&t.xz));
        let mut from = was.iter();
        for l in &is {
            assert!(from.any(|w| w == l), "{l} is not the original's, or not in its place");
        }
        // trimmed again there is nothing more to take
        assert!(matches!(cut(&t.xz, side), Err(Whole::NotWorth)));
        out = is;
    }
    out
}

fn unpacked(xz: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    lzma_rs::xz_decompress(&mut &xz[..], &mut out).unwrap();
    out
}

#[test]
fn made_up_cars_logs_trimmed_give_the_same_history() {
    let sc = synth::Scenario::new(11).days(1).rates(synth::Rates::Light).with_trouble(false);
    let mut trimmed = 0;
    for log in sc.logs().take(60) {
        let side: Value = serde_json::from_slice(&log.sidecar_bytes()).unwrap();
        // the frames of a real car that nothing reads: added between the log's own lines
        let mut noise = Noise(0x9E37_79B9_7F4A_7C15);
        let mut full = String::new();
        for l in text(&log.bytes) {
            if let logfmt::Line::Frame(f) = logfmt::Line::parse(l.as_bytes()) {
                full.push_str(&line(f.time_us, 0, UNKNOWN, noise.next()));
            }
            full.push_str(&l);
            full.push('\n');
        }
        let named = dbc::named_buses(&side);
        if !named.contains("can0") {
            continue;
        }
        let xz = columns(&full);
        let t = trim(&xz, &side, Profile::Tesla3Y, SampleParams::default(), None).unwrap();
        assert_eq!(read(&t.xz, &side), read(&xz, &side), "{}", log.name);
        assert!(t.xz.len() < xz.len());
        trimmed += 1;
    }
    assert!(trimmed > 10, "{trimmed}");
}

#[test]
fn what_decoding_goes_by_is_kept() {
    let side = side();
    let list = Identified::new(Profile::Tesla3Y, &side);
    let is_unknown = |l: &str| matches!(logfmt::Line::parse(l.as_bytes()), logfmt::Line::Frame(f) if !list.keeps(&f));
    let mut noise = Noise(0xD1B5_4A32_D192_ED03);
    let speed = |t: u64| line(t, 0, 0x257, 0x0000_9A44_0000_0000);

    // an unknown frame the first and one the last; seconds 3 and 4 with unknown frames only
    let mut log = String::from("# canbridge v1 app=test\n");
    unknown(&mut log, &mut noise, T0, 400);
    log += &speed(T0 + 500_000);
    unknown(&mut log, &mut noise, T0 + 1_000_000, 900);
    log += &speed(T0 + 2_000_000);
    unknown(&mut log, &mut noise, T0 + 2_000_500, 900);
    unknown(&mut log, &mut noise, T0 + 3_000_000, 1900);
    log += &speed(T0 + 5_000_000);
    unknown(&mut log, &mut noise, T0 + 5_001_000, 900);
    let kept = checked(&log, &side);
    assert!(is_unknown(&kept[1]), "the first frame: {}", kept[1]);
    assert_eq!(kept.last().unwrap(), log.lines().last().unwrap(), "the last frame says when the log's frames end");
    let kept_unknown = kept.iter().filter(|l| is_unknown(l)).count();
    assert!((5..=8).contains(&kept_unknown), "{kept_unknown} kept: one for each second and the edges");

    // an interface with unknown frames alone is still one that sent, a recording pause ends at the frame after it, and
    // times that step back make their seconds again
    let mut log = String::from("# canbridge v1 app=test\n");
    log += &speed(T0 + 10);
    unknown(&mut log, &mut noise, T0 + 1000, 900);
    log += &line(T0 + 950_000, 1, UNKNOWN, noise.next());
    log += &line(T0 + 951_000, 1, UNKNOWN, noise.next());
    log += "# not recorded: paused 120 s, about 3000 KB of frames (folder full)\n";
    unknown(&mut log, &mut noise, T0 + 960_000, 30);
    log += "# dropped 3 chunks of frames: logger fell behind\n";
    for i in 0..200u64 {
        log += &line(T0 + 1_000_000 + (i % 2) * 1_000_000 + i, 0, UNKNOWN, noise.next());
        log += &line(T0 + 1_000_000 + (i % 2) * 1_000_000 + i, 0, UNKNOWN, noise.next());
        log += &line(T0 + 1_000_000 + (i % 2) * 1_000_000 + i, 0, UNKNOWN, noise.next());
    }
    log += &speed(T0 + 2_500_000);
    let kept = checked(&log, &side);
    let pause = kept.iter().position(|l| l.starts_with("# not recorded")).unwrap();
    assert!(is_unknown(&kept[pause + 1]) && kept[pause + 1].contains(".960000)"), "{}", kept[pause + 1]);
    assert!(kept.iter().any(|l| l.contains(" can1 ")), "the interface still sent");
    assert!(kept.iter().any(|l| l.starts_with("# dropped")));

    // a log over the most samples one gives
    let mut log = String::new();
    for i in 0..(timeline::MAX_LOG_SAMPLES as u64 + 200) {
        log += &speed(T0 + i * 1_000_000);
        unknown(&mut log, &mut noise, T0 + i * 1_000_000 + 1000, 6);
    }
    checked(&log, &side);
}

#[test]
fn what_cannot_be_told_apart_is_left_whole() {
    let mut noise = Noise(0xA076_1D64_78BD_642F);
    let mut log = String::from("# canbridge v1 app=test\n");
    log += &line(T0, 0, 0x257, 1);
    unknown(&mut log, &mut noise, T0 + 10, 3000);
    let xz = columns(&log);
    assert!(cut(&xz, &side()).is_ok());
    let why = |xz: &[u8], side: &Value| cut(xz, side).unwrap_err();
    // cut short, or not a log at all
    assert_eq!(why(&xz[..xz.len() / 2], &side()), Whole::Unreadable);
    assert_eq!(why(b"made up", &side()), Whole::Unreadable);
    // no bus map (the set's defaults are a guess), a word it does not know, a frame on another interface
    assert_eq!(why(&xz, &json!({})), Whole::BusUnknown);
    assert_eq!(why(&xz, &json!({ "bus": { "can0": "something", "can1": "chassis" } })), Whole::BusUnknown);
    let other = columns(&(log.clone() + &line(T0 + 9_000_000, 2, UNKNOWN, 1)));
    assert_eq!(why(&other, &side()), Whole::BusUnknown);
    // a line too long to be read
    let long = format!("{log}# {}\n", "made up ".repeat(100));
    for xz in [candump(&long), columns(&long)] {
        assert_eq!(why(&xz, &side()), Whole::LongLines);
    }
    // nothing worth taking out
    let few: String = (0..200).map(|i| line(T0 + i * 1000, 0, 0x257, noise.next())).collect();
    assert_eq!(why(&columns(&few), &side()), Whole::NotWorth);
}
