//! Property reads (`obj[key]`) and spread (`[...x]`) on the JS values a YAML document becomes, with the prototype
//! chain and the TypeErrors of the reference runtime (Bun 1.4.4) recorded in jsprops.rs.

use crate::js::{self, Value};
use crate::jsprops::{KEYS, PROPS};

/// A JS value reached by property reads: a data value, a prototype object, an ArrayBuffer of a Buffer, or a function.
#[derive(Clone, Debug, PartialEq)]
pub enum JV {
    V(Value),
    Proto(&'static str),
    ArrayBuffer(usize),
    Func,
}

fn proto_of(v: &JV) -> Option<&'static str> {
    Some(match v {
        JV::V(Value::Null) => return None,
        JV::V(Value::Bool(_)) => "boolproto",
        JV::V(Value::Number(_)) => "numproto",
        JV::V(Value::String(_)) => "strproto",
        JV::V(Value::Array(_)) => "arrproto",
        JV::V(Value::Object(_) | Value::Circular) => "objproto",
        JV::V(Value::Bytes(_)) => "bufferproto",
        JV::V(Value::Date(_)) => "dateproto",
        JV::V(Value::Set(_)) => "setproto",
        JV::V(Value::Map(_)) => "mapproto",
        JV::V(Value::Symbol(_)) => "objproto",
        JV::ArrayBuffer(_) => "abproto",
        JV::Func => "fnproto",
        JV::Proto(p) => {
            return proto_entry(p, "__proto__")
                .and_then(|c| c.strip_prefix("o:"))
                .and_then(static_name);
        }
    })
}

fn static_name(s: &str) -> Option<&'static str> {
    PROPS.iter().map(|(k, _)| *k).find(|k| *k == s)
}

fn proto_entry(proto: &str, key: &str) -> Option<&'static str> {
    PROPS
        .iter()
        .find(|(k, _)| *k == proto)
        .and_then(|(_, props)| props.iter().find(|(n, _)| *n == key))
        .map(|(_, c)| *c)
}

/// A value class recorded in jsprops.rs.
fn decode(class: &str) -> Result<Option<JV>, String> {
    Ok(Some(match class {
        "f" => JV::Func,
        "u" => return Ok(None),
        "n" => JV::V(Value::Null),
        c if c.starts_with("o:") => JV::Proto(static_name(&c[2..]).expect("recorded prototype")),
        c if c.starts_with("num:") => JV::V(Value::Number(js::to_number(&c[4..]))),
        c if c.starts_with("s:") => JV::V(Value::String(c[2..].to_string())),
        c if c.starts_with("b:") => JV::V(Value::Bool(&c[2..] == "true")),
        c if c.starts_with("t:") => {
            let rest = &c[2..];
            let msg = rest.split_once(':').map_or(rest, |(_, m)| m);
            return Err(msg.to_string());
        }
        c => panic!("unknown property class {c}"),
    }))
}

fn index_of(key: &str) -> Option<usize> {
    let b = key.as_bytes();
    if b.is_empty() || !b.iter().all(u8::is_ascii_digit) || (b.len() > 1 && b[0] == b'0') {
        return None;
    }
    key.parse().ok()
}

/// `receiver[key]` for an object-like receiver: Ok(None) for undefined, Err(message) when a getter throws.
/// Null receivers are the caller's TypeError.
pub fn get(receiver: &JV, key: &str) -> Result<Option<JV>, String> {
    match receiver {
        JV::V(Value::Object(o)) => {
            if let Some(v) = o.get(key) {
                return Ok(Some(JV::V(v.clone())));
            }
        }
        JV::V(Value::Array(a)) => {
            if key == "length" {
                return Ok(Some(JV::V(Value::Number(a.len() as f64))));
            }
            if let Some(i) = index_of(key) {
                return Ok(a.get(i).map(|v| JV::V(v.clone())));
            }
        }
        JV::V(Value::String(s)) => {
            let units: Vec<u16> = s.encode_utf16().collect();
            if key == "length" {
                return Ok(Some(JV::V(Value::Number(units.len() as f64))));
            }
            if let Some(i) = index_of(key) {
                return Ok(units
                    .get(i)
                    .map(|u| JV::V(Value::String(String::from_utf16_lossy(&[*u])))));
            }
        }
        JV::V(Value::Bytes(b)) => {
            let n = |x: usize| Ok(Some(JV::V(Value::Number(x as f64))));
            match key {
                "length" | "byteLength" => return n(b.len()),
                "byteOffset" | "offset" => return n(0),
                "buffer" | "parent" => return Ok(Some(JV::ArrayBuffer(b.len()))),
                _ => {}
            }
            if let Some(i) = index_of(key) {
                return Ok(b.get(i).map(|x| JV::V(Value::Number(f64::from(*x)))));
            }
        }
        JV::V(Value::Set(s)) if key == "size" => {
            return Ok(Some(JV::V(Value::Number(s.len() as f64))));
        }
        JV::V(Value::Map(m)) if key == "size" => {
            return Ok(Some(JV::V(Value::Number(m.len() as f64))));
        }
        JV::ArrayBuffer(n) => match key {
            "byteLength" | "maxByteLength" => return Ok(Some(JV::V(Value::Number(*n as f64)))),
            "detached" | "resizable" => return Ok(Some(JV::V(Value::Bool(false)))),
            _ => {}
        },
        JV::Func => match key {
            "length" => return Ok(Some(JV::V(Value::Number(0.0)))),
            "name" => return Ok(Some(JV::V(Value::String(String::new())))),
            _ => {}
        },
        _ => {}
    }
    let proto = match receiver {
        JV::Proto(p) => Some(*p),
        other => proto_of(other),
    };
    if key == "__proto__" {
        return Ok(match receiver {
            JV::Proto(p) => proto_entry(p, "__proto__")
                .map(decode)
                .transpose()?
                .flatten(),
            other => proto_of(other).map(JV::Proto),
        });
    }
    let Some(proto) = proto else { return Ok(None) };
    let class = match receiver {
        // an instance reads inherited getters with itself as receiver; only prototypes hit the recorded throws
        JV::Proto(_) => proto_entry(proto, key),
        _ => proto_entry(proto, key).filter(|c| !c.starts_with("t:")),
    };
    match class {
        Some(c) => decode(c),
        None => Ok(None),
    }
}

/// typeof v === "object" && v !== null && !Array.isArray(v)
pub fn is_plain_object_like(v: &JV) -> bool {
    match v {
        JV::V(
            Value::Object(_)
            | Value::Circular
            | Value::Bytes(_)
            | Value::Date(_)
            | Value::Set(_)
            | Value::Map(_),
        ) => true,
        JV::Proto(p) => *p != "arrproto",
        JV::ArrayBuffer(_) => true,
        _ => false,
    }
}

/// Object.keys(v) for an object-like value.
pub fn keys(v: &JV) -> Vec<String> {
    match v {
        JV::V(Value::Object(o)) => o.keys(),
        JV::V(Value::Bytes(b)) => (0..b.len()).map(|i| i.to_string()).collect(),
        JV::Proto(p) => KEYS
            .iter()
            .find(|(k, _)| k == p)
            .map(|(_, ks)| ks.iter().map(|s| s.to_string()).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

pub const NOT_ITERABLE: &str =
    "Spread syntax requires ...iterable[Symbol.iterator] to be a function";

/// `[...v]` for a defined, non-null value.
pub fn spread(v: &JV) -> Result<Vec<JV>, String> {
    Ok(match v {
        JV::V(Value::Array(a)) => a.iter().cloned().map(JV::V).collect(),
        JV::V(Value::String(s)) => s
            .chars()
            .map(|c| JV::V(Value::String(c.to_string())))
            .collect(),
        JV::V(Value::Set(s)) => s.iter().cloned().map(JV::V).collect(),
        JV::V(Value::Map(m)) => m
            .iter()
            .map(|(k, x)| JV::V(Value::Array(vec![k.clone(), x.clone()])))
            .collect(),
        JV::V(Value::Bytes(b)) => b
            .iter()
            .map(|x| JV::V(Value::Number(f64::from(*x))))
            .collect(),
        JV::Proto("arrproto") | JV::Proto("strproto") => Vec::new(),
        _ => return Err(NOT_ITERABLE.into()),
    })
}

/// JS truthiness.
pub fn truthy(v: Option<&JV>) -> bool {
    match v {
        None | Some(JV::V(Value::Null)) => false,
        Some(JV::V(Value::Bool(b))) => *b,
        Some(JV::V(Value::Number(n))) => *n != 0.0 && !n.is_nan(),
        Some(JV::V(Value::String(s))) => !s.is_empty(),
        Some(_) => true,
    }
}
