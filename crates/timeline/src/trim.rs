//! A CAN log cut down to the messages Sentry Mate can identify ([`crate::identified`]), for a log older than the
//! server's setting says.
//!
//! The trimmed log is an ordinary log of the same format: the lines kept are the original's, byte for byte and in
//! their order. Besides the identified frames it keeps whatever else decoding goes by: every line that is no frame,
//! the frames that begin another second (a second with frames is a sample), the first frame of each interface, the
//! first after a recording pause, and the earliest and the latest. So everything worked out from it is what the
//! original gave, and [`trim`] proves that on the finished file before it hands it over: what does not come out the
//! same is left whole.
//!
//! The frames taken out are gone for good once the caller puts the trimmed log in the original's place.

use crate::identified::Identified;
use crate::read::read_log_with;
use crate::sample::SampleParams;
use logfmt::{Format, Limits, Line};
use model::gps::GpsLayout;
use serde_json::Value;

/// The most text a trimmed log may hold. (The bridge closes a log at 48 MB.)
const MAX_TEXT: usize = 256 << 20;
/// A trimmed log over this much of the original (percent) is not worth giving up the original for.
const WORTH_PCT: u64 = 95;

/// Why a log is left whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whole {
    /// It does not read to its end.
    Unreadable,
    /// It has lines too long to be read.
    LongLines,
    /// A frame came on an interface the sidecar's bus map does not name: which message it is can't be said.
    BusUnknown,
    TooLarge,
    /// Trimmed, it would hardly be smaller.
    NotWorth,
    /// The trimmed log did not give the same as the original (what differed).
    NotSame(&'static str),
}

impl Whole {
    /// The word it is noted and counted under.
    pub fn word(self) -> &'static str {
        match self {
            Whole::Unreadable | Whole::LongLines => "unreadable",
            Whole::BusUnknown => "bus_unknown",
            Whole::TooLarge => "too_large",
            Whole::NotWorth => "not_worth",
            Whole::NotSame(_) => "not_same",
        }
    }
}

/// A log trimmed and proved.
#[derive(Debug)]
pub struct Trimmed {
    /// The `.log.xz`.
    pub xz: Vec<u8>,
    pub frames_before: u64,
    pub frames_after: u64,
}

/// Trims a `.log.xz` (either format) with its sidecar, as a car of this set with this layout of the Screenmate's own
/// position is decoded. `Err`: it is left whole, and why.
pub fn trim(
    xz: &[u8],
    side: &Value,
    profile: dbc::Profile,
    params: SampleParams,
    gps: Option<GpsLayout>,
) -> Result<Trimmed, Whole> {
    let identified = Identified::new(profile, side);
    // first: does it read whole, is every interface named, and which frames are the earliest and the latest
    let named = dbc::named_buses(side);
    let mut bus_ok = [None::<bool>; 256];
    let (mut frames, mut unnamed) = (0u64, false);
    let (mut lowest, mut highest) = (None::<(u64, u64)>, None::<(u64, u64)>);
    let s = logfmt::read_lines(xz, Limits::default(), |l| {
        let Line::Frame(f) = l else { return };
        let known = *bus_ok[usize::from(f.bus)].get_or_insert_with(|| named.contains(&format!("can{}", f.bus)));
        unnamed |= !known;
        let ms = f.time_us / 1000;
        if lowest.is_none_or(|(m, _)| ms < m) {
            lowest = Some((ms, frames));
        }
        if highest.is_none_or(|(m, _)| ms > m) {
            highest = Some((ms, frames));
        }
        frames += 1;
    })
    .map_err(|_| Whole::Unreadable)?;
    if s.truncated {
        return Err(Whole::Unreadable);
    }
    if s.skipped_long_lines > 0 {
        return Err(Whole::LongLines);
    }
    if unnamed {
        return Err(Whole::BusUnknown);
    }
    let edges = [lowest.map(|e| e.1), highest.map(|e| e.1)];

    // then: the lines kept, as they are
    let mut text: Vec<u8> = Vec::new();
    let (mut n, mut kept) = (0u64, 0u64);
    let mut second = None::<u64>;
    let mut seen = [false; 256];
    let mut after_pause = false;
    let mut too_large = false;
    logfmt::read_log(xz, Limits::default(), |l| {
        let keep = match Line::parse(l) {
            Line::Frame(f) => {
                let sec = f.time_us / 1_000_000;
                let keep = identified.keeps(&f)
                    // the first frame, and each that comes in another second than the one before it
                    || second != Some(sec)
                    || !seen[usize::from(f.bus)]
                    || after_pause
                    || edges.contains(&Some(n));
                second = Some(sec);
                seen[usize::from(f.bus)] = true;
                after_pause = false;
                n += 1;
                kept += u64::from(keep);
                keep
            }
            other => {
                after_pause |= matches!(other, Line::NotRecorded { .. });
                true
            }
        };
        if keep && !too_large {
            if text.len() + l.len() + 1 > MAX_TEXT {
                too_large = true;
            } else {
                text.extend_from_slice(l);
                text.push(b'\n');
            }
        }
    })
    .map_err(|_| Whole::Unreadable)?;
    if too_large {
        return Err(Whole::TooLarge);
    }
    if kept == frames {
        return Err(Whole::NotWorth);
    }
    let body = match s.format {
        Format::Candump => text,
        Format::Columns => logfmt::columns::encode(lines(&text)),
    };
    let new = logfmt::pack(&body, 6).map_err(|_| Whole::NotSame("it was not packed"))?;
    drop(body);
    if new.len() as u64 * 100 > xz.len() as u64 * WORTH_PCT {
        return Err(Whole::NotWorth);
    }
    prove(xz, &new, s.format, &identified)?;
    for layout in [None, gps].into_iter().take(if gps.is_some() { 2 } else { 1 }) {
        let was = read_log_with(xz, side, profile, params, layout).map_err(|_| Whole::Unreadable)?;
        let is = read_log_with(&new, side, profile, params, layout).map_err(|_| Whole::NotSame("it does not read"))?;
        if was != is {
            return Err(Whole::NotSame("what is worked out from it"));
        }
    }
    Ok(Trimmed { xz: new, frames_before: frames, frames_after: kept })
}

/// The lines of candump text, each without its LF.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.strip_suffix(b"\n").map(|t| t.split(|&c| c == b'\n')).into_iter().flatten()
}

/// Whether the finished file holds the original's lines, byte for byte and in order, but for frames nothing reads.
fn prove(old: &[u8], new: &[u8], format: Format, identified: &Identified) -> Result<(), Whole> {
    let (text, s) = logfmt::to_candump(new, Limits::default()).map_err(|_| Whole::NotSame("it does not read"))?;
    if s.format != format || s.truncated || s.skipped_long_lines > 0 {
        return Err(Whole::NotSame("it does not read whole"));
    }
    let mut next = lines(&text).peekable();
    let mut lost = false;
    let read = logfmt::read_log(old, Limits::default(), |l| {
        if next.next_if(|n| *n == l).is_none() {
            lost |= !matches!(Line::parse(l), Line::Frame(f) if !identified.keeps(&f));
        }
    })
    .map_err(|_| Whole::Unreadable)?;
    if read.truncated {
        return Err(Whole::Unreadable);
    }
    if lost {
        return Err(Whole::NotSame("a line it had to keep is missing"));
    }
    if next.next().is_some() {
        return Err(Whole::NotSame("it holds a line the log never had"));
    }
    Ok(())
}
