//! System-1 providers: the typed decision interfaces skim may call, the per-invocation consent that enables one, and
//! strict validation of every reply. Two public wires exist and nothing else is spoken (no generic LLM):
//! - systemone: POST <root>/v1/systemone with named noul and choice questions; Jev servers and SubQ Snap
//!   (https://docs.subq.ai/markdown/endpoints/decisions-api.md)
//! - decisions: POST <root>/v1/decisions with ordered predicate and choice questions, model gpt-6-luna; OpenAI
//!   (https://developers.openai.com/api/reference/resources/decisions/methods/create.md: "post /decisions" under the
//!   /v1 base, curl https://api.openai.com/v1/decisions, "Only gpt-6-luna is supported")
//!
//! Jev has no public documentation: skim speaks only what its earlier Jev client spoke, one noul question named "real"
//! per request under /v1/systemone answered by answers.real.noul (no model in the reply). Choices, several questions
//! and batches are refused for Jev, and its endpoint and model are always given by the user.
//!
//! The repository takes no part: the provider is named by --system1 on the command line, the endpoint, model and key
//! come from the user's environment, and a provider's own key is sent to that provider's own host only.

use std::time::Duration;

use serde_json::{Map, Value as Json, json};

use skim_core::js;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Jev,
    Subq,
    OpenAi,
}

pub const PROVIDERS: &[&str] = &["jev", "subq", "openai"];
pub const ENDPOINT_VAR: &str = "SKIM_SYSTEM1_ENDPOINT";
pub const MODEL_VAR: &str = "SKIM_SYSTEM1_MODEL";
/// The key of an endpoint that is not a provider's public host.
pub const KEY_VAR: &str = "SKIM_SYSTEM1_API_KEY";
const JEV_QUESTIONS: &str = r#"jev takes one predicate question named "real" (the only Jev wire on record: questions.real noul, answers.real.noul); use subq or openai for choices or several questions"#;
const TIMEOUT: Duration = Duration::from_secs(30);

impl Provider {
    pub fn parse(name: &str) -> Option<Provider> {
        match name {
            "jev" => Some(Provider::Jev),
            "subq" => Some(Provider::Subq),
            "openai" => Some(Provider::OpenAi),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Provider::Jev => "jev",
            Provider::Subq => "subq",
            Provider::OpenAi => "openai",
        }
    }

    fn system_one(self) -> bool {
        self != Provider::OpenAi
    }

    /// Whether replies document the model that answered (SubQ and OpenAI do; Jev's wire has no public reply schema).
    pub fn names_model(self) -> bool {
        self != Provider::Jev
    }

    fn path(self) -> &'static str {
        if self.system_one() {
            "/v1/systemone"
        } else {
            "/v1/decisions"
        }
    }

    /// The public server root and the variable of its key; a Jev server has no public root.
    fn official(self) -> Option<(&'static str, &'static str)> {
        match self {
            Provider::Jev => None,
            Provider::Subq => Some(("https://api.subq.ai", "SUBQ_API_KEY")),
            Provider::OpenAi => Some(("https://api.openai.com", "OPENAI_API_KEY")),
        }
    }

    /// The documented decision model (a versioned id, so answers do not move under an alias).
    fn default_model(self) -> Option<&'static str> {
        match self {
            Provider::Jev => None,
            Provider::Subq => Some("subq-snap-1.3"),
            Provider::OpenAi => Some("gpt-6-luna"),
        }
    }

    /// The documented limits: questions per request and options per choice. Jev: the one question on record.
    pub fn max_questions(self) -> usize {
        match self {
            Provider::Jev => 1,
            Provider::Subq => 256,
            Provider::OpenAi => 400,
        }
    }

    pub fn max_options(self) -> usize {
        if self.system_one() { 2500 } else { 255 }
    }
}

/// Limits checked before anything is sent: requests and estimated input tokens of one invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub requests: usize,
    pub tokens: usize,
}

impl Default for Caps {
    fn default() -> Self {
        Caps {
            requests: 50,
            tokens: 200_000,
        }
    }
}

/// The consent of one invocation to one provider. The key is private: it is only ever put in the authorization header.
#[derive(Clone)]
pub struct System1 {
    pub provider: Provider,
    /// Server root without a trailing slash.
    pub root: String,
    pub model: String,
    key: Option<String>,
    pub caps: Caps,
    pub dry_run: bool,
    pub timeout: Duration,
}

impl std::fmt::Debug for System1 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("System1")
            .field("provider", &self.provider)
            .field("root", &self.root)
            .field("model", &self.model)
            .field("key", &self.key.as_ref().map(|_| "<set>"))
            .field("caps", &self.caps)
            .field("dry_run", &self.dry_run)
            .finish()
    }
}

impl System1 {
    /// The provider named on the command line, with the endpoint, model and key read through env (the process
    /// environment), never from the repository. Fails closed: an unknown provider, an endpoint that is not an https
    /// server root (plain http only on loopback), or a missing key for a remote endpoint outside a dry run.
    pub fn consent(
        provider: &str,
        caps: Caps,
        dry_run: bool,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<System1, String> {
        let p = Provider::parse(provider).ok_or_else(|| {
            format!(
                "unknown System-1 provider \"{provider}\"; use {}",
                PROVIDERS.join(", ")
            )
        })?;
        let var = |k: &str| {
            env(k)
                .map(|v| js::trim(&v).to_string())
                .filter(|v| !v.is_empty())
        };
        let official = p.official();
        let root = match var(ENDPOINT_VAR) {
            Some(r) => r,
            None => official.map(|(r, _)| r.to_string()).ok_or_else(|| {
                format!(
                    "{} has no public endpoint: set {ENDPOINT_VAR} to the server root",
                    p.name()
                )
            })?,
        };
        let (root, local) = crate::url::server_root(&root)
            .map_err(|why| format!("System-1 endpoint {root} {why}"))?;
        // a provider's key goes to that provider's own host only; any other endpoint has its own key
        let key_var = match official {
            Some((r, k)) if r == root => k,
            _ => KEY_VAR,
        };
        let key = var(key_var);
        if key.is_none() && !local && !dry_run {
            return Err(format!("no API key for {root}: set {key_var}"));
        }
        let model = var(MODEL_VAR)
            .or(p.default_model().map(str::to_string))
            .ok_or_else(|| format!("{} has no default model: set {MODEL_VAR}", p.name()))?;
        Ok(System1 {
            provider: p,
            root,
            model,
            key,
            caps,
            dry_run,
            timeout: TIMEOUT,
        })
    }

    pub fn url(&self) -> String {
        format!("{}{}", self.root, self.provider.path())
    }

    /// provider:model, the provenance of every answer.
    pub fn label(&self) -> String {
        format!("{}:{}", self.provider.name(), self.model)
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Yes or no: the answer is P(yes).
    Predicate { name: String, instructions: String },
    /// One of the options, with a probability for each.
    Choice {
        name: String,
        instructions: String,
        options: Vec<String>,
    },
}

impl Question {
    pub fn name(&self) -> &str {
        match self {
            Question::Predicate { name, .. } | Question::Choice { name, .. } => name,
        }
    }
}

/// The questions of --questions: a JSON array of {"name", "predicate": instructions} or
/// {"name", "choice": instructions, "options": [..]}. Names are unique, 1-64 of [A-Za-z0-9_-] (the stricter of the two
/// wires); counts and options stay within the provider's documented limits.
pub fn parse_questions(provider: Provider, text: &str) -> Result<Vec<Question>, String> {
    let v: Json =
        serde_json::from_str(text).map_err(|e| format!("--questions is not JSON: {e}"))?;
    let items = v.as_array().ok_or("--questions must be a JSON array")?;
    // the only Jev wire on record (skim's earlier Jev client) is one noul question named "real"
    if provider == Provider::Jev
        && !(items.len() == 1
            && items[0].get("name").and_then(Json::as_str) == Some("real")
            && items[0].get("predicate").is_some()
            && items[0].get("choice").is_none())
    {
        return Err(JEV_QUESTIONS.into());
    }
    if items.is_empty() || items.len() > provider.max_questions() {
        return Err(format!(
            "--questions must hold 1-{} questions for {}",
            provider.max_questions(),
            provider.name()
        ));
    }
    let mut out: Vec<Question> = Vec::new();
    for (i, q) in items.iter().enumerate() {
        let at = format!("--questions[{i}]");
        let o = q
            .as_object()
            .ok_or_else(|| format!("{at} must be an object"))?;
        if let Some(k) = o
            .keys()
            .find(|k| !matches!(k.as_str(), "name" | "predicate" | "choice" | "options"))
        {
            return Err(format!("{at}: unknown key {k:?}"));
        }
        let name = o
            .get("name")
            .and_then(Json::as_str)
            .filter(|n| {
                (1..=64).contains(&n.len())
                    && n.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
            .ok_or_else(|| format!("{at}.name must be 1-64 letters, digits, _ or -"))?
            .to_string();
        if out.iter().any(|x| x.name() == name) {
            return Err(format!("{at}.name {name:?} is used twice"));
        }
        let text = |k: &str| {
            o.get(k)
                .and_then(Json::as_str)
                .map(|s| js::trim(s).to_string())
                .filter(|s| !s.is_empty())
        };
        out.push(match (text("predicate"), text("choice"), o.get("options")) {
            (Some(instructions), None, None) => Question::Predicate { name, instructions },
            (None, Some(instructions), Some(options)) => {
                let options: Vec<String> = options
                    .as_array()
                    .map(|a| a.iter().filter_map(Json::as_str).map(str::to_string).collect())
                    .filter(|a: &Vec<String>| a.len() == options.as_array().map_or(0, Vec::len))
                    .ok_or_else(|| format!("{at}.options must be an array of strings"))?;
                let mut unique = options.clone();
                unique.sort();
                unique.dedup();
                if unique.len() != options.len()
                    || options.len() < 2
                    || options.len() > provider.max_options()
                    || options.iter().any(String::is_empty)
                {
                    return Err(format!(
                        "{at}.options must hold 2-{} distinct non-empty options for {}",
                        provider.max_options(),
                        provider.name()
                    ));
                }
                Question::Choice {
                    name,
                    instructions,
                    options,
                }
            }
            _ => {
                return Err(format!(
                    r#"{at} needs either a non-empty "predicate", or a non-empty "choice" with "options""#
                ));
            }
        });
    }
    Ok(out)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Predicate(f64),
    Choice {
        choice: String,
        confidence: f64,
        /// In option order.
        probabilities: Vec<(String, f64)>,
    },
    /// The model declined this question; the others of the request can still be answered.
    Refusal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reply {
    /// In question order.
    pub answers: Vec<Answer>,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
}

/// The JSON body of one request: the state and every question, in the provider's wire.
pub fn request_body(s: &System1, state: &str, questions: &[Question]) -> String {
    let body = if s.provider.system_one() {
        let mut qs = Map::new();
        for q in questions {
            let v = match q {
                Question::Predicate { instructions, .. } => {
                    json!({"type": "noul", "instructions": instructions})
                }
                Question::Choice {
                    instructions,
                    options,
                    ..
                } => {
                    let criteria: Map<String, Json> =
                        options.iter().map(|o| (o.clone(), Json::Null)).collect();
                    json!({"type": "choice", "instructions": instructions, "criteria": criteria})
                }
            };
            qs.insert(q.name().to_string(), v);
        }
        json!({"model": s.model, "state": state, "questions": qs})
    } else {
        let qs: Vec<Json> = questions
            .iter()
            .map(|q| match q {
                Question::Predicate { name, instructions } => {
                    json!({"type": "predicate", "name": name, "instructions": instructions})
                }
                Question::Choice {
                    name,
                    instructions,
                    options,
                } => json!({
                    "type": "choice",
                    "name": name,
                    "instructions": instructions,
                    "choices": options.iter().map(|o| json!({"value": o})).collect::<Vec<_>>()
                }),
            })
            .collect();
        json!({"model": s.model, "input": state, "questions": qs})
    };
    body.to_string()
}

fn probability(v: Option<&Json>, at: &str) -> Result<f64, String> {
    let n = v
        .and_then(Json::as_f64)
        .ok_or_else(|| format!("{at}: expected a number"))?;
    if !(0.0..=1.0).contains(&n) {
        return Err(format!("{at}: outside 0-1"));
    }
    Ok(n)
}

fn choice_answer(
    a: &Json,
    options: &[String],
    pairs: Vec<(String, f64)>,
    at: &str,
) -> Result<Answer, String> {
    let choice = a
        .get("choice")
        .and_then(Json::as_str)
        .ok_or_else(|| format!("{at}.choice: expected a string"))?;
    if !options.iter().any(|o| o == choice) {
        return Err(format!("{at}.choice: not an option"));
    }
    let confidence = probability(a.get("confidence"), &format!("{at}.confidence"))?;
    let mut got: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
    let mut want: Vec<&str> = options.iter().map(String::as_str).collect();
    got.sort_unstable();
    want.sort_unstable();
    if got != want {
        return Err(format!(
            "{at}.probabilities: expected one probability per option"
        ));
    }
    let probabilities = options
        .iter()
        .map(|o| {
            let p = pairs.iter().find(|(k, _)| k == o).map_or(0.0, |(_, p)| *p);
            (o.clone(), p)
        })
        .collect();
    Ok(Answer::Choice {
        choice: choice.to_string(),
        confidence,
        probabilities,
    })
}

/// A reply checked against the questions asked: every question answered once with its type, probabilities in 0-1, a
/// choice among the options, nothing that was not asked.
pub fn parse_reply(
    provider: Provider,
    questions: &[Question],
    text: &str,
) -> Result<Reply, String> {
    let v: Json = serde_json::from_str(text).map_err(|_| "not JSON".to_string())?;
    let model = v.get("model").and_then(Json::as_str).map(str::to_string);
    let input_tokens = v
        .get("usage")
        .and_then(|u| u.get("input_tokens"))
        .and_then(Json::as_u64);
    let mut answers = Vec::new();
    if provider.system_one() {
        let got = v
            .get("answers")
            .and_then(Json::as_object)
            .ok_or("answers: expected an object")?;
        if got
            .keys()
            .any(|k| !questions.iter().any(|q| q.name() == k.as_str()))
        {
            return Err("answers: an answer to a question that was not asked".into());
        }
        for q in questions {
            let at = format!("answers.{}", q.name());
            let a = got.get(q.name()).ok_or_else(|| format!("{at}: missing"))?;
            let ty = a.get("type").and_then(Json::as_str);
            answers.push(match q {
                Question::Predicate { .. } => {
                    if ty != Some("noul") {
                        return Err(format!("{at}.type: expected noul"));
                    }
                    Answer::Predicate(probability(a.get("noul"), &format!("{at}.noul"))?)
                }
                Question::Choice { options, .. } => {
                    if ty != Some("choice") {
                        return Err(format!("{at}.type: expected choice"));
                    }
                    let probs = a
                        .get("probabilities")
                        .and_then(Json::as_object)
                        .ok_or_else(|| format!("{at}.probabilities: expected an object"))?;
                    let pairs = probs
                        .iter()
                        .enumerate()
                        .map(|(j, (k, p))| {
                            Ok((
                                k.clone(),
                                probability(Some(p), &format!("{at}.probabilities[{j}]"))?,
                            ))
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    choice_answer(a, options, pairs, &at)?
                }
            });
        }
    } else {
        let got = v
            .get("answers")
            .and_then(Json::as_array)
            .ok_or("answers: expected an array")?;
        if got.len() != questions.len() {
            return Err(format!(
                "answers: {} for {} question(s)",
                got.len(),
                questions.len()
            ));
        }
        for (i, (q, a)) in questions.iter().zip(got).enumerate() {
            let at = format!("answers.{i}");
            if a.get("name").and_then(Json::as_str) != Some(q.name()) {
                return Err(format!("{at}.name: expected {}", q.name()));
            }
            let ty = a.get("type").and_then(Json::as_str);
            answers.push(match (q, ty) {
                (_, Some("refusal")) => Answer::Refusal,
                (Question::Predicate { .. }, Some("predicate")) => Answer::Predicate(probability(
                    a.get("probability"),
                    &format!("{at}.probability"),
                )?),
                (Question::Choice { options, .. }, Some("choice")) => {
                    let probs = a
                        .get("probabilities")
                        .and_then(Json::as_array)
                        .ok_or_else(|| format!("{at}.probabilities: expected an array"))?;
                    let pairs = probs
                        .iter()
                        .enumerate()
                        .map(|(j, p)| {
                            let value = p.get("value").and_then(Json::as_str).ok_or_else(|| {
                                format!("{at}.probabilities.{j}.value: expected a string")
                            })?;
                            Ok((
                                value.to_string(),
                                probability(
                                    p.get("probability"),
                                    &format!("{at}.probabilities.{j}.probability"),
                                )?,
                            ))
                        })
                        .collect::<Result<Vec<_>, String>>()?;
                    choice_answer(a, options, pairs, &at)?
                }
                (q, _) => {
                    let want = match q {
                        Question::Predicate { .. } => "predicate",
                        Question::Choice { .. } => "choice",
                    };
                    return Err(format!("{at}.type: expected {want} or refusal"));
                }
            });
        }
    }
    Ok(Reply {
        answers,
        model,
        input_tokens,
    })
}

/// Sends one request and returns the body of a 2xx answer; redirects are never followed. No text of the answer reaches
/// an error (it is untrusted and may hold instructions or echo the request): a failure names the status and the size
/// of the body only.
pub fn post(s: &System1, body: &str) -> Result<String, String> {
    let url = s.url();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = &s.key {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let res = crate::http::send("POST", &url, &headers, Some(body), s.timeout).map_err(|_| {
        format!("System-1 request to {url} failed: no answer (connection, TLS or timeout)")
    })?;
    if !(200..300).contains(&res.status) {
        return Err(format!(
            "System-1 endpoint {url} answered {} ({} byte body not shown)",
            res.status,
            res.body.len()
        ));
    }
    Ok(res.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    }

    fn consent(p: &str, pairs: &[(&str, &str)]) -> Result<System1, String> {
        System1::consent(p, Caps::default(), false, &env(pairs))
    }

    #[test]
    fn consent_reads_endpoint_model_and_key_from_the_environment_and_isolates_provider_keys() {
        let s = consent("subq", &[("SUBQ_API_KEY", "k1"), ("OPENAI_API_KEY", "k2")]).unwrap();
        assert_eq!(
            (s.url(), s.label(), s.key.as_deref()),
            (
                "https://api.subq.ai/v1/systemone".to_string(),
                "subq:subq-snap-1.3".to_string(),
                Some("k1")
            )
        );
        let o = consent(
            "openai",
            &[("OPENAI_API_KEY", "k2"), ("SUBQ_API_KEY", "k1")],
        )
        .unwrap();
        assert_eq!(
            (o.url(), o.label(), o.key.as_deref()),
            (
                "https://api.openai.com/v1/decisions".to_string(),
                "openai:gpt-6-luna".to_string(),
                Some("k2")
            )
        );
        // another endpoint never receives a provider's key, only its own
        let proxy = consent(
            "subq",
            &[
                (ENDPOINT_VAR, "https://proxy.example/"),
                ("SUBQ_API_KEY", "k1"),
                (KEY_VAR, "k3"),
            ],
        )
        .unwrap();
        assert_eq!(
            (proxy.root.as_str(), proxy.key.as_deref()),
            ("https://proxy.example", Some("k3"))
        );
        assert_eq!(
            consent(
                "subq",
                &[
                    (ENDPOINT_VAR, "https://proxy.example"),
                    ("SUBQ_API_KEY", "k1")
                ]
            )
            .unwrap_err(),
            "no API key for https://proxy.example: set SKIM_SYSTEM1_API_KEY"
        );
        assert!(!format!("{proxy:?}").contains("k3"));
    }

    #[test]
    fn consent_fails_closed_on_unknown_providers_untrusted_endpoints_and_missing_keys() {
        for (p, pairs, want) in [
            (
                "gpt",
                vec![],
                "unknown System-1 provider \"gpt\"; use jev, subq, openai",
            ),
            (
                "jev",
                vec![],
                "jev has no public endpoint: set SKIM_SYSTEM1_ENDPOINT to the server root",
            ),
            (
                "jev",
                vec![(ENDPOINT_VAR, "http://127.0.0.1:9")],
                "jev has no default model: set SKIM_SYSTEM1_MODEL",
            ),
            (
                "subq",
                vec![],
                "no API key for https://api.subq.ai: set SUBQ_API_KEY",
            ),
            (
                "subq",
                vec![(ENDPOINT_VAR, "http://judge.example"), (KEY_VAR, "k")],
                "System-1 endpoint http://judge.example must use https (plain http only on loopback)",
            ),
            (
                "subq",
                vec![(ENDPOINT_VAR, "https://u:p@judge.example"), (KEY_VAR, "k")],
                "System-1 endpoint https://u:p@judge.example must be an http(s) server root without credentials, query or fragment",
            ),
            (
                "subq",
                vec![(ENDPOINT_VAR, "https://judge.example/?x=1"), (KEY_VAR, "k")],
                "System-1 endpoint https://judge.example/?x=1 must be an http(s) server root without credentials, query or fragment",
            ),
            (
                "subq",
                vec![(ENDPOINT_VAR, "file:///etc/passwd")],
                "System-1 endpoint file:///etc/passwd must be an http(s) server root without credentials, query or fragment",
            ),
        ] {
            assert_eq!(consent(p, &pairs).unwrap_err(), want, "{p} {pairs:?}");
        }
        // a loopback server needs no key, and a dry run sends nothing so it needs none either
        let local = consent(
            "jev",
            &[(ENDPOINT_VAR, "http://localhost:8017"), (MODEL_VAR, "m")],
        )
        .unwrap();
        assert_eq!(
            (local.url(), local.has_key()),
            ("http://localhost:8017/v1/systemone".to_string(), false)
        );
        assert!(System1::consent("subq", Caps::default(), true, &env(&[])).is_ok());
    }

    fn questions() -> Vec<Question> {
        vec![
            Question::Predicate {
                name: "q1".into(),
                instructions: "Is it pure?".into(),
            },
            Question::Choice {
                name: "q2".into(),
                instructions: "Which layer?".into(),
                options: vec!["ui".into(), "db".into()],
            },
        ]
    }

    #[test]
    fn requests_follow_each_documented_wire() {
        let subq = consent(
            "subq",
            &[(ENDPOINT_VAR, "http://127.0.0.1:1"), (MODEL_VAR, "m")],
        )
        .unwrap();
        assert_eq!(
            request_body(&subq, "S", &questions()),
            r#"{"model":"m","state":"S","questions":{"q1":{"type":"noul","instructions":"Is it pure?"},"q2":{"type":"choice","instructions":"Which layer?","criteria":{"ui":null,"db":null}}}}"#
        );
        // Jev: only the wire of skim's earlier client, one noul question named real
        let jev = consent(
            "jev",
            &[(ENDPOINT_VAR, "http://127.0.0.1:1"), (MODEL_VAR, "m")],
        )
        .unwrap();
        let real = vec![Question::Predicate {
            name: "real".into(),
            instructions: "Real?".into(),
        }];
        assert_eq!(
            request_body(&jev, "S", &real),
            r#"{"model":"m","state":"S","questions":{"real":{"type":"noul","instructions":"Real?"}}}"#
        );
        assert_eq!(
            parse_reply(
                Provider::Jev,
                &real,
                r#"{"answers":{"real":{"type":"noul","noul":0.25}}}"#
            )
            .unwrap()
            .answers,
            vec![Answer::Predicate(0.25)]
        );
        for q in [
            r#"[{"name":"pure","predicate":"Is it pure?"}]"#,
            r#"[{"name":"real","choice":"Which?","options":["a","b"]}]"#,
            r#"[{"name":"real","predicate":"Real?"},{"name":"q2","predicate":"More?"}]"#,
        ] {
            assert_eq!(
                parse_questions(Provider::Jev, q).unwrap_err(),
                JEV_QUESTIONS,
                "{q}"
            );
        }
        assert!(parse_questions(Provider::Jev, r#"[{"name":"real","predicate":"Real?"}]"#).is_ok());
        let openai = consent("openai", &[("OPENAI_API_KEY", "k")]).unwrap();
        assert_eq!(
            request_body(&openai, "S", &questions()),
            r#"{"model":"gpt-6-luna","input":"S","questions":[{"type":"predicate","name":"q1","instructions":"Is it pure?"},{"type":"choice","name":"q2","instructions":"Which layer?","choices":[{"value":"ui"},{"value":"db"}]}]}"#
        );
    }

    #[test]
    fn replies_are_checked_against_the_questions() {
        let q = questions();
        let ok = parse_reply(
            Provider::Subq,
            &q,
            r#"{"model":"subq-snap-1.3","answers":{"q1":{"type":"noul","noul":0.9},"q2":{"type":"choice","choice":"db","probabilities":{"db":0.8,"ui":0.2},"confidence":0.8}},"usage":{"input_tokens":12,"output_tokens":0}}"#,
        )
        .unwrap();
        assert_eq!(
            ok,
            Reply {
                answers: vec![
                    Answer::Predicate(0.9),
                    Answer::Choice {
                        choice: "db".into(),
                        confidence: 0.8,
                        probabilities: vec![("ui".into(), 0.2), ("db".into(), 0.8)]
                    }
                ],
                model: Some("subq-snap-1.3".into()),
                input_tokens: Some(12)
            }
        );
        let refusal = parse_reply(
            Provider::OpenAi,
            &q,
            r#"{"model":"gpt-6-luna","answers":[{"type":"refusal","name":"q1"},{"type":"choice","name":"q2","choice":"ui","confidence":0.6,"probabilities":[{"value":"ui","probability":0.6},{"value":"db","probability":0.4}]}]}"#,
        )
        .unwrap();
        assert_eq!(refusal.answers[0], Answer::Refusal);
        for (p, body, want) in [
            (Provider::Subq, "nope", "not JSON"),
            (
                Provider::Subq,
                r#"{"answers":{"q1":{"type":"noul","noul":1.5}}}"#,
                "answers.q1.noul: outside 0-1",
            ),
            (
                Provider::Subq,
                r#"{"answers":{"q1":{"type":"noul","noul":0.5}}}"#,
                "answers.q2: missing",
            ),
            (
                Provider::Subq,
                r#"{"answers":{"q1":{"type":"noul","noul":0.5},"q2":{"type":"choice","choice":"api","probabilities":{"ui":0.5,"db":0.5},"confidence":0.5},"q3":{}}}"#,
                "answers: an answer to a question that was not asked",
            ),
            (
                Provider::Subq,
                r#"{"answers":{"q1":{"type":"noul","noul":0.5},"q2":{"type":"choice","choice":"api","probabilities":{"ui":0.5,"db":0.5},"confidence":0.5}}}"#,
                "answers.q2.choice: not an option",
            ),
            (
                Provider::Subq,
                r#"{"answers":{"q1":{"type":"noul","noul":0.5},"q2":{"type":"choice","choice":"ui","probabilities":{"ui":1},"confidence":0.5}}}"#,
                "answers.q2.probabilities: expected one probability per option",
            ),
            (
                Provider::Subq,
                r#"{"answers":{"q1":{"type":"choice"},"q2":{}}}"#,
                "answers.q1.type: expected noul",
            ),
            (
                Provider::OpenAi,
                r#"{"answers":[{"type":"predicate","name":"q1","probability":0.5}]}"#,
                "answers: 1 for 2 question(s)",
            ),
            (
                Provider::OpenAi,
                r#"{"answers":[{"type":"predicate","name":"q2","probability":0.5},{}]}"#,
                "answers.0.name: expected q1",
            ),
            (
                Provider::OpenAi,
                r#"{"answers":[{"type":"choice","name":"q1"},{}]}"#,
                "answers.0.type: expected predicate or refusal",
            ),
        ] {
            let err = parse_reply(p, &q, body).unwrap_err();
            assert!(err.starts_with(want), "{body}: {err}");
        }
    }
}
