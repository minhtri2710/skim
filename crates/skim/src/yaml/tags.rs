//! yaml 2.9.1 schema tags: core and yaml-1.1 scalar tags, collection tags and their tests and resolvers.

use super::node::{Format, SVal, SchemaName};
use crate::js;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarTag {
    Str,
    Null,
    Bool,
    True11,
    False11,
    IntOct,
    Int,
    IntHex,
    FloatNaN,
    FloatExp,
    Float,
    IntBin11,
    IntOct11,
    Int11,
    IntHex11,
    FloatExp11,
    Float11,
    Binary,
    Merge,
    IntTime,
    FloatTime,
    Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollTag {
    Map,
    Seq,
    Set,
    OMap,
    Pairs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Default {
    Yes,
    No,
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Scalar(ScalarTag),
    Coll(CollTag),
}

/// A schema tag entry: the tag, its default flag and whether its test is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TagEntry {
    pub tag: Tag,
    pub default: Default,
    pub has_test: bool,
}

const Y: &str = "tag:yaml.org,2002:";

impl ScalarTag {
    pub fn name(self) -> String {
        let n = match self {
            ScalarTag::Str => "str",
            ScalarTag::Null => "null",
            ScalarTag::Bool | ScalarTag::True11 | ScalarTag::False11 => "bool",
            ScalarTag::IntOct
            | ScalarTag::Int
            | ScalarTag::IntHex
            | ScalarTag::IntBin11
            | ScalarTag::IntOct11
            | ScalarTag::Int11
            | ScalarTag::IntHex11
            | ScalarTag::IntTime => "int",
            ScalarTag::FloatNaN
            | ScalarTag::FloatExp
            | ScalarTag::Float
            | ScalarTag::FloatExp11
            | ScalarTag::Float11
            | ScalarTag::FloatTime => "float",
            ScalarTag::Binary => "binary",
            ScalarTag::Merge => "merge",
            ScalarTag::Timestamp => "timestamp",
        };
        format!("{Y}{n}")
    }

    pub fn format(self) -> Option<Format> {
        match self {
            ScalarTag::IntOct | ScalarTag::IntOct11 => Some(Format::Oct),
            ScalarTag::IntHex | ScalarTag::IntHex11 => Some(Format::Hex),
            ScalarTag::IntBin11 => Some(Format::Bin),
            ScalarTag::FloatExp | ScalarTag::FloatExp11 => Some(Format::Exp),
            ScalarTag::IntTime | ScalarTag::FloatTime => Some(Format::Time),
            _ => None,
        }
    }

    pub fn has_test(self) -> bool {
        !matches!(self, ScalarTag::Str | ScalarTag::Binary)
    }

    /// The tag's test RegExp.
    pub fn test(self, s: &str) -> bool {
        let b = s.as_bytes();
        match self {
            ScalarTag::Str | ScalarTag::Binary => false,
            ScalarTag::Null => matches!(s, "" | "~" | "null" | "Null" | "NULL"),
            ScalarTag::Bool => matches!(s, "true" | "True" | "TRUE" | "false" | "False" | "FALSE"),
            ScalarTag::True11 => matches!(
                s,
                "Y" | "y" | "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON"
            ),
            ScalarTag::False11 => matches!(
                s,
                "N" | "n"
                    | "no"
                    | "No"
                    | "NO"
                    | "false"
                    | "False"
                    | "FALSE"
                    | "off"
                    | "Off"
                    | "OFF"
            ),
            ScalarTag::IntOct => {
                b.len() > 2
                    && b.starts_with(b"0o")
                    && b[2..].iter().all(|c| (b'0'..=b'7').contains(c))
            }
            ScalarTag::Int => {
                let d = strip_sign(b);
                !d.is_empty() && d.iter().all(u8::is_ascii_digit)
            }
            ScalarTag::IntHex => {
                b.len() > 2 && b.starts_with(b"0x") && b[2..].iter().all(u8::is_ascii_hexdigit)
            }
            ScalarTag::FloatNaN => {
                matches!(s, ".nan" | ".NaN" | ".NAN")
                    || matches!(strip_sign_str(s), ".inf" | ".Inf" | ".INF")
            }
            ScalarTag::FloatExp => {
                let d = strip_sign(b);
                let Some(e) = d.iter().position(|c| *c == b'e' || *c == b'E') else {
                    return false;
                };
                let (m, x) = (&d[..e], &d[e + 1..]);
                let x = strip_sign(x);
                let mant = if let Some(rest) = m.strip_prefix(b".") {
                    !rest.is_empty() && rest.iter().all(u8::is_ascii_digit)
                } else {
                    let i = m.iter().take_while(|c| c.is_ascii_digit()).count();
                    i > 0
                        && (i == m.len()
                            || (m[i] == b'.' && m[i + 1..].iter().all(u8::is_ascii_digit)))
                };
                mant && !x.is_empty() && x.iter().all(u8::is_ascii_digit)
            }
            ScalarTag::Float => {
                let d = strip_sign(b);
                if let Some(rest) = d.strip_prefix(b".") {
                    return !rest.is_empty() && rest.iter().all(u8::is_ascii_digit);
                }
                let i = d.iter().take_while(|c| c.is_ascii_digit()).count();
                i > 0 && i < d.len() && d[i] == b'.' && d[i + 1..].iter().all(u8::is_ascii_digit)
            }
            ScalarTag::IntBin11 => {
                let d = strip_sign(b);
                d.len() > 2
                    && d.starts_with(b"0b")
                    && d[2..].iter().all(|c| matches!(c, b'0' | b'1' | b'_'))
            }
            ScalarTag::IntOct11 => {
                let d = strip_sign(b);
                d.len() > 1
                    && d[0] == b'0'
                    && d[1..].iter().all(|c| matches!(c, b'0'..=b'7' | b'_'))
            }
            ScalarTag::Int11 => {
                let d = strip_sign(b);
                !d.is_empty()
                    && d[0].is_ascii_digit()
                    && d.iter().all(|c| c.is_ascii_digit() || *c == b'_')
            }
            ScalarTag::IntHex11 => {
                let d = strip_sign(b);
                d.len() > 2
                    && d.starts_with(b"0x")
                    && d[2..].iter().all(|c| c.is_ascii_hexdigit() || *c == b'_')
            }
            ScalarTag::FloatExp11 => {
                let d = strip_sign(b);
                let Some(e) = d.iter().position(|c| *c == b'e' || *c == b'E') else {
                    return false;
                };
                let (m, x) = (&d[..e], strip_sign(&d[e + 1..]));
                let mut i = 0;
                if i < m.len() && m[i].is_ascii_digit() {
                    i += 1;
                    while i < m.len() && (m[i].is_ascii_digit() || m[i] == b'_') {
                        i += 1;
                    }
                }
                if i < m.len() && m[i] == b'.' {
                    i += 1;
                    while i < m.len() && (m[i].is_ascii_digit() || m[i] == b'_') {
                        i += 1;
                    }
                }
                i == m.len() && !x.is_empty() && x.iter().all(u8::is_ascii_digit)
            }
            ScalarTag::Float11 => {
                let d = strip_sign(b);
                let mut i = 0;
                if i < d.len() && d[i].is_ascii_digit() {
                    i += 1;
                    while i < d.len() && (d[i].is_ascii_digit() || d[i] == b'_') {
                        i += 1;
                    }
                }
                i < d.len()
                    && d[i] == b'.'
                    && d[i + 1..].iter().all(|c| c.is_ascii_digit() || *c == b'_')
            }
            ScalarTag::Merge => s == "<<",
            ScalarTag::IntTime => sexagesimal(strip_sign(b), false),
            ScalarTag::FloatTime => sexagesimal(strip_sign(b), true),
            ScalarTag::Timestamp => timestamp_match(s).is_some(),
        }
    }

    /// tag.resolve(str); Err is a thrown Error's message.
    pub fn resolve(self, s: &str) -> Result<(SVal, Option<usize>), String> {
        let num = |n: f64| Ok((SVal::Num(n), None));
        match self {
            ScalarTag::Str => Ok((SVal::Str(s.to_string()), None)),
            ScalarTag::Null => Ok((SVal::Null, None)),
            ScalarTag::Bool => Ok((SVal::Bool(s.starts_with(['t', 'T'])), None)),
            ScalarTag::True11 => Ok((SVal::Bool(true), None)),
            ScalarTag::False11 => Ok((SVal::Bool(false), None)),
            ScalarTag::IntOct => num(js::parse_int(&s[2..], 8)),
            ScalarTag::Int => num(js::parse_int(s, 10)),
            ScalarTag::IntHex => num(js::parse_int(&s[2..], 16)),
            ScalarTag::FloatNaN | ScalarTag::FloatExp => num(nan_or_float(self, s)),
            ScalarTag::Float => {
                let n = js::parse_float(s);
                let mfd = match s.find('.') {
                    Some(dot) if s.ends_with('0') => Some(js::utf16_len(s) - dot - 1),
                    _ => None,
                };
                Ok((SVal::Num(n), mfd))
            }
            ScalarTag::IntBin11 => num(int11(s, 2, 2)),
            ScalarTag::IntOct11 => num(int11(s, 1, 8)),
            ScalarTag::Int11 => num(int11(s, 0, 10)),
            ScalarTag::IntHex11 => num(int11(s, 2, 16)),
            ScalarTag::FloatExp11 => num(js::parse_float(&s.replace('_', ""))),
            ScalarTag::Float11 => {
                let n = js::parse_float(&s.replace('_', ""));
                let mfd = s.find('.').and_then(|dot| {
                    let f = s[dot + 1..].replace('_', "");
                    f.ends_with('0').then_some(f.len())
                });
                Ok((SVal::Num(n), mfd))
            }
            ScalarTag::Binary => Ok((SVal::Bytes(base64_decode(s)), None)),
            ScalarTag::Merge => Ok((SVal::Merge, None)),
            ScalarTag::IntTime | ScalarTag::FloatTime => num(parse_sexagesimal(s)),
            ScalarTag::Timestamp => {
                let m = timestamp_match(s).ok_or_else(|| {
                    "!!timestamp expects a date, starting with yyyy-mm-dd".to_string()
                })?;
                Ok((SVal::Date(m), None))
            }
        }
    }
}

fn nan_or_float(t: ScalarTag, s: &str) -> f64 {
    if t == ScalarTag::FloatExp {
        return js::parse_float(s);
    }
    let last3: String = s
        .chars()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if last3.to_lowercase() == "nan" {
        f64::NAN
    } else if s.starts_with('-') {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    }
}

fn strip_sign(b: &[u8]) -> &[u8] {
    match b.first() {
        Some(b'+' | b'-') => &b[1..],
        _ => b,
    }
}

fn strip_sign_str(s: &str) -> &str {
    s.strip_prefix(['+', '-']).unwrap_or(s)
}

/// `^[0-9][0-9_]*(?::[0-5]?[0-9])+` followed by `\.[0-9_]*` for floats, then end.
fn sexagesimal(d: &[u8], float: bool) -> bool {
    let mut i = 0;
    if !(i < d.len() && d[i].is_ascii_digit()) {
        return false;
    }
    while i < d.len() && (d[i].is_ascii_digit() || d[i] == b'_') {
        i += 1;
    }
    let mut groups = 0;
    while i < d.len() && d[i] == b':' {
        let rest = &d[i + 1..];
        let n = if rest.len() >= 2 && (b'0'..=b'5').contains(&rest[0]) && rest[1].is_ascii_digit() {
            2
        } else if !rest.is_empty() && rest[0].is_ascii_digit() {
            1
        } else {
            return false;
        };
        i += 1 + n;
        groups += 1;
    }
    if groups == 0 {
        return false;
    }
    if float {
        i < d.len() && d[i] == b'.' && d[i + 1..].iter().all(|c| c.is_ascii_digit() || *c == b'_')
    } else {
        i == d.len()
    }
}

fn parse_sexagesimal(s: &str) -> f64 {
    let (neg, parts) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let res = parts
        .replace('_', "")
        .split(':')
        .fold(0.0, |acc, p| acc * 60.0 + js::to_number(p));
    if neg { -res } else { res }
}

fn int11(s: &str, offset: usize, radix: u32) -> f64 {
    let sign = s.as_bytes()[0];
    let off = if sign == b'-' || sign == b'+' {
        offset + 1
    } else {
        offset
    };
    let digits = s[off.min(s.len())..].replace('_', "");
    let n = js::parse_int(&digits, radix);
    if sign == b'-' { -n } else { n }
}

/// The time value of a `!!timestamp` string, if it matches the timestamp test.
fn timestamp_match(s: &str) -> Option<f64> {
    let b = s.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize, min: usize, max: usize| -> Option<f64> {
        let st = *i;
        while *i < b.len() && *i - st < max && b[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i - st < min {
            return None;
        }
        s[st..*i].parse::<f64>().ok()
    };
    let year = digits(&mut i, 4, 4)?;
    (b.get(i) == Some(&b'-')).then_some(())?;
    i += 1;
    let month = digits(&mut i, 1, 2)?;
    (b.get(i) == Some(&b'-')).then_some(())?;
    i += 1;
    let day = digits(&mut i, 1, 2)?;
    let (mut hour, mut minute, mut second, mut millis, mut tz) = (0.0, 0.0, 0.0, 0.0, None);
    if i < b.len() {
        match b[i] {
            b't' | b'T' => i += 1,
            b' ' | b'\t' => {
                while i < b.len() && matches!(b[i], b' ' | b'\t') {
                    i += 1;
                }
            }
            _ => return None,
        }
        hour = digits(&mut i, 1, 2)?;
        (b.get(i) == Some(&b':')).then_some(())?;
        i += 1;
        minute = digits(&mut i, 1, 2)?;
        (b.get(i) == Some(&b':')).then_some(())?;
        i += 1;
        let sst = i;
        second = digits(&mut i, 1, 2)?;
        if b.get(i) == Some(&b'.') {
            let fst = i;
            i += 1;
            let ds = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == ds {
                return None;
            }
            second = s[sst..i].parse().ok()?;
            let frac = format!("{}00", &s[fst..i]);
            millis = frac[1..4].parse::<f64>().ok()?;
        }
        let save = i;
        while i < b.len() && matches!(b[i], b' ' | b'\t') {
            i += 1;
        }
        if i < b.len() {
            if b[i] == b'Z' {
                tz = Some("Z".to_string());
                i += 1;
            } else if matches!(b[i], b'-' | b'+') {
                let st = i;
                i += 1;
                if i < b.len()
                    && (b'0'..=b'2').contains(&b[i])
                    && b.get(i + 1).is_some_and(u8::is_ascii_digit)
                {
                    i += 2;
                } else if i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                } else {
                    return None;
                }
                if b.get(i) == Some(&b':')
                    && b.get(i + 1).is_some_and(u8::is_ascii_digit)
                    && b.get(i + 2).is_some_and(u8::is_ascii_digit)
                {
                    i += 3;
                }
                tz = Some(s[st..i].to_string());
            } else {
                return None;
            }
        } else {
            i = save.max(i);
        }
        if i != b.len() {
            return None;
        }
    }
    let mut date = js::date_utc(year, month - 1.0, day, hour, minute, second, millis);
    if let Some(tz) = tz.filter(|t| t != "Z") {
        let mut d = parse_sexagesimal(&tz);
        if d.abs() < 30.0 {
            d *= 60.0;
        }
        date -= 60000.0 * d;
    }
    Some(if date.is_nan() || date.abs() > 8.64e15 {
        f64::NAN
    } else {
        date
    })
}

/// Buffer.from(s, "base64"): Node's lenient decoder (url-safe alphabet too; stops at the first '=').
pub fn base64_decode(s: &str) -> Vec<u8> {
    let val = |c: char| -> Option<u32> {
        Some(match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' | '-' => 62,
            '/' | '_' => 63,
            _ => return None,
        })
    };
    let mut out = Vec::new();
    let (mut acc, mut n) = (0u32, 0);
    for c in s.chars() {
        if c == '=' {
            break;
        }
        let Some(v) = val(c) else { continue };
        acc = (acc << 6) | v;
        n += 1;
        if n == 4 {
            out.extend_from_slice(&[(acc >> 16) as u8, (acc >> 8) as u8, acc as u8]);
            acc = 0;
            n = 0;
        }
    }
    match n {
        2 => out.push((acc >> 4) as u8),
        3 => out.extend_from_slice(&[(acc >> 10) as u8, (acc >> 2) as u8]),
        _ => {}
    }
    out
}

impl CollTag {
    pub fn name(self) -> String {
        let n = match self {
            CollTag::Map => "map",
            CollTag::Seq => "seq",
            CollTag::Set => "set",
            CollTag::OMap => "omap",
            CollTag::Pairs => "pairs",
        };
        format!("{Y}{n}")
    }

    pub fn is_map(self) -> bool {
        matches!(self, CollTag::Map | CollTag::Set)
    }
}

impl Tag {
    pub fn name(self) -> String {
        match self {
            Tag::Scalar(s) => s.name(),
            Tag::Coll(c) => c.name(),
        }
    }
}

/// schema.tags for a document's schema.
pub fn schema_tags(name: SchemaName) -> Vec<TagEntry> {
    use ScalarTag as S;
    let sc = |t: ScalarTag, d: Default| TagEntry {
        tag: Tag::Scalar(t),
        default: d,
        has_test: t.has_test(),
    };
    let co = |t: CollTag, d: Default| TagEntry {
        tag: Tag::Coll(t),
        default: d,
        has_test: false,
    };
    match name {
        SchemaName::Core => vec![
            co(CollTag::Map, Default::Yes),
            co(CollTag::Seq, Default::Yes),
            sc(S::Str, Default::Yes),
            sc(S::Null, Default::Yes),
            sc(S::Bool, Default::Yes),
            sc(S::IntOct, Default::Yes),
            sc(S::Int, Default::Yes),
            sc(S::IntHex, Default::Yes),
            sc(S::FloatNaN, Default::Yes),
            sc(S::FloatExp, Default::Yes),
            sc(S::Float, Default::Yes),
        ],
        SchemaName::Yaml11 => vec![
            co(CollTag::Map, Default::Yes),
            co(CollTag::Seq, Default::Yes),
            sc(S::Str, Default::Yes),
            sc(S::Null, Default::Yes),
            sc(S::True11, Default::Yes),
            sc(S::False11, Default::Yes),
            sc(S::IntBin11, Default::Yes),
            sc(S::IntOct11, Default::Yes),
            sc(S::Int11, Default::Yes),
            sc(S::IntHex11, Default::Yes),
            sc(S::FloatNaN, Default::Yes),
            sc(S::FloatExp11, Default::Yes),
            sc(S::Float11, Default::Yes),
            sc(S::Binary, Default::No),
            sc(S::Merge, Default::Key),
            co(CollTag::OMap, Default::No),
            co(CollTag::Pairs, Default::No),
            co(CollTag::Set, Default::No),
            sc(S::IntTime, Default::Yes),
            sc(S::FloatTime, Default::Yes),
            sc(S::Timestamp, Default::Yes),
        ],
    }
}

/// schema.knownTags: the core schema resolves these extra tags by name.
pub fn known_tag(schema: SchemaName, name: &str) -> Option<Tag> {
    if schema != SchemaName::Core {
        return None;
    }
    let rest = name.strip_prefix(Y)?;
    Some(match rest {
        "binary" => Tag::Scalar(ScalarTag::Binary),
        "merge" => Tag::Scalar(ScalarTag::Merge),
        "omap" => Tag::Coll(CollTag::OMap),
        "pairs" => Tag::Coll(CollTag::Pairs),
        "set" => Tag::Coll(CollTag::Set),
        "timestamp" => Tag::Scalar(ScalarTag::Timestamp),
        _ => return None,
    })
}
