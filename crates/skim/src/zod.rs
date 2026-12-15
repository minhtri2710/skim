//! The zod 4.6.7 validation semantics skim's config schemas rely on: issue order, abort/continue rules,
//! optional/default/prefault presence handling, union selection and the en-locale messages.

use crate::js::{self, Object, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Seg {
    Key(String),
    Index(usize),
}

#[derive(Clone, Debug)]
pub struct Issue {
    pub path: Vec<Seg>,
    pub code: &'static str,
    pub message: String,
    /// zod's `continue`: None aborts the schema's later checks, Some(false) aborts explicitly, Some(true) continues.
    pub cont: Option<bool>,
}

impl Issue {
    fn new(code: &'static str, message: String) -> Self {
        Issue {
            path: Vec::new(),
            code,
            message,
            cont: None,
        }
    }

    /// `  a.0.b: message` with `(root)` for the empty path.
    pub fn line(&self) -> String {
        let p = self
            .path
            .iter()
            .map(|s| match s {
                Seg::Key(k) => k.clone(),
                Seg::Index(i) => i.to_string(),
            })
            .collect::<Vec<_>>()
            .join(".");
        format!(
            "  {}: {}",
            if p.is_empty() { "(root)" } else { &p },
            self.message
        )
    }
}

pub struct Payload {
    /// None is JS undefined.
    pub value: Option<Value>,
    pub issues: Vec<Issue>,
    pub aborted: bool,
}

impl Payload {
    fn new(value: Option<Value>) -> Self {
        Payload {
            value,
            issues: Vec::new(),
            aborted: false,
        }
    }

    fn is_aborted(&self, from: usize) -> bool {
        self.aborted || self.issues[from..].iter().any(|i| i.cont != Some(true))
    }

    fn explicitly_aborted(&self) -> bool {
        self.aborted || self.issues.iter().any(|i| i.cont == Some(false))
    }
}

pub type Refiner = fn(&Value) -> bool;
pub type SuperRefiner = fn(&Value, &mut Vec<Issue>);

pub enum Check {
    /// .min(n) on a string or array (runs whenever the input has a length).
    MinLen(usize),
    /// .regex(re, message): a matcher and the message.
    Regex(fn(&str) -> bool, &'static str),
    /// .min / .max on a number (inclusive).
    NumMin(f64),
    NumMax(f64),
    /// .refine(fn, { message, path }).
    Refine(Refiner, &'static str, &'static [&'static str]),
    SuperRefine(SuperRefiner),
    /// z.url({ protocol: /^https?$/ }): the WHATWG parse with the http(s) guard.
    HttpUrl,
}

pub enum S {
    Unknown,
    Str,
    Num,
    /// z.int(): a number that is a safe integer.
    Int,
    Bool,
    Enum(Vec<String>),
    Literal(bool),
    Array(Box<S>),
    Object(Vec<(&'static str, S)>, bool),
    Record(Box<S>, Box<S>),
    Union(Vec<S>),
    Optional(Box<S>),
    Nullable(Box<S>),
    Default(Box<S>, Value),
    Prefault(Box<S>, Value),
    Checked(Box<S>, Vec<Check>),
    Lazy(fn() -> S),
    Pipe(Box<S>, fn(Value) -> Value),
    /// { error }: every issue the inner schema raises itself gets this message (computed from the input).
    WithError(Box<S>, fn(Option<&Value>) -> String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Opt {
    None,
    Optional,
    Defaulted,
}

pub fn str() -> S {
    S::Str
}
pub fn array(e: S) -> S {
    S::Array(Box::new(e))
}
pub fn strict(shape: Vec<(&'static str, S)>) -> S {
    S::Object(shape, true)
}
pub fn object(shape: Vec<(&'static str, S)>) -> S {
    S::Object(shape, false)
}
pub fn record(k: S, v: S) -> S {
    S::Record(Box::new(k), Box::new(v))
}
pub fn enum_of(vals: &[&str]) -> S {
    S::Enum(vals.iter().map(|s| s.to_string()).collect())
}

impl S {
    pub fn optional(self) -> S {
        S::Optional(Box::new(self))
    }
    pub fn nullable(self) -> S {
        S::Nullable(Box::new(self))
    }
    pub fn default(self, v: Value) -> S {
        S::Default(Box::new(self), v)
    }
    pub fn prefault(self, v: Value) -> S {
        S::Prefault(Box::new(self), v)
    }
    pub fn check(self, c: Check) -> S {
        match self {
            S::Checked(inner, mut cs) => {
                cs.push(c);
                S::Checked(inner, cs)
            }
            s => S::Checked(Box::new(s), vec![c]),
        }
    }
    pub fn min(self, n: usize) -> S {
        self.check(Check::MinLen(n))
    }
    pub fn refine(self, f: Refiner, msg: &'static str) -> S {
        self.check(Check::Refine(f, msg, &[]))
    }
    pub fn super_refine(self, f: SuperRefiner) -> S {
        self.check(Check::SuperRefine(f))
    }

    fn optin(&self) -> Opt {
        match self {
            S::Optional(i) => {
                if i.optin() == Opt::Defaulted {
                    Opt::Defaulted
                } else {
                    Opt::Optional
                }
            }
            S::Default(..) | S::Prefault(..) => Opt::Defaulted,
            S::Nullable(i) | S::Checked(i, _) | S::WithError(i, _) | S::Pipe(i, _) => i.optin(),
            S::Lazy(f) => f().optin(),
            S::Union(os) => {
                if os.iter().any(|o| o.optin() == Opt::Defaulted) {
                    Opt::Defaulted
                } else if os.iter().any(|o| o.optin() != Opt::None) {
                    Opt::Optional
                } else {
                    Opt::None
                }
            }
            _ => Opt::None,
        }
    }

    fn optout(&self) -> bool {
        match self {
            S::Optional(_) => true,
            S::Nullable(i) | S::Checked(i, _) | S::WithError(i, _) => i.optout(),
            S::Lazy(f) => f().optout(),
            S::Union(os) => os.iter().any(S::optout),
            _ => false,
        }
    }
}

/// A Buffer's inherited methods as an object schema reads them: `input[key]` is a function.
const FUNCTION: &str = "\0function";

/// The enumerable keys `for (key in buffer)` visits after the indices on the reference runtime (Bun 1.4.4).
const BUFFER_ENUMERABLE: &[&str] = &[
    "asciiSlice",
    "asciiWrite",
    "base64Slice",
    "base64Write",
    "base64urlSlice",
    "base64urlWrite",
    "compare",
    "copy",
    "equals",
    "fill",
    "hexSlice",
    "hexWrite",
    "includes",
    "indexOf",
    "inspect",
    "lastIndexOf",
    "latin1Slice",
    "latin1Write",
    "readBigInt64",
    "readBigInt64BE",
    "readBigInt64LE",
    "readBigUInt64",
    "readBigUInt64BE",
    "readBigUInt64LE",
    "readDouble",
    "readDoubleBE",
    "readDoubleLE",
    "readFloat",
    "readFloatBE",
    "readFloatLE",
    "readInt16",
    "readInt16BE",
    "readInt16LE",
    "readInt32",
    "readInt32BE",
    "readInt32LE",
    "readInt8",
    "readIntBE",
    "readIntLE",
    "readUInt16BE",
    "readUInt16LE",
    "readUInt32BE",
    "readUInt32LE",
    "readUInt8",
    "readUIntBE",
    "readUIntLE",
    "slice",
    "subarray",
    "swap16",
    "swap32",
    "swap64",
    "toJSON",
    "toLocaleString",
    "toString",
    "ucs2Slice",
    "ucs2Write",
    "utf16leSlice",
    "utf16leWrite",
    "utf8Slice",
    "utf8Write",
    "write",
    "writeBigInt64BE",
    "writeBigInt64LE",
    "writeBigUInt64BE",
    "writeBigUInt64LE",
    "writeDouble",
    "writeDoubleBE",
    "writeDoubleLE",
    "writeFloat",
    "writeFloatBE",
    "writeFloatLE",
    "writeInt16BE",
    "writeInt16LE",
    "writeInt32BE",
    "writeInt32LE",
    "writeInt8",
    "writeIntBE",
    "writeIntLE",
    "writeUInt16",
    "writeUInt16BE",
    "writeUInt16LE",
    "writeUInt32",
    "writeUInt32BE",
    "writeUInt32LE",
    "writeUInt8",
    "writeUIntBE",
    "writeUIntLE",
    "readUintBE",
    "readUintLE",
    "readUint8",
    "readUint16BE",
    "readUint16LE",
    "readUint32BE",
    "readUint32LE",
    "readBigUint64BE",
    "readBigUint64LE",
    "writeUintBE",
    "writeUintLE",
    "writeUint8",
    "writeUint16",
    "writeUint16BE",
    "writeUint16LE",
    "writeUint32",
    "writeUint32BE",
    "writeUint32LE",
    "writeBigUint64BE",
    "writeBigUint64LE",
];
/// Non-enumerable typed-array methods a Buffer also answers.
const TYPED_ARRAY_METHODS: &[&str] = &[
    "at",
    "copyWithin",
    "entries",
    "every",
    "filter",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "forEach",
    "join",
    "keys",
    "map",
    "reduce",
    "reduceRight",
    "reverse",
    "set",
    "some",
    "sort",
    "toReversed",
    "toSorted",
    "values",
    "with",
    "constructor",
];

fn buffer_property(b: &[u8], key: &str) -> Option<Value> {
    if let Ok(i) = key.parse::<usize>()
        && i.to_string() == key
    {
        return b.get(i).map(|&x| Value::Number(f64::from(x)));
    }
    match key {
        "length" | "byteLength" => Some(Value::Number(b.len() as f64)),
        "byteOffset" | "offset" => Some(Value::Number(0.0)),
        k if BUFFER_ENUMERABLE.contains(&k) || TYPED_ARRAY_METHODS.contains(&k) => {
            Some(Value::Symbol(FUNCTION.into()))
        }
        _ => None,
    }
}

/// zod's util.parsedType through the en locale's type names.
pub fn received(v: Option<&Value>) -> String {
    match v {
        Some(Value::Symbol(s)) if s == FUNCTION => "function".into(),
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(_)) => "boolean".into(),
        Some(Value::Number(n)) if n.is_nan() => "NaN".into(),
        Some(Value::Number(n)) if n.is_infinite() => js::number_to_string(*n),
        Some(Value::Number(_)) => "number".into(),
        Some(Value::String(_)) => "string".into(),
        Some(Value::Array(_)) => "array".into(),
        Some(Value::Object(_)) | Some(Value::Circular) => "object".into(),
        Some(Value::Bytes(_)) => "Buffer".into(),
        Some(Value::Date(_)) => "Date".into(),
        Some(Value::Set(_)) => "Set".into(),
        Some(Value::Map(_)) => "Map".into(),
        Some(Value::Symbol(_)) => "symbol".into(),
    }
}

fn invalid_type(expected: &str, input: Option<&Value>) -> Issue {
    Issue::new(
        "invalid_type",
        format!(
            "Invalid input: expected {expected}, received {}",
            received(input)
        ),
    )
}

/// `input.length` when the input has one: strings (UTF-16 units), arrays, Buffers and objects with a length property.
fn length_of(v: Option<&Value>) -> Option<(f64, &'static str)> {
    match v? {
        Value::String(s) => Some((js::utf16_len(s) as f64, "string")),
        Value::Array(a) => Some((a.len() as f64, "array")),
        Value::Bytes(b) => Some((b.len() as f64, "unknown")),
        Value::Object(o) => o.get("length").map(|l| (loose_number(l), "unknown")),
        _ => None,
    }
}

/// ToNumber for the relational comparison `length >= minimum`.
fn loose_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => *n,
        Value::String(s) => js::to_number(s),
        Value::Date(t) => *t,
        Value::Array(_) | Value::Bytes(_) => js::to_number(&js::to_display(v)),
        _ => f64::NAN,
    }
}

pub fn safe_parse(schema: &S, input: Option<Value>) -> Result<Value, Vec<Issue>> {
    let p = run(schema, Payload::new(input));
    if p.issues.is_empty() {
        Ok(p.value.unwrap_or(Value::Null))
    } else {
        Err(p.issues)
    }
}

fn prefix(issues: Vec<Issue>, seg: Seg) -> impl Iterator<Item = Issue> {
    issues.into_iter().map(move |mut i| {
        i.path.insert(0, seg.clone());
        i
    })
}

fn run(schema: &S, mut p: Payload) -> Payload {
    match schema {
        S::Unknown => p,
        S::Str => {
            if !matches!(p.value, Some(Value::String(_))) {
                p.issues.push(invalid_type("string", p.value.as_ref()));
            }
            p
        }
        S::Num | S::Int => {
            match p.value {
                Some(Value::Number(n)) if n.is_finite() => {
                    if matches!(schema, S::Int) {
                        if n.fract() != 0.0 {
                            let mut i = invalid_type("int", p.value.as_ref());
                            i.cont = Some(false);
                            p.issues.push(i);
                        } else if n.abs() > 9_007_199_254_740_991.0 {
                            let msg = if n > 0.0 {
                                "Too big: expected int to be <=9007199254740991"
                            } else {
                                "Too small: expected int to be >=-9007199254740991"
                            };
                            let mut i = Issue::new(
                                if n > 0.0 { "too_big" } else { "too_small" },
                                msg.into(),
                            );
                            i.cont = Some(true);
                            p.issues.push(i);
                        }
                    }
                }
                _ => p.issues.push(invalid_type("number", p.value.as_ref())),
            }
            p
        }
        S::Bool => {
            if !matches!(p.value, Some(Value::Bool(_))) {
                p.issues.push(invalid_type("boolean", p.value.as_ref()));
            }
            p
        }
        S::Enum(vals) => {
            if !matches!(&p.value, Some(Value::String(s)) if vals.contains(s)) {
                let msg = if vals.len() == 1 {
                    format!("Invalid input: expected \"{}\"", vals[0])
                } else {
                    format!(
                        "Invalid option: expected one of {}",
                        vals.iter()
                            .map(|v| format!("\"{v}\""))
                            .collect::<Vec<_>>()
                            .join("|")
                    )
                };
                p.issues.push(Issue::new("invalid_value", msg));
            }
            p
        }
        S::Literal(b) => {
            if p.value != Some(Value::Bool(*b)) {
                p.issues.push(Issue::new(
                    "invalid_value",
                    format!("Invalid input: expected {b}"),
                ));
            }
            p
        }
        S::Array(elem) => {
            let Some(Value::Array(items)) = p.value.take_if(|v| matches!(v, Value::Array(_)))
            else {
                p.issues.push(invalid_type("array", p.value.as_ref()));
                return p;
            };
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.into_iter().enumerate() {
                let r = run(elem, Payload::new(Some(item)));
                p.issues.extend(prefix(r.issues, Seg::Index(i)));
                out.push(r.value.unwrap_or(Value::Null));
            }
            p.value = Some(Value::Array(out));
            p
        }
        S::Object(shape, is_strict) => run_object(shape, *is_strict, p),
        S::Record(key, val) => {
            let Some(Value::Object(input)) = p.value.take_if(|v| matches!(v, Value::Object(_)))
            else {
                p.issues.push(invalid_type("record", p.value.as_ref()));
                return p;
            };
            let mut out = Object::new();
            for (k, v) in input.iter() {
                if k == "__proto__" {
                    continue;
                }
                let kr = run(key, Payload::new(Some(Value::String(k.clone()))));
                if !kr.issues.is_empty() {
                    let mut i = Issue::new("invalid_key", "Invalid key in record".into());
                    i.path = vec![Seg::Key(k.clone())];
                    p.issues.push(i);
                    continue;
                }
                let r = run(val, Payload::new(Some(v.clone())));
                p.issues.extend(prefix(r.issues, Seg::Key(k.clone())));
                out.insert(k, r.value.unwrap_or(Value::Null));
            }
            p.value = Some(Value::Object(out));
            p
        }
        S::Union(opts) => {
            if opts.len() == 1 {
                return run(&opts[0], p);
            }
            let mut results = Vec::new();
            for o in opts {
                let r = run(o, Payload::new(p.value.clone()));
                if r.issues.is_empty() {
                    p.value = r.value;
                    return p;
                }
                results.push(r);
            }
            let mut nonaborted: Vec<Payload> =
                results.into_iter().filter(|r| !r.is_aborted(0)).collect();
            if nonaborted.len() == 1 {
                let r = nonaborted.remove(0);
                p.value = r.value.clone();
                return r;
            }
            p.issues
                .push(Issue::new("invalid_union", "Invalid input".into()));
            p
        }
        S::Optional(inner) => {
            if p.value.is_none() && inner.optin() != Opt::Defaulted {
                return p;
            }
            run(inner, p)
        }
        S::Nullable(inner) => {
            if p.value == Some(Value::Null) {
                return p;
            }
            run(inner, p)
        }
        S::Default(inner, d) => {
            if p.value.is_none() {
                p.value = Some(d.clone());
                return p;
            }
            let mut r = run(inner, p);
            if r.value.is_none() {
                r.value = Some(d.clone());
            }
            r
        }
        S::Prefault(inner, d) => {
            if p.value.is_none() {
                p.value = Some(d.clone());
            }
            run(inner, p)
        }
        S::Checked(inner, checks) => {
            let mut p = run(inner, p);
            let mut aborted = p.is_aborted(0);
            for c in checks {
                let before = p.issues.len();
                if let Check::MinLen(_) = c {
                    if p.explicitly_aborted() || length_of(p.value.as_ref()).is_none() {
                        continue;
                    }
                } else if aborted {
                    continue;
                }
                run_check(c, &mut p);
                if !aborted && p.issues.len() > before {
                    aborted = p.is_aborted(before);
                }
            }
            p
        }
        S::Lazy(f) => run(&f(), p),
        S::Pipe(inner, transform) => {
            let mut left = run(inner, p);
            if left.issues.iter().any(|i| i.code != "unrecognized_keys") {
                left.aborted = true;
                return left;
            }
            left.value = left.value.map(transform);
            left
        }
        S::WithError(inner, msg) => {
            let input = p.value.clone();
            let before = p.issues.len();
            let mut r = run(inner, p);
            for i in &mut r.issues[before..] {
                i.message = msg(input.as_ref());
            }
            r
        }
    }
}

fn run_check(c: &Check, p: &mut Payload) {
    let v = p.value.as_ref();
    let issue = match c {
        Check::MinLen(n) => {
            let (len, origin) = length_of(v).unwrap();
            if len >= *n as f64 {
                return;
            }
            let unit = match origin {
                "string" => Some("characters"),
                "array" => Some("items"),
                _ => None,
            };
            let msg = match unit {
                Some(u) => format!("Too small: expected {origin} to have >={n} {u}"),
                None => format!("Too small: expected {origin} to be >={n}"),
            };
            Issue {
                cont: Some(true),
                ..Issue::new("too_small", msg)
            }
        }
        Check::Regex(f, msg) => {
            if f(v.and_then(Value::as_str).unwrap_or_default()) {
                return;
            }
            Issue {
                cont: Some(true),
                ..Issue::new("invalid_format", (*msg).into())
            }
        }
        Check::NumMin(m) => {
            if v.and_then(Value::as_f64).is_some_and(|x| x >= *m) {
                return;
            }
            Issue {
                cont: Some(true),
                ..Issue::new(
                    "too_small",
                    format!(
                        "Too small: expected number to be >={}",
                        js::number_to_string(*m)
                    ),
                )
            }
        }
        Check::NumMax(m) => {
            if v.and_then(Value::as_f64).is_some_and(|x| x <= *m) {
                return;
            }
            Issue {
                cont: Some(true),
                ..Issue::new(
                    "too_big",
                    format!(
                        "Too big: expected number to be <={}",
                        js::number_to_string(*m)
                    ),
                )
            }
        }
        Check::Refine(f, msg, path) => {
            if f(v.unwrap_or(&Value::Null)) {
                return;
            }
            let mut i = Issue {
                cont: Some(true),
                ..Issue::new("custom", (*msg).into())
            };
            i.path = path.iter().map(|s| Seg::Key(s.to_string())).collect();
            i
        }
        Check::SuperRefine(f) => {
            let mut out = Vec::new();
            f(v.unwrap_or(&Value::Null), &mut out);
            p.issues.extend(out);
            return;
        }
        Check::HttpUrl => {
            let s = v.and_then(Value::as_str).unwrap_or_default();
            let trimmed = s.trim_matches(js::is_js_whitespace);
            let lower: String = trimmed
                .chars()
                .take(8)
                .collect::<String>()
                .to_ascii_lowercase();
            let ok = (lower.starts_with("http://") || lower.starts_with("https://"))
                && crate::url::can_parse(trimmed);
            if ok {
                p.value = Some(Value::String(
                    trimmed
                        .chars()
                        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
                        .collect(),
                ));
                return;
            }
            Issue {
                cont: Some(true),
                ..Issue::new("invalid_format", "Invalid URL".into())
            }
        }
    };
    p.issues.push(issue);
}

fn run_object(shape: &[(&'static str, S)], is_strict: bool, mut p: Payload) -> Payload {
    let input = p.value.take();
    let (obj, extra_keys): (Option<&Object>, Vec<String>) = match &input {
        Some(Value::Object(o)) => (Some(o), Vec::new()),
        Some(Value::Bytes(b)) => (
            None,
            (0..b.len())
                .map(|i| i.to_string())
                .chain(BUFFER_ENUMERABLE.iter().map(|s| s.to_string()))
                .collect(),
        ),
        Some(Value::Date(_) | Value::Set(_) | Value::Map(_)) => (None, Vec::new()),
        _ => {
            p.issues.push(invalid_type("object", input.as_ref()));
            p.value = input;
            return p;
        }
    };
    let mut out = Object::new();
    for (key, s) in shape {
        let (present, value) = match (&input, obj) {
            (_, Some(o)) => (o.contains_key(key), o.get(key).cloned()),
            (Some(Value::Bytes(b)), None) => {
                let v = buffer_property(b, key);
                (v.is_some(), v)
            }
            _ => (false, None),
        };
        let r = run(s, Payload::new(value));
        let (optin, optout) = (s.optin(), s.optout());
        if !present && optout && optin == Opt::Optional {
            continue;
        }
        if !r.issues.is_empty() {
            if optin != Opt::None && optout && !present {
                continue;
            }
            p.issues.extend(prefix(r.issues, Seg::Key(key.to_string())));
        } else if !present && optin == Opt::None {
            let mut i = Issue::new(
                "invalid_type",
                "Invalid input: expected nonoptional, received undefined".into(),
            );
            i.path = vec![Seg::Key(key.to_string())];
            p.issues.push(i);
            continue;
        }
        if let Some(v) = r.value {
            out.insert(key.to_string(), v);
        }
    }
    if is_strict {
        let keys: Vec<String> = match obj {
            Some(o) => o.keys(),
            None => extra_keys,
        };
        let unrecognized: Vec<String> = keys
            .into_iter()
            .filter(|k| !shape.iter().any(|(s, _)| s == k))
            .collect();
        if !unrecognized.is_empty() {
            let msg = format!(
                "Unrecognized key{}: {}",
                if unrecognized.len() > 1 { "s" } else { "" },
                unrecognized
                    .iter()
                    .map(|k| format!("\"{k}\""))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            p.issues.push(Issue {
                cont: Some(true),
                ..Issue::new("unrecognized_keys", msg)
            });
        }
    }
    p.value = Some(Value::Object(out));
    p
}
