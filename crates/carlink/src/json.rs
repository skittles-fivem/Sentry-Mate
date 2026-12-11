//! The strict JSON reader of D.1, used for every payload (and the outer envelope and Pi log lines).
//!
//! It reads exactly RFC 8259 JSON, and refuses more:
//! - a leading byte order mark, and bytes that are not UTF-8;
//! - duplicate keys in any object, at any depth (keys compared after unescaping, so `"a"` and `"a"` are the
//!   same key);
//! - any number with a fraction or an exponent (`80.0`, `8e1`), a leading zero (`080`), `-0`, or a value outside
//!   −(2^53−1)..=2^53−1: every number on the wire is a JSON-safe integer;
//! - `\u` escapes that leave a surrogate unpaired;
//! - nesting deeper than [`MAX_DEPTH`] levels, the top object counting as level 1. That is exactly what
//!   `serde_json::from_slice` accepts with its default recursion limit (it refuses 128 levels), so a Pi reading
//!   with serde_json agrees; `encoding.json` has both edges;
//! - anything but an object at the top.
//!
//! Whether a number may be negative is a rule of each field, checked by the schema, not here.

use serde_json::{Map, Number, Value};

/// The largest magnitude of a wire integer: 2^53 − 1.
pub const MAX_INT: i64 = (1 << 53) - 1;
/// Arrays and objects nested deeper than this are refused (the top object is level 1).
pub const MAX_DEPTH: usize = 127;

/// Why a text is not strict JSON. [`JsonError::code`] is the word the vectors use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonError {
    Bom,
    BadUtf8,
    /// Not JSON at all (byte offset).
    Syntax(usize),
    DuplicateKey(String),
    /// A fraction, an exponent, a leading zero or `-0`.
    BadNumber,
    /// An integer beyond ±(2^53−1).
    OutOfRange,
    LoneSurrogate,
    TooDeep,
    /// Valid JSON whose top value is not an object.
    NotObject,
}

impl JsonError {
    pub fn code(&self) -> &'static str {
        match self {
            JsonError::Bom => "bom",
            JsonError::BadUtf8 => "bad_utf8",
            JsonError::Syntax(_) => "bad_json",
            JsonError::DuplicateKey(_) => "duplicate_key",
            JsonError::BadNumber => "bad_number",
            JsonError::OutOfRange => "number_out_of_range",
            JsonError::LoneSurrogate => "lone_surrogate",
            JsonError::TooDeep => "too_deep",
            JsonError::NotObject => "not_object",
        }
    }
}

/// Reads one payload: strict JSON whose top value is an object.
pub fn parse_object(bytes: &[u8]) -> Result<Map<String, Value>, JsonError> {
    match parse(bytes)? {
        Value::Object(m) => Ok(m),
        _ => Err(JsonError::NotObject),
    }
}

/// Reads one strict JSON value (any type at the top).
pub fn parse(bytes: &[u8]) -> Result<Value, JsonError> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(JsonError::Bom);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| JsonError::BadUtf8)?;
    let mut p = Parser { s: text.as_bytes(), i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(JsonError::Syntax(p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.s.get(self.i) {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, b: u8) -> Result<(), JsonError> {
        if self.peek() == Some(b) {
            self.i += 1;
            Ok(())
        } else {
            Err(JsonError::Syntax(self.i))
        }
    }

    fn lit(&mut self, word: &[u8], v: Value) -> Result<Value, JsonError> {
        if self.s[self.i..].starts_with(word) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(JsonError::Syntax(self.i))
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, JsonError> {
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b't') => self.lit(b"true", Value::Bool(true)),
            Some(b'f') => self.lit(b"false", Value::Bool(false)),
            Some(b'n') => self.lit(b"null", Value::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(JsonError::Syntax(self.i)),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::TooDeep);
        }
        self.eat(b'{')?;
        let mut m = Map::new();
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Value::Object(m));
        }
        loop {
            self.ws();
            if self.peek() != Some(b'"') {
                return Err(JsonError::Syntax(self.i));
            }
            let k = self.string()?;
            self.ws();
            self.eat(b':')?;
            self.ws();
            let v = self.value(depth)?;
            if m.contains_key(&k) {
                return Err(JsonError::DuplicateKey(k));
            }
            m.insert(k, v);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Value::Object(m));
                }
                _ => return Err(JsonError::Syntax(self.i)),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError::TooDeep);
        }
        self.eat(b'[')?;
        let mut a = Vec::new();
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Value::Array(a));
        }
        loop {
            self.ws();
            a.push(self.value(depth)?);
            self.ws();
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Array(a));
                }
                _ => return Err(JsonError::Syntax(self.i)),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        let h = self.s.get(self.i..self.i + 4).ok_or(JsonError::Syntax(self.i))?;
        let mut v = 0u32;
        for &c in h {
            let d = (c as char).to_digit(16).ok_or(JsonError::Syntax(self.i))?;
            v = v * 16 + d;
        }
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.eat(b'"')?;
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c < 0x20 {
                    break;
                }
                self.i += 1;
            }
            // (the input is valid UTF-8 and the stops are ASCII, so this slice is whole characters)
            out.push_str(std::str::from_utf8(&self.s[start..self.i]).map_err(|_| JsonError::BadUtf8)?);
            match self.peek() {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let e = self.peek().ok_or(JsonError::Syntax(self.i))?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let c = if (0xD800..0xDC00).contains(&hi) {
                                if self.s.get(self.i..self.i + 2) != Some(b"\\u") {
                                    return Err(JsonError::LoneSurrogate);
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(JsonError::LoneSurrogate);
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                return Err(JsonError::LoneSurrogate);
                            } else {
                                hi
                            };
                            out.push(char::from_u32(c).ok_or(JsonError::LoneSurrogate)?);
                        }
                        _ => return Err(JsonError::Syntax(self.i - 1)),
                    }
                }
                _ => return Err(JsonError::Syntax(self.i)),
            }
        }
    }

    fn number(&mut self) -> Result<Value, JsonError> {
        let neg = self.peek() == Some(b'-');
        if neg {
            self.i += 1;
        }
        let int_start = self.i;
        while let Some(b'0'..=b'9') = self.peek() {
            self.i += 1;
        }
        let digits = &self.s[int_start..self.i];
        if digits.is_empty() {
            return Err(JsonError::Syntax(self.i));
        }
        // a fraction or an exponent: valid JSON, refused here
        if let Some(b'.' | b'e' | b'E') = self.peek() {
            return Err(JsonError::BadNumber);
        }
        if digits.len() > 1 && digits[0] == b'0' {
            return Err(JsonError::BadNumber);
        }
        if neg && digits == b"0" {
            return Err(JsonError::BadNumber);
        }
        if digits.len() > 16 {
            return Err(JsonError::OutOfRange);
        }
        let mut v: i64 = 0;
        for &d in digits {
            v = v * 10 + i64::from(d - b'0');
        }
        if v > MAX_INT {
            return Err(JsonError::OutOfRange);
        }
        Ok(Value::Number(Number::from(if neg { -v } else { v })))
    }
}

/// An integer field: `Some` only for a JSON integer (the reader allows no other numbers).
pub fn int(v: &Value) -> Option<i64> {
    v.as_i64()
}

/// A non-negative integer field.
pub fn uint(v: &Value) -> Option<u64> {
    v.as_i64().and_then(|n| u64::try_from(n).ok())
}
