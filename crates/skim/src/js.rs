//! JavaScript value semantics the reference runtime gave for free: property order of plain objects,
//! Number::toString, JSON.stringify and JSON.parse, and UTF-16 code-unit string order.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write as _;

use indexmap::IndexMap;

/// A JSON-like JS value. Bytes, Date, Set and Map are the non-plain objects YAML 1.1 tags produce.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Value>),
    Object(Object),
    /// A Node Buffer (`!!binary`).
    Bytes(Vec<u8>),
    /// A Date by its time value in ms (`!!timestamp`); NaN for an invalid date.
    Date(f64),
    /// A JS Set (`!!set`): JSON.stringify writes {}.
    Set(Vec<Value>),
    /// A JS Map (`!!omap`): JSON.stringify writes {}.
    Map(Vec<(Value, Value)>),
    /// A JS Symbol (the YAML merge key `Symbol(<<)`), by description.
    Symbol(String),
    /// A reference back to an enclosing object or array (a YAML alias to its own ancestor).
    Circular,
}

/// A plain JS object: integer-index keys ascending first, then string keys in insertion order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Object {
    index: BTreeMap<u32, Value>,
    named: IndexMap<String, Value>,
}

/// The array index a property key denotes, if any (canonical decimal in 0..=2^32-2).
fn array_index(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.is_empty()
        || b.len() > 10
        || !b.iter().all(u8::is_ascii_digit)
        || (b.len() > 1 && b[0] == b'0')
    {
        return None;
    }
    let n: u64 = key.parse().ok()?;
    (n <= 4_294_967_294).then_some(n as u32)
}

impl Object {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.index.len() + self.named.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sets a property; an existing key keeps its position.
    pub fn insert(&mut self, key: String, value: Value) {
        match array_index(&key) {
            Some(i) => {
                self.index.insert(i, value);
            }
            None => {
                self.named.insert(key, value);
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match array_index(key) {
            Some(i) => self.index.get(&i),
            None => self.named.get(key),
        }
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Properties in JS enumeration order.
    pub fn iter(&self) -> impl Iterator<Item = (String, &Value)> {
        self.index
            .iter()
            .map(|(k, v)| (k.to_string(), v))
            .chain(self.named.iter().map(|(k, v)| (k.clone(), v)))
    }

    pub fn keys(&self) -> Vec<String> {
        self.iter().map(|(k, _)| k).collect()
    }
}

impl FromIterator<(String, Value)> for Object {
    fn from_iter<T: IntoIterator<Item = (String, Value)>>(iter: T) -> Self {
        let mut o = Object::new();
        for (k, v) in iter {
            o.insert(k, v);
        }
        o
    }
}

impl Value {
    pub fn str(s: impl Into<String>) -> Value {
        Value::String(s.into())
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Value::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    /// JS typeof-style name used in messages: "object" for every object kind.
    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::String(_) => "string",
            _ => "object",
        }
    }

    /// JSON.stringify(value) for values without cycles.
    pub fn to_json(&self) -> String {
        self.try_to_json().expect("acyclic value")
    }

    /// JSON.stringify(value): None for undefined (a top-level symbol), Err for a cyclic value.
    pub fn try_to_json(&self) -> Result<String, String> {
        if self.contains_circular() {
            return Err("JSON.stringify cannot serialize cyclic structures.".into());
        }
        let mut out = String::new();
        write_json(&mut out, self);
        Ok(out)
    }

    /// JSON.stringify(value, null, 2) for values without cycles.
    pub fn to_json_pretty(&self) -> String {
        assert!(!self.contains_circular(), "acyclic value");
        let mut out = String::new();
        write_json_pretty(&mut out, self, 0);
        out
    }

    fn contains_circular(&self) -> bool {
        match self {
            Value::Circular => true,
            Value::Array(a) => a.iter().any(Value::contains_circular),
            Value::Object(o) => o.iter().any(|(_, v)| v.contains_circular()),
            _ => false,
        }
    }
}

/// Number.prototype.toString() for radix 10.
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n < 0.0 {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    dragonbox_ecma::Buffer::new().format_finite(n).to_owned()
}

/// String(value) for primitives (template-literal interpolation).
pub fn to_display(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(*n),
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                if matches!(x, Value::Null) {
                    String::new()
                } else {
                    to_display(x)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Date(t) => date_to_string(*t),
        Value::Bytes(b) => utf8_lossy(b),
        Value::Symbol(d) => format!("Symbol({d})"),
        Value::Set(_) => "[object Set]".into(),
        Value::Map(_) => "[object Map]".into(),
        _ => "[object Object]".into(),
    }
}

/// JSON.stringify of a string.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    write_quoted(&mut out, s);
    out
}

fn write_quoted(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_json(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_finite() {
                out.push_str(&number_to_string(*n));
            } else {
                out.push_str("null");
            }
        }
        Value::String(s) => write_quoted(out, s),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(out, x);
            }
            out.push(']');
        }
        Value::Object(o) => {
            out.push('{');
            let mut first = true;
            for (k, x) in o.iter() {
                if matches!(x, Value::Symbol(_)) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                write_quoted(out, &k);
                out.push(':');
                write_json(out, x);
            }
            out.push('}');
        }
        Value::Symbol(_) | Value::Circular => out.push_str("null"),
        Value::Bytes(b) => {
            out.push_str("{\"type\":\"Buffer\",\"data\":[");
            for (i, x) in b.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let _ = write!(out, "{x}");
            }
            out.push_str("]}");
        }
        Value::Date(t) => {
            if t.is_nan() {
                out.push_str("null");
            } else {
                write_quoted(out, &iso_date(*t));
            }
        }
        Value::Set(_) | Value::Map(_) => out.push_str("{}"),
    }
}

fn write_json_pretty(out: &mut String, v: &Value, depth: usize) {
    fn pad(out: &mut String, d: usize) {
        out.push('\n');
        out.push_str(&"  ".repeat(d));
    }
    match v {
        Value::Array(a) if !a.is_empty() => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, depth + 1);
                write_json_pretty(out, x, depth + 1);
            }
            pad(out, depth);
            out.push(']');
        }
        Value::Object(o) if o.iter().any(|(_, x)| !matches!(x, Value::Symbol(_))) => {
            out.push('{');
            let mut first = true;
            for (k, x) in o.iter() {
                if matches!(x, Value::Symbol(_)) {
                    continue;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                pad(out, depth + 1);
                write_quoted(out, &k);
                out.push_str(": ");
                write_json_pretty(out, x, depth + 1);
            }
            pad(out, depth);
            out.push('}');
        }
        other => write_json(out, other),
    }
}

/// Date.prototype.toISOString for a valid time value.
pub fn iso_date(t: f64) -> String {
    let ms_total = t as i64;
    let days = ms_total.div_euclid(86_400_000);
    let ms_day = ms_total.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    let (hh, mm, ss, ms) = (
        ms_day / 3_600_000,
        ms_day / 60_000 % 60,
        ms_day / 1000 % 60,
        ms_day % 1000,
    );
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    format!("{year}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{ms:03}Z")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Date.UTC(year, monthIndex, day, h, min, s, ms) with JS overflow arithmetic; NaN outside the time range.
pub fn date_utc(year: f64, month: f64, day: f64, h: f64, min: f64, s: f64, ms: f64) -> f64 {
    let [year, month, day, h, min, s, ms] = [year, month, day, h, min, s, ms].map(f64::trunc);
    let ym = year + (month / 12.0).floor();
    let mn = month.rem_euclid(12.0);
    let days = days_from_civil(ym as i64, mn as i64 + 1, 1) as f64 + day - 1.0;
    let t = days * 86_400_000.0 + h * 3_600_000.0 + min * 60_000.0 + s * 1000.0 + ms;
    if t.abs() > 8.64e15 {
        f64::NAN
    } else {
        t.trunc() + 0.0
    }
}

/// Buffer.toString() / TextDecoder: UTF-8 with WHATWG replacement of invalid sequences.
pub fn utf8_lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Date.prototype.toString in the local time zone: "Fri Dec 14 2001 07:00:00 GMT+0700 (<zone>)".
/// The zone name is the C library's abbreviation; JS engines print an ICU display name there.
pub fn date_to_string(t: f64) -> String {
    if t.is_nan() {
        return "Invalid Date".into();
    }
    let secs = (t / 1000.0).floor() as libc::time_t;
    // SAFETY: localtime_r writes only into the provided tm.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
    let (off_s, zone) = if ok {
        let zone = if tm.tm_zone.is_null() {
            String::new()
        } else {
            unsafe { std::ffi::CStr::from_ptr(tm.tm_zone) }
                .to_string_lossy()
                .into_owned()
        };
        (tm.tm_gmtoff as i64, zone)
    } else {
        (0, "UTC".into())
    };
    let local = t + off_s as f64 * 1000.0;
    let days = (local / 86_400_000.0).floor() as i64;
    let (y, m, d) = civil_from_days(days);
    let ms_day = (local as i64).rem_euclid(86_400_000);
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let mon = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][m as usize - 1];
    let year = if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("{y:04}")
    };
    let sign = if off_s < 0 { '-' } else { '+' };
    let off = off_s.abs() / 60;
    format!(
        "{wd} {mon} {d:02} {year} {:02}:{:02}:{:02} GMT{sign}{:02}{:02} ({zone})",
        ms_day / 3_600_000,
        ms_day / 60_000 % 60,
        ms_day / 1000 % 60,
        off / 60,
        off % 60
    )
}

/// The global parseInt(s, radix) for radix 2..=36 (correctly rounded, like V8 and JSC).
pub fn parse_int(s: &str, radix: u32) -> f64 {
    let t = s.trim_start_matches(is_js_whitespace);
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, t) = if (radix == 16 || radix == 0) && (t.starts_with("0x") || t.starts_with("0X"))
    {
        (16, &t[2..])
    } else {
        (if radix == 0 { 10 } else { radix }, t)
    };
    let digits: Vec<u32> = t.chars().map_while(|c| c.to_digit(radix)).collect();
    if digits.is_empty() {
        return f64::NAN;
    }
    let n = if radix == 10 {
        t[..digits.len()].parse::<f64>().unwrap_or(f64::NAN)
    } else if radix.is_power_of_two() {
        pow2_radix_value(&digits, radix)
    } else {
        digits
            .iter()
            .fold(0.0, |acc, &d| acc * radix as f64 + d as f64)
    };
    if neg { -n } else { n }
}

/// Correctly rounded value of digits in a power-of-two radix (round half to even on the bits).
fn pow2_radix_value(digits: &[u32], radix: u32) -> f64 {
    let bits = radix.trailing_zeros();
    let mut mant: u128 = 0;
    let mut exp: i32 = 0;
    let mut sticky = false;
    for &d in digits {
        if mant >> 100 != 0 {
            sticky |= d != 0;
            exp += bits as i32;
        } else {
            mant = (mant << bits) | d as u128;
        }
    }
    if mant == 0 {
        return 0.0;
    }
    let len = 128 - mant.leading_zeros() as i32;
    if len <= 53 {
        return mant as f64 * 2f64.powi(exp);
    }
    let shift = len - 53;
    let kept = mant >> shift;
    let rem = mant & ((1u128 << shift) - 1);
    let half = 1u128 << (shift - 1);
    let round_up =
        rem > half || (rem == half && (sticky || kept & 1 == 1)) || (rem == half && sticky);
    let kept = if round_up { kept + 1 } else { kept };
    (kept as f64) * 2f64.powi(exp + shift)
}

/// The global parseFloat(s).
pub fn parse_float(s: &str) -> f64 {
    let t = s.trim_start_matches(is_js_whitespace);
    let b = t.as_bytes();
    let mut i = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        i += 1;
    }
    if t[i..].starts_with("Infinity") {
        return if b[0] == b'-' {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let ds = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut digits = i - ds;
    if i < b.len() && b[i] == b'.' {
        let f = i + 1;
        let mut j = f;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        digits += j - f;
        if digits > 0 {
            i = j;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let es = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > es {
            i = j;
        }
    }
    t[..i].parse::<f64>().unwrap_or(f64::NAN)
}

/// Number(s) for strings (StringToNumber).
pub fn to_number(s: &str) -> f64 {
    let t = s.trim_matches(is_js_whitespace);
    if t.is_empty() {
        return 0.0;
    }
    let b = t.as_bytes();
    if b.len() > 2 && b[0] == b'0' {
        let radix = match b[1] {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => 0,
        };
        if radix != 0 {
            return if t[2..].chars().all(|c| c.is_digit(radix)) {
                pow2_radix_value(
                    &t[2..]
                        .chars()
                        .map(|c| c.to_digit(radix).unwrap())
                        .collect::<Vec<_>>(),
                    radix,
                )
            } else {
                f64::NAN
            };
        }
    }
    match t.strip_prefix(['+', '-']).unwrap_or(t) {
        "Infinity" => {
            return if b[0] == b'-' {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            };
        }
        r if r.starts_with(['i', 'I', 'n', 'N']) => return f64::NAN,
        _ => {}
    }
    if !t
        .bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// JS WhiteSpace and LineTerminator code points (String.prototype.trim).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{A}' | '\u{B}' | '\u{C}' | '\u{D}' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// decodeURIComponent; Err carries String(error).
pub fn decode_uri_component(s: &str) -> Result<String, String> {
    let err = || "URIError: URI error".to_string();
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut out: Vec<u16> = Vec::with_capacity(units.len());
    let hex = |i: usize| -> Option<u8> {
        let h = |c: u16| (c < 128).then(|| (c as u8 as char).to_digit(16)).flatten();
        Some((h(*units.get(i + 1)?)? * 16 + h(*units.get(i + 2)?)?) as u8)
    };
    let mut i = 0;
    while i < units.len() {
        if units[i] != 0x25 {
            out.push(units[i]);
            i += 1;
            continue;
        }
        let b0 = hex(i).ok_or_else(err)?;
        if b0 < 0x80 {
            out.push(b0 as u16);
            i += 3;
            continue;
        }
        let n = match b0 {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => return Err(err()),
        };
        let mut bytes = vec![b0];
        for k in 1..n {
            let j = i + 3 * k;
            if units.get(j) != Some(&0x25) {
                return Err(err());
            }
            let b = hex(j).ok_or_else(err)?;
            if b & 0xC0 != 0x80 {
                return Err(err());
            }
            bytes.push(b);
        }
        let c = std::str::from_utf8(&bytes)
            .map_err(|_| err())?
            .chars()
            .next()
            .ok_or_else(err)?;
        let mut buf = [0u16; 2];
        out.extend_from_slice(c.encode_utf16(&mut buf));
        i += 3 * n;
    }
    Ok(String::from_utf16_lossy(&out))
}

/// JS string comparison: UTF-16 code-unit order.
pub fn cmp_utf16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// String.prototype.slice(start, end) in UTF-16 units (non-negative bounds).
pub fn slice_utf16(s: &str, start: usize, end: usize) -> String {
    let units: Vec<u16> = s.encode_utf16().collect();
    let end = end.min(units.len());
    let start = start.min(end);
    String::from_utf16_lossy(&units[start..end])
}

/// text.replace(/\s+/g, " ").trim()
pub fn collapse_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if is_js_whitespace(c) {
            space = true;
        } else {
            if space && !out.is_empty() {
                out.push(' ');
            }
            space = false;
            out.push(c);
        }
    }
    out
}

/// text.replace(/\s+/g, "")
pub fn strip_ws(text: &str) -> String {
    text.chars().filter(|c| !is_js_whitespace(*c)).collect()
}

/// String.prototype.trim.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// Math.round: halves round toward +Infinity.
pub fn math_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let f = x.floor();
    if x - f >= 0.5 { f + 1.0 } else { f }
}

/// String.prototype.length.
pub fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// Sorts strings like Array.prototype.sort() without a comparator.
pub fn sort_strings(v: &mut [String]) {
    v.sort_by(|a, b| cmp_utf16(a, b));
}

/// String.prototype.toLowerCase (full Unicode mapping, final sigma by context).
pub fn to_lower(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == 'Σ' && is_final_sigma(&chars, i) {
            out.push('ς');
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

/// String.prototype.toUpperCase (full Unicode mapping).
pub fn to_upper(s: &str) -> String {
    s.to_uppercase()
}

fn is_final_sigma(chars: &[char], i: usize) -> bool {
    let cased = |c: char| c.is_lowercase() || c.is_uppercase();
    let ignorable = |c: char| {
        matches!(
            c,
            '\'' | '.' | ':' | '^' | '`' | '\u{AD}' | '\u{B7}' | '\u{2019}'
        ) || unicode_case_ignorable(c)
    };
    let before = chars[..i]
        .iter()
        .rev()
        .find(|&&c| !ignorable(c))
        .is_some_and(|&c| cased(c));
    let after = chars[i + 1..]
        .iter()
        .find(|&&c| !ignorable(c))
        .is_some_and(|&c| cased(c));
    before && !after
}

fn unicode_case_ignorable(c: char) -> bool {
    // combining marks are case-ignorable
    matches!(c as u32, 0x300..=0x36F | 0x483..=0x489 | 0x591..=0x5BD | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

/// JSON.parse with JS semantics: last duplicate wins at the first position, numbers as f64.
pub fn parse_json(text: &str) -> Result<Value, String> {
    let mut p = JsonParser {
        s: text.as_bytes(),
        i: 0,
        text,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.s.len() {
        return Err(p.unexpected());
    }
    Ok(v)
}

struct JsonParser<'a> {
    s: &'a [u8],
    i: usize,
    text: &'a str,
}

impl JsonParser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn unexpected(&self) -> String {
        match self.text[self.i..].chars().next() {
            None => "JSON Parse error: Unexpected EOF".into(),
            Some(c) => format!("JSON Parse error: Unexpected identifier \"{c}\""),
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > 10_000 {
            return Err("JSON Parse error: Exceeds maximum depth".into());
        }
        match self.s.get(self.i) {
            Some(b'{') => {
                self.i += 1;
                let mut o = Object::new();
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    return Ok(Value::Object(o));
                }
                loop {
                    self.ws();
                    if self.s.get(self.i) != Some(&b'"') {
                        return Err(self.unexpected());
                    }
                    let k = self.string()?;
                    self.ws();
                    if self.s.get(self.i) != Some(&b':') {
                        return Err(self.unexpected());
                    }
                    self.i += 1;
                    self.ws();
                    let v = self.value(depth + 1)?;
                    o.insert(k, v);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b'}') => {
                            self.i += 1;
                            return Ok(Value::Object(o));
                        }
                        _ => return Err(self.unexpected()),
                    }
                }
            }
            Some(b'[') => {
                self.i += 1;
                let mut a = Vec::new();
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    return Ok(Value::Array(a));
                }
                loop {
                    self.ws();
                    a.push(self.value(depth + 1)?);
                    self.ws();
                    match self.s.get(self.i) {
                        Some(b',') => self.i += 1,
                        Some(b']') => {
                            self.i += 1;
                            return Ok(Value::Array(a));
                        }
                        _ => return Err(self.unexpected()),
                    }
                }
            }
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b't') if self.s[self.i..].starts_with(b"true") => {
                self.i += 4;
                Ok(Value::Bool(true))
            }
            Some(b'f') if self.s[self.i..].starts_with(b"false") => {
                self.i += 5;
                Ok(Value::Bool(false))
            }
            Some(b'n') if self.s[self.i..].starts_with(b"null") => {
                self.i += 4;
                Ok(Value::Null)
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.unexpected()),
        }
    }

    fn number(&mut self) -> Result<Value, String> {
        let start = self.i;
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        let digits = |p: &mut Self| {
            let st = p.i;
            while p.i < p.s.len() && p.s[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i - st
        };
        match self.s.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return Err(self.unexpected()),
        }
        if self.s.get(self.i) == Some(&b'.') {
            self.i += 1;
            if digits(self) == 0 {
                return Err(self.unexpected());
            }
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                return Err(self.unexpected());
            }
        }
        let n: f64 = self.text[start..self.i]
            .parse()
            .map_err(|_| self.unexpected())?;
        Ok(Value::Number(n))
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1;
        let mut units: Vec<u16> = Vec::new();
        loop {
            let Some(&b) = self.s.get(self.i) else {
                return Err("JSON Parse error: Unterminated string".into());
            };
            match b {
                b'"' => {
                    self.i += 1;
                    return Ok(String::from_utf16_lossy(&units));
                }
                b'\\' => {
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else {
                        return Err("JSON Parse error: Unterminated string".into());
                    };
                    self.i += 1;
                    match e {
                        b'"' => units.push(0x22),
                        b'\\' => units.push(0x5C),
                        b'/' => units.push(0x2F),
                        b'b' => units.push(8),
                        b'f' => units.push(12),
                        b'n' => units.push(10),
                        b'r' => units.push(13),
                        b't' => units.push(9),
                        b'u' => {
                            let hex = self
                                .text
                                .get(self.i..self.i + 4)
                                .filter(|h| h.bytes().all(|c| c.is_ascii_hexdigit()));
                            let Some(hex) = hex else {
                                return Err("JSON Parse error: Invalid escape character u".into());
                            };
                            units.push(u16::from_str_radix(hex, 16).unwrap());
                            self.i += 4;
                        }
                        _ => {
                            return Err(format!(
                                "JSON Parse error: Invalid escape character {}",
                                e as char
                            ));
                        }
                    }
                }
                0..=0x1F => return Err("JSON Parse error: Unterminated string".into()),
                _ => {
                    let c = self.text[self.i..].chars().next().unwrap();
                    let mut buf = [0u16; 2];
                    units.extend_from_slice(c.encode_utf16(&mut buf));
                    self.i += c.len_utf8();
                }
            }
        }
    }
}

/// Number.prototype.toFixed(digits) for finite values below 1e21: the exact decimal value of the double, ties rounded
/// away from zero (Rust rounds them to even).
pub fn to_fixed(x: f64, digits: usize) -> String {
    if !x.is_finite() || x.abs() >= 1e21 {
        return number_to_string(x);
    }
    let exact = format!("{:.1100}", x.abs());
    let (int, frac) = exact.split_once('.').expect("fraction digits");
    let (kept, rest) = frac.split_at(digits);
    let mut digits_vec: Vec<u8> = format!("{int}{kept}").bytes().collect();
    let round_up = rest.as_bytes()[0] >= b'5';
    if round_up {
        let mut i = digits_vec.len();
        loop {
            if i == 0 {
                digits_vec.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits_vec[i] == b'9' {
                digits_vec[i] = b'0';
            } else {
                digits_vec[i] += 1;
                break;
            }
        }
    }
    let s = String::from_utf8(digits_vec).expect("ascii digits");
    let split = s.len() - digits;
    let body = if digits == 0 {
        s
    } else {
        format!("{}.{}", &s[..split], &s[split..])
    };
    if x < 0.0 { format!("-{body}") } else { body }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_print_like_js() {
        for (n, s) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.5, "1.5"),
            (1e21, "1e+21"),
            (1e-7, "1e-7"),
            (1e20, "100000000000000000000"),
            (0.1 + 0.2, "0.30000000000000004"),
            (5e-324, "5e-324"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (-1e-7, "-1e-7"),
            (9007199254740994.0, "9007199254740994"),
            (1.0 / 3.0, "0.3333333333333333"),
            (18446744073709552000.0, "18446744073709552000"),
            (0.000001, "0.000001"),
            (1.23e-18, "1.23e-18"),
        ] {
            assert_eq!(number_to_string(n), s);
        }
    }

    #[test]
    fn objects_order_index_keys_first() {
        let o: Object = [
            ("b", 1.0),
            ("2", 1.0),
            ("a", 1.0),
            ("1", 1.0),
            ("01", 1.0),
            ("4294967295", 1.0),
            ("4294967294", 1.0),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), Value::Number(v)))
        .collect();
        assert_eq!(
            Value::Object(o).to_json(),
            r#"{"1":1,"2":1,"4294967294":1,"b":1,"a":1,"01":1,"4294967295":1}"#
        );
    }

    #[test]
    fn json_strings_escape_like_js() {
        assert_eq!(
            quote("a\u{7f}\u{2028}\u{1}x\"\\\u{8}\u{c}\n\r\t"),
            "\"a\u{7f}\u{2028}\\u0001x\\\"\\\\\\b\\f\\n\\r\\t\""
        );
    }

    #[test]
    fn dates_print_iso() {
        assert_eq!(
            iso_date(date_utc(2001.0, 11.0, 14.0, 0.0, 0.0, 0.0, 0.0)),
            "2001-12-14T00:00:00.000Z"
        );
        assert_eq!(
            iso_date(date_utc(-5.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0)),
            "-000005-01-01T00:00:00.000Z"
        );
        assert_eq!(
            iso_date(date_utc(20000.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0)),
            "+020000-01-01T00:00:00.000Z"
        );
    }

    #[test]
    fn lowercase_like_js() {
        assert_eq!(to_lower("İ").encode_utf16().count(), 2);
        assert_eq!(to_lower("ΣΑΣ"), "σας");
    }

    #[test]
    fn json_parse_keeps_first_position_of_duplicates() {
        let v = parse_json(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        assert_eq!(v.to_json(), r#"{"a":3,"b":2}"#);
        assert_eq!(
            parse_json("9007199254740993").unwrap(),
            Value::Number(9007199254740992.0)
        );
    }
}
