//! Verdicts from the opt-in decision model (src/decide/decide.ts): a deterministic request per finding, answered by
//! System One, cached by the hash of the request so an unchanged finding is never asked twice.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use super::systemone::{SystemOneClient, SystemOneRequest, ask_system_one, questions};
use crate::config::RulesConfig;
use crate::error::Error;
use crate::js::{self, Object, Value};
use crate::model::{FindingFact, VerdictFact, sha256};
use crate::rules::rule::rule_family;
use crate::slice::source::SourceView;
use crate::slice::target::resolve_target;
use crate::store::Store;
use crate::workspace::Workspace;

/// About 4 characters per token: keeps the state near 6000 tokens.
const STATE_CHAR_BUDGET: usize = 24_000;
const MAX_SNIPPET_LINES: i64 = 60;

const QUESTION: &str = "Is this finding a real problem in this code, rather than a false positive of the static analyzer? Judge only from the evidence.";

#[derive(Clone, Debug, PartialEq)]
pub struct EnabledDecisionConfig {
    pub endpoint: String,
    pub model: String,
    pub confirm_above: f64,
    pub reject_below: f64,
    pub concurrency: usize,
    pub timeout_ms: u64,
}

impl EnabledDecisionConfig {
    /// The validated decision block, or None while decision.enabled is false.
    pub fn from_rules(config: &RulesConfig) -> Option<Self> {
        let d = config.get("decision").as_object()?;
        if d.get("enabled") != Some(&Value::Bool(true)) {
            return None;
        }
        let num = |k: &str| d.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let text = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Some(EnabledDecisionConfig {
            endpoint: text("endpoint"),
            model: text("model"),
            confirm_above: num("confirmAbove"),
            reject_below: num("rejectBelow"),
            concurrency: num("concurrency") as usize,
            timeout_ms: num("timeoutMs") as u64,
        })
    }
}

struct DecisionRequest {
    instructions: String,
    state: String,
    /// sha256 of state, questions and model: equal hashes mean an identical request.
    input_hash: String,
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    field(v, key).and_then(Value::as_array).unwrap_or(&[])
}

fn text_of(v: &Value, key: &str) -> String {
    field(v, key).map(js::to_display).unwrap_or_default()
}

fn snippet_of(
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    target: &str,
) -> Result<Option<String>, Error> {
    match resolve_target(store, ws, target) {
        Ok(t) => {
            let r = t.symbol.range;
            let end = r.end_line.min(r.start_line + MAX_SNIPPET_LINES - 1);
            let more = if r.end_line > end {
                format!("\n... {} lines omitted", r.end_line - end)
            } else {
                String::new()
            };
            Ok(Some(format!(
                "{}{more}",
                source.snippet(&t.symbol.file, r.start_line as usize, end as usize)
            )))
        }
        Err(Error::Target(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

fn sections(
    f: &FindingFact,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
) -> Result<Vec<String>, Error> {
    let e = &f.evidence;
    let mut out = Vec::new();
    for s in items(e, "slices") {
        let lines: Vec<String> = items(s, "lines")
            .iter()
            .map(|l| {
                format!(
                    "{} [{}] {}",
                    text_of(l, "startLine"),
                    text_of(l, "reason"),
                    text_of(l, "text")
                )
            })
            .collect();
        out.push(format!(
            "Statement slice of the call at {} (reason: line):\n{}",
            text_of(s, "at"),
            lines.join("\n")
        ));
    }
    let conditions = items(e, "conditions");
    if !conditions.is_empty() {
        let lines: Vec<String> = conditions
            .iter()
            .map(|c| {
                format!(
                    "{} [{}] {}",
                    text_of(c, "at"),
                    text_of(c, "kind"),
                    text_of(c, "text")
                )
            })
            .collect();
        out.push(format!("Conditions on the path:\n{}", lines.join("\n")));
    }
    for step in items(e, "path") {
        let target = text_of(step, "target");
        if let Some(code) = snippet_of(store, ws, source, &target)? {
            out.push(format!(
                "Source of {target} (call at {}):\n{code}",
                text_of(step, "at")
            ));
        }
    }
    let single = field(e, "import").filter(|i| !matches!(i, Value::Null));
    for imp in single.into_iter().chain(items(e, "imports")) {
        let line = field(imp, "line")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as usize;
        out.push(format!(
            "Import in {} line {line} (to {}):\n{}",
            text_of(imp, "from"),
            text_of(imp, "to"),
            source.snippet(&text_of(imp, "from"), line, line)
        ));
    }
    out.push(format!("Structured evidence:\n{}", e.to_json()));
    Ok(out)
}

/// Deterministic request for a finding; the state is capped at the character budget (later sections are dropped first).
fn build_request(
    f: &FindingFact,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    model: &str,
) -> Result<DecisionRequest, Error> {
    let family = rule_family(&f.rule_id)?;
    let mut state = format!(
        "Rule: {}\nFinding: {}\nLocation: {}:{}\nEvidence:",
        f.rule_id, f.message, f.location.file, f.location.start_line
    );
    let mut dropped = 0;
    for section in sections(f, store, ws, source)? {
        if js::utf16_len(&state) + js::utf16_len(&section) + 2 > STATE_CHAR_BUDGET {
            dropped += 1;
            continue;
        }
        state.push_str("\n\n");
        state.push_str(&section);
    }
    if dropped > 0 {
        state.push_str(&format!(
            "\n\n[{dropped} evidence section(s) omitted to fit the state budget]"
        ));
    }
    let instructions = format!("{}\n{}\n{QUESTION}", family.title, family.description);
    let mut hashed = Object::new();
    hashed.insert("state".into(), Value::str(state.clone()));
    hashed.insert("questions".into(), questions(&instructions));
    let input_hash = sha256(&format!("{}{model}", Value::Object(hashed).to_json()));
    Ok(DecisionRequest {
        instructions,
        state,
        input_hash,
    })
}

fn verdict_of(probability: f64, config: &EnabledDecisionConfig) -> &'static str {
    if probability >= config.confirm_above {
        "confirmed"
    } else if probability <= config.reject_below {
        "rejected"
    } else {
        "uncertain"
    }
}

fn se(e: crate::store::StoreError) -> Error {
    Error::Other(e.to_string())
}

/// Asks the decision model about every finding without a cached verdict for its current request, with bounded
/// concurrency, and stores the verdicts. Fails when any request fails; verdicts stored before the failure stay.
pub fn decide_findings(
    findings: &[FindingFact],
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    config: &EnabledDecisionConfig,
) -> Result<(), Error> {
    let api_key = std::env::var("SKIM_DECISION_API_KEY")
        .ok()
        .map(|k| js::trim(&k).to_string())
        .filter(|k| !k.is_empty());
    let client = SystemOneClient {
        endpoint: config.endpoint.clone(),
        api_key,
        timeout: Duration::from_millis(config.timeout_ms),
    };
    let mut todo: Vec<(&FindingFact, DecisionRequest)> = Vec::new();
    for finding in findings {
        let request = build_request(finding, store, ws, source, &config.model)?;
        match store.get_verdict(&finding.id).map_err(se)? {
            Some(c) if c.input_hash == request.input_hash => {
                // the thresholds changed since the answer was stored: re-map it without asking again
                let verdict = verdict_of(c.probability, config);
                if c.verdict != verdict {
                    store
                        .upsert_verdict(&VerdictFact {
                            verdict: verdict.into(),
                            ..c
                        })
                        .map_err(se)?;
                }
            }
            _ => todo.push((finding, request)),
        }
    }
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let workers = config.concurrency.min(todo.len());
    let mut first_error: Option<String> = None;
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel::<(usize, Result<f64, String>)>();
        for _ in 0..workers {
            let tx = tx.clone();
            let (todo, next, failed, client) = (&todo, &next, &failed, &client);
            scope.spawn(move || {
                while !failed.load(Ordering::SeqCst) {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some((_, request)) = todo.get(i) else {
                        break;
                    };
                    let answer = ask_system_one(
                        client,
                        &SystemOneRequest {
                            model: config.model.clone(),
                            state: request.state.clone(),
                            instructions: request.instructions.clone(),
                        },
                    );
                    if answer.is_err() {
                        failed.store(true, Ordering::SeqCst);
                    }
                    if tx.send((i, answer)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, answer) in rx {
            let (finding, request) = &todo[i];
            match answer {
                Ok(probability) => {
                    let v = VerdictFact {
                        finding_id: finding.id.clone(),
                        input_hash: request.input_hash.clone(),
                        model: config.model.clone(),
                        verdict: verdict_of(probability, config).into(),
                        probability,
                    };
                    if let Err(e) = store.upsert_verdict(&v) {
                        first_error.get_or_insert(e.to_string());
                        failed.store(true, Ordering::SeqCst);
                    }
                }
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
    });
    match first_error {
        Some(e) => Err(Error::Other(e)),
        None => Ok(()),
    }
}

/// A stored verdict and whether the finding's current request differs from the one answered.
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentVerdict {
    pub verdict: VerdictFact,
    pub stale: bool,
}

impl CurrentVerdict {
    /// Confidence of the verdict's provenance: how far the probability is from a coin flip.
    pub fn confidence(&self) -> f64 {
        self.verdict.probability.max(1.0 - self.verdict.probability)
    }

    pub fn to_js(&self) -> Value {
        let v = &self.verdict;
        let mut o = Object::new();
        o.insert("findingId".into(), Value::str(v.finding_id.clone()));
        o.insert("inputHash".into(), Value::str(v.input_hash.clone()));
        o.insert("model".into(), Value::str(v.model.clone()));
        o.insert("verdict".into(), Value::str(v.verdict.clone()));
        o.insert("probability".into(), Value::Number(v.probability));
        o.insert("stale".into(), Value::Bool(self.stale));
        let mut p = Object::new();
        p.insert("source".into(), Value::str("decision"));
        p.insert("confidence".into(), Value::Number(self.confidence()));
        p.insert("detail".into(), Value::str(v.model.clone()));
        o.insert("provenance".into(), Value::Object(p));
        Value::Object(o)
    }
}

/// The stored verdict of a finding, marked stale when the finding's current request differs from the one answered.
pub fn current_verdict(
    f: &FindingFact,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
) -> Result<Option<CurrentVerdict>, Error> {
    let Some(v) = store.get_verdict(&f.id).map_err(se)? else {
        return Ok(None);
    };
    let stale = build_request(f, store, ws, source, &v.model)?.input_hash != v.input_hash;
    Ok(Some(CurrentVerdict { verdict: v, stale }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testserver::serve;
    use crate::model::Location;

    fn finding(id: &str, file: &str) -> FindingFact {
        let location = Location {
            file: file.into(),
            start_line: 1,
            end_line: 1,
        };
        FindingFact {
            id: id.into(),
            rule_id: "no-circular".into(),
            severity: "warning".into(),
            message: format!("cycle {id}"),
            location,
            evidence: Value::Object(Object::new()),
        }
    }

    fn config(endpoint: &str, confirm: f64) -> EnabledDecisionConfig {
        EnabledDecisionConfig {
            endpoint: endpoint.into(),
            model: "m1".into(),
            confirm_above: confirm,
            reject_below: 0.3,
            concurrency: 2,
            timeout_ms: 5000,
        }
    }

    #[test]
    fn verdicts_are_cached_by_request_remapped_by_threshold_and_failures_name_the_endpoint() {
        let root = std::env::temp_dir().join(format!("skim-decide-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("package.json"), "{\"name\":\"p\"}\n").unwrap();
        std::fs::write(root.join("src/a.ts"), "export const a = 1;\n").unwrap();
        let ws = crate::workspace::load_workspace(
            std::fs::canonicalize(&root).unwrap().to_str().unwrap(),
        )
        .unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        let source = SourceView::new(&ws);
        let findings = [finding("f1", "src/a.ts"), finding("f2", "src/a.ts")];

        let ok = serve(|_, path, body| {
            assert_eq!(path, "/v1/systemone");
            let p = if body.contains("cycle f1") { 0.9 } else { 0.1 };
            (
                200,
                format!(r#"{{"answers":{{"real":{{"type":"noul","noul":{p}}}}}}}"#),
            )
        });
        decide_findings(&findings, &store, &ws, &source, &config(&ok.url, 0.7)).unwrap();
        assert_eq!(ok.requests.lock().unwrap().len(), 2);
        let verdict = |id: &str| store.get_verdict(id).unwrap().unwrap().verdict;
        assert_eq!(
            (verdict("f1"), verdict("f2")),
            ("confirmed".to_string(), "rejected".to_string())
        );
        assert!(
            !current_verdict(&findings[0], &store, &ws, &source)
                .unwrap()
                .unwrap()
                .stale
        );

        // same requests: nothing is asked again; a stricter threshold re-maps the stored answer
        decide_findings(&findings, &store, &ws, &source, &config(&ok.url, 0.95)).unwrap();
        assert_eq!(ok.requests.lock().unwrap().len(), 2);
        assert_eq!(verdict("f1"), "uncertain");

        // a changed finding makes the stored verdict stale
        let changed = FindingFact {
            message: "cycle f1 again".into(),
            ..findings[0].clone()
        };
        assert!(
            current_verdict(&changed, &store, &ws, &source)
                .unwrap()
                .unwrap()
                .stale
        );

        // an endpoint failure is an error naming the URL; verdicts stored before it stay
        let bad = serve(|_, _, _| (500, "overloaded".into()));
        let err = decide_findings(
            &[finding("f3", "src/a.ts")],
            &store,
            &ws,
            &source,
            &config(&bad.url, 0.7),
        )
        .unwrap_err()
        .to_string();
        assert_eq!(
            err,
            format!(
                "decision endpoint {}/v1/systemone answered 500: overloaded",
                bad.url
            )
        );
        assert!(
            store.get_verdict("f3").unwrap().is_none()
                && store.get_verdict("f1").unwrap().is_some()
        );
        let out_of_range = serve(|_, _, _| {
            (
                200,
                r#"{"answers":{"real":{"type":"noul","noul":1.5}}}"#.into(),
            )
        });
        let err = decide_findings(
            &[finding("f4", "src/a.ts")],
            &store,
            &ws,
            &source,
            &config(&out_of_range.url, 0.7),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains(
                "unexpected response (answers.real.noul: Too big: expected number to be <=1)"
            ),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
