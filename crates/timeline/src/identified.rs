//! The messages Sentry Mate can identify: the one list of what is read from a log's frames.
//!
//! Decoding goes by it ([`crate::read_log`] hands no other frame to the sample builder), and a CAN log older than the
//! server's setting says is trimmed to it ([`crate::trim`]): what decoding does not read is not in it, and what is not
//! in it is gone for good from a trimmed log. So **whatever reads a frame's bytes must be in it**:
//!
//! - every message the car's DBC set names, on the bus the set gives it (read here from the set itself);
//! - every message read from its raw bytes without the DBC set: one line in [`RAW`], its ids taken from the reader's
//!   own table, never written here a second time.
//!
//! A test feeds every message, on every bus, to decoding with and without the list and compares: a reader added
//! without its line here fails it.

use std::collections::BTreeSet;

/// The bus a message read from raw bytes is read on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum On {
    /// The car's bus of that DBC name, wherever the log's bus map has it.
    Bus(&'static str),
    /// Any interface.
    AnyBus,
    /// The interfaces the firmware fingerprints are read on ([`crate::firmware::vehicle_buses`]).
    Firmware,
    /// The interfaces the log's sidecar calls internal ([`dbc::internal_buses`]).
    Internal,
}

/// Something that reads messages from their raw bytes.
pub struct RawRead {
    /// What reads them, in words.
    pub what: &'static str,
    /// The messages and where they are read, from the reader's own table.
    pub ids: fn() -> Vec<(u32, On)>,
    /// Only for cars of this set (`None`: for every car).
    pub profile: Option<dbc::Profile>,
}

/// Everything that reads messages from their raw bytes. **Code that starts to read another message adds its line
/// here** (see the module docs).
pub static RAW: &[RawRead] = &[
    RawRead {
        what: "the thermal readings",
        ids: || crate::thermal::thermal_buses().into_iter().map(|(id, bus)| (id, On::Bus(bus))).collect(),
        profile: Some(dbc::Profile::Tesla3Y),
    },
    RawRead {
        what: "the 12 V battery's cells",
        ids: || crate::lv_cells::LV_IDS.iter().map(|&id| (id, On::Bus(crate::lv_cells::LV_BUS))).collect(),
        profile: Some(dbc::Profile::Tesla3Y),
    },
    RawRead {
        what: "the VIN",
        ids: || vec![(crate::vin::VIN_3Y, On::AnyBus), (crate::vin::VIN_LEGACY, On::AnyBus)],
        profile: None,
    },
    RawRead {
        what: "the firmware fingerprints",
        ids: || dbc::firmware::MODULES.iter().map(|m| (m.can_id, On::Firmware)).collect(),
        profile: None,
    },
    RawRead {
        what: "the Screenmate's own position",
        ids: || vec![(dbc::INTERNAL_MESSAGE, On::Internal)],
        profile: None,
    },
];

/// One bit for each 11-bit id.
type Ids = [u64; 32];

fn set(ids: &mut Ids, id: u32) {
    if id < 0x800 {
        ids[(id >> 6) as usize] |= 1 << (id & 63);
    }
}

fn has(ids: &Ids, id: u32) -> bool {
    id < 0x800 && (ids[(id >> 6) as usize] >> (id & 63)) & 1 == 1
}

/// What one log's frames are read for: the car's DBC set and the log's own bus map together.
#[derive(Debug, Clone)]
pub struct Identified {
    /// The interfaces something is read on, each with its messages.
    by_bus: Vec<(u8, Ids)>,
    /// What is read on any interface.
    other: Ids,
}

impl Identified {
    /// For a log with this sidecar, of a car of this set.
    pub fn new(profile: dbc::Profile, side: &serde_json::Value) -> Identified {
        let map = dbc::bus_map(side, profile);
        let internal = dbc::internal_buses(side);
        let firmware = crate::firmware::vehicle_buses(&map);
        let mut out = Identified { by_bus: Vec::new(), other: [0; 32] };
        for (iface, bus) in &map {
            let Some(n) = number(iface) else { continue };
            for m in profile.dbc().messages.values().filter(|m| &m.bus == bus) {
                set(out.on(n), m.id);
            }
        }
        for r in RAW.iter().filter(|r| r.profile.is_none_or(|p| p == profile)) {
            for (id, on) in (r.ids)() {
                match on {
                    On::Bus(want) => {
                        for n in map.iter().filter(|(_, b)| b.as_str() == want).filter_map(|(i, _)| number(i)) {
                            set(out.on(n), id);
                        }
                    }
                    On::AnyBus => set(&mut out.other, id),
                    On::Firmware => firmware.iter().for_each(|&n| set(out.on(n), id)),
                    On::Internal => internal.iter().filter_map(|i| number(i)).for_each(|n| set(out.on(n), id)),
                }
            }
        }
        out
    }

    fn on(&mut self, bus: u8) -> &mut Ids {
        let i = self.by_bus.iter().position(|(b, _)| *b == bus).unwrap_or_else(|| {
            self.by_bus.push((bus, [0; 32]));
            self.by_bus.len() - 1
        });
        &mut self.by_bus[i].1
    }

    /// Whether something reads this frame. (By its number alone: an extended one of the same number counts too, as it
    /// does for the DBC decoder.)
    pub fn keeps(&self, f: &logfmt::Frame) -> bool {
        self.keeps_id(f.bus, f.id)
    }

    /// [`Identified::keeps`] of any frame with this id on this interface.
    pub fn keeps_id(&self, bus: u8, id: u32) -> bool {
        has(&self.other, id) || self.by_bus.iter().any(|(b, ids)| *b == bus && has(ids, id))
    }
}

/// The number of an interface written as the bridge writes it (`can0`).
fn number(iface: &str) -> Option<u8> {
    let n = iface.strip_prefix("can")?.parse::<u8>().ok()?;
    (format!("can{n}") == iface).then_some(n)
}

/// What a car's logs are trimmed to, as text (a line `<bus> <id>` for each message, sorted): what its short name in a
/// trimmed log's note is made from. The same for every log of the set, whatever its bus map.
pub fn set_text(profile: dbc::Profile) -> String {
    let mut lines: BTreeSet<String> =
        profile.dbc().messages.values().map(|m| format!("{} {:03X}", m.bus, m.id)).collect();
    for r in RAW.iter().filter(|r| r.profile.is_none_or(|p| p == profile)) {
        for (id, on) in (r.ids)() {
            let bus = match on {
                On::Bus(b) => b,
                On::AnyBus => "any",
                On::Firmware => "firmware",
                On::Internal => "internal",
            };
            lines.insert(format!("{bus} {id:03X}"));
        }
    }
    let mut out = String::new();
    for l in lines {
        out.push_str(&l);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]
    use super::*;
    use crate::{FactsCollector, FirmwareCollector, LogFacts, SampleBuilder, SampleParams};
    use dbc::Profile;
    use serde_json::{Value, json};

    fn maps() -> Vec<Value> {
        vec![
            json!({}),
            json!({ "bus": { "can0": "vehicle", "can1": "chassis" } }),
            json!({ "bus": { "can0": "chassis", "can1": "vehicle" } }),
            json!({ "bus": { "can0": "vehicle", "can1": "chassis", "can3": "screenmate internal" } }),
            json!({ "bus": { "can0": "powertrain", "can1": "chassis", "can2": "party" } }),
            json!({ "bus": { "can0": "chassis" } }),
        ]
    }

    /// Every message on four interfaces over some seconds: with made-up bytes on 32 pages, then with bytes that stay the
    /// same on a few pages, so a value that must be repeated is. And two made-up VINs.
    fn frames() -> Vec<logfmt::Frame> {
        let mut out = Vec::new();
        let mut t = 1_767_225_600_000_000u64;
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for (round, pages) in [32u8, 8, 8].into_iter().enumerate() {
            for bus in 0..4u8 {
                for id in 0..0x800u32 {
                    for first in 0..pages {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let bytes = if round == 0 { x } else { 0x1122_3344_5566_7788 ^ (u64::from(id) << 8) };
                        let mut data = [0u8; 64];
                        data[..8].copy_from_slice(&bytes.to_le_bytes());
                        data[0] = first;
                        t += 97;
                        out.push(logfmt::Frame { time_us: t, bus, id, extended: false, len: 8, data });
                    }
                }
            }
        }
        // a made-up VIN on an interface no bus map names
        for (id, pages) in [
            (crate::vin::VIN_3Y, [*b"\x10\0\0\0\0XP7", *b"\x11YGCEK0R", *b"\x12B000042"]),
            (crate::vin::VIN_LEGACY, [*b"\x005YJSA1E", *b"\x0126PF000", *b"\x02007\0\0\0\0"]),
        ] {
            for p in pages {
                t += 7;
                let mut data = [0u8; 64];
                data[..8].copy_from_slice(&p);
                out.push(logfmt::Frame { time_us: t, bus: 3, id, extended: false, len: 8, data });
            }
        }
        out
    }

    /// What decoding makes of the frames, every one of them handed to every reader (`all`), or by the list as
    /// [`crate::read_log`] does.
    fn read(profile: Profile, side: &Value, frames: &[logfmt::Frame], all: bool) -> impl PartialEq + std::fmt::Debug {
        let identified = Identified::new(profile, side);
        let mut decoder = dbc::Decoder::new(profile, side);
        let mut builder = SampleBuilder::new(profile, SampleParams::default());
        let mut facts = FactsCollector::new(LogFacts::from_sidecar(side));
        let mut firmware = FirmwareCollector::on_buses(crate::firmware::vehicle_buses(decoder.buses()));
        for f in frames {
            facts.line(&logfmt::Line::Frame(f.clone()));
            if !all && !identified.keeps(f) {
                builder.second(f.time_us);
                continue;
            }
            builder.feed(&mut decoder, f);
            firmware.frame(f);
        }
        let gps = builder.used_internal_gps();
        let (samples, vin) = builder.finish();
        (samples, vin, facts.finish(), firmware.finish(), gps)
    }

    #[test]
    fn whatever_reads_a_frame_is_in_the_list() {
        let frames = frames();
        for profile in [Profile::Tesla3Y, Profile::TeslaSxLegacy] {
            for side in maps() {
                let (whole, by_list) = (read(profile, &side, &frames, true), read(profile, &side, &frames, false));
                assert!(
                    whole == by_list,
                    "{} with {side}: something reads a message that is not in timeline/src/identified.rs: add its \
                     line to RAW there, or a trimmed log loses it for good",
                    profile.name()
                );
            }
        }
    }

    #[test]
    fn every_message_of_the_sets_fits_the_list_and_every_wanted_signal_is_on_one() {
        for profile in [Profile::Tesla3Y, Profile::TeslaSxLegacy] {
            let text = set_text(profile);
            for m in profile.dbc().messages.values() {
                assert!(m.id < 0x800, "{} {:X}: the list holds 11-bit ids", profile.name(), m.id);
                assert!(text.lines().any(|l| l == format!("{} {:03X}", m.bus, m.id)));
            }
        }
        // (a signal decoding wants is one of the set's, so its message is in the list on its bus)
        let map = json!({ "bus": { "can0": "vehicle", "can1": "chassis", "can2": "powertrain", "can4": "party" } });
        for profile in [Profile::Tesla3Y, Profile::TeslaSxLegacy] {
            let list = Identified::new(profile, &map);
            for m in profile.dbc().messages.values() {
                let bus = match m.bus.as_str() {
                    "VehicleBus" => 0,
                    "ChassisBus" => 1,
                    "PowertrainBus" => 2,
                    "PartyBus" => 4,
                    _ => continue,
                };
                for s in m.signals.iter().filter(|s| crate::signals::WANTED.iter().any(|w| w.1 == s.series)) {
                    let f = logfmt::Frame { time_us: 0, bus, id: m.id, extended: false, len: 8, data: [0; 64] };
                    assert!(list.keeps(&f), "{} {}", profile.name(), s.series);
                }
            }
        }
        assert_ne!(set_text(Profile::Tesla3Y), set_text(Profile::TeslaSxLegacy));
    }

    #[test]
    fn a_message_counts_only_on_its_bus() {
        let side = json!({ "bus": { "can0": "vehicle", "can1": "chassis", "can3": "internal" } });
        let l = Identified::new(Profile::Tesla3Y, &side);
        let on =
            |bus: u8, id: u32| l.keeps(&logfmt::Frame { time_us: 0, bus, id, extended: false, len: 8, data: [0; 64] });
        // the speed is the vehicle bus's; the Screenmate's position is read on the internal bus only (and where the
        // set has it); the VIN on any
        assert!(on(0, 0x257) && !on(1, 0x257) && !on(3, 0x257));
        assert!(on(3, dbc::INTERNAL_MESSAGE));
        assert!((0..8).all(|b| on(b, crate::vin::VIN_3Y) && on(b, crate::vin::VIN_LEGACY)));
        // no DBC set names 0x677, the raw reader does
        assert!(on(0, 0x677) && !on(1, 0x677));
        assert!(!on(0, 0x7FE) || Profile::Tesla3Y.dbc().messages.contains_key(&0x7FE));
        assert!(!on(0, 0x801) && !on(0, 0x1FFF_FFFF));
    }
}
