//! The amounts printed on a Supercharger invoice's PDF: its subtotal, its tax and its total (what was billed).
//!
//! Tesla's charging history gives each session's fees before tax (`netDue` / `totalDue`); the invoice is the only
//! place the tax and the billed total are given. Its text is drawn a glyph at a time in subset fonts (Type0
//! Identity-H, or simple fonts), each with a `/ToUnicode` map, so it reads only through those maps.
//!
//! [`read`] is a small reader for that: it scans the file's objects (no cross-reference table needed), inflates the
//! page's content streams and the fonts' maps (FlateDecode, each capped at [`MAX_INFLATED`]), follows the text
//! operators to place each run of text on the page, groups the runs into rows by their height, and reads the rows
//! whose label is `Subtotal`, `Tax` / `Total Tax` / `Sales Tax` / `VAT`, and `Total Amount (XXX)`: the amount is the
//! row's last number. The three are taken only when they add up (subtotal + tax = total, to the cent); anything else
//! (another layout, a font without a map, a damaged file) is `None`, and the caller keeps the history's figure.

use std::collections::HashMap;
use std::io::Read;

/// The most a stream inflates to (bytes): an invoice's page is a few kB.
pub const MAX_INFLATED: u64 = 2 << 20;
/// The most objects read from one file.
const MAX_OBJECTS: usize = 20_000;
/// The most runs of text read from one page.
const MAX_PIECES: usize = 100_000;
/// The most codes one font's map holds (two-byte codes: 65,536).
const MAX_CODES: usize = 70_000;
/// The most bytes all the streams of one file inflate to, together (each read of a stream counts).
const MAX_TOTAL_INFLATED: u64 = 16 << 20;
/// The most steps of work one file takes (a token of a content stream, a code put in a font's map): an invoice takes
/// tens of thousands.
const MAX_STEPS: u64 = 4_000_000;
/// The most pages read from one file (an invoice has one or two).
const MAX_PAGES: usize = 100;

/// What reading one file may still spend, over all its pages and fonts: a hostile file stops early (and reads as
/// nothing), whatever it repeats.
struct Budget {
    inflated: u64,
    steps: u64,
    pieces: usize,
}

impl Budget {
    fn new() -> Budget {
        Budget { inflated: MAX_TOTAL_INFLATED, steps: MAX_STEPS, pieces: MAX_PIECES }
    }

    /// Spends `n` bytes of inflating (`false`: not that many left; none is then left).
    fn inflate(&mut self, n: u64) -> bool {
        match self.inflated.checked_sub(n) {
            Some(left) => {
                self.inflated = left;
                true
            }
            None => {
                self.inflated = 0;
                false
            }
        }
    }

    /// Spends `n` steps of work (`false`: not that many left; none is then left).
    fn step(&mut self, n: u64) -> bool {
        match self.steps.checked_sub(n) {
            Some(left) => {
                self.steps = left;
                true
            }
            None => {
                self.steps = 0;
                false
            }
        }
    }
}

/// What an invoice billed: `subtotal + tax = total` (to the cent).
#[derive(Debug, Clone, PartialEq)]
pub struct Amounts {
    pub subtotal: f64,
    pub tax: f64,
    pub total: f64,
    /// ISO 4217, from the total's label (`Total Amount (USD)`), where it names one.
    pub currency: Option<String>,
}

/// Reads an invoice PDF's amounts (`None`: not readable, or the amounts are not there or do not add up).
pub fn read(pdf: &[u8]) -> Option<Amounts> {
    let objs = objects(pdf);
    let mut budget = Budget::new();
    let mut rows: Vec<Row> = Vec::new();
    let mut pages = 0;
    // (by number, so the same file reads the same way)
    let mut ids: Vec<u32> = objs.iter().filter(|(_, o)| is_page(&o.dict)).map(|(id, _)| *id).collect();
    ids.sort_unstable();
    for o in ids.iter().take(MAX_PAGES).filter_map(|id| objs.get(id)) {
        let res = resources(&objs, &o.dict);
        let fonts = fonts(&objs, &res, &mut budget);
        let mut content = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for id in refs_of(&o.dict, "/Contents") {
            // (a page draws each of its streams once)
            if !seen.insert(id) {
                continue;
            }
            if let Some(b) = objs.get(&id).and_then(|c| c.data(&mut budget)) {
                content.extend_from_slice(&b);
                content.push(b'\n');
            }
        }
        let page = pages;
        pages += 1;
        let pieces = text_pieces(&content, &fonts, &mut budget);
        rows.extend(rows_of(pieces).into_iter().map(|mut r| {
            r.page = page;
            r
        }));
    }
    amounts(&rows)
}

// ---- the file's objects -------------------------------------------------------------------------------------------

struct Obj<'a> {
    dict: String,
    stream: Option<&'a [u8]>,
}

impl Obj<'_> {
    /// The stream's bytes, decoded (FlateDecode or none; another filter: none), out of the file's `budget`.
    fn data(&self, budget: &mut Budget) -> Option<Vec<u8>> {
        let raw = self.stream?;
        if !budget.inflate(raw.len() as u64) {
            return None;
        }
        let filter = value_after(&self.dict, "/Filter").unwrap_or_default();
        if filter.is_empty() {
            return Some(raw.to_vec());
        }
        let names: Vec<&str> = filter.split(|c: char| c == '/' || c == '[' || c == ']' || c.is_whitespace()).collect();
        let names: Vec<&str> = names.into_iter().filter(|n| !n.is_empty()).collect();
        if names.iter().all(|n| *n == "FlateDecode" || *n == "Fl") {
            let mut out = raw.to_vec();
            for _ in &names {
                if budget.inflated == 0 {
                    return None;
                }
                match inflate(&out) {
                    Some(o) if budget.inflate(o.len() as u64) => out = o,
                    Some(_) => return None,
                    // (one that inflates too far took as much work as the most one may)
                    None => {
                        budget.inflate(MAX_INFLATED);
                        return None;
                    }
                }
            }
            return Some(out);
        }
        None
    }
}

/// Inflates zlib data, at most [`MAX_INFLATED`] bytes out (more: `None`).
fn inflate(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut d = flate2::read::ZlibDecoder::new(b).take(MAX_INFLATED + 1);
    // (a stream cut short still gives what it held)
    let read = d.read_to_end(&mut out);
    if out.len() as u64 > MAX_INFLATED || (read.is_err() && out.is_empty()) {
        return None;
    }
    Some(out)
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() || needle.is_empty() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// A search kept while still ahead: where it was searched from, and what it found there (if anything).
type Ahead = Option<(usize, Option<usize>)>;

/// Every `N G obj ... endobj` of the file, by number (a later one of a number wins, as an update would).
fn objects(b: &[u8]) -> HashMap<u32, Obj<'_>> {
    let mut out = HashMap::new();
    let mut at = 0;
    // The next `endobj` and `stream` at or after a place, kept while still ahead: each part of the file is searched
    // once, however many `obj` come before one `endobj` (the whole file read in one pass).
    let (mut next_end, mut next_stream): (Ahead, Ahead) = (None, None);
    let next = |cache: &mut Ahead, word: &[u8], from: usize| -> Option<usize> {
        match *cache {
            // (searched from at or before `from`, and what it found, if anything, is not behind it)
            Some((searched, found)) if searched <= from && found.is_none_or(|f| f >= from) => found,
            _ => {
                let found = find(b, word, from);
                *cache = Some((from, found));
                found
            }
        }
    };
    // The bytes of dictionaries copied: a file's dictionaries do not overlap, so twice the file (each is read twice)
    // is more than any file takes; overlapping ones (a hostile file) stop here.
    let mut copied = 0usize;
    let most_copied = b.len().saturating_mul(2).saturating_add(1 << 20);
    while let Some(p) = find(b, b"obj", at) {
        at = p + 3;
        // `obj` preceded by `<num> <gen> ` and not part of `endobj`
        let Some(id) = obj_number(b, p) else { continue };
        if b.get(p + 3).is_some_and(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let body_from = p + 3;
        // (no `endobj` after it: no whole object is left)
        let Some(end_at) = next(&mut next_end, b"endobj", body_from) else { break };
        let stream_at = next(&mut next_stream, b"stream", body_from).filter(|s| s + 6 <= end_at);
        let (dict_end, stream) = match stream_at {
            Some(s) if !b[..s].ends_with(b"end") => {
                copied = copied.saturating_add(s - body_from);
                if copied > most_copied {
                    break;
                }
                let mut d = s + 6;
                if b.get(d) == Some(&b'\r') {
                    d += 1;
                }
                if b.get(d) == Some(&b'\n') {
                    d += 1;
                }
                let dict = String::from_utf8_lossy(&b[body_from..s]).into_owned();
                let len = value_after(&dict, "/Length")
                    .and_then(|v| {
                        let mut t = v.split_whitespace();
                        let n: usize = t.next()?.parse().ok()?;
                        // (an indirect length is not followed: the stream ends at `endstream`)
                        t.next().is_none().then_some(n)
                    })
                    .and_then(|n| d.checked_add(n))
                    .filter(|&end| {
                        end <= b.len() && {
                            let after = &b[end..];
                            let k = after.iter().take_while(|c| c.is_ascii_whitespace()).count();
                            after[k..].starts_with(b"endstream")
                        }
                    });
                let end = match len {
                    Some(end) => end,
                    None => match find(b, b"endstream", d) {
                        Some(e) => {
                            let mut e = e;
                            while e > d && matches!(b[e - 1], b'\r' | b'\n') {
                                e -= 1;
                            }
                            e
                        }
                        None => break,
                    },
                };
                (s, Some((d, end)))
            }
            _ => {
                copied = copied.saturating_add(end_at - body_from);
                if copied > most_copied {
                    break;
                }
                (end_at, None)
            }
        };
        let dict = String::from_utf8_lossy(&b[body_from..dict_end]).into_owned();
        if let Some((_, e)) = stream {
            at = e;
        }
        out.insert(id, Obj { dict, stream: stream.map(|(d, e)| &b[d..e]) });
        if out.len() >= MAX_OBJECTS {
            break;
        }
    }
    out
}

/// The object number of an `obj` at `p` (`<num> <gen> obj`).
fn obj_number(b: &[u8], p: usize) -> Option<u32> {
    let mut i = p;
    let skip_ws = |i: &mut usize| {
        while *i > 0 && b[*i - 1].is_ascii_whitespace() {
            *i -= 1;
        }
    };
    let digits = |i: &mut usize| {
        let end = *i;
        while *i > 0 && b[*i - 1].is_ascii_digit() {
            *i -= 1;
        }
        (end > *i).then(|| std::str::from_utf8(&b[*i..end]).ok()?.parse::<u32>().ok()).flatten()
    };
    let before = i;
    skip_ws(&mut i);
    if i == before {
        return None;
    }
    digits(&mut i)?;
    let before = i;
    skip_ws(&mut i);
    if i == before {
        return None;
    }
    let id = digits(&mut i)?;
    if i > 0 && !b[i - 1].is_ascii_whitespace() {
        return None;
    }
    Some(id)
}

/// Where each `key` of `s` ends, as a whole name (not the start of a longer one).
fn key_at(s: &str, key: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(p) = s[from..].find(key) {
        let at = from + p;
        let next = s.as_bytes().get(at + key.len());
        if !next.is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-' || *c == b'.') {
            out.push(at + key.len());
        }
        from = at + key.len();
    }
    out
}

/// The text of the value after a key: a name, a number or a reference, an array or a dictionary (balanced).
fn value_after(dict: &str, key: &str) -> Option<String> {
    let at = *key_at(dict, key).first()?;
    let rest = dict[at..].trim_start();
    let b = rest.as_bytes();
    let end = match b.first()? {
        b'<' if b.get(1) == Some(&b'<') => balanced(rest, "<<", ">>")?,
        b'[' => balanced(rest, "[", "]")?,
        b'/' => 1 + rest[1..].find(|c: char| c.is_whitespace() || "/[]<>()".contains(c)).unwrap_or(rest.len() - 1),
        _ => {
            // a number, or `N G R`
            let t: Vec<&str> = rest.split_whitespace().take(3).collect();
            if t.len() == 3 && t[2].starts_with('R') && t[0].parse::<u32>().is_ok() && t[1].parse::<u32>().is_ok() {
                rest.find('R')? + 1
            } else {
                rest.find(|c: char| c.is_whitespace() || "/[]<>()".contains(c)).unwrap_or(rest.len())
            }
        }
    };
    Some(rest[..end].trim().to_string())
}

/// Where the open at the start of `s` closes (just past it).
fn balanced(s: &str, open: &str, close: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with(open) {
            depth += 1;
            i += open.len();
        } else if s[i..].starts_with(close) {
            depth -= 1;
            i += close.len();
            if depth == 0 {
                return Some(i);
            }
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    None
}

/// The `N 0 R` references in a value.
fn refs(v: &str) -> Vec<u32> {
    let t: Vec<&str> = v.split(|c: char| c.is_whitespace() || c == '[' || c == ']').filter(|t| !t.is_empty()).collect();
    t.windows(3).filter(|w| w[2] == "R" && w[1].parse::<u32>().is_ok()).filter_map(|w| w[0].parse().ok()).collect()
}

fn refs_of(dict: &str, key: &str) -> Vec<u32> {
    value_after(dict, key).map(|v| refs(&v)).unwrap_or_default()
}

fn is_page(dict: &str) -> bool {
    value_after(dict, "/Type").as_deref() == Some("/Page")
}

/// A dictionary value, followed when it is a reference.
fn dict_value(objs: &HashMap<u32, Obj<'_>>, dict: &str, key: &str) -> Option<String> {
    let v = value_after(dict, key)?;
    if v.starts_with("<<") {
        return Some(v);
    }
    let id = *refs(&v).first()?;
    Some(objs.get(&id)?.dict.clone())
}

/// The page's resources (its own, else none: an invoice's page carries them).
fn resources(objs: &HashMap<u32, Obj<'_>>, page: &str) -> String {
    dict_value(objs, page, "/Resources").unwrap_or_default()
}

/// A font as the text needs it: how many bytes a code is, and what each code reads as.
struct Font {
    two_bytes: bool,
    map: HashMap<u32, String>,
}

/// The fonts of a page's resources, by name (without `/`).
fn fonts(objs: &HashMap<u32, Obj<'_>>, res: &str, budget: &mut Budget) -> HashMap<String, Font> {
    let mut out = HashMap::new();
    let Some(fd) = dict_value(objs, res, "/Font") else { return out };
    let inner = fd.trim().trim_start_matches("<<").trim_end_matches(">>");
    let t: Vec<&str> = inner.split_whitespace().collect();
    let mut i = 0;
    while i < t.len() {
        if let Some(name) = t[i].strip_prefix('/')
            && t.get(i + 3) == Some(&"R")
            && let (Ok(id), Ok(_)) = (t[i + 1].parse::<u32>(), t[i + 2].parse::<u32>())
        {
            if let Some(f) = objs.get(&id) {
                let two_bytes = value_after(&f.dict, "/Subtype").as_deref() == Some("/Type0");
                let map = refs_of(&f.dict, "/ToUnicode")
                    .first()
                    .and_then(|id| objs.get(id))
                    .and_then(|o| o.data(budget))
                    .map(|b| cmap(&b, budget))
                    .unwrap_or_default();
                out.insert(name.to_string(), Font { two_bytes, map });
            }
            i += 4;
        } else {
            i += 1;
        }
    }
    out
}

// ---- ToUnicode maps -----------------------------------------------------------------------------------------------

fn hex_bytes(h: &str) -> Vec<u8> {
    let d: Vec<u8> = h.bytes().filter(u8::is_ascii_hexdigit).collect();
    d.chunks(2)
        .map(|c| {
            let s = std::str::from_utf8(c).unwrap_or("0");
            let s = if s.len() == 1 { format!("{s}0") } else { s.to_string() };
            u8::from_str_radix(&s, 16).unwrap_or(0)
        })
        .collect()
}

fn utf16(b: &[u8]) -> String {
    let units: Vec<u16> = b.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
    String::from_utf16_lossy(&units)
}

fn code_of(b: &[u8]) -> u32 {
    b.iter().fold(0u32, |a, x| (a << 8) | u32::from(*x))
}

/// The hex strings and brackets of a cmap section, in order.
fn cmap_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        match c {
            '<' => {
                let end = s[i..].find('>').map_or(s.len(), |e| i + e);
                out.push(s[i + 1..end].to_string());
                while it.peek().is_some_and(|(j, _)| *j <= end) {
                    it.next();
                }
            }
            '[' | ']' => out.push(c.to_string()),
            _ => {}
        }
    }
    out
}

/// A ToUnicode CMap: each code to its text (`bfchar`, and `bfrange` with a start or with an array). Each code put in
/// the map is work out of the file's `budget` (by the length of its text), and the map holds at most [`MAX_CODES`]:
/// a map that names the same codes over and over stops there.
fn cmap(b: &[u8], budget: &mut Budget) -> HashMap<u32, String> {
    let s = String::from_utf8_lossy(b);
    let mut map = HashMap::new();
    // the codes put in the map, again or not
    let mut put = 0usize;
    let room = |put: &mut usize, budget: &mut Budget, text_len: usize| {
        *put += 1;
        *put <= MAX_CODES && budget.step(1 + text_len as u64)
    };
    let mut rest: &str = &s;
    'chars: while let Some(p) = rest.find("beginbfchar") {
        let body = &rest[p + 11..];
        let end = body.find("endbfchar").unwrap_or(body.len());
        let t = cmap_tokens(&body[..end]);
        for pair in t.chunks(2) {
            if let [src, dst] = pair {
                if !room(&mut put, budget, dst.len()) {
                    break 'chars;
                }
                map.insert(code_of(&hex_bytes(src)), utf16(&hex_bytes(dst)));
            }
        }
        rest = &body[end..];
    }
    let mut rest: &str = &s;
    'ranges: while let Some(p) = rest.find("beginbfrange") {
        let body = &rest[p + 12..];
        let end = body.find("endbfrange").unwrap_or(body.len());
        let t = cmap_tokens(&body[..end]);
        let mut i = 0;
        while i + 2 < t.len() {
            let (lo, hi) = (code_of(&hex_bytes(&t[i])), code_of(&hex_bytes(&t[i + 1])));
            if hi < lo || hi - lo > 0xFFFF {
                break;
            }
            if t[i + 2] == "[" {
                let mut j = i + 3;
                let mut c = lo;
                while j < t.len() && t[j] != "]" {
                    if c <= hi {
                        if !room(&mut put, budget, t[j].len()) {
                            break 'ranges;
                        }
                        map.insert(c, utf16(&hex_bytes(&t[j])));
                    }
                    c = c.saturating_add(1);
                    j += 1;
                }
                i = j + 1;
            } else {
                let start = hex_bytes(&t[i + 2]);
                let mut units: Vec<u16> =
                    start.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
                for c in lo..=hi {
                    if !room(&mut put, budget, units.len()) {
                        break 'ranges;
                    }
                    map.insert(c, String::from_utf16_lossy(&units));
                    if let Some(last) = units.last_mut() {
                        *last = last.wrapping_add(1);
                    }
                }
                i += 3;
            }
        }
        rest = &body[end..];
    }
    map
}

// ---- the content stream -------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Tok {
    Num(f64),
    Name(String),
    Str(Vec<u8>),
    Arr(Vec<Tok>),
    Op(String),
}

struct Lexer<'a> {
    b: &'a [u8],
    i: usize,
}

impl Lexer<'_> {
    fn skip_ws(&mut self) {
        while self.i < self.b.len() {
            match self.b[self.i] {
                b'%' => {
                    while self.i < self.b.len() && !matches!(self.b[self.i], b'\r' | b'\n') {
                        self.i += 1;
                    }
                }
                c if c.is_ascii_whitespace() || c == 0 => self.i += 1,
                _ => break,
            }
        }
    }

    fn literal(&mut self) -> Vec<u8> {
        // after `(`
        let mut out = Vec::new();
        let mut depth = 1;
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'\\' => {
                    let Some(&n) = self.b.get(self.i) else { break };
                    self.i += 1;
                    match n {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(8),
                        b'f' => out.push(12),
                        b'\r' => {
                            if self.b.get(self.i) == Some(&b'\n') {
                                self.i += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut v = u32::from(n - b'0');
                            for _ in 0..2 {
                                match self.b.get(self.i) {
                                    Some(d @ b'0'..=b'7') => {
                                        v = v * 8 + u32::from(d - b'0');
                                        self.i += 1;
                                    }
                                    _ => break,
                                }
                            }
                            out.push((v & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    depth += 1;
                    out.push(c);
                }
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    out.push(c);
                }
                _ => out.push(c),
            }
        }
        out
    }

    fn token(&mut self) -> Option<Tok> {
        self.token_in(0)
    }

    /// The next token, inside `depth` arrays (deeper ones are read as empty: nothing here nests them).
    fn token_in(&mut self, depth: u32) -> Option<Tok> {
        loop {
            self.skip_ws();
            let c = *self.b.get(self.i)?;
            match c {
                b']' | b'>' | b'{' | b'}' | b')' => self.i += 1,
                b'<' if self.b.get(self.i + 1) == Some(&b'<') => self.skip_dict(),
                _ => return self.token_at(c, depth),
            }
        }
    }

    /// A dictionary (marked content), skipped whole.
    fn skip_dict(&mut self) {
        let mut depth = 0u32;
        while self.i < self.b.len() {
            if self.b[self.i..].starts_with(b"<<") {
                depth += 1;
                self.i += 2;
            } else if self.b[self.i..].starts_with(b">>") {
                depth = depth.saturating_sub(1);
                self.i += 2;
                if depth == 0 {
                    break;
                }
            } else if self.b[self.i] == b'(' {
                self.i += 1;
                self.literal();
            } else {
                self.i += 1;
            }
        }
    }

    fn token_at(&mut self, c: u8, depth: u32) -> Option<Tok> {
        match c {
            b'(' => {
                self.i += 1;
                Some(Tok::Str(self.literal()))
            }
            b'<' => {
                let end = find(self.b, b">", self.i).unwrap_or(self.b.len());
                let h = String::from_utf8_lossy(&self.b[self.i + 1..end]).into_owned();
                self.i = (end + 1).min(self.b.len());
                Some(Tok::Str(hex_bytes(&h)))
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                loop {
                    self.skip_ws();
                    match self.b.get(self.i) {
                        None => break,
                        Some(b']') => {
                            self.i += 1;
                            break;
                        }
                        _ if depth >= 8 => self.i += 1,
                        _ => match self.token_in(depth + 1) {
                            Some(t) => v.push(t),
                            None => break,
                        },
                    }
                }
                Some(Tok::Arr(v))
            }
            b'/' => {
                self.i += 1;
                let s = self.i;
                while self.i < self.b.len()
                    && !self.b[self.i].is_ascii_whitespace()
                    && !b"/[]<>(){}%".contains(&self.b[self.i])
                {
                    self.i += 1;
                }
                Some(Tok::Name(String::from_utf8_lossy(&self.b[s..self.i]).into_owned()))
            }
            b'0'..=b'9' | b'-' | b'+' | b'.' => {
                let s = self.i;
                self.i += 1;
                while self.i < self.b.len() && (self.b[self.i].is_ascii_digit() || self.b[self.i] == b'.') {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.b[s..self.i]).unwrap_or("0");
                Some(Tok::Num(t.parse().unwrap_or(0.0)))
            }
            _ => {
                let s = self.i;
                while self.i < self.b.len()
                    && !self.b[self.i].is_ascii_whitespace()
                    && !b"/[]<>(){}%".contains(&self.b[self.i])
                {
                    self.i += 1;
                }
                if self.i == s {
                    self.i += 1;
                }
                let op = String::from_utf8_lossy(&self.b[s..self.i]).into_owned();
                if op == "ID" {
                    // an inline image's data, to `EI`
                    let end = find(self.b, b"EI", self.i).map_or(self.b.len(), |e| e + 2);
                    self.i = end;
                }
                Some(Tok::Op(op))
            }
        }
    }
}

/// An affine matrix `[a b c d e f]`.
#[derive(Debug, Clone, Copy)]
struct M([f64; 6]);

impl M {
    const ID: M = M([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);

    /// `self × o`.
    fn times(self, o: M) -> M {
        let [a, b, c, d, e, f] = self.0;
        let [p, q, r, s, t, u] = o.0;
        M([a * p + b * r, a * q + b * s, c * p + d * r, c * q + d * s, e * p + f * r + t, e * q + f * s + u])
    }

    fn translate(tx: f64, ty: f64) -> M {
        M([1.0, 0.0, 0.0, 1.0, tx, ty])
    }
}

/// A run of text where the page draws it: its start and the size of its letters (in the page's units).
#[derive(Debug, Clone)]
struct Piece {
    x: f64,
    y: f64,
    size: f64,
    text: String,
}

fn decode(s: &[u8], font: Option<&Font>) -> String {
    let Some(f) = font else { return s.iter().map(|b| char::from(*b)).collect() };
    let step = if f.two_bytes { 2 } else { 1 };
    let mut out = String::new();
    for c in s.chunks(step) {
        let code = code_of(c);
        match f.map.get(&code) {
            Some(t) => out.push_str(t),
            // a simple font with no map for it: the byte as Latin-1; a two-byte glyph id reads as nothing
            None if !f.two_bytes && f.map.is_empty() => out.push(char::from(c[0])),
            None => out.push('\u{FFFD}'),
        }
    }
    out
}

/// Every run of text of a content stream, where it is drawn.
fn text_pieces(content: &[u8], fonts: &HashMap<String, Font>, budget: &mut Budget) -> Vec<Piece> {
    let mut lx = Lexer { b: content, i: 0 };
    let mut ops: Vec<Tok> = Vec::new();
    let mut out = Vec::new();
    let (mut tm, mut lm) = (M::ID, M::ID);
    let mut ctm = M::ID;
    let mut stack: Vec<M> = Vec::new();
    let mut font: Option<&Font> = None;
    let mut size = 0.0;
    let mut leading = 0.0;
    while let Some(t) = lx.token() {
        if !budget.step(1) {
            break;
        }
        let Tok::Op(op) = t else {
            ops.push(t);
            continue;
        };
        let num = |i: usize| match ops.len().checked_sub(i + 1).and_then(|k| ops.get(k)) {
            Some(Tok::Num(v)) => *v,
            _ => 0.0,
        };
        let six = || M([num(5), num(4), num(3), num(2), num(1), num(0)]);
        let mut show: Option<String> = None;
        match op.as_str() {
            "q" => stack.push(ctm),
            "Q" => ctm = stack.pop().unwrap_or(M::ID),
            "cm" if ops.len() >= 6 => ctm = six().times(ctm),
            "BT" => {
                tm = M::ID;
                lm = M::ID;
            }
            "Tf" => {
                if let Some(Tok::Name(nm)) = ops.len().checked_sub(2).and_then(|k| ops.get(k)) {
                    font = fonts.get(nm.as_str());
                }
                size = num(0);
            }
            "TL" => leading = num(0),
            "Tm" if ops.len() >= 6 => {
                tm = six();
                lm = tm;
            }
            "Td" | "TD" => {
                if op == "TD" {
                    leading = -num(0);
                }
                lm = M::translate(num(1), num(0)).times(lm);
                tm = lm;
            }
            "T*" => {
                lm = M::translate(0.0, -leading).times(lm);
                tm = lm;
            }
            "Tj" | "'" | "\"" => {
                if op != "Tj" {
                    lm = M::translate(0.0, -leading).times(lm);
                    tm = lm;
                }
                if let Some(Tok::Str(s)) = ops.last() {
                    show = Some(decode(s, font));
                }
            }
            "TJ" => {
                if let Some(Tok::Arr(a)) = ops.last() {
                    let mut s = String::new();
                    for x in a {
                        match x {
                            Tok::Str(b) => s.push_str(&decode(b, font)),
                            // a wide gap (thousandths of the size) is a space
                            Tok::Num(v) if *v < -200.0 && !s.ends_with(' ') => s.push(' '),
                            _ => {}
                        }
                    }
                    show = Some(s);
                }
            }
            _ => {}
        }
        if let Some(text) = show.filter(|_| budget.pieces > 0) {
            budget.pieces -= 1;
            let at = tm.times(ctm);
            let scale =
                (at.0[0] * at.0[0] + at.0[1] * at.0[1]).sqrt().max((at.0[2] * at.0[2] + at.0[3] * at.0[3]).sqrt());
            out.push(Piece { x: at.0[4], y: at.0[5], size: (size * scale).abs().max(0.1), text });
        }
        ops.clear();
    }
    out
}

// ---- rows and amounts ---------------------------------------------------------------------------------------------

/// A line of the page: its runs left to right, a space where a gap is wider than a letter.
#[derive(Debug, Clone)]
struct Row {
    page: usize,
    y: f64,
    text: String,
}

fn rows_of(mut pieces: Vec<Piece>) -> Vec<Row> {
    // rows by height (within 2 units), each left to right (runs at the same place in the order drawn)
    // (a page is a few hundred units: a run far off it is not read)
    pieces.retain(|p| p.x.is_finite() && p.y.is_finite() && p.x.abs() < 1e7 && p.y.abs() < 1e7);
    let mut rows: Vec<(f64, Vec<Piece>)> = Vec::new();
    // Each row by the 2-unit band of its height: a run's row is in its band or one either side, and rows are more
    // than 2 apart, so those three bands hold a handful (each run is placed in steps, not by a look at every row).
    let mut bands: HashMap<i64, Vec<usize>> = HashMap::new();
    for p in pieces {
        let band = (p.y / 2.0).floor() as i64;
        // the first row made that is near enough, as a look through them all in order would find
        let hit = (band - 1..=band + 1)
            .filter_map(|k| bands.get(&k))
            .flatten()
            .copied()
            .filter(|&i| (rows[i].0 - p.y).abs() <= 2.0)
            .min();
        match hit {
            Some(i) => rows[i].1.push(p),
            None => {
                bands.entry(band).or_default().push(rows.len());
                rows.push((p.y, vec![p]));
            }
        }
    }
    rows.into_iter()
        .map(|(y, mut ps)| {
            ps.sort_by(|a, b| a.x.total_cmp(&b.x));
            let mut text = String::new();
            let mut end: Option<f64> = None;
            for p in ps {
                if let Some(e) = end
                    && p.x - e > p.size
                    && !text.ends_with(' ')
                {
                    text.push(' ');
                }
                text.push_str(&p.text);
                let w = p.text.chars().count() as f64 * 0.5 * p.size;
                end = Some(end.map_or(p.x + w, |e: f64| e.max(p.x + w)));
            }
            Row { page: 0, y, text }
        })
        .collect()
}

/// The last number of a text (`1,234.50` → 1234.5).
fn last_number(s: &str) -> Option<f64> {
    let mut best: Option<f64> = None;
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let st = i;
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b',' || b[i] == b'.') {
                i += 1;
            }
            let t = s[st..i].trim_end_matches(['.', ',']).replace(',', "");
            let neg = st > 0 && b[st - 1] == b'-';
            if let Ok(v) = t.parse::<f64>() {
                best = Some(if neg { -v } else { v });
            }
        } else {
            i += 1;
        }
    }
    best
}

/// A row's text, lower case with no spaces (labels compared so, whatever the spacing).
fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// A word that starts `s` and ends there (no letter after it: `tax` but not `taxid`).
fn starts_with_word(s: &str, word: &str) -> bool {
    s.strip_prefix(word).is_some_and(|r| !r.starts_with(|c: char| c.is_alphabetic()))
}

fn is_tax_label(sq: &str) -> bool {
    let t = sq.strip_prefix("total").unwrap_or(sq);
    let t = t.strip_prefix("sales").unwrap_or(t);
    // (`VAT No.`, `VAT ID`, `VAT Reg No.` are not the tax)
    starts_with_word(t, "tax") || starts_with_word(sq, "vat")
}

/// Just past the first `word` (ASCII, any case) in `text`, as a place in `text` itself (`None`: not there). Matched
/// on the bytes, so a letter whose lower case is longer or shorter does not move it.
fn after_word(text: &str, word: &str) -> Option<usize> {
    let w = word.as_bytes();
    text.as_bytes().windows(w.len()).position(|x| x.eq_ignore_ascii_case(w)).map(|p| p + w.len())
}

fn amounts(rows: &[Row]) -> Option<Amounts> {
    let mut subtotal = None;
    // every row that reads as a tax, in order: the first that adds up is the tax (a `VAT: GB…` number is not)
    let mut taxes: Vec<f64> = Vec::new();
    let mut total: Option<(f64, Option<String>)> = None;
    let mut ordered: Vec<&Row> = rows.iter().collect();
    ordered.sort_by(|a, b| a.page.cmp(&b.page).then(a.y.total_cmp(&b.y)));
    for r in ordered {
        let text = r.text.replace(['\u{A0}', '\u{202F}'], " ");
        let sq = squash(&text);
        // the label is before the amount: the number after it (the places are in `text`, an ASCII word's end)
        if sq.starts_with("subtotal") {
            subtotal = subtotal.or_else(|| last_number(&text[after_word(&text, "total")?..]));
        } else if sq.starts_with("totalamount") {
            if total.is_none() {
                let cur = sq
                    .strip_prefix("totalamount(")
                    .and_then(|r| r.get(..4))
                    .filter(|c| c.ends_with(')') && c[..3].bytes().all(|b| b.is_ascii_alphabetic()))
                    .map(|c| c[..3].to_ascii_uppercase());
                let after = text.find(')').map_or_else(|| after_word(&text, "amount").unwrap_or(0), |p| p + 1);
                if let Some(v) = last_number(&text[after..]) {
                    total = Some((v, cur));
                }
            }
        } else if is_tax_label(&sq) {
            let after = after_word(&text, "tax").or_else(|| after_word(&text, "vat")).unwrap_or(0);
            // (a rate in the label, `Tax (8.25%)`: the amount is after it)
            let after = match text[after..].find('%') {
                Some(p) => after + p + 1,
                None => after,
            };
            taxes.extend(last_number(&text[after..]));
        }
    }
    let (subtotal, (total, currency)) = (subtotal?, total?);
    let adds_up = |tax: f64| {
        [subtotal, tax, total].iter().all(|v| v.is_finite())
            && tax >= 0.0
            && subtotal >= 0.0
            && ((subtotal + tax) - total).abs() <= 0.011
    };
    let tax = taxes.into_iter().find(|t| adds_up(*t))?;
    Some(Amounts { subtotal, tax, total, currency })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::io::Write;

    /// A made-up invoice drawn as Chromium draws one: a Type0 Identity-H font with shuffled glyph ids and a
    /// ToUnicode map (some codes by `bfchar`, some by `bfrange`), a one-byte font for the header, each glyph its own
    /// `Tj` with a `Td` between, the amounts right-aligned on their rows.
    pub(super) struct Made {
        pub rows: Vec<(f64, String, String)>,
        pub header: Option<String>,
        pub compress: bool,
        pub array_range: bool,
        pub tounicode: bool,
        pub tj_arrays: bool,
    }

    impl Made {
        pub fn invoice(sub: &str, tax: &str, total: &str, cur: &str, top: f64) -> Made {
            Made {
                rows: vec![
                    (top - 49.0, "2026/01/02".into(), "Energy fee 0.40 / kWh".into()),
                    (top, "Subtotal".into(), sub.into()),
                    (top + 20.0, "Total Tax".into(), tax.into()),
                    (top + 40.0, format!("Total Amount ({cur})"), total.into()),
                ],
                header: Some(format!("Date of Event Description Tax (%) Total ({cur})")),
                compress: true,
                array_range: false,
                tounicode: true,
                tj_arrays: false,
            }
        }

        fn glyph(c: char) -> u16 {
            // shuffled ids: nothing reads as text without the map
            ((c as u32 * 37 + 11) % 900 + 3) as u16
        }

        pub fn pdf(&self) -> Vec<u8> {
            let mut chars: Vec<char> = self
                .rows
                .iter()
                .flat_map(|r| r.1.chars().chain(r.2.chars()))
                .chain(self.header.iter().flat_map(|h| h.chars()))
                .collect();
            chars.sort();
            chars.dedup();
            // the map: the first half by bfchar, the rest by bfrange (one code each, as a start or an array)
            let mut cm = String::from(
                "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
            );
            let half = chars.len() / 2;
            cm += &format!("{half} beginbfchar\n");
            for c in &chars[..half] {
                cm += &format!("<{:04X}> <{:04X}>\n", Made::glyph(*c), *c as u32);
            }
            cm += "endbfchar\n";
            cm += &format!("{} beginbfrange\n", chars.len() - half);
            for c in &chars[half..] {
                let g = Made::glyph(*c);
                if self.array_range {
                    cm += &format!("<{g:04X}> <{g:04X}> [<{:04X}>]\n", *c as u32);
                } else {
                    cm += &format!("<{g:04X}> <{g:04X}> <{:04X}>\n", *c as u32);
                }
            }
            cm += "endbfrange\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";
            // a one-byte font for the header: codes 1.. for its letters
            let hchars: Vec<char> = {
                let mut v: Vec<char> = self.header.iter().flat_map(|h| h.chars()).collect();
                v.sort();
                v.dedup();
                v
            };
            let mut cm1 = String::from("begincmap\n");
            cm1 += &format!("{} beginbfchar\n", hchars.len());
            for (i, c) in hchars.iter().enumerate() {
                cm1 += &format!("<{:02X}> <{:04X}>\n", i + 1, *c as u32);
            }
            cm1 += "endbfchar\nendcmap\n";
            let code1 = |c: char| hchars.iter().position(|x| *x == c).map_or(0, |i| i + 1);

            let mut content = String::from("q\n1 0 0 -1 0 792 cm\n");
            if let Some(h) = &self.header {
                content += "BT\n/F2 9 Tf\n1 0 0 -1 14 380 Tm\n";
                for c in h.chars() {
                    content += &format!("<{:02X}> Tj\n5 0 Td\n", code1(c));
                }
                content += "ET\n";
            }
            for (y, label, amount) in &self.rows {
                content += &format!("BT\n/F1 10 Tf\n1 0 0 -1 400 {y} Tm\n");
                if self.tj_arrays {
                    let hex: String = label.chars().map(|c| format!("{:04X}", Made::glyph(c))).collect();
                    content += &format!("[<{hex}>] TJ\n");
                } else {
                    for c in label.chars() {
                        content += &format!("<{:04X}> Tj\n6 0 Td\n", Made::glyph(c));
                    }
                }
                content += "ET\n";
                // right-aligned at 700
                let x = 700.0 - 6.0 * amount.chars().count() as f64;
                content += &format!("BT\n/F1 10 Tf\n1 0 0 -1 {x} {y} Tm\n");
                if self.tj_arrays {
                    let parts: Vec<String> = amount.chars().map(|c| format!("<{:04X}>", Made::glyph(c))).collect();
                    content += &format!("[{}] TJ\n", parts.join(" -10 "));
                } else {
                    for c in amount.chars() {
                        content += &format!("<{:04X}> Tj\n6 0 Td\n", Made::glyph(c));
                    }
                }
                content += "ET\n";
            }
            content += "Q\n";

            let stream = |data: &[u8], compress: bool| -> (String, Vec<u8>) {
                if compress {
                    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
                    z.write_all(data).unwrap();
                    let b = z.finish().unwrap();
                    (format!("<< /Length {} /Filter /FlateDecode >>", b.len()), b)
                } else {
                    (format!("<< /Length {} >>", data.len()), data.to_vec())
                }
            };
            let mut objs: Vec<(String, Option<Vec<u8>>)> = vec![
                ("<< /Type /Catalog /Pages 2 0 R >>".into(), None),
                ("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), None),
                (
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R /F2 8 0 R >> >> /Contents 4 0 R >>"
                        .into(),
                    None,
                ),
            ];
            let (d, b) = stream(content.as_bytes(), self.compress);
            objs.push((d, Some(b)));
            let tu = if self.tounicode { " /ToUnicode 6 0 R" } else { "" };
            objs.push((
                format!("<< /Type /Font /Subtype /Type0 /BaseFont /AAAAAA+MadeUpSans /Encoding /Identity-H /DescendantFonts [7 0 R]{tu} >>"),
                None,
            ));
            let (d, b) = stream(cm.as_bytes(), self.compress);
            objs.push((d, Some(b)));
            objs.push(("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /AAAAAA+MadeUpSans >>".into(), None));
            objs.push(("<< /Type /Font /Subtype /Type3 /FontMatrix [1 0 0 1 0 0] /ToUnicode 9 0 R >>".into(), None));
            let (d, b) = stream(cm1.as_bytes(), self.compress);
            objs.push((d, Some(b)));
            let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
            for (i, (d, s)) in objs.iter().enumerate() {
                out.extend_from_slice(format!("{} 0 obj\n{d}\n", i + 1).as_bytes());
                if let Some(s) = s {
                    out.extend_from_slice(b"stream\n");
                    out.extend_from_slice(s);
                    out.extend_from_slice(b"\nendstream\n");
                }
                out.extend_from_slice(b"endobj\n");
            }
            out.extend_from_slice(b"trailer\n<< /Root 1 0 R >>\n%%EOF\n");
            out
        }
    }

    fn amounts_of(a: &Amounts) -> (f64, f64, f64, Option<&str>) {
        (a.subtotal, a.tax, a.total, a.currency.as_deref())
    }

    #[test]
    fn reads_the_amounts_through_the_fonts_maps() {
        let pdf = Made::invoice("12.34", "0.56", "12.90", "USD", 300.0).pdf();
        let a = read(&pdf).unwrap();
        assert_eq!(amounts_of(&a), (12.34, 0.56, 12.90, Some("USD")));
        // the rows drawn further down the page
        let a = read(&Made::invoice("7.65", "0.43", "8.08", "USD", 330.0).pdf()).unwrap();
        assert_eq!(amounts_of(&a), (7.65, 0.43, 8.08, Some("USD")));
    }

    #[test]
    fn ranges_as_arrays_tj_arrays_and_plain_streams() {
        let mut m = Made::invoice("3.21", "0.17", "3.38", "CAD", 300.0);
        m.array_range = true;
        assert_eq!(amounts_of(&read(&m.pdf()).unwrap()), (3.21, 0.17, 3.38, Some("CAD")));
        m.tj_arrays = true;
        assert_eq!(amounts_of(&read(&m.pdf()).unwrap()), (3.21, 0.17, 3.38, Some("CAD")));
        m.compress = false;
        assert_eq!(amounts_of(&read(&m.pdf()).unwrap()), (3.21, 0.17, 3.38, Some("CAD")));
    }

    #[test]
    fn thousands_and_a_tax_rate_in_the_label() {
        let mut m = Made::invoice("1,234.50", "86.42", "1,320.92", "USD", 300.0);
        assert_eq!(amounts_of(&read(&m.pdf()).unwrap()), (1234.5, 86.42, 1320.92, Some("USD")));
        m.rows[2].1 = "Sales Tax (7%)".into();
        assert_eq!(amounts_of(&read(&m.pdf()).unwrap()), (1234.5, 86.42, 1320.92, Some("USD")));
        // a literal string in a simple font with no map reads as it is
        let mut lit = b"%PDF-1.4\n1 0 obj\n<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> /Contents 3 0 R >>\nendobj\n2 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_vec();
        let c = b"BT /F1 10 Tf 1 0 0 1 400 300 Tm (Subtotal) Tj 200 0 Td (20.00) Tj ET\nBT /F1 10 Tf 1 0 0 1 400 280 Tm (VAT \\(20%\\)) Tj 200 0 Td (4.00) Tj ET\nBT /F1 10 Tf 1 0 0 1 400 260 Tm [(Total Amount) -300 (\\(EUR\\))] TJ 200 0 Td (24.00) Tj ET";
        lit.extend_from_slice(format!("3 0 obj\n<< /Length {} >>\nstream\n", c.len()).as_bytes());
        lit.extend_from_slice(c);
        lit.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");
        assert_eq!(amounts_of(&read(&lit).unwrap()), (20.0, 4.0, 24.0, Some("EUR")));
    }

    #[test]
    fn nothing_when_unreadable_or_not_adding_up() {
        // no map: glyph ids only
        let mut m = Made::invoice("12.34", "0.56", "12.90", "USD", 300.0);
        m.tounicode = false;
        assert_eq!(read(&m.pdf()), None);
        // cut short
        let pdf = Made::invoice("12.34", "0.56", "12.90", "USD", 300.0).pdf();
        assert_eq!(read(&pdf[..pdf.len() / 3]), None);
        // the sum is off
        assert_eq!(read(&Made::invoice("12.34", "0.56", "13.90", "USD", 300.0).pdf()), None);
        // no total
        let mut m = Made::invoice("12.34", "0.56", "12.90", "USD", 300.0);
        m.rows.pop();
        assert_eq!(read(&m.pdf()), None);
        assert_eq!(read(b"%PDF-1.4\nnothing"), None);
        assert_eq!(read(b""), None);
    }

    #[test]
    fn a_stream_that_inflates_too_far_is_not_read() {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(&vec![b' '; (MAX_INFLATED as usize) + 10]).unwrap();
        let bomb = z.finish().unwrap();
        assert_eq!(inflate(&bomb), None);
        let mut pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Page /Contents 2 0 R >>\nendobj\n".to_vec();
        pdf.extend_from_slice(
            format!("2 0 obj\n<< /Length {} /Filter /FlateDecode >>\nstream\n", bomb.len()).as_bytes(),
        );
        pdf.extend_from_slice(&bomb);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        assert_eq!(read(&pdf), None);
    }

    #[test]
    fn a_hostile_content_stream_ends_without_harm() {
        // closing brackets by the hundred thousand, arrays nested deep, dictionaries one after another: read in a loop
        let mut c = String::from("BT /F1 10 Tf ");
        c += &")".repeat(200_000);
        c += &"[".repeat(50_000);
        c += &"<<>>".repeat(50_000);
        c += " ET";
        let mut pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Page /Contents 2 0 R >>\nendobj\n".to_vec();
        pdf.extend_from_slice(
            format!("2 0 obj\n<< /Length {} >>\nstream\n{c}\nendstream\nendobj\n", c.len()).as_bytes(),
        );
        assert_eq!(read(&pdf), None);
        // a map that claims every code there is
        let m = cmap(b"beginbfrange\n<0000> <FFFF> <0041>\n<0000> <FFFF> <0041>\nendbfrange\n", &mut Budget::new());
        assert!(m.len() <= MAX_CODES);
    }

    #[test]
    fn numbers_and_labels() {
        assert_eq!(last_number("Total Amount (USD) 1,320.92"), Some(1320.92));
        assert_eq!(last_number("$23.45."), Some(23.45));
        assert_eq!(last_number("none"), None);
        assert!(is_tax_label("totaltax0.10"));
        assert!(is_tax_label("salestax0.10"));
        assert!(is_tax_label("tax(%)"));
        assert!(!is_tax_label("taxid:ca"));
        assert!(!is_tax_label("totalamount(usd)"));
        assert!(is_tax_label("vat(20%)4.00"));
        assert!(!is_tax_label("vatregno.gb123456789"));
        assert!(!is_tax_label("vatid:de123"));
    }

    fn rows(v: &[(f64, &str)]) -> Vec<Row> {
        v.iter().map(|(y, t)| Row { page: 0, y: *y, text: t.to_string() }).collect()
    }

    #[test]
    fn a_vat_number_row_is_not_the_tax() {
        // the number rows come first (read from the top), the tax that adds up wins
        let r = rows(&[
            (10.0, "VAT Reg No. GB123456789"),
            (20.0, "VAT: GB 987654321"),
            (90.0, "Subtotal 20.00"),
            (100.0, "VAT (20%) 4.00"),
            (110.0, "Total Amount (EUR) 24.00"),
        ]);
        assert_eq!(amounts_of(&amounts(&r).unwrap()), (20.0, 4.0, 24.0, Some("EUR")));
    }

    #[test]
    fn letters_whose_lower_case_is_longer_do_not_move_the_amount() {
        // `İ` is two bytes, its lower case three: the amount is read after the word in the text itself
        let r =
            rows(&[(90.0, "Subtotal İİ 10.00"), (100.0, "VAT: İİİİ tax 1.25"), (110.0, "Total Amount (TRY) İ 11.25")]);
        assert_eq!(amounts_of(&amounts(&r).unwrap()), (10.0, 1.25, 11.25, Some("TRY")));
        // and a label with nothing after it reads as nothing, without harm
        assert_eq!(amounts(&rows(&[(1.0, "VAT İ tax"), (2.0, "Subtotal İ"), (3.0, "Total Amount İ")])), None);
    }

    #[test]
    fn a_length_past_the_end_is_not_followed() {
        // a length that wraps around when added to where the stream starts
        let pdf = b"%PDF-1.4\n1 0 obj << /Length 18446744073709551615 >>stream\nendstream endobj\n2 0 obj << /Type /Page /Contents 1 0 R >> endobj\n";
        assert_eq!(read(pdf), None);
        let pdf = b"%PDF-1.4\n1 0 obj << /Length 4294967295 >>stream\nendstream endobj\n";
        assert_eq!(read(pdf), None);
    }

    /// A one-page file whose page draws `refs` (its `/Contents`), with the objects given after it.
    fn file_of(contents: &str, objs: &[Vec<u8>]) -> Vec<u8> {
        let mut pdf = format!("%PDF-1.4\n1 0 obj\n<< /Type /Page /Contents {contents} >>\nendobj\n").into_bytes();
        for (i, o) in objs.iter().enumerate() {
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 2).as_bytes());
            pdf.extend_from_slice(o);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        pdf
    }

    fn flate_stream(data: &[u8]) -> Vec<u8> {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(data).unwrap();
        let b = z.finish().unwrap();
        let mut o = format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", b.len()).into_bytes();
        o.extend_from_slice(&b);
        o.extend_from_slice(b"\nendstream");
        o
    }

    #[test]
    fn a_stream_named_over_and_over_is_read_within_the_budget() {
        // one stream of 2 MiB (a few kB in the file), named 150,000 times by the page: read once
        let s = flate_stream(&vec![b' '; MAX_INFLATED as usize]);
        let refs = format!("[{}]", "2 0 R ".repeat(150_000));
        assert_eq!(read(&file_of(&refs, std::slice::from_ref(&s))), None);
        // and by a thousand pages: the file's budget runs out after a few
        let mut pdf = file_of("2 0 R", &[s]);
        for i in 0..1000 {
            pdf.extend_from_slice(format!("{} 0 obj\n<< /Type /Page /Contents 2 0 R >>\nendobj\n", i + 10).as_bytes());
        }
        assert_eq!(read(&pdf), None);
        let mut b = Budget::new();
        let objs = objects(&pdf);
        let mut n = 0;
        while objs.get(&2).and_then(|o| o.data(&mut b)).is_some() {
            n += 1;
        }
        assert_eq!(n, (MAX_TOTAL_INFLATED / MAX_INFLATED) as usize - 1);
    }

    #[test]
    fn a_map_that_names_the_same_codes_over_and_over_stops() {
        // every two-byte code, 10,000 times over (each 65,536 puts): the map stops at the most it takes
        let c = format!("beginbfrange\n{}endbfrange\n", "<0000> <FFFF> <0041>\n".repeat(10_000));
        let mut b = Budget::new();
        let m = cmap(c.as_bytes(), &mut b);
        assert_eq!(m.len(), 65_536);
        // the work spent is the most one map takes (each put: one step and one for its one letter)
        assert_eq!(MAX_STEPS - b.steps, 2 * MAX_CODES as u64);
        // the same one code by `bfchar`, 100,000 times
        let c = format!("beginbfchar\n{}endbfchar\n", "<0001> <0042>\n".repeat(100_000));
        let mut b = Budget::new();
        assert_eq!(cmap(c.as_bytes(), &mut b).len(), 1);
        assert_eq!(MAX_STEPS - b.steps, 5 * MAX_CODES as u64);
    }

    #[test]
    fn many_objects_before_one_end_and_many_rows_are_read_in_one_pass() {
        // half a million `obj` with one `endobj` at the end of the file (4 MB)
        let mut pdf = b"%PDF-1.4\n".to_vec();
        pdf.extend_from_slice(&b"1 0 obj ".repeat(500_000));
        pdf.extend_from_slice(b"endobj\n");
        assert_eq!(read(&pdf), None);
        // a hundred thousand runs of text, each on its own row
        let mut c = String::new();
        for i in 0..100_000 {
            c += &format!("BT 1 0 0 1 10 {} Tm (a) Tj ET\n", i * 3);
        }
        let mut b = Budget::new();
        let p = text_pieces(c.as_bytes(), &HashMap::new(), &mut b);
        assert_eq!(p.len(), 100_000);
        assert_eq!(rows_of(p).len(), 100_000);
        // runs at nearly the same height make one row, the first one made near enough
        let p = |y: f64, x: f64, t: &str| Piece { x, y, size: 10.0, text: t.into() };
        let r = rows_of(vec![p(100.0, 10.0, "A"), p(101.9, 200.0, "B"), p(103.5, 10.0, "C"), p(98.1, 300.0, "D")]);
        let got: Vec<(f64, String)> = r.into_iter().map(|r| (r.y, r.text)).collect();
        assert_eq!(got, vec![(100.0, "A B D".to_string()), (103.5, "C".to_string())]);
    }

    /// Reads every PDF in the folder `SM_INVOICE_PDF_DIR` names and prints only the amounts (a check on a machine
    /// that has real invoices; nothing of them is kept here).
    #[test]
    #[ignore = "reads a local folder of invoices named by SM_INVOICE_PDF_DIR"]
    fn local_invoices() {
        let Ok(dir) = std::env::var("SM_INVOICE_PDF_DIR") else { return };
        let mut names: Vec<_> = std::fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
        names.sort();
        let (mut ok, mut n) = (0, 0);
        for (i, p) in names.iter().filter(|p| p.extension().is_some_and(|x| x == "pdf")).enumerate() {
            n += 1;
            let b = std::fs::read(p).unwrap();
            match read(&b) {
                Some(a) => {
                    ok += 1;
                    let adds = ((a.subtotal + a.tax) - a.total).abs() < 0.005;
                    println!(
                        "#{:02} subtotal {:.2} tax {:.2} total {:.2} {:?} adds_up {adds}",
                        i + 1,
                        a.subtotal,
                        a.tax,
                        a.total,
                        a.currency
                    );
                }
                None => println!("#{:02} not read", i + 1),
            }
        }
        println!("read {ok} of {n}");
    }
}
