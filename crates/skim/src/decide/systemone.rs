//! The System One client (src/decide/systemone.ts): one POST per finding, answering P(real).

use std::time::Duration;

use crate::js::{self, Object, Value};

/// The question skim asks about every finding: P(the finding is a real problem).
pub struct SystemOneRequest {
    pub model: String,
    pub state: String,
    pub instructions: String,
}

pub struct SystemOneClient {
    /// Server root, e.g. http://127.0.0.1:8017.
    pub endpoint: String,
    pub api_key: Option<String>,
    pub timeout: Duration,
}

const BODY_LIMIT: usize = 500;

fn truncate(text: &str) -> String {
    if js::utf16_len(text) > BODY_LIMIT {
        format!("{}...", js::slice_utf16(text, 0, BODY_LIMIT))
    } else {
        text.to_string()
    }
}

/// The questions object of a request, also hashed into the input hash.
pub fn questions(instructions: &str) -> Value {
    let mut real = Object::new();
    real.insert("type".into(), Value::str("noul"));
    real.insert("instructions".into(), Value::str(instructions));
    let mut q = Object::new();
    q.insert("real".into(), Value::Object(real));
    Value::Object(q)
}

fn issue(json: &Value) -> Option<(String, String)> {
    let get = |v: &Value, k: &str| v.as_object().and_then(|o| o.get(k)).cloned();
    let not_object = |path: &str, v: Option<Value>| {
        Some((
            path.to_string(),
            format!(
                "Invalid input: expected object, received {}",
                v.map_or("undefined".into(), |v| kind(&v))
            ),
        ))
    };
    let Some(answers) = get(json, "answers").filter(|a| a.as_object().is_some()) else {
        return not_object("answers", get(json, "answers"));
    };
    let Some(real) = get(&answers, "real").filter(|r| r.as_object().is_some()) else {
        return not_object("answers.real", get(&answers, "real"));
    };
    match get(&real, "type") {
        Some(Value::String(s)) if s == "noul" => {}
        Some(v) => {
            return Some((
                "answers.real.type".into(),
                format!("Invalid input: expected \"noul\", received {}", display(&v)),
            ));
        }
        None => {
            return Some((
                "answers.real.type".into(),
                "Invalid input: expected \"noul\"".into(),
            ));
        }
    }
    match get(&real, "noul") {
        Some(Value::Number(n)) if n.is_finite() => {
            if n < 0.0 {
                Some((
                    "answers.real.noul".into(),
                    "Too small: expected number to be >=0".into(),
                ))
            } else if n > 1.0 {
                Some((
                    "answers.real.noul".into(),
                    "Too big: expected number to be <=1".into(),
                ))
            } else {
                None
            }
        }
        Some(v) => Some((
            "answers.real.noul".into(),
            format!("Invalid input: expected number, received {}", kind(&v)),
        )),
        None => Some((
            "answers.real.noul".into(),
            "Invalid input: expected number, received undefined".into(),
        )),
    }
}

fn kind(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Array(_) => "array".into(),
        other => other.type_of().into(),
    }
}

fn display(v: &Value) -> String {
    match v {
        Value::String(s) => js::quote(s),
        other => js::to_display(other),
    }
}

/// POST <endpoint>/v1/systemone; returns P(real). Any failure is an Err, never a made-up answer.
pub fn ask_system_one(client: &SystemOneClient, request: &SystemOneRequest) -> Result<f64, String> {
    let url = format!("{}/v1/systemone", client.endpoint.trim_end_matches('/'));
    let mut body = Object::new();
    body.insert("model".into(), Value::str(request.model.clone()));
    body.insert("state".into(), Value::str(request.state.clone()));
    body.insert("questions".into(), questions(&request.instructions));
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = client.api_key.as_ref().filter(|k| !k.is_empty()) {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let res = crate::http::send(
        "POST",
        &url,
        &headers,
        Some(&Value::Object(body).to_json()),
        client.timeout,
    )
    .map_err(|e| format!("decision request to {url} failed: {e}"))?;
    if !(200..300).contains(&res.status) {
        return Err(format!(
            "decision endpoint {url} answered {}: {}",
            res.status,
            truncate(&res.body)
        ));
    }
    let json = js::parse_json(&res.body).map_err(|_| {
        format!(
            "decision endpoint {url} returned a body that is not JSON: {}",
            truncate(&res.body)
        )
    })?;
    if let Some((path, message)) = issue(&json) {
        return Err(format!(
            "decision endpoint {url} returned an unexpected response ({path}: {message}): {}",
            truncate(&res.body)
        ));
    }
    Ok(json
        .as_object()
        .and_then(|o| o.get("answers"))
        .and_then(Value::as_object)
        .and_then(|a| a.get("real"))
        .and_then(Value::as_object)
        .and_then(|r| r.get("noul"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0))
}
