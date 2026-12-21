//! Read fields in diagnostic order. A type error prevents dependent checks on that
//! object only; independent fields and semantic errors are still reported together.
use serde::de::value::{Error, StrDeserializer};
use skim_core::js::{self, Value};

pub(crate) struct Input<'a> {
    pub value: Option<&'a Value>,
    path: String,
    errors: &'a mut Vec<String>,
    pub malformed: bool,
    fields: Vec<&'static str>,
}

impl<'a> Input<'a> {
    pub fn read<T>(value: &Value, decode: impl FnOnce(&mut Input) -> T) -> Result<T, Vec<String>> {
        let mut errors = Vec::new();
        let result = decode(&mut Input {
            value: Some(value),
            path: String::new(),
            errors: &mut errors,
            malformed: false,
            fields: vec![],
        });
        if errors.is_empty() {
            Ok(result)
        } else {
            Err(errors)
        }
    }

    pub fn error(&mut self, msg: impl std::fmt::Display) {
        let path = if self.path.is_empty() {
            "(root)"
        } else {
            &self.path
        };
        self.errors.push(format!("{path}: {msg}"));
    }
    pub fn at(&mut self, key: &str, msg: impl std::fmt::Display) {
        self.child(key, None, |i| i.error(msg))
    }
    pub fn invalid(&mut self, msg: impl std::fmt::Display) {
        self.malformed = true;
        self.error(msg);
    }
    pub fn expected(&mut self, expected: &str) {
        let received = match self.value {
            None => "undefined",
            Some(Value::Null) => "null",
            Some(Value::Bool(_)) => "boolean",
            Some(Value::Number(n)) if !n.is_finite() => {
                return self.invalid(format!(
                    "Invalid input: expected {expected}, received {}",
                    js::number_to_string(*n)
                ));
            }
            Some(Value::Number(_)) => "number",
            Some(Value::String(_)) => "string",
            Some(Value::Array(_)) => "array",
            Some(Value::Object(_)) => "object",
            Some(Value::Bytes(_)) => "binary",
            Some(Value::Date(_)) => "Date",
            Some(Value::Set(_)) => "Set",
            Some(Value::Map(_)) => "Map",
            Some(Value::Symbol(_)) => "symbol",
        };
        self.invalid(format!(
            "Invalid input: expected {expected}, received {received}"
        ));
    }
    fn child<T>(&mut self, key: &str, value: Option<&Value>, f: impl FnOnce(&mut Input) -> T) -> T {
        let path = if self.path.is_empty() {
            key.to_owned()
        } else {
            format!("{}.{key}", self.path)
        };
        let mut child = Input {
            value,
            path,
            errors: self.errors,
            malformed: false,
            fields: vec![],
        };
        let out = f(&mut child);
        self.malformed |= child.malformed;
        out
    }
    pub fn field<T>(&mut self, key: &'static str, f: impl FnOnce(&mut Input) -> T) -> T {
        self.fields.push(key);
        let v = self
            .value
            .and_then(Value::as_object)
            .and_then(|o| o.get(key));
        self.child(key, v, f)
    }
    pub fn optional<T>(&mut self, key: &'static str, f: impl FnOnce(&mut Input) -> T) -> Option<T> {
        self.field(key, |i| i.value.is_some().then(|| f(i)))
    }
    pub fn section<T: Default>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        if self.value.is_none() {
            f(self)
        } else {
            self.object(f)
        }
    }
    pub fn object<T: Default>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let Some(o) = self.value.and_then(Value::as_object) else {
            self.expected("object");
            return T::default();
        };
        let result = f(self);
        let unknown: Vec<_> = o
            .keys()
            .into_iter()
            .filter(|key| !self.fields.contains(&key.as_str()))
            .map(|k| format!("\"{k}\""))
            .collect();
        if !unknown.is_empty() {
            self.error(format!(
                "Unrecognized key{}: {}",
                if unknown.len() > 1 { "s" } else { "" },
                unknown.join(", ")
            ));
        }
        result
    }
    pub fn list<T>(&mut self, f: impl Fn(&mut Input) -> T) -> Vec<T> {
        let Some(items) = self.value.and_then(Value::as_array) else {
            self.expected("array");
            return vec![];
        };
        items
            .iter()
            .enumerate()
            .map(|(i, v)| self.child(&i.to_string(), Some(v), &f))
            .collect()
    }
    pub fn nonempty_list<T>(&mut self, f: impl Fn(&mut Input) -> T) -> Vec<T> {
        let out = self.list(f);
        self.nonempty();
        out
    }
    pub fn record<T>(&mut self, f: impl Fn(&str, &mut Input) -> T) -> Vec<(String, T)> {
        let Some(o) = self.value.and_then(Value::as_object) else {
            self.expected("record");
            return vec![];
        };
        o.iter()
            .map(|(k, v)| {
                let x = self.child(&k, Some(v), |i| f(&k, i));
                (k, x)
            })
            .collect()
    }
    pub fn string(&mut self) -> String {
        if let Some(s) = self.value.and_then(Value::as_str) {
            s.to_owned()
        } else {
            self.expected("string");
            String::new()
        }
    }
    fn nonempty(&mut self) {
        match self.value {
            Some(Value::String(s)) if s.is_empty() => {
                self.error("Too small: expected string to have >=1 characters")
            }
            Some(Value::Array(a)) if a.is_empty() => {
                self.error("Too small: expected array to have >=1 items")
            }
            _ => {}
        }
    }
    pub fn text(&mut self) -> String {
        let s = self.string();
        self.nonempty();
        s
    }
    pub fn variant<T: serde::de::DeserializeOwned + Default>(&mut self, options: &[&str]) -> T {
        if let Some(s) = self.value.and_then(Value::as_str)
            && let Ok(v) = T::deserialize(StrDeserializer::<Error>::new(s))
        {
            return v;
        }
        self.invalid_choice(options);
        T::default()
    }
    pub fn choice(&mut self, choices: &[&str]) -> String {
        if let Some(s) = self.value.and_then(Value::as_str)
            && choices.contains(&s)
        {
            return s.into();
        }
        self.invalid_choice(choices);
        String::new()
    }
    fn invalid_choice(&mut self, choices: &[&str]) {
        self.invalid(format!(
            "Invalid option: expected one of \"{}\"",
            choices.join("\"|\"")
        ));
    }
    pub fn boolean(&mut self) -> bool {
        if let Some(Value::Bool(b)) = self.value {
            *b
        } else {
            self.expected("boolean");
            false
        }
    }
    pub fn literal(&mut self, b: bool) -> bool {
        if self.value != Some(&Value::Bool(b)) {
            self.invalid(format!("Invalid input: expected {b}"))
        }
        b
    }
    fn number(&mut self) -> f64 {
        if let Some(n) = self.value.and_then(Value::as_f64).filter(|n| n.is_finite()) {
            n
        } else {
            self.expected("number");
            0.
        }
    }
    pub fn integer(&mut self, min: u64) -> u64 {
        let n = self.number();
        if self.malformed {
            return 0;
        }
        if n.fract() != 0. {
            self.expected("int");
            return 0;
        }
        if n > 9_007_199_254_740_991. {
            self.error("Too big: expected int to be <=9007199254740991")
        }
        if n < -9_007_199_254_740_991. {
            self.error("Too small: expected int to be >=-9007199254740991")
        }
        if n < min as f64 {
            self.error(format!("Too small: expected number to be >={min}"))
        }
        n as u64
    }
    pub fn probability(&mut self) -> f64 {
        let n = self.number();
        if n < 0. {
            self.error("Too small: expected number to be >=0")
        }
        if n > 1. {
            self.error("Too big: expected number to be <=1")
        }
        n
    }
    pub fn checkpoint(&self) -> usize {
        self.errors.len()
    }
    pub fn invalid_formula(&mut self, start: usize) {
        self.errors.truncate(start);
        self.invalid("Invalid input")
    }
}

pub(crate) fn diagnostic(file: &str, errors: Vec<String>) -> String {
    format!("invalid {file}:\n  {}", errors.join("\n  "))
}
