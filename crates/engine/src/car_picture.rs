//! A car's top-down picture: what the server accepts, how it is cleaned and how the crop box is judged.
//!
//! The browser re-encodes every picture before sending it (which drops its EXIF and every other tag), but the server
//! never trusts that: [`clean`] reads the type from the first bytes alone (PNG, JPEG or WebP), walks the file's
//! chunks or segments, refuses what is cut short, animated or the wrong size, and writes the file again with only
//! what draws the picture. What is dropped: every PNG chunk but `IHDR`, `PLTE`, `tRNS`, `gAMA`, `cHRM`, `sRGB`,
//! `IDAT` and `IEND` (so `eXIf`, `tEXt`, `iTXt`, `zTXt`, `tIME`, `iCCP`, `pHYs` go); every JPEG segment but the
//! frame, the tables, the restart interval, the scans, a JFIF `APP0` and an Adobe `APP14` (each written again as its
//! fixed bytes only, the JFIF one with no thumbnail; so the EXIF, XMP and ICC segments, comments and anything after
//! the end of the image go); and every WebP chunk but `VP8X` (its ten fixed bytes only), `ALPH`, `VP8 ` and `VP8L`
//! (so `EXIF`, `XMP ` and `ICCP` go, and the flags that said they were there). No crate is used: the
//! three walkers are a few lines each, and the PNG chunks' checksums are checked with a small CRC-32.
//!
//! The crop box ([`Crop`]) says which part of the picture the car's drawing on Settings: Cars (viewBox 0 0 260 560, so
//! 13 wide to 28 high) shows, as fractions of the picture; the same rules are kept in the mock server and the page
//! (`pages/car-picture-math.js`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The shortest side a picture may have, in pixels.
pub const MIN_SIDE: u32 = 64;
/// The longest side, in pixels.
pub const MAX_SIDE: u32 = 4096;
/// The most pixels a picture may have (width times height).
pub const MAX_PIXELS: u64 = 16_000_000;
/// The drawing's shape: width over height (viewBox `0 0 260 560`).
pub const ASPECT: f64 = 13.0 / 28.0;
/// How far a crop box's shape may differ from [`ASPECT`], as a fraction of it.
pub const ASPECT_SLACK: f64 = 0.02;
/// The longest a picture may be over its width (or the reverse): a box in the drawing's shape that holds a picture
/// this thin is still within the crop's limits.
pub const MAX_RATIO: u32 = 6;

/// The kind of file a picture is kept as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Png,
    Jpeg,
    Webp,
}

impl Kind {
    /// The kind the first bytes say (never what a client called it), `None` for any other file.
    pub fn of(b: &[u8]) -> Option<Kind> {
        if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
            Some(Kind::Png)
        } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Kind::Jpeg)
        } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
            Some(Kind::Webp)
        } else {
            None
        }
    }

    /// The media type the picture is served as.
    pub fn mime(self) -> &'static str {
        match self {
            Kind::Png => "image/png",
            Kind::Jpeg => "image/jpeg",
            Kind::Webp => "image/webp",
        }
    }

    /// The extension of the (fixed) file name the picture is served under.
    pub fn ext(self) -> &'static str {
        match self {
            Kind::Png => "png",
            Kind::Jpeg => "jpg",
            Kind::Webp => "webp",
        }
    }
}

/// Why a file is not kept: not one of the three kinds (`415`), or one that is, but not as it is (`422`, the reason
/// in words).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    Type,
    Invalid(&'static str),
}

/// A picture as kept: the cleaned file and what it says of its size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clean {
    pub kind: Kind,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

const CUT: Why = Why::Invalid("The file is cut short or damaged.");
const SIZE: Why =
    Why::Invalid("The picture must be 64 to 4096 pixels on each side, and at most 16 million pixels in all.");
const RATIO: Why = Why::Invalid("The picture must not be more than 6 times longer than it is wide, or the reverse.");
const ANIMATED: Why = Why::Invalid("An animated picture is not accepted: send a still one.");

/// Checks a file and writes it again without its metadata (see the module's notes).
pub fn clean(bytes: &[u8]) -> Result<Clean, Why> {
    let kind = Kind::of(bytes).ok_or(Why::Type)?;
    let (width, height, bytes) = match kind {
        Kind::Png => png(bytes)?,
        Kind::Jpeg => jpeg(bytes)?,
        Kind::Webp => webp(bytes)?,
    };
    if !(MIN_SIDE..=MAX_SIDE).contains(&width)
        || !(MIN_SIDE..=MAX_SIDE).contains(&height)
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(SIZE);
    }
    if width.max(height) > MAX_RATIO * width.min(height) {
        return Err(RATIO);
    }
    Ok(Clean { kind, width, height, bytes })
}

/// The etag of a kept picture: `p` and 16 hex digits of the SHA-256 of its cleaned bytes.
pub fn etag(bytes: &[u8]) -> String {
    format!("p{}", hex::encode(&Sha256::digest(bytes)[..8]))
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be16(b: &[u8]) -> u32 {
    u32::from(u16::from_be_bytes([b[0], b[1]]))
}

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le24(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], 0])
}

fn le16(b: &[u8]) -> u32 {
    u32::from(u16::from_le_bytes([b[0], b[1]]))
}

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        t[n] = c;
        n += 1;
    }
    t
}

static CRC: [u32; 256] = crc_table();

/// The CRC-32 of PNG chunks (their type and data).
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &x in data {
        c = CRC[((c ^ u32::from(x)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

/// PNG: the chunks are walked and their checksums checked; the kept ones are copied as they are.
fn png(b: &[u8]) -> Result<(u32, u32, Vec<u8>), Why> {
    let mut out = Vec::with_capacity(b.len());
    out.extend_from_slice(&b[..8]);
    let mut at = 8usize;
    let mut dims = None;
    let (mut data_seen, mut ended) = (false, false);
    while at < b.len() {
        if b.len() - at < 12 {
            return Err(CUT);
        }
        let len = be32(&b[at..]) as usize;
        let kind = &b[at + 4..at + 8];
        let end = at.checked_add(12).and_then(|n| n.checked_add(len)).ok_or(CUT)?;
        if end > b.len() {
            return Err(CUT);
        }
        let data = &b[at + 8..at + 8 + len];
        if crc32(&b[at + 4..at + 8 + len]) != be32(&b[at + 8 + len..]) {
            return Err(CUT);
        }
        // the header comes first, and once
        if (dims.is_none()) != (kind == b"IHDR") {
            return Err(CUT);
        }
        match kind {
            b"IHDR" => {
                if len != 13 {
                    return Err(CUT);
                }
                dims = Some((be32(data), be32(&data[4..])));
                out.extend_from_slice(&b[at..end]);
            }
            b"acTL" | b"fcTL" | b"fdAT" => return Err(ANIMATED),
            b"PLTE" | b"tRNS" | b"gAMA" | b"cHRM" | b"sRGB" => out.extend_from_slice(&b[at..end]),
            b"IDAT" => {
                data_seen = true;
                out.extend_from_slice(&b[at..end]);
            }
            b"IEND" => {
                out.extend_from_slice(&b[at..end]);
                ended = true;
                break;
            }
            _ => {}
        }
        at = end;
    }
    match dims {
        Some((w, h)) if ended && data_seen => Ok((w, h, out)),
        _ => Err(CUT),
    }
}

/// JPEG: the segments are walked, the scans' entropy-coded data is copied as it is, and everything after the end of
/// the image is left out. Only baseline, extended and progressive frames are accepted.
fn jpeg(b: &[u8]) -> Result<(u32, u32, Vec<u8>), Why> {
    let mut out = vec![0xFF, 0xD8];
    let mut at = 2usize;
    let mut dims = None;
    let mut scans = 0usize;
    loop {
        // a marker: 0xFF (any number of them as fill), then its code
        if b.get(at) != Some(&0xFF) {
            return Err(CUT);
        }
        while b.get(at) == Some(&0xFF) {
            at += 1;
        }
        let m = *b.get(at).ok_or(CUT)?;
        at += 1;
        match m {
            0xD9 => {
                if dims.is_none() || scans == 0 {
                    return Err(Why::Invalid("The picture has no image in it."));
                }
                out.extend_from_slice(&[0xFF, 0xD9]);
                break;
            }
            // a marker with no length, outside an image's data: not a file we read
            0x00 | 0x01 | 0xD0..=0xD8 => return Err(CUT),
            _ => {}
        }
        if b.len() < at + 2 {
            return Err(CUT);
        }
        let len = be16(&b[at..]) as usize;
        if len < 2 {
            return Err(CUT);
        }
        let end = at + len;
        if end > b.len() {
            return Err(CUT);
        }
        let seg = &b[at + 2..end];
        // a kept APP0 or APP14 is written again as its fixed part only (the rest of the segment is where a JFIF
        // thumbnail, or anything else put there, would ride along)
        let mut fixed: Option<Vec<u8>> = None;
        let keep = match m {
            0xC0..=0xC2 => {
                // one frame header only: a decoder sets the image up from the first one, so a second (after or
                // before a scan) would let the size that was checked differ from the size that is drawn
                if seg.len() < 6 || dims.is_some() {
                    return Err(CUT);
                }
                dims = Some((be16(&seg[3..]), be16(&seg[1..])));
                true
            }
            0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                return Err(Why::Invalid("This kind of JPEG is not accepted: send a baseline or progressive one."));
            }
            0xC4 | 0xDB | 0xDD | 0xDA => true,
            0xE0 if seg.len() >= 14 && seg.starts_with(b"JFIF\0") => {
                // "JFIF\0", version, units, densities, then no thumbnail (a segment too short for these is dropped)
                let mut d = seg[..12].to_vec();
                d.extend_from_slice(&[0, 0]);
                fixed = Some(d);
                true
            }
            0xEE if seg.len() >= 12 && seg.starts_with(b"Adobe") => {
                // "Adobe", version, two flags words, the colour transform
                fixed = Some(seg[..12].to_vec());
                true
            }
            _ => false,
        };
        if let Some(d) = fixed {
            out.extend_from_slice(&[0xFF, m]);
            out.extend_from_slice(&((d.len() + 2) as u16).to_be_bytes());
            out.extend_from_slice(&d);
        } else if keep {
            out.extend_from_slice(&[0xFF, m]);
            out.extend_from_slice(&b[at..end]);
        }
        at = end;
        if m == 0xDA {
            if dims.is_none() {
                return Err(Why::Invalid("The picture has no frame header."));
            }
            scans += 1;
            // the scan's entropy-coded data: up to the next marker that is not a stuffed byte or a restart
            let start = at;
            loop {
                let Some(i) = b[at..].iter().position(|x| *x == 0xFF) else { return Err(CUT) };
                at += i;
                match b.get(at + 1) {
                    None => return Err(CUT),
                    Some(0x00 | 0xD0..=0xD7) => at += 2,
                    Some(0xFF) => at += 1,
                    Some(_) => break,
                }
            }
            out.extend_from_slice(&b[start..at]);
        }
    }
    match dims {
        Some((w, h)) => Ok((w, h, out)),
        None => Err(CUT),
    }
}

/// One RIFF chunk written out: its name, its size and data, and a pad byte when the size is odd.
fn riff_chunk(out: &mut Vec<u8>, name: &[u8], data: &[u8]) {
    out.extend_from_slice(name);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
}

/// WebP: the RIFF chunks are walked; the image's chunks are kept and the file's size and flags written again.
fn webp(b: &[u8]) -> Result<(u32, u32, Vec<u8>), Why> {
    if b.len() < 20 {
        return Err(CUT);
    }
    let riff = le32(&b[4..]) as usize;
    if riff < 12 || riff.checked_add(8).is_none_or(|n| n > b.len()) {
        return Err(CUT);
    }
    let b = &b[..riff + 8];
    let mut at = 12usize;
    let mut canvas: Option<(u32, u32)> = None;
    let mut image: Option<(u32, u32)> = None;
    let mut kept: Vec<(&[u8], Vec<u8>)> = Vec::new();
    while at < b.len() {
        if b.len() - at < 8 {
            return Err(CUT);
        }
        let name = &b[at..at + 4];
        let size = le32(&b[at + 4..]) as usize;
        let end = at.checked_add(8).and_then(|n| n.checked_add(size)).ok_or(CUT)?;
        let next = end + (size & 1);
        if next > b.len() {
            return Err(CUT);
        }
        let data = &b[at + 8..end];
        match name {
            b"ANIM" | b"ANMF" => return Err(ANIMATED),
            b"VP8X" => {
                if !kept.is_empty() || data.len() < 10 {
                    return Err(CUT);
                }
                if data[0] & 0x02 != 0 {
                    return Err(ANIMATED);
                }
                canvas = Some((le24(&data[4..]) + 1, le24(&data[7..]) + 1));
                // the ten fixed bytes only: whatever follows them is not part of the format
                let mut d = data[..10].to_vec();
                // no ICC profile, EXIF or XMP any more
                d[0] &= !(0x20 | 0x08 | 0x04);
                kept.push((name, d));
            }
            b"ALPH" if canvas.is_some() => kept.push((name, data.to_vec())),
            b"VP8 " => {
                if image.is_some() || data.len() < 10 || data[3..6] != [0x9D, 0x01, 0x2A] {
                    return Err(CUT);
                }
                image = Some((le16(&data[6..]) & 0x3FFF, le16(&data[8..]) & 0x3FFF));
                kept.push((name, data.to_vec()));
            }
            b"VP8L" => {
                if image.is_some() || data.len() < 5 || data[0] != 0x2F {
                    return Err(CUT);
                }
                let bits = le32(&data[1..]);
                image = Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1));
                kept.push((name, data.to_vec()));
            }
            _ => {}
        }
        at = next;
    }
    let (w, h) = image.ok_or(CUT)?;
    if canvas.is_some_and(|c| c != (w, h)) {
        return Err(CUT);
    }
    let mut body = b"WEBP".to_vec();
    for (name, data) in &kept {
        riff_chunk(&mut body, name, data);
    }
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok((w, h, out))
}

/// The part of a picture the drawing shows, in fractions of the picture (`x`, `y`: its top left corner, `w`, `h`: its
/// size). It may reach past the picture's edges (that part is transparent).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Crop {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Crop {
    /// The 13:28 box that holds the whole picture, centred on it.
    pub fn fit(width: u32, height: u32) -> Crop {
        let r = f64::from(width) / f64::from(height);
        if r >= ASPECT {
            // wider than the drawing: as wide as the picture, taller
            let h = r / ASPECT;
            Crop { x: 0.0, y: (1.0 - h) / 2.0, w: 1.0, h }
        } else {
            let w = ASPECT / r;
            Crop { x: (1.0 - w) / 2.0, y: 0.0, w, h: 1.0 }
        }
    }

    /// `x,y,w,h` as text (the query of `PUT`), four numbers.
    pub fn parse(text: &str) -> Option<Crop> {
        let mut it = text.split(',').map(|p| p.trim().parse::<f64>().ok().filter(|n| n.is_finite()));
        let c = Crop { x: it.next()??, y: it.next()??, w: it.next()??, h: it.next()?? };
        it.next().is_none().then_some(c)
    }

    /// Whether the box is one the drawing can show for a picture of `width` by `height`: finite numbers, a corner
    /// within 16 picture sizes of the picture's, a size of 0.02 to 16 picture sizes, the drawing's shape (13:28, to
    /// 2 %) and some overlap with the picture. `Err`: what is wrong, in words.
    pub fn check(&self, width: u32, height: u32) -> Result<(), &'static str> {
        let all = [self.x, self.y, self.w, self.h];
        if !all.iter().all(|n| n.is_finite()) {
            return Err("x, y, w and h must be numbers.");
        }
        if !(-16.0..=16.0).contains(&self.x) || !(-16.0..=16.0).contains(&self.y) {
            return Err("x and y must be from -16 to 16.");
        }
        if !(self.w > 0.02 && self.w <= 16.0 && self.h > 0.02 && self.h <= 16.0) {
            return Err("w and h must be over 0.02 and at most 16.");
        }
        let shape = (self.w * f64::from(width)) / (self.h * f64::from(height));
        if (shape / ASPECT - 1.0).abs() > ASPECT_SLACK {
            return Err("The box must be 13 wide to 28 high, as the drawing is.");
        }
        if !(self.x < 1.0 && self.x + self.w > 0.0 && self.y < 1.0 && self.y + self.h > 0.0) {
            return Err("The box must cover some of the picture.");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = (data.len() as u32).to_be_bytes().to_vec();
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        c.extend_from_slice(&body);
        c.extend_from_slice(&crc32(&body).to_be_bytes());
        c
    }

    /// A PNG of made-up pixels (its IDAT is not a real stream: the cleaner never inflates), with `extra` chunks
    /// before the pixels.
    fn png_with(w: u32, h: u32, extra: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut ihdr = w.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut f = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        f.extend(chunk(b"IHDR", &ihdr));
        for (k, d) in extra {
            f.extend(chunk(k, d));
        }
        f.extend(chunk(b"IDAT", &[1, 2, 3, 4, 5, 6, 7, 8]));
        f.extend(chunk(b"IEND", &[]));
        f
    }

    fn segment(m: u8, data: &[u8]) -> Vec<u8> {
        let mut s = vec![0xFF, m];
        s.extend_from_slice(&((data.len() + 2) as u16).to_be_bytes());
        s.extend_from_slice(data);
        s
    }

    /// A JPEG of made-up scan data with `extra` segments after the SOI.
    fn jpeg_with(w: u32, h: u32, extra: &[(u8, &[u8])], tail: &[u8]) -> Vec<u8> {
        let mut f = vec![0xFF, 0xD8];
        for (m, d) in extra {
            f.extend(segment(*m, d));
        }
        f.extend(segment(0xDB, &[0; 65]));
        let mut sof = vec![8];
        sof.extend_from_slice(&(h as u16).to_be_bytes());
        sof.extend_from_slice(&(w as u16).to_be_bytes());
        sof.extend_from_slice(&[1, 1, 0x11, 0]);
        f.extend(segment(0xC0, &sof));
        f.extend(segment(0xC4, &[0; 20]));
        f.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
        // entropy data with a stuffed 0xFF and a restart marker in it
        f.extend_from_slice(&[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]);
        f.extend_from_slice(&[0xFF, 0xD9]);
        f.extend_from_slice(tail);
        f
    }

    fn riff(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (n, d) in chunks {
            riff_chunk(&mut body, *n, d);
        }
        let mut f = b"RIFF".to_vec();
        f.extend_from_slice(&(body.len() as u32).to_le_bytes());
        f.extend(body);
        f
    }

    fn vp8(w: u32, h: u32) -> Vec<u8> {
        let mut d = vec![0x10, 0x02, 0x00, 0x9D, 0x01, 0x2A];
        d.extend_from_slice(&(w as u16).to_le_bytes());
        d.extend_from_slice(&(h as u16).to_le_bytes());
        d.extend_from_slice(&[0; 7]);
        d
    }

    fn vp8l(w: u32, h: u32) -> Vec<u8> {
        let bits = (w - 1) | ((h - 1) << 14);
        let mut d = vec![0x2F];
        d.extend_from_slice(&bits.to_le_bytes());
        d.extend_from_slice(&[0; 5]);
        d
    }

    fn vp8x(flags: u8, w: u32, h: u32) -> Vec<u8> {
        let mut d = vec![flags, 0, 0, 0];
        d.extend_from_slice(&(w - 1).to_le_bytes()[..3]);
        d.extend_from_slice(&(h - 1).to_le_bytes()[..3]);
        d
    }

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn the_checksum_is_the_pngs() {
        // the checksum of every PNG's IEND chunk
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn png_keeps_pixels_drops_text_and_exif() {
        let f = png_with(
            120,
            240,
            &[
                (b"eXIf", b"Exif made-up"),
                (b"tEXt", b"Comment\0made up"),
                (b"iTXt", b"XML:com.example\0\0\0\0\0made up"),
                (b"tIME", &[7, 0xEA, 1, 2, 3, 4, 5]),
                (b"iCCP", b"profile\0\0x"),
                (b"gAMA", &[0, 1, 0x86, 0xA0]),
                (b"sRGB", &[0]),
            ],
        );
        let c = clean(&f).unwrap();
        assert_eq!((c.kind, c.width, c.height), (Kind::Png, 120, 240));
        for gone in [&b"eXIf"[..], b"tEXt", b"iTXt", b"tIME", b"iCCP", b"made up"] {
            assert!(!has(&c.bytes, gone), "{:?} is still there", String::from_utf8_lossy(gone));
        }
        for kept in [&b"IHDR"[..], b"gAMA", b"sRGB", b"IDAT", b"IEND"] {
            assert!(has(&c.bytes, kept), "{:?} is gone", String::from_utf8_lossy(kept));
        }
        assert!(has(&c.bytes, &[1, 2, 3, 4, 5, 6, 7, 8]), "the pixels are as they were");
        // cleaning a clean file changes nothing, and the etag follows the bytes
        assert_eq!(clean(&c.bytes).unwrap().bytes, c.bytes);
        assert_eq!(etag(&c.bytes), etag(&c.bytes.clone()));
        assert_ne!(etag(&c.bytes), etag(&f));
        assert_eq!(etag(&f).len(), 17);
        // a wrong checksum is a damaged file
        let mut bad = f.clone();
        let n = bad.len();
        bad[n - 20] ^= 0xFF;
        assert!(matches!(clean(&bad), Err(Why::Invalid(_))));
    }

    #[test]
    fn png_animated_refused() {
        let f = png_with(100, 100, &[(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0])]);
        assert_eq!(clean(&f), Err(ANIMATED));
    }

    #[test]
    fn jpeg_drops_app1_exif_and_comments() {
        let f = jpeg_with(
            200,
            400,
            &[
                (0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"),
                (0xE1, b"Exif\0\0made-up gps"),
                (0xE1, b"http://ns.example.com/xap/1.0/\0made-up"),
                (0xE2, b"ICC_PROFILE\0made-up"),
                (0xFE, b"made-up comment"),
                (0xED, b"Photoshop 3.0\0made-up"),
            ],
            b"trailing made-up thumbnail bytes",
        );
        let c = clean(&f).unwrap();
        assert_eq!((c.kind, c.width, c.height), (Kind::Jpeg, 200, 400));
        for gone in [&b"Exif"[..], b"made-up", b"ICC_PROFILE", b"Photoshop", b"trailing"] {
            assert!(!has(&c.bytes, gone), "{:?} is still there", String::from_utf8_lossy(gone));
        }
        assert!(has(&c.bytes, b"JFIF\0"));
        // the scan, with its stuffed byte and its restart marker, is as it was; the file ends with the end marker
        assert!(has(&c.bytes, &[0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD0, 0x56]));
        assert_eq!(&c.bytes[c.bytes.len() - 2..], &[0xFF, 0xD9]);
        assert_eq!(clean(&c.bytes).unwrap().bytes, c.bytes);
        // an arithmetic-coded frame is not one a browser reads
        let mut arith = f.clone();
        let sof = arith.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        arith[sof + 1] = 0xC9;
        assert!(matches!(clean(&arith), Err(Why::Invalid(_))));
    }

    #[test]
    fn jpeg_keeps_the_fixed_part_of_app0_and_app14_only() {
        // a JFIF segment with a made-up 4x4 RGB thumbnail, and an Adobe segment with bytes after its twelve
        let mut jfif = b"JFIF\0\x01\x02\x01\0\x48\0\x48\x04\x04".to_vec();
        jfif.extend_from_slice(b"made-up thumbnail pixels, 48 bytes in all.......!");
        let mut adobe = b"Adobe\0\x64\0\0\0\0\x01".to_vec();
        adobe.extend_from_slice(b"made-up trailing bytes");
        let f = jpeg_with(200, 400, &[(0xE0, &jfif), (0xEE, &adobe)], b"");
        let c = clean(&f).unwrap();
        assert!(!has(&c.bytes, b"made-up"), "a tail is still there");
        // the JFIF segment is its 14 bytes with the thumbnail's size set to 0 x 0 (length 16 with its own two bytes)
        let at = c.bytes.windows(5).position(|w| w == b"JFIF\0").unwrap();
        assert_eq!(&c.bytes[at - 4..at + 14], b"\xFF\xE0\0\x10JFIF\0\x01\x02\x01\0\x48\0\x48\0\0");
        // the Adobe one is its twelve, length 14
        let at = c.bytes.windows(5).position(|w| w == b"Adobe").unwrap();
        assert_eq!(&c.bytes[at - 4..at + 12], b"\xFF\xEE\0\x0EAdobe\0\x64\0\0\0\0\x01");
        // still one picture of the same size, and cleaning it again changes nothing
        assert_eq!((c.width, c.height), (200, 400));
        assert_eq!(clean(&c.bytes).unwrap().bytes, c.bytes);
        // a JFIF segment too short to hold its fixed part, and an Adobe one too short for its twelve, are dropped
        let short = jpeg_with(200, 400, &[(0xE0, b"JFIF\0\x01\x02\x01\0\x48\0\x48"), (0xEE, b"Adobe\0\x64\0")], b"");
        let c = clean(&short).unwrap();
        assert!(!has(&c.bytes, b"JFIF") && !has(&c.bytes, b"Adobe"));
    }

    #[test]
    fn jpeg_with_a_second_frame_header_refused() {
        // a huge first frame header, a scan, then a second one that passes the size limits: a decoder sets up the
        // first, so the file is refused whichever of the two a check would read
        let sof = |w: u16, h: u16| {
            let mut d = vec![8];
            d.extend_from_slice(&h.to_be_bytes());
            d.extend_from_slice(&w.to_be_bytes());
            d.extend_from_slice(&[1, 1, 0x11, 0]);
            segment(0xC0, &d)
        };
        let scan = |f: &mut Vec<u8>| {
            f.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
            f.extend_from_slice(&[0x12, 0x34]);
        };
        let mut after_scan = vec![0xFF, 0xD8];
        after_scan.extend(segment(0xDB, &[0; 65]));
        after_scan.extend(sof(65000, 65000));
        after_scan.extend(segment(0xC4, &[0; 20]));
        scan(&mut after_scan);
        after_scan.extend(sof(1000, 2000));
        scan(&mut after_scan);
        after_scan.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(clean(&after_scan), Err(CUT));
        // two frame headers before the scan
        let mut before_scan = vec![0xFF, 0xD8];
        before_scan.extend(segment(0xDB, &[0; 65]));
        before_scan.extend(sof(65000, 65000));
        before_scan.extend(sof(1000, 2000));
        scan(&mut before_scan);
        before_scan.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(clean(&before_scan), Err(CUT));
        // the same file with only the second frame header is fine
        let mut one = vec![0xFF, 0xD8];
        one.extend(segment(0xDB, &[0; 65]));
        one.extend(sof(1000, 2000));
        scan(&mut one);
        one.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(clean(&one).map(|c| (c.width, c.height)), Ok((1000, 2000)));
    }

    #[test]
    fn jpeg_without_frame_refused() {
        // tables and a scan, but no frame header
        let mut f = vec![0xFF, 0xD8];
        f.extend(segment(0xDB, &[0; 65]));
        f.extend(segment(0xDA, &[1, 1, 0, 0, 63, 0]));
        f.extend_from_slice(&[0x12, 0x34, 0xFF, 0xD9]);
        assert!(matches!(clean(&f), Err(Why::Invalid(_))));
        // a frame but no scan
        let mut g = vec![0xFF, 0xD8];
        g.extend(segment(0xC0, &[8, 0, 100, 0, 100, 1, 1, 0x11, 0]));
        g.extend_from_slice(&[0xFF, 0xD9]);
        assert!(matches!(clean(&g), Err(Why::Invalid(_))));
    }

    #[test]
    fn webp_drops_exif_xmp_and_clears_flags() {
        let f = riff(&[
            (b"VP8X", vp8x(0x20 | 0x10 | 0x08 | 0x04, 150, 300)),
            (b"ICCP", b"made-up profile".to_vec()),
            (b"ALPH", vec![0, 1, 2, 3, 4]),
            (b"VP8 ", vp8(150, 300)),
            (b"EXIF", b"Exif made-up".to_vec()),
            (b"XMP ", b"<x:xmpmeta made-up/>".to_vec()),
        ]);
        let c = clean(&f).unwrap();
        assert_eq!((c.kind, c.width, c.height), (Kind::Webp, 150, 300));
        for gone in [&b"ICCP"[..], b"EXIF", b"XMP ", b"made-up"] {
            assert!(!has(&c.bytes, gone), "{:?} is still there", String::from_utf8_lossy(gone));
        }
        for kept in [&b"VP8X"[..], b"ALPH", b"VP8 "] {
            assert!(has(&c.bytes, kept));
        }
        // the alpha flag stays, the three that named metadata are cleared, and the size of the RIFF is right
        let x = c.bytes.windows(4).position(|w| w == b"VP8X").unwrap();
        assert_eq!(c.bytes[x + 8], 0x10);
        assert_eq!(le32(&c.bytes[4..]) as usize + 8, c.bytes.len());
        assert_eq!(clean(&c.bytes).unwrap().bytes, c.bytes);
        // a lossless one with an odd-sized chunk is padded
        let l = riff(&[(b"VP8L", vp8l(90, 70)), (b"EXIF", vec![1, 2, 3])]);
        let c = clean(&l).unwrap();
        assert_eq!((c.width, c.height), (90, 70));
        assert!(!has(&c.bytes, b"EXIF"));
        assert_eq!(le32(&c.bytes[4..]) as usize + 8, c.bytes.len());
    }

    #[test]
    fn webp_keeps_ten_bytes_of_vp8x() {
        let mut big = vp8x(0x10, 150, 300);
        big.extend_from_slice(b"made-up bytes after the ten");
        let f = riff(&[(b"VP8X", big), (b"VP8 ", vp8(150, 300))]);
        let c = clean(&f).unwrap();
        assert_eq!((c.width, c.height), (150, 300));
        assert!(!has(&c.bytes, b"made-up"), "a tail is still there");
        let x = c.bytes.windows(4).position(|w| w == b"VP8X").unwrap();
        assert_eq!(le32(&c.bytes[x + 4..]), 10);
        assert_eq!(le32(&c.bytes[4..]) as usize + 8, c.bytes.len());
        assert_eq!(clean(&c.bytes).unwrap().bytes, c.bytes);
    }

    #[test]
    fn webp_animated_refused() {
        let a = riff(&[(b"VP8X", vp8x(0x02, 100, 100)), (b"ANIM", vec![0; 6]), (b"ANMF", vec![0; 16])]);
        assert_eq!(clean(&a), Err(ANIMATED));
        let flag = riff(&[(b"VP8X", vp8x(0x02, 100, 100)), (b"VP8 ", vp8(100, 100))]);
        assert_eq!(clean(&flag), Err(ANIMATED));
    }

    #[test]
    fn reads_size_of_each_kind() {
        assert_eq!(clean(&png_with(700, 4096, &[])).map(|c| (c.width, c.height)), Ok((700, 4096)));
        assert_eq!(clean(&jpeg_with(1000, 2000, &[], &[])).map(|c| (c.width, c.height)), Ok((1000, 2000)));
        assert_eq!(clean(&riff(&[(b"VP8 ", vp8(300, 640))])).map(|c| (c.width, c.height)), Ok((300, 640)));
        assert_eq!(clean(&riff(&[(b"VP8L", vp8l(4096, 700))])).map(|c| (c.width, c.height)), Ok((4096, 700)));
        // a canvas that is not the image's size is a damaged file
        let odd = riff(&[(b"VP8X", vp8x(0, 200, 200)), (b"VP8 ", vp8(300, 640))]);
        assert!(matches!(clean(&odd), Err(Why::Invalid(_))));
    }

    #[test]
    fn size_limits() {
        for (w, h) in [(63, 200), (200, 63), (4097, 100), (100, 4097), (0, 100), (4096, 4096)] {
            assert_eq!(clean(&png_with(w, h, &[])), Err(SIZE), "{w}x{h}");
        }
        assert_eq!(clean(&png_with(64, 385, &[])), Err(RATIO), "more than 6 to 1");
        assert!(clean(&png_with(64, 384, &[])).is_ok());
        assert!(clean(&png_with(4000, 4000, &[])).is_ok(), "16 million pixels exactly");
        assert!(clean(&png_with(64, 64, &[])).is_ok());
    }

    #[test]
    fn truncated_refused() {
        let png = png_with(100, 200, &[]);
        let jpeg = jpeg_with(100, 200, &[], &[]);
        let webp = riff(&[(b"VP8 ", vp8(100, 200))]);
        for (name, f) in [("png", png), ("jpeg", jpeg), ("webp", webp)] {
            for cut in [f.len() - 1, f.len() - 7, f.len() / 2, 20] {
                assert!(matches!(clean(&f[..cut]), Err(Why::Invalid(_))), "{name} cut at {cut}");
            }
        }
        // a PNG with no pixels, one that starts with something else than its header
        let mut f = png_with(100, 200, &[]);
        f.truncate(8 + 25);
        f.extend(chunk(b"IEND", &[]));
        assert!(matches!(clean(&f), Err(Why::Invalid(_))));
    }

    #[test]
    fn unknown_type_refused() {
        for f in [
            &b""[..],
            b"GIF89a....",
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            b"%PDF-1.4",
            b"RIFF\0\0\0\0WAVE",
            &[0xFF, 0xD8],
        ] {
            assert_eq!(clean(f), Err(Why::Type), "{f:?}");
        }
    }

    #[test]
    fn crop_rules() {
        let (w, h) = (1000, 2000);
        // a 1000 x 2000 picture's box of the whole height is 13:28 when it is 0.9286 of the width wide
        let w1 = ASPECT * 2.0;
        assert_eq!(Crop { x: 0.03, y: 0.0, w: w1, h: 1.0 }.check(w, h), Ok(()));
        // the whole picture, held in the drawing's shape (thin ones and wide ones too)
        for (pw, ph) in [(390, 844), (2000, 1000), (1000, 1000), (64, 384), (384, 64), (4000, 4000)] {
            assert_eq!(Crop::fit(pw, ph).check(pw, ph), Ok(()), "{pw}x{ph}");
        }
        let f = Crop::fit(1000, 1000);
        assert_eq!((f.w, f.x), (1.0, 0.0));
        assert!(f.h > 2.0 && f.y < 0.0, "a square picture is held by a box twice as tall: {f:?}");
        let t = Crop::fit(390, 844);
        assert!(t.w > 1.0 && t.h == 1.0 && t.x < 0.0, "a picture a little wider than the drawing: {t:?}");
        // the shape: 2 % of slack
        assert!(Crop { x: 0.0, y: 0.0, w: w1 * 1.019, h: 1.0 }.check(w, h).is_ok());
        assert!(Crop { x: 0.0, y: 0.0, w: w1 * 1.03, h: 1.0 }.check(w, h).is_err());
        assert!(Crop { x: 0.0, y: 0.0, w: 0.5, h: 0.5 }.check(w, h).is_err());
        // the ranges, and a box that reaches only the transparent part
        let at = |x, y| Crop { x, y, w: w1, h: 1.0 };
        assert!(at(-2.0, 2.0).check(w, h).is_err(), "no overlap below");
        assert!(at(-0.92, 0.0).check(w, h).is_ok());
        assert!(at(1.0, 0.0).check(w, h).is_err(), "starts where the picture ends");
        assert!(at(-w1, 0.0).check(w, h).is_err(), "ends where the picture starts");
        assert!(at(-17.0, 0.0).check(w, h).is_err());
        assert!(at(f64::NAN, 0.0).check(w, h).is_err());
        assert!(Crop { x: 0.0, y: 0.0, w: f64::INFINITY, h: 1.0 }.check(w, h).is_err());
        assert!(Crop { x: 0.0, y: 0.0, w: 0.01, h: 0.01 * 28.0 / 13.0 * 2.0 }.check(w, h).is_err(), "too small");
        assert!(Crop { x: 0.0, y: 0.0, w: 17.0 * w1, h: 17.0 }.check(w, h).is_err(), "too big");
        // the query's text
        assert_eq!(Crop::parse("0.1, 0.2,0.3,0.4"), Some(Crop { x: 0.1, y: 0.2, w: 0.3, h: 0.4 }));
        for bad in ["", "1,2,3", "1,2,3,4,5", "a,b,c,d", "1,2,3,NaN", "1,2,3,inf", "1,,3,4"] {
            assert_eq!(Crop::parse(bad), None, "{bad:?}");
        }
    }
}
