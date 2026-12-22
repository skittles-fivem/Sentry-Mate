//! One stored log, read whole: its samples, its facts, the VIN and the firmware fingerprints, in one pass over its
//! lines.

use crate::facts::{FactsCollector, LogFacts};
use crate::firmware::{FirmwareCollector, LogFirmware};
use crate::identified::Identified;
use crate::sample::{SampleBuilder, SampleParams};
use model::{Sample, VinInfo};

/// The most samples one log gives (an hour of seconds). A real log has about 60 (the bridge closes one after a minute
/// of frames), but a sample is made at every change of second, so a crafted or broken log whose frame times go back and
/// forth would otherwise make one per frame: millions, at about 450 bytes each. Past this, the rest of the log's frames
/// still count for its facts, not for samples.
pub const MAX_LOG_SAMPLES: usize = 3_600;

/// What one log gives the timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct LogRead {
    /// In time order, one per second.
    pub samples: Vec<Sample>,
    pub facts: LogFacts,
    pub vin: Option<VinInfo>,
    /// The firmware fingerprints its vehicle-bus frames carried, and the bridge's hint lines.
    pub firmware: LogFirmware,
    /// Whether the Screenmate's own GPS frames gave positions: only such a log reads otherwise when the car's layout
    /// of that frame changes.
    pub internal_gps: bool,
}

/// Reads a `.log.xz` (either format) with its sidecar: decodes it with the car's DBC set (the sidecar's bus map
/// applies), and builds its samples, its facts and the VIN. Bounded as `logfmt` reads (lines, unpacked size), and a
/// log gives at most [`MAX_LOG_SAMPLES`] samples (one per second of it).
pub fn read_log(
    xz: &[u8],
    sidecar: &serde_json::Value,
    profile: dbc::Profile,
    params: SampleParams,
) -> Result<LogRead, logfmt::Error> {
    read_log_with(xz, sidecar, profile, params, None)
}

/// [`read_log`], the Screenmate's own GPS frames read with the car's layout when it has one
/// ([`SampleBuilder::set_internal_gps`]).
pub fn read_log_with(
    xz: &[u8],
    sidecar: &serde_json::Value,
    profile: dbc::Profile,
    params: SampleParams,
    internal_gps: Option<model::gps::GpsLayout>,
) -> Result<LogRead, logfmt::Error> {
    let mut decoder = dbc::Decoder::new(profile, sidecar);
    let mut builder = SampleBuilder::new(profile, params);
    builder.set_internal_gps(internal_gps);
    let mut facts = FactsCollector::new(LogFacts::from_sidecar(sidecar));
    // the vehicle bus as the sidecar's bus map names it, as the decoder reads it
    let mut firmware = FirmwareCollector::on_buses(crate::firmware::vehicle_buses(decoder.buses()));
    // only a message in the list is read: what is not in it is not in a trimmed log either
    let identified = Identified::new(profile, sidecar);
    let keep = |bus: u8, id: u32| identified.keeps_id(bus, id);
    logfmt::read_kept_lines(xz, logfmt::Limits::default(), keep, |given| {
        match given {
            logfmt::Given::LeftOut { time_us, bus } => {
                // (it still makes its second one with frames)
                if builder.pending() < MAX_LOG_SAMPLES {
                    builder.second(time_us);
                }
                facts.frame(time_us, bus);
            }
            logfmt::Given::Line(line) => {
                if let logfmt::Line::Frame(f) = line
                    && builder.pending() < MAX_LOG_SAMPLES
                {
                    builder.feed(&mut decoder, f);
                }
                facts.line(line);
                firmware.line(line);
            }
        }
        true
    })?;
    let internal_gps = builder.used_internal_gps();
    let (mut samples, vin) = builder.finish();
    in_time_order(&mut samples);
    Ok(LogRead { samples, facts: facts.finish(), vin, firmware: firmware.finish(), internal_gps })
}

/// Puts a log's samples in time order, one per second (the last made of it). They are already, unless frame times
/// step back over a second (two buses' frames a little out of order, a broken log): what stores them takes no others.
/// What rides on the last sample made (the newest bricks and thermal readings) then rides on the newest one.
fn in_time_order(samples: &mut Vec<Sample>) {
    if samples.is_sorted_by(|a, b| a.t_ms < b.t_ms) {
        return;
    }
    let Some(last) = samples.last_mut() else { return };
    let (bricks, thermal) = (last.extra.bricks.take(), last.extra.thermal.take());
    let by: std::collections::BTreeMap<u64, Sample> = samples.drain(..).map(|s| (s.t_ms, s)).collect();
    samples.extend(by.into_values());
    if let Some(last) = samples.last_mut() {
        (last.extra.bricks, last.extra.thermal) = (bricks, thermal);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use dbc::Profile;
    use serde_json::{Value, json};

    /// [`read_log`] with every line made first and each frame then asked for ([`Identified::keeps`]).
    fn read_every_line(xz: &[u8], side: &Value, profile: Profile) -> Result<LogRead, logfmt::Error> {
        let mut decoder = dbc::Decoder::new(profile, side);
        let mut builder = SampleBuilder::new(profile, SampleParams::default());
        let mut facts = FactsCollector::new(LogFacts::from_sidecar(side));
        let mut firmware = FirmwareCollector::on_buses(crate::firmware::vehicle_buses(decoder.buses()));
        let identified = Identified::new(profile, side);
        logfmt::read_lines(xz, logfmt::Limits::default(), |line| {
            facts.line(line);
            let mut kept = true;
            if let logfmt::Line::Frame(f) = line {
                kept = identified.keeps(f);
                if builder.pending() < MAX_LOG_SAMPLES {
                    if kept {
                        builder.feed(&mut decoder, f);
                    } else {
                        builder.second(f.time_us);
                    }
                }
            }
            if kept {
                firmware.line(line);
            }
        })?;
        let internal_gps = builder.used_internal_gps();
        let (mut samples, vin) = builder.finish();
        in_time_order(&mut samples);
        Ok(LogRead { samples, facts: facts.finish(), vin, firmware: firmware.finish(), internal_gps })
    }

    /// Reads a log both ways and compares: the same history, or the same refusal.
    fn both(xz: &[u8], side: &Value, profile: Profile, what: &str) -> Option<LogRead> {
        let new = read_log(xz, side, profile, SampleParams::default()).map_err(|e| e.to_string());
        let old = read_every_line(xz, side, profile).map_err(|e| e.to_string());
        assert!(new == old, "{what}: {new:?}\nand every line made: {old:?}");
        new.ok()
    }

    /// An id nothing reads on this interface.
    fn unread(side: &Value, bus: u8) -> u32 {
        let list = Identified::new(Profile::Tesla3Y, side);
        (0x100..0x800).find(|&id| !list.keeps_id(bus, id)).unwrap()
    }

    fn side() -> Value {
        json!({ "bus": { "can0": "vehicle", "can1": "chassis", "can3": "internal" }, "closed_because": "rotate" })
    }

    /// Made-up lines: messages read and not, with data of one length and of several, odd keys, notes (one of them a
    /// frame in all but its form) and times that step back.
    fn odd_lines() -> Vec<String> {
        let x = unread(&side(), 0);
        vec![
            "# canbridge v1 app=test".to_string(),
            "# not recorded: paused 5 s, about 1 KB of frames (folder full)".into(),
            format!("(1767225600.000100) can0 {x:03X}#0102"),
            "(1767225600.000200) can0 257#0000000000000000".into(),
            "(1767225600.900000) can1 132#00000000".into(),
            format!("(1767225601.000100) can0 {x:03X}#0102030405060708"),
            "(1767225600.999900) can0 257#10203040".into(),
            "(1767225601.000300) can0 33A#0000000000470000".into(),
            format!("(1767225601.000400) can0 {x:03X}#"),
            "(1767225601.500000) can0 257#1020304050607080".into(),
            "(01767225601.600000) can0 257#1020304050607080".into(),
            format!("(01767225601.700000) can2 {x:03X}#10"),
            "(1767225602.000000) can0 401#0000409C409C409C".into(),
            "(1767225602.000001) can0 00000257#1020304050607080".into(),
            "(1767225602.000002) can007 405#10000000005850".into(),
            "(1767225602.000003) can256 257#00".into(),
            "(1767225602.000004) vcan0 257#00".into(),
            "(1767225602.000005) can0  257#00".into(),
            "# dropped 3 frames".into(),
            "(1767225603.000000) can3 04F#0011223344556677".into(),
            "# firmware changed: Battery management (0x300), BMS_appCrc 920f4248 -> 1a2b3c4d".into(),
            "(1767225602.500000) can0 33A#0000000000480000".into(),
            format!("(1767225604.000000) can5 {x:03X}#FF"),
        ]
    }

    fn columns(lines: &[String]) -> Vec<u8> {
        logfmt::columns::encode(lines.iter().map(String::as_bytes))
    }

    fn pack(body: &[u8]) -> Vec<u8> {
        logfmt::pack(body, 1).unwrap()
    }

    #[test]
    fn frames_nobody_reads_left_unmade_change_nothing_in_a_day_of_logs() {
        let mut samples = 0;
        for formats in [synth::Formats::Candump, synth::Formats::Columns] {
            for log in synth::Scenario::new(5).days(1).with_trouble(true).formats(formats).logs() {
                let side = serde_json::from_slice(&log.sidecar_bytes()).unwrap();
                for profile in [Profile::Tesla3Y, Profile::TeslaSxLegacy] {
                    samples += both(&log.bytes, &side, profile, &log.name).map_or(0, |r| r.samples.len());
                }
            }
        }
        assert!(samples > 5_000, "{samples}");
    }

    #[test]
    fn frames_nobody_reads_left_unmade_change_nothing_in_an_odd_log() {
        let mut lines = odd_lines();
        for side in [side(), json!({}), json!({ "bus": { "can0": "chassis", "can1": "vehicle" } })] {
            let text = both(&pack(lines.join("\n").as_bytes()), &side, Profile::Tesla3Y, "text").unwrap();
            let cols = both(&pack(&columns(&lines)), &side, Profile::Tesla3Y, "columns").unwrap();
            assert_eq!(text, cols);
            assert_eq!(cols.facts.buses, vec!["can0", "can1", "can2", "can3", "can5", "can7"]);
            assert_eq!((cols.facts.dropped, cols.facts.not_recorded.len()), (1, 1));
        }
        // times that go back and forth, past the most samples a log gives: frames read and not, by turns
        let x = unread(&side(), 0);
        for i in 0..3 * MAX_LOG_SAMPLES {
            let id = if i % 3 == 0 { 0x33A } else { x };
            lines.push(format!("({}.{i:06}) can0 {id:03X}#0000000000470000", 1_767_225_700 + i % 2));
        }
        let text = both(&pack(lines.join("\n").as_bytes()), &side(), Profile::Tesla3Y, "text").unwrap();
        assert_eq!(Some(text), both(&pack(&columns(&lines)), &side(), Profile::Tesla3Y, "columns"));
    }

    #[test]
    fn a_damaged_columns_log_is_read_or_refused_the_same_both_ways() {
        let body = columns(&odd_lines());
        let side = side();
        let (mut read, mut refused) = (0, 0);
        let mut check = |body: &[u8], what: String| match both(&pack(body), &side, Profile::Tesla3Y, &what) {
            Some(_) => read += 1,
            None => refused += 1,
        };
        for at in 0..body.len() {
            check(&body[..at], format!("cut at {at}"));
            for flip in [0x01, 0x80] {
                let mut bad = body.clone();
                bad[at] ^= flip;
                check(&bad, format!("byte {at} changed by {flip:02X}"));
            }
        }
        assert!(read > 100 && refused > 100, "{read} read, {refused} refused");
    }
}
