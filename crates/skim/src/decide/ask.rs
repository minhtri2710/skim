//! System-1 questions about indexed code: the one owner of what is sent, under which identity it is cached and what
//! comes back. A request is built only from indexed source inside the repository (a target's span, a finding's
//! evidence or a radar candidate's), never from an env file or a file whose real path lies outside the workspace, with
//! every secret the scanner recognizes redacted and secret findings never sent. Questions holding a secret are refused.
//! Items (findings, radar candidates) are asked in bounded batches where the provider's verified wire takes several
//! questions about one input, and each item's verdict is cached under its own identity, so a batch's composition never
//! invalidates an answer. Caps are checked before anything leaves, each request succeeds or fails on its own, and an
//! answer about source that changed since it was indexed is dropped. Verdicts never change risk, gates or exit codes.

use std::collections::HashMap;
use std::path::Path;

use super::provider::{
    Answer, Provider, Question, Reply, System1, parse_reply, post, request_body,
};
use crate::error::Error;
use crate::review::change_radar::{Ask, ChangeCandidate};
use crate::rules::radar::Candidate;
use crate::rules::rule::rule_family;
use crate::scan::ScanHit;
use crate::scan::secrets::{SecretOptions, is_env_file, scan_secrets};
use crate::slice::source::SourceView;
use crate::slice::target::resolve_target;
use crate::store::Store;
use crate::workspace::Workspace;
use skim_core::js::{self, Object, Value};
use skim_core::model::{FindingFact, VerdictFact, sha256};

/// P(real) at or above which an item is confirmed, at or below which it is rejected; uncertain in between.
pub const CONFIRM_ABOVE: f64 = 0.7;
pub const REJECT_BELOW: f64 = 0.3;
/// Part of every cache identity: a change to the questions or thresholds asks again.
const POLICY: &str = "skim system1: one P(real) question per item; confirmed at P(real) >= 0.7, rejected at P(real) <= 0.3";
/// About 4 characters per token: keeps a state near 6000 tokens.
const STATE_CHAR_BUDGET: usize = 24_000;
/// Most items one request asks about, each its own question (within the provider's documented question limit).
const MAX_BATCH: usize = 16;
const MAX_SNIPPET_LINES: i64 = 60;
const REAL: &str = "Is this finding a real problem in this code, rather than a false positive of the static analyzer? Judge only from the evidence.";
const ANOMALY: &str = "Is this difference from its peers a real defect of the member (it should follow the group's norm), rather than an intended difference? Judge only from the evidence.";

/// One request as it would be sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// The target, or the items, it asks about.
    pub subject: String,
    /// Indexed files whose text the state holds: all must be unchanged when the answer arrives.
    pub files: Vec<String>,
    pub questions: Vec<Question>,
    pub body: String,
    /// sha256 of provider, endpoint, policy, body and the indexed content hash of every file.
    pub input_hash: String,
    /// Estimated input tokens (UTF-16 length / 4, rounded up); the provider reports the real count.
    pub tokens: usize,
}

impl Request {
    pub fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert("subject".into(), Value::str(self.subject.clone()));
        o.insert("inputHash".into(), Value::str(self.input_hash.clone()));
        o.insert("tokens".into(), Value::Number(self.tokens as f64));
        o.insert("body".into(), Value::str(self.body.clone()));
        Value::Object(o)
    }
}

fn estimate(body: &str) -> usize {
    js::utf16_len(body).div_ceil(4)
}

fn secrets_in(text: &str) -> Vec<ScanHit> {
    scan_secrets(
        "system1-state",
        text,
        &SecretOptions {
            severity: "error".into(),
            allow: &[],
        },
    )
}

/// Whether the text holds a value the secret scanner recognizes.
pub fn holds_secret(text: &str) -> bool {
    !secrets_in(text).is_empty()
}

/// The text with every value the secret scanner recognizes replaced by its redaction (first 4 characters and length).
pub fn redact_secrets(text: &str) -> String {
    let hits = secrets_in(text);
    if hits.is_empty() {
        return text.to_string();
    }
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    let mut spans: Vec<(usize, usize, usize, String)> = hits
        .iter()
        .filter_map(|h| {
            let len = h.evidence.get("length").and_then(Value::as_f64)? as usize;
            let shown = h
                .evidence
                .get("redacted")
                .and_then(Value::as_str)?
                .to_string();
            Some((h.line as usize - 1, h.col as usize - 1, len, shown))
        })
        .collect();
    // right to left, so earlier columns stay valid
    spans.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
    for (line, col, len, shown) in spans {
        let l = &lines[line];
        let n = js::utf16_len(l);
        lines[line] = format!(
            "{}{shown}{}",
            js::slice_utf16(l, 0, col),
            js::slice_utf16(l, col + len, n)
        );
    }
    lines.join("\n")
}

/// Fails unless the file may be quoted to a model: not an env file, and its real path (symbolic links resolved) inside
/// the workspace root and not an env file either.
pub fn quotable(ws: &Workspace, file: &str) -> Result<(), String> {
    if is_env_file(file) {
        return Err(format!("{file} is an env file: it is never sent"));
    }
    let real = ws
        .abs_path(file)
        .ok()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .ok_or_else(|| format!("{file} cannot be read: nothing is sent"))?;
    let root = std::fs::canonicalize(&ws.root)
        .map_err(|_| format!("{} cannot be read: nothing is sent", ws.root))?;
    if !real.starts_with(&root) {
        return Err(format!(
            "{file} resolves outside the repository: it is never sent"
        ));
    }
    if real
        .file_name()
        .is_some_and(|n| is_env_file(&n.to_string_lossy()))
    {
        return Err(format!("{file} resolves to an env file: it is never sent"));
    }
    Ok(())
}

fn content_hashes(store: &Store, files: &[String]) -> Result<String, String> {
    let mut out = String::new();
    for f in files {
        let hash = store
            .get_file(f)
            .map_err(|e| e.to_string())?
            .map(|x| x.content_hash)
            .unwrap_or_default();
        out.push_str(&format!("\n{f} {hash}"));
    }
    Ok(out)
}

/// A request from a state already checked and redacted.
fn assemble(
    store: &Store,
    s: &System1,
    subject: String,
    files: Vec<String>,
    state: &str,
    questions: Vec<Question>,
) -> Result<Request, String> {
    let body = request_body(s, state, &questions);
    let identity = format!(
        "{}\n{}\n{POLICY}\n{body}{}",
        s.label(),
        s.url(),
        content_hashes(store, &files)?
    );
    Ok(Request {
        subject,
        files,
        input_hash: sha256(&identity),
        tokens: estimate(&body),
        questions,
        body,
    })
}

/// Fails unless no question text holds a value the secret scanner recognizes.
fn questions_secret_free(questions: &[Question]) -> Result<(), String> {
    for q in questions {
        let texts: Vec<&String> = match q {
            Question::Predicate { instructions, .. } => vec![instructions],
            Question::Choice {
                instructions,
                options,
                ..
            } => std::iter::once(instructions).chain(options).collect(),
        };
        if texts.iter().any(|t| holds_secret(t)) {
            return Err(format!(
                "question {} holds a secret value: nothing is sent",
                q.name()
            ));
        }
    }
    Ok(())
}

/// Fails unless every file still has the text the index holds (the state was built from, and the answer is about).
pub fn unchanged(store: &Store, ws: &Workspace, files: &[String]) -> Result<(), String> {
    for f in files {
        let indexed = store
            .get_file(f)
            .map_err(|e| e.to_string())?
            .map(|x| x.content_hash);
        let now = ws
            .abs_path(f)
            .ok()
            .and_then(|p| crate::fsx::read_utf8(Path::new(&p)).ok())
            .map(|t| sha256(&t));
        if indexed.is_none() || indexed != now {
            return Err(format!(
                "{f} changed since it was indexed: nothing is used from this request; run the command again"
            ));
        }
    }
    Ok(())
}

/// Refuses requests over the invocation's caps; nothing is sent then.
pub fn within_caps(s: &System1, requests: &[&Request]) -> Result<(), String> {
    let tokens: usize = requests.iter().map(|r| r.tokens).sum();
    if requests.len() > s.caps.requests {
        return Err(format!(
            "{} System-1 request(s) exceed --max-requests {}: nothing was sent",
            requests.len(),
            s.caps.requests
        ));
    }
    if tokens > s.caps.tokens {
        return Err(format!(
            "about {tokens} input tokens exceed --max-tokens {}: nothing was sent",
            s.caps.tokens
        ));
    }
    Ok(())
}

/// Sends each request on its own (in parallel) and checks each reply against its questions and the model asked for.
/// No text of a reply reaches an error: replies are untrusted.
pub fn send(s: &System1, requests: &[&Request]) -> Vec<Result<Reply, String>> {
    crate::par::map(requests, |r| {
        let text = post(s, &r.body)?;
        let reply = parse_reply(s.provider, &r.questions, &text).map_err(|e| {
            format!(
                "System-1 endpoint {} returned an invalid reply ({e})",
                s.url()
            )
        })?;
        match &reply.model {
            Some(m) if *m != s.model => Err(format!(
                "System-1 endpoint {} answered with another model than {}",
                s.url(),
                s.model
            )),
            None if s.provider.names_model() => Err(format!(
                "System-1 endpoint {} returned an invalid reply (model: missing)",
                s.url()
            )),
            _ => Ok(reply),
        }
    })
}

// ---------------------------------------------------------------- targets

/// The request about one target: its lines (a span) or its symbol's source, with the questions. Fails for what is not
/// an indexed source file inside the repository, an env file, questions holding a secret, or a span over the budget.
pub fn target_request(
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    target: &str,
    questions: &[Question],
    s: &System1,
) -> Result<Request, Error> {
    questions_secret_free(questions).map_err(Error::Usage)?;
    let t = resolve_target(store, ws, target)?;
    let file = t.symbol.file.clone();
    quotable(ws, &file).map_err(Error::Target)?;
    let (start, end) = match &t.lines {
        Some(l) => (l.start as i64, l.end as i64),
        None => (t.symbol.range.start_line, t.symbol.range.end_line),
    };
    let what = match &t.lines {
        Some(_) if t.symbol.name == skim_core::model::MODULE_NAME => String::new(),
        _ => format!(" in {}", crate::slice::target::display_target(&t.symbol.id)),
    };
    let state = format!(
        "File: {file}\nLines {start}-{end}{what}\n\n{}",
        source
            .cite_symbol(&t.symbol, start.max(1) as usize, end.max(1) as usize)?
            .numbered()
            .join("\n")
    );
    if js::utf16_len(&state) > STATE_CHAR_BUDGET {
        return Err(Error::Target(format!(
            "{target} has more than {STATE_CHAR_BUDGET} characters: ask about a narrower span"
        )));
    }
    assemble(
        store,
        s,
        target.to_string(),
        vec![file],
        &redact_secrets(&state),
        questions.to_vec(),
    )
    .map_err(Error::Other)
}

// ---------------------------------------------------------------- items

/// One thing judged by P(real): a finding or a radar candidate, with its evidence as sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// The id its verdict is stored under: the finding id, or radar:kind:target:subject.
    pub id: String,
    /// Indexed files its evidence quotes: all inside the repository and unchanged when the answer arrives.
    pub files: Vec<String>,
    /// The evidence, secrets redacted.
    pub section: String,
    pub instructions: String,
    /// The options of a choice question, empty for a P(real) predicate. A choice's P(real) is the probability of its
    /// first option.
    pub options: Vec<String>,
    /// sha256 of provider:model, endpoint, policy, instructions, options, section and the indexed content hash of every
    /// file: the cache identity of its verdict, whatever batch it is asked in.
    pub identity: String,
}

#[allow(clippy::too_many_arguments)]
fn item(
    store: &Store,
    ws: &Workspace,
    s: &System1,
    id: String,
    mut files: Vec<String>,
    section: &str,
    instructions: String,
    options: Vec<String>,
) -> Result<Item, String> {
    files.sort();
    files.dedup();
    for f in &files {
        quotable(ws, f)?;
    }
    let section = redact_secrets(section);
    let identity = sha256(&format!(
        "{}\n{}\n{POLICY}\n{instructions}\n{}\n{section}{}",
        s.label(),
        s.url(),
        options.join("\n"),
        content_hashes(store, &files)?
    ));
    Ok(Item {
        id,
        files,
        section,
        instructions,
        options,
        identity,
    })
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

/// The file and source (at most MAX_SNIPPET_LINES) of a target, when it resolves.
fn snippet_of(
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    target: &str,
) -> Result<Option<(String, String)>, String> {
    match resolve_target(store, ws, target) {
        Ok(t) => {
            let r = t.symbol.range;
            let end = r.end_line.min(r.start_line + MAX_SNIPPET_LINES - 1);
            let more = if r.end_line > end {
                format!("\n... {} lines omitted", r.end_line - end)
            } else {
                String::new()
            };
            Ok(Some((
                t.symbol.file.clone(),
                format!(
                    "{}{more}",
                    source
                        .cite_symbol(&t.symbol, r.start_line as usize, end as usize)?
                        .numbered()
                        .join("\n")
                ),
            )))
        }
        Err(Error::Target(_)) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The evidence sections of a finding, and the files their source comes from.
fn sections(
    f: &FindingFact,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    files: &mut Vec<String>,
) -> Result<Vec<String>, String> {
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
        if let Some((file, code)) = snippet_of(store, ws, source, &target)? {
            if quotable(ws, &file).is_err() {
                continue;
            }
            files.push(file);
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
        let from = text_of(imp, "from");
        if quotable(ws, &from).is_err() {
            continue;
        }
        files.push(from.clone());
        out.push(format!(
            "Import in {from} line {line} (to {}):\n{}",
            text_of(imp, "to"),
            source.cite(&from, line, line)?.numbered().join("\n")
        ));
    }
    out.push(format!("Structured evidence:\n{}", e.to_json()));
    Ok(out)
}

/// A finding as an item: its rule, location and evidence (later sections dropped first to fit the budget). Err is
/// why it is not sent: a secret finding, or a location that may not be quoted.
pub fn finding_item(
    f: &FindingFact,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    s: &System1,
) -> Result<Item, String> {
    if f.rule_id.starts_with("secrets:") || is_env_file(&f.location.file) {
        return Err("secret findings are never sent: their source holds the value".into());
    }
    quotable(ws, &f.location.file)?;
    let family = rule_family(&f.rule_id)?;
    let mut state = format!(
        "Rule: {}\nFinding: {}\nLocation: {}:{}\nEvidence:",
        f.rule_id, f.message, f.location.file, f.location.start_line
    );
    let mut files = vec![f.location.file.clone()];
    let mut dropped = 0;
    for section in sections(f, store, ws, source, &mut files)? {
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
    item(
        store,
        ws,
        s,
        f.id.clone(),
        files,
        &state,
        format!("{}\n{}\n{REAL}", family.title, family.description),
        vec![],
    )
}

/// The verdict id of a radar candidate.
pub fn candidate_id(c: &Candidate) -> String {
    format!("radar:{}:{}:{}", c.kind.name(), c.target, c.subject)
}

/// The file of an evidence line ("[first: |then: |peer: ]file:line text").
fn evidence_file(line: &str) -> Option<&str> {
    let rest = ["first: ", "then: ", "peer: "]
        .iter()
        .find_map(|p| line.strip_prefix(p))
        .unwrap_or(line);
    let at = rest.split(' ').next()?;
    Some(at.rsplit_once(':')?.0)
}

/// A radar candidate as an item asking the question under the id: the difference with its denominator, the static
/// confidence and uncertainty, the source lines it rests on and the member's source. Err is why it is not sent.
fn candidate_item(
    c: &Candidate,
    id: String,
    instructions: String,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    s: &System1,
) -> Result<Item, String> {
    let mut files: Vec<String> = Vec::new();
    for e in &c.evidence {
        if let Some(f) = evidence_file(e)
            && store.get_file(f).map_err(|x| x.to_string())?.is_some()
        {
            files.push(f.to_string());
        }
    }
    let mut state = format!(
        "Peer group: {}\nMember: {}\nDifference ({}): {}\nSupport: {} of {} peers follow the norm{}\nStatic confidence: {} ({}){}",
        c.group,
        c.target,
        c.kind.name(),
        c.subject,
        c.support,
        c.of,
        if c.counterexamples.is_empty() {
            String::new()
        } else {
            format!("; also different: {}", c.counterexamples.join(", "))
        },
        js::to_fixed(c.confidence, 2),
        if c.strong {
            "strong anomaly"
        } else {
            "hypothesis"
        },
        if c.uncertainty.is_empty() {
            String::new()
        } else {
            format!("; uncertain: {}", c.uncertainty.join("; "))
        }
    );
    if !c.evidence.is_empty() {
        state.push_str(&format!("\nSource lines:\n{}", c.evidence.join("\n")));
    }
    if let Some((file, code)) = snippet_of(store, ws, source, &c.target)? {
        files.push(file);
        state.push_str(&format!("\n\nSource of {}:\n{code}", c.target));
    }
    item(store, ws, s, id, files, &state, instructions, vec![])
}

/// The id of a candidate's relevance verdict for a goal: one verdict per candidate and goal.
pub fn relevance_id(c: &Candidate, goal: &str) -> String {
    format!("goal:{}:{}", &sha256(goal)[..16], candidate_id(c))
}

fn relevance_question(goal: &str) -> String {
    format!(
        "The user's goal: {goal}
Does this difference from its peers bear on that goal, as a real defect of the member that matters for it? Judge only from the evidence."
    )
}

/// The requests asking about items: one per item where the provider's verified wire is a single P(real) question
/// (Jev), else up to MAX_BATCH items per request, one predicate each, as long as their sections fit the state budget.
fn batches(
    store: &Store,
    s: &System1,
    todo: &[Item],
) -> Result<Vec<(Vec<usize>, Request)>, String> {
    let limit = batch_limit(s.provider);
    let mut out = Vec::new();
    let mut start = 0;
    while start < todo.len() {
        let mut end = start + 1;
        let mut size = js::utf16_len(&todo[start].section);
        while end < todo.len()
            && end - start < limit
            && size + js::utf16_len(&todo[end].section) + 16 <= STATE_CHAR_BUDGET
        {
            size += js::utf16_len(&todo[end].section) + 16;
            end += 1;
        }
        let group: Vec<usize> = (start..end).collect();
        let files: Vec<String> = {
            let mut f: Vec<String> = group.iter().flat_map(|&i| todo[i].files.clone()).collect();
            f.sort();
            f.dedup();
            f
        };
        let subject = group
            .iter()
            .map(|&i| todo[i].id.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let request = if limit == 1 {
            let it = &todo[start];
            assemble(
                store,
                s,
                subject,
                files,
                &it.section,
                vec![Question::Predicate {
                    name: "real".into(),
                    instructions: it.instructions.clone(),
                }],
            )?
        } else {
            let state = group
                .iter()
                .enumerate()
                .map(|(k, &i)| format!("Item i{k}:\n{}", todo[i].section))
                .collect::<Vec<_>>()
                .join("\n\n");
            let questions = group
                .iter()
                .enumerate()
                .map(|(k, &i)| {
                    let (name, instructions) = (
                        format!("i{k}"),
                        format!("About item i{k} only: {}", todo[i].instructions),
                    );
                    if todo[i].options.is_empty() {
                        Question::Predicate { name, instructions }
                    } else {
                        Question::Choice {
                            name,
                            instructions,
                            options: todo[i].options.clone(),
                        }
                    }
                })
                .collect();
            assemble(store, s, subject, files, &state, questions)?
        };
        out.push((group, request));
        start = end;
    }
    Ok(out)
}

/// Items per request: Jev's wire is known only with its one "real" question (skim's earlier Jev client); SubQ and
/// OpenAI document several questions about one input.
fn batch_limit(p: Provider) -> usize {
    MAX_BATCH.min(p.max_questions())
}

pub fn verdict_of(probability: f64) -> &'static str {
    if probability >= CONFIRM_ABOVE {
        "confirmed"
    } else if probability <= REJECT_BELOW {
        "rejected"
    } else {
        "uncertain"
    }
}

/// What System-1 said about one item in this invocation.
#[derive(Clone, Debug, PartialEq)]
pub enum Judgement {
    Verdict {
        fact: VerdictFact,
        cached: bool,
    },
    /// Dry run: the request that would carry the item.
    Planned(Request),
    /// Not sent, and why.
    Skipped(String),
    Failed(String),
}

impl Judgement {
    pub fn status(&self) -> &'static str {
        match self {
            Judgement::Verdict { cached: true, .. } => "cached",
            Judgement::Verdict { .. } => "answered",
            Judgement::Planned(_) => "planned",
            Judgement::Skipped(_) => "skipped",
            Judgement::Failed(_) => "failed",
        }
    }

    pub fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert("status".into(), Value::str(self.status()));
        match self {
            Judgement::Verdict { fact, .. } => {
                o.insert("verdict".into(), Value::str(fact.verdict.clone()));
                o.insert("probability".into(), Value::Number(fact.probability));
                o.insert("model".into(), Value::str(fact.model.clone()));
                o.insert("inputHash".into(), Value::str(fact.input_hash.clone()));
                let mut p = Object::new();
                p.insert("source".into(), Value::str("decision"));
                p.insert("detail".into(), Value::str(fact.model.clone()));
                o.insert("provenance".into(), Value::Object(p));
            }
            Judgement::Planned(r) => {
                o.insert("inputHash".into(), Value::str(r.input_hash.clone()));
                o.insert("tokens".into(), Value::Number(r.tokens as f64));
                o.insert("body".into(), Value::str(r.body.clone()));
            }
            Judgement::Skipped(why) | Judgement::Failed(why) => {
                o.insert("reason".into(), Value::str(why.clone()));
            }
        }
        Value::Object(o)
    }

    /// The line printed under the item.
    pub fn line(&self) -> String {
        match self {
            Judgement::Verdict { fact, cached } => format!(
                "decision: {} P(real)={} by {}{}",
                fact.verdict,
                js::to_fixed(fact.probability, 2),
                fact.model,
                if *cached { " (cached)" } else { "" }
            ),
            Judgement::Planned(r) => format!(
                "decision: dry run, in a request of about {} input tokens",
                r.tokens
            ),
            Judgement::Skipped(why) => format!("decision: not sent: {why}"),
            Judgement::Failed(why) => format!("decision: failed: {why}"),
        }
    }
}

fn se(e: crate::store::StoreError) -> Error {
    Error::Other(e.to_string())
}

/// Judges items: a stored verdict whose identity matches is reused; an item whose files changed since indexing fails
/// unsent; the rest are asked in batches unless the invocation is a dry run. Fails closed and sends nothing when the
/// requests exceed the caps. A failed request fails its items only; a refusal or a stale file fails its item only.
pub fn judge(
    items: Vec<Item>,
    s: &System1,
    store: &Store,
    ws: &Workspace,
) -> Result<HashMap<String, Judgement>, Error> {
    let mut out = HashMap::new();
    let mut todo: Vec<Item> = Vec::new();
    for it in items {
        if !it.options.is_empty() && batch_limit(s.provider) == 1 {
            out.insert(
                it.id,
                Judgement::Skipped(format!(
                    "{}'s wire on record takes one P(real) predicate: a choice is not sent",
                    s.provider.name()
                )),
            );
            continue;
        }
        if let Err(e) = unchanged(store, ws, &it.files) {
            out.insert(it.id, Judgement::Failed(e));
            continue;
        }
        match store.get_verdict(&it.id).map_err(se)? {
            Some(v) if v.input_hash == it.identity => {
                out.insert(
                    it.id,
                    Judgement::Verdict {
                        fact: v,
                        cached: true,
                    },
                );
            }
            _ => todo.push(it),
        }
    }
    let planned = batches(store, s, &todo).map_err(Error::Other)?;
    let requests: Vec<&Request> = planned.iter().map(|(_, r)| r).collect();
    within_caps(s, &requests).map_err(Error::Other)?;
    if s.dry_run {
        for (group, r) in &planned {
            for &i in group {
                out.insert(todo[i].id.clone(), Judgement::Planned(r.clone()));
            }
        }
        return Ok(out);
    }
    let replies = send(s, &requests);
    for ((group, _), reply) in planned.iter().zip(replies) {
        for (k, &i) in group.iter().enumerate() {
            let it = &todo[i];
            let outcome = reply.as_ref().map_err(String::clone).and_then(|reply| {
                unchanged(store, ws, &it.files)?;
                match reply.answers.get(k) {
                    Some(Answer::Predicate(p)) if it.options.is_empty() => Ok(*p),
                    Some(Answer::Choice { probabilities, .. }) if !it.options.is_empty() => {
                        probabilities
                            .iter()
                            .find(|(o, _)| *o == it.options[0])
                            .map(|(_, p)| *p)
                            .ok_or_else(|| "the answer does not match the question".to_string())
                    }
                    Some(Answer::Refusal) => Err("the model declined to answer".to_string()),
                    _ => Err("the answer does not match the question".to_string()),
                }
            });
            let j = match outcome {
                Ok(p) => {
                    let fact = VerdictFact {
                        finding_id: it.id.clone(),
                        input_hash: it.identity.clone(),
                        model: s.label(),
                        verdict: verdict_of(p).into(),
                        probability: p,
                    };
                    store.upsert_verdict(&fact).map_err(se)?;
                    Judgement::Verdict {
                        fact,
                        cached: false,
                    }
                }
                Err(e) => Judgement::Failed(e),
            };
            out.insert(it.id.clone(), j);
        }
    }
    Ok(out)
}

/// Judges findings (check --system1): secret findings and findings quoting what may not be sent are skipped.
pub fn judge_findings(
    findings: &[FindingFact],
    s: &System1,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
) -> Result<HashMap<String, Judgement>, Error> {
    let mut skipped = HashMap::new();
    let mut todo = Vec::new();
    for f in findings {
        match finding_item(f, store, ws, source, s) {
            Ok(it) => todo.push(it),
            Err(why) => {
                skipped.insert(f.id.clone(), Judgement::Skipped(why));
            }
        }
    }
    let mut out = judge(todo, s, store, ws)?;
    out.extend(skipped);
    Ok(out)
}

/// Judges radar candidates (radar --system1), keyed by candidate_id.
pub fn judge_candidates(
    candidates: &[&Candidate],
    s: &System1,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
) -> Result<HashMap<String, Judgement>, Error> {
    let mut skipped = HashMap::new();
    let mut todo = Vec::new();
    for c in candidates {
        match candidate_item(c, candidate_id(c), ANOMALY.into(), store, ws, source, s) {
            Ok(it) => todo.push(it),
            Err(why) => {
                skipped.insert(candidate_id(c), Judgement::Skipped(why));
            }
        }
    }
    let mut out = judge(todo, s, store, ws)?;
    out.extend(skipped);
    Ok(out)
}

/// Judges whether candidates bear on a goal (radar --goal --system1), keyed by relevance_id. A goal holding a secret
/// value is refused before anything is built.
pub fn judge_relevance(
    candidates: &[&Candidate],
    goal: &str,
    s: &System1,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
) -> Result<HashMap<String, Judgement>, Error> {
    if !secrets_in(goal).is_empty() {
        return Err(Error::Usage(
            "--goal holds a secret value: nothing is sent".into(),
        ));
    }
    let mut skipped = HashMap::new();
    let mut todo = Vec::new();
    for c in candidates {
        let id = relevance_id(c, goal);
        match candidate_item(
            c,
            id.clone(),
            relevance_question(goal),
            store,
            ws,
            source,
            s,
        ) {
            Ok(it) => todo.push(it),
            Err(why) => {
                skipped.insert(id, Judgement::Skipped(why));
            }
        }
    }
    let mut out = judge(todo, s, store, ws)?;
    out.extend(skipped);
    Ok(out)
}

// ---------------------------------------------------------------- change candidates

/// The verdict id of a change candidate.
pub fn change_id(c: &ChangeCandidate) -> String {
    format!("change:{}:{}:{}", c.check.name(), c.target, c.subject)
}

/// The file of a change evidence line ("[was ]file:line text").
fn change_evidence_file(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("was ").unwrap_or(line);
    Some(rest.split(' ').next()?.rsplit_once(':')?.0)
}

/// A change candidate as an item: the check, the claim, its static facts, project context, uncertainty and the lines
/// of the change it rests on, under the revision range. With live files (a working tree head) every quoted file must
/// be quotable and unchanged when the answer arrives, and the member's source is added; committed revisions do not
/// change, so their lines are only refused when a file is an env file. Err is why it is not sent.
#[allow(clippy::too_many_arguments)]
fn change_item(
    c: &ChangeCandidate,
    range: &str,
    live: bool,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
    s: &System1,
) -> Result<Item, String> {
    let mut files: Vec<String> = Vec::new();
    for e in &c.evidence {
        if let Some(f) = change_evidence_file(e) {
            if is_env_file(f) {
                return Err(format!("{f} is an env file: it is never sent"));
            }
            if live && store.get_file(f).map_err(|x| x.to_string())?.is_some() {
                files.push(f.to_string());
            }
        }
    }
    let facts = c
        .facts
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut state = format!(
        "Change: {range}\nCheck: {}\nTarget: {}\nClaim: {}",
        c.check.name(),
        c.target,
        c.subject
    );
    if !facts.is_empty() {
        state.push_str(&format!("\nStatic facts: {facts}"));
    }
    for x in &c.context {
        state.push_str(&format!("\nProject context: {x}"));
    }
    if !c.uncertainty.is_empty() {
        state.push_str(&format!("\nUncertain: {}", c.uncertainty.join("; ")));
    }
    state.push_str(&format!(
        "\nLines of the change:\n{}",
        c.evidence.join("\n")
    ));
    if live
        && c.member.is_some()
        && let Some((file, code)) = snippet_of(store, ws, source, &c.target)?
    {
        files.push(file);
        state.push_str(&format!("\n\nSource of {}:\n{code}", c.target));
    }
    if js::utf16_len(&state) > STATE_CHAR_BUDGET {
        return Err(format!(
            "its evidence has more than {STATE_CHAR_BUDGET} characters"
        ));
    }
    let (instructions, options) = match c.check.ask() {
        Ask::Predicate(q) => (q.to_string(), vec![]),
        Ask::Choice(q, o) => (q.to_string(), o.iter().map(|x| x.to_string()).collect()),
    };
    item(
        store,
        ws,
        s,
        change_id(c),
        files,
        &state,
        instructions,
        options,
    )
}

/// Judges change candidates (radar change --system1), keyed by change_id. live: the head is the working tree, whose
/// files the session's index holds.
pub fn judge_changes(
    candidates: &[&ChangeCandidate],
    range: &str,
    live: bool,
    s: &System1,
    store: &Store,
    ws: &Workspace,
    source: &SourceView,
) -> Result<HashMap<String, Judgement>, Error> {
    let mut skipped = HashMap::new();
    let mut todo = Vec::new();
    for c in candidates {
        match change_item(c, range, live, store, ws, source, s) {
            Ok(it) => todo.push(it),
            Err(why) => {
                skipped.insert(change_id(c), Judgement::Skipped(why));
            }
        }
    }
    let mut out = judge(todo, s, store, ws)?;
    out.extend(skipped);
    Ok(out)
}

#[cfg(test)]
mod tests;
