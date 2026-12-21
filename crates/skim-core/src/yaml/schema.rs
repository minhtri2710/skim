//! Scalar resolution and collection tags for skim's value model.
use super::{Kind, Node};
use crate::js::{self, Value};
use base64::{Engine, engine::general_purpose::STANDARD};
use saphyr_parser::{ScalarStyle, Tag};
use std::collections::HashSet;

fn name(tag: Option<&Tag>) -> Option<&str> {
    tag.filter(|t| t.is_yaml_core_schema())
        .map(|t| t.suffix.as_str())
}

pub(super) fn scalar(
    s: &str,
    style: ScalarStyle,
    tag: Option<&Tag>,
    legacy: bool,
    key: bool,
) -> Result<Value, &'static str> {
    let plain = style == ScalarStyle::Plain;
    let explicit = name(tag);
    match explicit {
        Some("binary") => {
            return STANDARD
                .decode(s.split_whitespace().collect::<String>())
                .map(Value::Bytes)
                .map_err(|_| "invalid !!binary data");
        }
        Some("timestamp") => return timestamp(s).ok_or("invalid !!timestamp"),
        Some("merge") => return Ok(Value::Symbol("<<".into())),
        Some("bool" | "int" | "float" | "null") => {}
        _ if !plain || tag.is_some() => return Ok(Value::str(s)),
        _ => {}
    }
    let (ty, v) = match s {
        "" | "~" | "null" | "Null" | "NULL" => ("null", Value::Null),
        "true" | "True" | "TRUE" => ("bool", Value::Bool(true)),
        "false" | "False" | "FALSE" => ("bool", Value::Bool(false)),
        "Y" | "y" | "yes" | "Yes" | "YES" | "on" | "On" | "ON" if legacy => {
            ("bool", Value::Bool(true))
        }
        "N" | "n" | "no" | "No" | "NO" | "off" | "Off" | "OFF" if legacy => {
            ("bool", Value::Bool(false))
        }
        "<<" if legacy && key => ("merge", Value::Symbol("<<".into())),
        ".nan" | ".NaN" | ".NAN" => ("float", Value::Number(f64::NAN)),
        _ if matches!(
            s.strip_prefix(['+', '-']).unwrap_or(s),
            ".inf" | ".Inf" | ".INF"
        ) =>
        {
            (
                "float",
                Value::Number(if s.starts_with('-') {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }),
            )
        }
        _ if s.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-' | '.')) => {
            if legacy && let Some(date) = timestamp(s) {
                ("timestamp", date)
            } else if let Some((ty, n)) = number(s, legacy) {
                (ty, Value::Number(n))
            } else {
                return Ok(Value::str(s));
            }
        }
        _ => return Ok(Value::str(s)),
    };
    Ok(if explicit.is_none_or(|t| t == ty) {
        v
    } else {
        Value::str(s)
    })
}

fn number(s: &str, legacy: bool) -> Option<(&'static str, f64)> {
    let cleaned;
    let s = if legacy && s.contains('_') {
        cleaned = s.replace('_', "");
        &cleaned
    } else {
        s
    };
    let sign = if s.starts_with('-') { -1.0 } else { 1.0 };
    let body = if legacy {
        s.strip_prefix(['-', '+']).unwrap_or(s)
    } else {
        s
    };
    let radix = if body.starts_with("0x") {
        Some((16, 2))
    } else if !legacy && body.starts_with("0o") {
        Some((8, 2))
    } else if legacy && body.starts_with("0b") {
        Some((2, 2))
    } else if legacy
        && body.len() > 1
        && body.starts_with('0')
        && body.chars().all(|c| c.is_digit(8))
    {
        Some((8, 1))
    } else {
        None
    };
    if let Some((radix, skip)) = radix {
        let digits = &body[skip..];
        return (!digits.is_empty() && digits.chars().all(|c| c.is_digit(radix)))
            .then(|| ("int", sign * js::parse_int(digits, radix)));
    }
    let ty = if s.contains(['.', 'e', 'E']) {
        "float"
    } else {
        "int"
    };
    if legacy && body.contains(':') && crate::re!(r"^[0-9]+(:[0-5]?[0-9])+(\.[0-9]*)?$").test(body)
    {
        return Some((
            ty,
            sign * body.split(':').fold(0., |a, b| a * 60. + js::to_number(b)),
        ));
    }
    if !s
        .bytes()
        .all(|c| c.is_ascii_digit() || matches!(c, b'+' | b'-' | b'.' | b'e' | b'E'))
    {
        return None;
    }
    Some((ty, s.parse().ok()?))
}

fn timestamp(s: &str) -> Option<Value> {
    if s.as_bytes().get(4) != Some(&b'-') {
        return None;
    }
    let m = crate::re!(r"^(\d{4})-(\d\d?)-(\d\d?)(?:[Tt \t]+(\d\d?):(\d\d?):(\d\d?)(?:\.(\d+))?[ \t]*(?:Z|([-+])(\d\d?)(?::(\d\d))?)?)?$").exec(s)?;
    let n = |i| m.get(i).and_then(|p| p.parse::<f64>().ok()).unwrap_or(0.);
    let ms = format!("{}000", m.get(7).unwrap_or_default())[..3]
        .parse()
        .ok()?;
    let zone = if m.get(8).as_deref() == Some("-") {
        -1.0
    } else {
        1.0
    };
    Some(Value::Date(
        js::date_utc(n(1), n(2) - 1., n(3), n(4), n(5), n(6), ms)
            - zone * (n(9) * 60. + n(10)) * 60000.,
    ))
}

pub(super) fn collection(
    map: bool,
    mut pairs: Vec<(Node, Node)>,
    items: Vec<Node>,
    tag: Option<&Tag>,
) -> Result<Kind, &'static str> {
    match (map, name(tag)) {
        (true, Some("set")) => {
            if pairs
                .iter()
                .any(|(_, v)| !matches!(v.scalar(), Some(Value::Null)))
            {
                return Err("set items must have null values");
            }
            Ok(Kind::Scalar(Value::Set(
                pairs.iter().map(|(k, _)| k.value()).collect(),
            )))
        }
        (false, Some("omap" | "pairs")) => {
            let mut keys = HashSet::new();
            let mut entries = Vec::new();
            for item in &items {
                let [(k, v)] = item.entries() else {
                    return Err("expected a single mapping pair");
                };
                if name(tag) == Some("omap") && !keys.insert(k.key()) {
                    return Err("duplicate ordered map key");
                }
                entries.push((k.value(), v.value()));
            }
            if name(tag) == Some("omap") {
                Ok(Kind::Scalar(Value::Map(entries)))
            } else {
                Ok(Kind::Seq(items))
            }
        }
        (false, _) => Ok(Kind::Seq(items)),
        (true, _) => {
            let merge = |k: &Node| matches!(k.scalar(), Some(Value::Symbol(_)));
            if pairs.iter().any(|(k, _)| merge(k)) {
                let mut known: HashSet<_> = pairs
                    .iter()
                    .filter(|(k, _)| !merge(k))
                    .map(|(k, _)| k.key())
                    .collect();
                let mut out = Vec::new();
                for (key, value) in pairs {
                    if !merge(&key) {
                        out.push((key, value));
                        continue;
                    }
                    let sources = match &*value.kind {
                        Kind::Seq(v) => v.as_slice(),
                        _ => std::slice::from_ref(&value),
                    };
                    for src in sources {
                        let Kind::Map(entries) = &*src.kind else {
                            return Err("merge source must be a mapping");
                        };
                        out.extend(
                            entries
                                .iter()
                                .filter(|(k, _)| known.insert(k.key()))
                                .cloned(),
                        );
                    }
                }
                pairs = out;
            }
            Ok(Kind::Map(pairs))
        }
    }
}
