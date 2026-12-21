//! How a trimmed log is stored: the note of what it was, then the trimmed `.log.xz`.
//!
//! ```text
//! "SMTRIM1\n" | the note's length u32 (little-endian, at most 4096) | the note (JSON) | the trimmed .log.xz
//! ```
//!
//! The note goes with the bytes, so whatever carries them (a day pack, an export, a move, a restore) carries it too,
//! and a log and its note are always changed in one step. The store takes it off whenever a log is read, and answers
//! the original's SHA-256 and length when it is asked for a log's: what the bridge signed and the server checked when
//! the log came was the original, which every later check goes on comparing.
//!
//! Only the server writes this form ([`crate::Store::trim_loose`], [`crate::Store::trim_pack`]). An xz file starts with
//! other bytes, and an upload that starts with these is refused, so nothing sent here can pass itself off as a log the
//! server trimmed. What is in storage is sealed with the vault, so nothing can be put there either.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// The first bytes of a trimmed log as it is stored.
pub(crate) const MAGIC: &[u8; 8] = b"SMTRIM1\n";
/// The most a note takes.
const MAX_NOTE: usize = 4096;
/// The most of a file's start that holds its note.
pub(crate) const HEAD: usize = MAGIC.len() + 4 + MAX_NOTE;

/// What a trimmed log says of itself: what it was, when it was trimmed, and to what.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrimNote {
    /// The original's SHA-256 and length, as it was uploaded (and, when it was signed, as it was signed).
    pub sha256: String,
    pub length: u64,
    /// The trimmed `.log.xz`'s own.
    pub trimmed_sha256: String,
    pub trimmed_length: u64,
    pub trimmed_ms: u64,
    /// The DBC set the car's logs were decoded with then.
    pub profile: String,
    /// Which messages were kept: the start of the SHA-256 of the list.
    pub set: String,
    pub frames_before: u64,
    pub frames_after: u64,
}

/// A trimmed log as it is stored.
pub(crate) fn wrap(note: &TrimNote, xz: &[u8]) -> std::io::Result<Zeroizing<Vec<u8>>> {
    let json = serde_json::to_vec(note)?;
    if json.len() > MAX_NOTE {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "a trimmed log's note is too long"));
    }
    let mut out = Zeroizing::new(Vec::with_capacity(MAGIC.len() + 4 + json.len() + xz.len()));
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(xz);
    Ok(out)
}

/// The note at the start of a stored log's bytes (its first [`HEAD`] are enough), and where the `.log.xz` starts.
/// `Ok(None)`: the log is as it was uploaded.
pub(crate) fn note_of(b: &[u8]) -> Result<Option<(TrimNote, usize)>, String> {
    let Some(rest) = b.strip_prefix(MAGIC) else { return Ok(None) };
    let bad = || "a trimmed log's note doesn't read".to_string();
    let (len, rest) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
    let len = u32::from_le_bytes(*len) as usize;
    if len > MAX_NOTE {
        return Err(bad());
    }
    let note = serde_json::from_slice(rest.get(..len).ok_or_else(bad)?).map_err(|_| bad())?;
    Ok(Some((note, MAGIC.len() + 4 + len)))
}

/// A stored log's bytes with the note taken off.
pub(crate) fn unwrapped(mut b: Zeroizing<Vec<u8>>) -> Result<Zeroizing<Vec<u8>>, String> {
    if let Some((_, at)) = note_of(&b)? {
        b.drain(..at);
    }
    Ok(b)
}

/// The original's SHA-256 and length, for a trimmed log's whole bytes: only when the trimmed log is the one the note
/// was written for.
pub(crate) fn original(b: &[u8]) -> Result<(String, u64), String> {
    let (note, at) = note_of(b)?.ok_or_else(|| "not a trimmed log".to_string())?;
    let xz = &b[at..];
    if xz.len() as u64 != note.trimmed_length || hex::encode(Sha256::digest(xz)) != note.trimmed_sha256 {
        return Err("a trimmed log differs from its note".into());
    }
    Ok((note.sha256, note.length))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn note(xz: &[u8]) -> TrimNote {
        TrimNote {
            sha256: "ab".repeat(32),
            length: 1234,
            trimmed_sha256: hex::encode(Sha256::digest(xz)),
            trimmed_length: xz.len() as u64,
            trimmed_ms: 1_795_478_400_000,
            profile: "tesla-3y".into(),
            set: "0011223344556677".into(),
            frames_before: 100,
            frames_after: 40,
        }
    }

    #[test]
    fn the_note_comes_back_and_comes_off() {
        let xz = [0xfd, b'7', b'z', 1, 2, 3];
        let (n, b) = (note(&xz), wrap(&note(&xz), &xz).unwrap());
        let (got, at) = note_of(&b).unwrap().unwrap();
        assert_eq!((got, &b[at..]), (n.clone(), &xz[..]));
        assert!(at <= HEAD);
        assert_eq!(original(&b).unwrap(), (n.sha256, 1234));
        assert_eq!(unwrapped(b.clone()).unwrap().as_slice(), &xz);
        // a log as uploaded has none
        assert!(note_of(&xz).unwrap().is_none() && note_of(b"").unwrap().is_none());
        assert_eq!(unwrapped(Zeroizing::new(xz.to_vec())).unwrap().as_slice(), &xz);
        // cut short, or with other bytes in it, it is no log of the server's
        for cut in [8, 11, 12, at - 1] {
            assert!(note_of(&b[..cut]).is_err(), "cut at {cut}");
        }
        let mut other = b.clone();
        *other.last_mut().unwrap() ^= 1;
        assert!(original(&other).is_err());
        let mut long = b.clone();
        long[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(note_of(&long).is_err());
    }
}
