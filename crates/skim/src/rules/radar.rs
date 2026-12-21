//! skim radar: differences between peers. A peer group is a set of symbols the indexed facts give one role: the
//! handlers of one entry-point kind in one project and language, or the overrides of one base method. Radar learns the
//! group's norms (the call it leads with, the calls most members make, the options they pass to a shared callee, the
//! guards they put before it) and reports members that break one, with the denominator, support, counterexamples, the
//! confidence of the facts and the source lines it rests on. These are statistical anomalies, never rule findings: they
//! do not reach skim check, its gates or its exit codes. Where the facts are absent nothing is inferred: small groups,
//! languages without statement analysis (options, guards) and languages without peer facts are listed as omissions.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::config::{Expected, Radar};
use crate::error::Result;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::source::SourceView;
use crate::slice::stmt::Reason;
use crate::slice::target::display_target;
use crate::store::Store;
use skim_core::jsre::JsRegex;
use skim_core::model::SymbolFact;
use skim_core::output::packet::Support;

/// Calls followed to find the effects a member reaches.
const EFFECT_DEPTH: usize = 3;
/// A member this many times the group median, in lines or callees, is a complexity candidate...
const COMPLEXITY_FACTOR: f64 = 3.0;
/// ...when it also has at least this many lines or callees.
const MIN_LINES: i64 = 20;
const MIN_CALLEES: usize = 8;
/// The confidence a strong anomaly needs: every call edge it rests on resolved by scope or better.
const STRONG_CONFIDENCE: f64 = 0.85;
/// Lines of a file read for a generated-code marker.
const HEADER_LINES: usize = 5;
/// Languages whose call options radar reads: keyword arguments (python) and object-literal options (TS/JS).
pub const OPTION_LANGUAGES: &[&str] = &["python", "typescript", "javascript"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// The member lacks the call its peers lead with.
    MissingLeading,
    /// The member makes the peers' leading call, but after another call.
    LateLeading,
    /// The member calls a shared callee without an option its peers pass.
    CallOption,
    /// The member calls a shared callee with no condition before it, where its peers guard it.
    Guard,
    /// The member lacks another call most peers make.
    MissingCall,
    /// The member reaches an effect kind few peers reach.
    ExtraEffect,
    Complexity,
    Duplicate,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::MissingLeading => "missing-leading-call",
            Kind::LateLeading => "late-leading-call",
            Kind::CallOption => "call-option",
            Kind::Guard => "guard",
            Kind::MissingCall => "missing-call",
            Kind::ExtraEffect => "extra-effect",
            Kind::Complexity => "complexity",
            Kind::Duplicate => "duplicate",
        }
    }

    pub const ALL: [Kind; 8] = [
        Kind::MissingLeading,
        Kind::LateLeading,
        Kind::CallOption,
        Kind::Guard,
        Kind::MissingCall,
        Kind::ExtraEffect,
        Kind::Complexity,
        Kind::Duplicate,
    ];

    /// Kinds that can be strong: a norm of the group's control flow broken on precise facts.
    fn can_be_strong(self) -> bool {
        matches!(
            self,
            Kind::MissingLeading | Kind::LateLeading | Kind::CallOption | Kind::Guard
        )
    }

    /// The radar view that shows the kind.
    pub fn view(self) -> &'static str {
        match self {
            Kind::Complexity => "complexity",
            Kind::Duplicate => "hygiene",
            _ => "outliers",
        }
    }
}

/// One claim about one member of a group.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub kind: Kind,
    pub group: String,
    pub target: String,
    /// The member's symbol id.
    pub member: String,
    /// What the claim is about: the call, "callee without option", the effect kind, the size.
    pub subject: String,
    /// Peers that follow the norm, of the peers that could (the member itself never counts).
    pub support: usize,
    pub of: usize,
    /// Peers that, like this member, do not follow the norm (at most three, sorted).
    pub counterexamples: Vec<String>,
    /// Lowest provenance confidence of the call edges the claim rests on.
    pub confidence: f64,
    /// A well-supported anomaly on precise facts; else a hypothesis. Neither is a defect.
    pub strong: bool,
    /// Why the claim is uncertain.
    pub uncertainty: Vec<String>,
    /// How far the facts settle the claim: inconclusive when a gap in them may hide what the member lacks, partial
    /// when the measured difference holds and only its meaning is open. A System-1 verdict never changes it.
    pub status: Support,
    /// Source lines the claim rests on: the member's call and a peer's (file:line text).
    pub evidence: Vec<String>,
    /// The note of the expected exception it matches.
    pub expected: Option<String>,
}

/// A norm of a group: what at least the support share of its members do.
#[derive(Clone, Debug, PartialEq)]
pub struct Norm {
    /// leading, call, option, guard
    pub kind: &'static str,
    pub subject: String,
    pub support: usize,
    pub of: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub label: String,
    /// Distinct bodies after exclusions: the denominator of the group.
    pub n: usize,
    pub members: Vec<String>,
    pub excluded: Vec<(String, &'static str)>,
    pub norms: Vec<Norm>,
    /// Members with a call skim could not resolve: a missing call may hide behind it.
    pub unresolved: Vec<String>,
    pub median_lines: f64,
    pub median_callees: f64,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RadarReport {
    pub groups: Vec<Group>,
    pub candidates: Vec<Candidate>,
    /// What was not analyzed, and why.
    pub omissions: Vec<String>,
}

/// What radar needs from the workspace besides the facts.
pub struct Inputs<'a, 'w> {
    pub scope: &'a dyn Fn(&str) -> bool,
    pub is_test: &'a dyn Fn(&str) -> bool,
    /// A project file's text, for the generated-code marker.
    pub read: &'a dyn Fn(&str) -> Option<String>,
    /// The project of a logical path ("" for the implicit one).
    pub project: &'a dyn Fn(&str) -> String,
    /// Statement analysis, for call options and guards.
    pub source: &'a SourceView<'w>,
    /// Only the groups this symbol id is a member of (a brief's peers); None for every group.
    pub member: Option<&'a str>,
}

/// One callee of a member, from its first call.
struct CallInfo {
    line: i64,
    confidence: f64,
    /// The call's text; None without statement analysis.
    text: Option<String>,
    /// Option names passed; None when not read (language or call shape).
    options: Option<BTreeSet<String>>,
    /// The first condition deciding whether the call runs, as file:line text; Some(None) when the call is
    /// unconditional; None without statement analysis.
    guard: Option<Option<String>>,
}

struct Member {
    symbol: SymbolFact,
    target: String,
    calls: BTreeMap<String, CallInfo>,
    decorators: BTreeSet<String>,
    effects: BTreeMap<String, f64>,
    /// What its callees reach within EFFECT_DEPTH calls, by target.
    reaches: BTreeSet<String>,
    /// Calls skim could not resolve: (line, the name called).
    unresolved: Vec<(i64, String)>,
    statements: bool,
}

impl Member {
    /// The callees of the lowest call line.
    fn leading(&self) -> BTreeSet<&String> {
        let first = self.calls.values().map(|c| c.line).min();
        self.calls
            .iter()
            .filter(|(_, c)| Some(c.line) == first)
            .map(|(k, _)| k)
            .collect()
    }

    /// The call as one evidence line: a call written over several lines is joined by single spaces.
    fn call_line(&self, callee: &str) -> String {
        let c = &self.calls[callee];
        let text = c.text.as_deref().unwrap_or(callee);
        format!(
            "{}:{} {}",
            self.symbol.file,
            c.line,
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    }
}

fn generated(text: &str) -> bool {
    text.lines()
        .take(HEADER_LINES)
        .any(|l| l.contains("DO NOT EDIT") || l.contains("@generated"))
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let m = v.len() / 2;
    if v.len() % 2 == 1 {
        v[m]
    } else {
        (v[m - 1] + v[m]) / 2.0
    }
}

fn file_of(id: &str) -> &str {
    &id[..id.find('#').unwrap_or(id.len())]
}

/// The name a call site uses for a callee id: the last segment of its qualified name.
fn callee_name(id: &str) -> &str {
    let q = id.rsplit('#').next().unwrap_or(id);
    q.rsplit('.').next().unwrap_or(q)
}

/// The top-level arguments of a call's text, split at commas outside brackets and strings.
fn arguments(call: &str) -> Vec<String> {
    let Some(open) = call.find('(') else {
        return vec![];
    };
    let mut out = Vec::new();
    let (mut depth, mut cur, mut quote) = (0i32, String::new(), None::<char>);
    let mut chars = call[open + 1..].chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' if depth == 0 => break,
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out.into_iter().map(|a| a.trim().to_string()).collect()
}

/// Option names a call passes: python keyword arguments, or the keys of TS/JS object-literal arguments.
fn options_of(language: &str, call: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for arg in arguments(call) {
        if language == "python" {
            if let Some(m) = skim_core::re!(r"^([A-Za-z_][A-Za-z0-9_]*)\s*=(?!=)").exec(&arg) {
                out.insert(m.get(1).unwrap_or_default());
            }
        } else if let Some(inner) = arg.strip_prefix('{').and_then(|a| a.strip_suffix('}')) {
            for key in arguments(&format!("({inner})")) {
                if let Some(m) = skim_core::re!(r"^([A-Za-z_$][A-Za-z0-9_$]*)\s*(:|$)").exec(&key) {
                    out.insert(m.get(1).unwrap_or_default());
                }
            }
        }
    }
    out
}

/// The groups the facts give, by label: entry-point kinds per project and language, the overrides of each base.
fn raw_groups(
    store: &Store,
    languages: &HashMap<String, String>,
    project: &dyn Fn(&str) -> String,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut groups: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let language = |f: &str| languages.get(f).cloned().unwrap_or_default();
    for e in store.list_entry_points()? {
        let file = file_of(&e.symbol_id);
        let p = project(file);
        let label = format!(
            "{} handlers ({}{})",
            e.kind,
            language(file),
            if p.is_empty() {
                String::new()
            } else {
                format!(", project {p}")
            }
        );
        groups.entry(label).or_default().insert(e.symbol_id.clone());
    }
    for e in store.list_edges(Some("overrides"))? {
        groups
            .entry(format!("overrides of {}", display_target(&e.to_id)))
            .or_default()
            .insert(e.from_id.clone());
    }
    Ok(groups)
}

fn member(
    graph: &CallGraph,
    store: &Store,
    source: &SourceView,
    language: &str,
    symbol: SymbolFact,
) -> Result<Member> {
    let mut calls: BTreeMap<String, CallInfo> = BTreeMap::new();
    let mut unresolved: Vec<(i64, String)> = Vec::new();
    for e in store.edges_from(&symbol.id, Some(&["calls", "instantiates"]))? {
        if let Some(name) = e.to_id.strip_prefix("unresolved:") {
            unresolved.push((e.provenance.start_line, name.to_string()));
            continue;
        }
        let (line, conf) = (e.provenance.start_line, e.provenance.confidence);
        let c = calls.entry(display_target(&e.to_id)).or_insert(CallInfo {
            line,
            confidence: conf,
            text: None,
            options: None,
            guard: None,
        });
        c.line = c.line.min(line);
        c.confidence = c.confidence.min(conf);
        if c.line == line {
            c.text = Some(e.to_id.clone());
        }
    }
    let statements = source.has_statements(&symbol.file);
    for c in calls.values_mut() {
        let id = c.text.take().unwrap_or_default();
        if !statements {
            continue;
        }
        let Some((text, conditions)) =
            source.call_on_line(&symbol, c.line as usize, callee_name(&id))?
        else {
            continue;
        };
        if OPTION_LANGUAGES.contains(&language) {
            c.options = Some(options_of(language, &text));
        }
        c.guard = Some(
            conditions
                .iter()
                .find(|x| matches!(x.kind, Reason::Guard | Reason::Control))
                .map(|x| format!("{}:{} {}", symbol.file, x.start_line, x.text)),
        );
        c.text = Some(text);
    }
    let mut effects: BTreeMap<String, f64> = BTreeMap::new();
    let mut reaches = BTreeSet::new();
    for r in graph.traverse(&symbol.id, Direction::Callees, EFFECT_DEPTH, None, false)? {
        if r.depth > 0 {
            reaches.insert(display_target(&r.id));
        }
        for e in graph.effects_of(&r.id)? {
            let c = r.confidence.min(e.provenance.confidence);
            effects
                .entry(e.kind.clone())
                .and_modify(|x| *x = x.max(c))
                .or_insert(c);
        }
    }
    unresolved.sort();
    unresolved.dedup();
    Ok(Member {
        target: display_target(&symbol.id),
        decorators: symbol.decorators.iter().map(|d| format!("@{d}")).collect(),
        symbol,
        calls,
        effects,
        reaches,
        unresolved,
        statements,
    })
}

fn first_three(mut v: Vec<String>) -> Vec<String> {
    skim_core::js::sort_strings(&mut v);
    v.truncate(3);
    v
}

/// Radar over the index: groups with their norms, candidates (strong first, deterministic order) and omissions.
pub fn radar(
    store: &Store,
    graph: &CallGraph,
    settings: &Radar,
    inputs: &Inputs,
) -> Result<RadarReport> {
    let min_group = settings.min_group as usize;
    let expected: Vec<(JsRegex, JsRegex, &Expected)> = settings
        .expected
        .iter()
        .map(|x| {
            (
                JsRegex::new(&x.target, "").expect("validated regex"),
                JsRegex::new(&x.missing, "").expect("validated regex"),
                x,
            )
        })
        .collect();
    let files = store.list_files()?;
    let languages: HashMap<String, String> = files
        .iter()
        .map(|f| (f.path.clone(), f.language.clone()))
        .collect();
    let mut report = RadarReport::default();
    let mut generated_files: HashMap<String, bool> = HashMap::new();
    let mut peer_languages: BTreeSet<String> = BTreeSet::new();
    for (label, ids) in raw_groups(store, &languages, inputs.project)? {
        let ids: Vec<&String> = ids
            .iter()
            .filter(|id| (inputs.scope)(file_of(id)))
            .collect();
        if ids.is_empty()
            || inputs
                .member
                .is_some_and(|m| !ids.iter().any(|id| *id == m))
        {
            continue;
        }
        let mut excluded: Vec<(String, &'static str)> = Vec::new();
        let mut members: Vec<Member> = Vec::new();
        let mut bodies: HashMap<String, String> = HashMap::new();
        let mut duplicates: Vec<(String, String, String)> = Vec::new();
        for id in ids {
            let file = file_of(id);
            let language = languages.get(file).cloned().unwrap_or_default();
            peer_languages.insert(language.clone());
            let target = display_target(id);
            if (inputs.is_test)(file) {
                excluded.push((target, "test file"));
                continue;
            }
            let generated_file = *generated_files
                .entry(file.to_string())
                .or_insert_with(|| (inputs.read)(file).is_some_and(|t| generated(&t)));
            if generated_file {
                excluded.push((target, "generated file"));
                continue;
            }
            let Some(symbol) = graph.symbol(id)? else {
                continue;
            };
            if !symbol.body_hash.is_empty() {
                if let Some(first) = bodies.get(&symbol.body_hash) {
                    duplicates.push((target.clone(), first.clone(), id.to_string()));
                    excluded.push((target, "same body as another member"));
                    continue;
                }
                bodies.insert(symbol.body_hash.clone(), target);
            }
            members.push(member(graph, store, inputs.source, &language, symbol)?);
        }
        let n = members.len();
        for (t, first, id) in &duplicates {
            report.candidates.push(Candidate {
                kind: Kind::Duplicate,
                group: label.clone(),
                target: t.clone(),
                member: id.clone(),
                subject: format!("same body as {first}"),
                support: 0,
                of: n,
                counterexamples: vec![],
                confidence: 1.0,
                strong: false,
                uncertainty: vec![
                    "identical bodies may be intended (adapters, generated code)".into(),
                ],
                status: Support::Partial,
                evidence: vec![],
                expected: None,
            });
        }
        let lines = |m: &Member| (m.symbol.range.end_line - m.symbol.range.start_line + 1) as f64;
        let mut group = Group {
            label: label.clone(),
            n,
            members: members.iter().map(|m| m.target.clone()).collect(),
            excluded,
            norms: vec![],
            unresolved: members
                .iter()
                .filter(|m| !m.unresolved.is_empty())
                .map(|m| m.target.clone())
                .collect(),
            median_lines: median(members.iter().map(lines).collect()),
            median_callees: median(members.iter().map(|m| m.calls.len() as f64).collect()),
        };
        if n < min_group {
            report.omissions.push(format!(
                "{label}: {n} distinct member(s), fewer than {min_group}: no claim"
            ));
            report.groups.push(group);
            continue;
        }
        let without = members.iter().filter(|m| !m.statements).count();
        if without > 0 {
            report.omissions.push(format!(
                "{label}: options and guards not read for {without} member(s) (no statement analysis for their language)"
            ));
        }
        let language = members
            .first()
            .and_then(|m| languages.get(&m.symbol.file))
            .cloned()
            .unwrap_or_default();
        if !OPTION_LANGUAGES.contains(&language.as_str()) {
            report.omissions.push(format!(
                "{label}: call options are read for {} only",
                OPTION_LANGUAGES.join(", ")
            ));
        }
        group.norms = compare(&label, &members, settings, &mut report.candidates);
        report.groups.push(group);
    }
    for c in report.candidates.iter_mut() {
        if let Some((_, _, x)) = expected
            .iter()
            .find(|(t, m, _)| t.test(&c.target) && m.test(&c.subject))
        {
            c.expected = Some(x.note.clone());
        }
    }
    let mut unsupported: BTreeMap<String, usize> = BTreeMap::new();
    for f in &files {
        if (inputs.scope)(&f.path)
            && !peer_languages.contains(&f.language)
            && crate::lang::depth_of(&f.language) != "none"
        {
            *unsupported.entry(f.language.clone()).or_default() += 1;
        }
    }
    for (lang, count) in unsupported {
        report.omissions.push(format!(
            "{lang}: {count} file(s), no entry points or overrides: no peer group, no claim"
        ));
    }
    report.candidates.sort_by(|a, b| {
        (a.expected.is_some(), !a.strong)
            .cmp(&(b.expected.is_some(), !b.strong))
            .then_with(|| (b.support * a.of.max(1)).cmp(&(a.support * b.of.max(1))))
            .then_with(|| b.confidence.total_cmp(&a.confidence))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| skim_core::js::cmp_utf16(&a.group, &b.group))
            .then_with(|| skim_core::js::cmp_utf16(&a.target, &b.target))
            .then_with(|| skim_core::js::cmp_utf16(&a.subject, &b.subject))
    });
    Ok(report)
}

/// The norms of one group of at least minGroup distinct members, and the candidates that break them.
fn compare(
    label: &str,
    members: &[Member],
    settings: &Radar,
    out: &mut Vec<Candidate>,
) -> Vec<Norm> {
    let support = settings.support;
    let min_peers = (settings.min_group as usize).saturating_sub(1).max(1);
    // agreement among the other members only: a member is never evidence about itself
    let needed = |others: usize| ((support * others as f64).ceil() as usize).max(1);
    let n = members.len();
    let mut norms = Vec::new();
    let claim = |kind: Kind, m: &Member, subject: String, support: usize, of: usize| Candidate {
        kind,
        group: label.to_string(),
        target: m.target.clone(),
        member: m.symbol.id.clone(),
        subject,
        support,
        of,
        counterexamples: vec![],
        confidence: 1.0,
        strong: false,
        uncertainty: vec![],
        status: Support::Supported,
        evidence: vec![],
        expected: None,
    };
    let finish = |mut c: Candidate, m: &Member, missing: bool| -> Candidate {
        if !c.uncertainty.is_empty() {
            c.status = Support::Partial;
        }
        if missing && !m.unresolved.is_empty() {
            c.uncertainty
                .push("the member has unresolved calls, which may reach it".into());
            c.status = Support::Inconclusive;
        }
        if c.confidence < STRONG_CONFIDENCE {
            c.uncertainty.push(format!(
                "the calls are resolved at confidence {}",
                skim_core::js::to_fixed(c.confidence, 2)
            ));
        }
        c.strong = c.kind.can_be_strong() && c.uncertainty.is_empty();
        c
    };
    let all_calls: BTreeSet<&String> = members.iter().flat_map(|m| m.calls.keys()).collect();
    let all_decorators: BTreeSet<&String> = members.iter().flat_map(|m| &m.decorators).collect();
    // group norms, counted over all members
    let count = |f: &dyn Fn(&Member) -> bool| members.iter().filter(|m| f(m)).count();
    for c in &all_calls {
        let lead = count(&|m| m.leading().contains(c));
        if lead >= needed(n) {
            norms.push(Norm {
                kind: "leading",
                subject: (*c).clone(),
                support: lead,
                of: n,
            });
        }
        let have = count(&|m| m.calls.contains_key(*c));
        if have >= needed(n) {
            norms.push(Norm {
                kind: "call",
                subject: (*c).clone(),
                support: have,
                of: n,
            });
        }
    }
    for d in &all_decorators {
        let have = count(&|m| m.decorators.contains(*d));
        if have >= needed(n) {
            norms.push(Norm {
                kind: "call",
                subject: (*d).clone(),
                support: have,
                of: n,
            });
        }
    }
    for m in members {
        let others: Vec<&Member> = members
            .iter()
            .filter(|o| o.symbol.id != m.symbol.id)
            .collect();
        let mine = m.leading();
        let mut leading_claimed: BTreeSet<&String> = BTreeSet::new();
        // the call the peers lead with
        for c in &all_calls {
            if mine.contains(c) {
                continue;
            }
            let lead: Vec<&Member> = others
                .iter()
                .copied()
                .filter(|o| o.leading().contains(c))
                .collect();
            if lead.len() < needed(others.len()) {
                continue;
            }
            leading_claimed.insert(c);
            let has = m.calls.contains_key(*c);
            let kind = if has {
                Kind::LateLeading
            } else {
                Kind::MissingLeading
            };
            let mut x = claim(kind, m, (*c).clone(), lead.len(), others.len());
            x.confidence = lead
                .iter()
                .map(|o| o.calls[*c].confidence)
                .fold(1.0, f64::min);
            if has {
                x.confidence = x.confidence.min(m.calls[*c].confidence);
                let before = mine
                    .iter()
                    .next()
                    .map(|f| m.call_line(f))
                    .unwrap_or_default();
                x.evidence = vec![
                    format!("first: {before}"),
                    format!("then: {}", m.call_line(c)),
                ];
            }
            x.evidence.push(format!("peer: {}", lead[0].call_line(c)));
            x.counterexamples = first_three(
                others
                    .iter()
                    .filter(|o| !o.leading().contains(c))
                    .map(|o| o.target.clone())
                    .collect(),
            );
            out.push(finish(x, m, !has));
        }
        // other calls and decorators most peers make
        for f in all_calls.iter().chain(all_decorators.iter()) {
            if m.calls.contains_key(*f) || m.decorators.contains(*f) || leading_claimed.contains(f)
            {
                continue;
            }
            let have: Vec<&Member> = others
                .iter()
                .copied()
                .filter(|o| o.calls.contains_key(*f) || o.decorators.contains(*f))
                .collect();
            if have.len() < needed(others.len()) {
                continue;
            }
            let mut x = claim(Kind::MissingCall, m, (*f).clone(), have.len(), others.len());
            x.confidence = have
                .iter()
                .map(|o| o.calls.get(*f).map_or(1.0, |c| c.confidence))
                .fold(1.0, f64::min);
            x.counterexamples = first_three(
                others
                    .iter()
                    .filter(|o| !o.calls.contains_key(*f) && !o.decorators.contains(*f))
                    .map(|o| o.target.clone())
                    .collect(),
            );
            if let Some(o) = have.iter().find(|o| o.calls.contains_key(*f)) {
                x.evidence.push(format!("peer: {}", o.call_line(f)));
            }
            out.push(finish(x, m, true));
        }
        // options and guards of the calls the member shares with its peers
        for (c, info) in &m.calls {
            if let Some(opts) = &info.options {
                let read: Vec<&Member> = others
                    .iter()
                    .copied()
                    .filter(|o| o.calls.get(c).is_some_and(|x| x.options.is_some()))
                    .collect();
                let union: BTreeSet<&String> = read
                    .iter()
                    .flat_map(|o| o.calls[c].options.as_ref().unwrap())
                    .collect();
                for opt in union {
                    if opts.contains(opt) || read.len() < min_peers {
                        continue;
                    }
                    let pass: Vec<&Member> = read
                        .iter()
                        .copied()
                        .filter(|o| o.calls[c].options.as_ref().unwrap().contains(opt))
                        .collect();
                    if pass.len() < needed(read.len()) {
                        continue;
                    }
                    let mut x = claim(
                        Kind::CallOption,
                        m,
                        format!("{c} without {opt}"),
                        pass.len(),
                        read.len(),
                    );
                    x.confidence = pass
                        .iter()
                        .map(|o| o.calls[c].confidence)
                        .fold(info.confidence, f64::min);
                    x.evidence = vec![m.call_line(c), format!("peer: {}", pass[0].call_line(c))];
                    x.counterexamples = first_three(
                        read.iter()
                            .filter(|o| !o.calls[c].options.as_ref().unwrap().contains(opt))
                            .map(|o| o.target.clone())
                            .collect(),
                    );
                    out.push(finish(x, m, false));
                }
            }
            if info.guard == Some(None) {
                let read: Vec<&Member> = others
                    .iter()
                    .copied()
                    .filter(|o| o.calls.get(c).is_some_and(|x| x.guard.is_some()))
                    .collect();
                let guarded: Vec<&Member> = read
                    .iter()
                    .copied()
                    .filter(|o| matches!(o.calls[c].guard, Some(Some(_))))
                    .collect();
                if read.len() < min_peers || guarded.len() < needed(read.len()) {
                    continue;
                }
                let mut x = claim(
                    Kind::Guard,
                    m,
                    format!("{c} without a guard"),
                    guarded.len(),
                    read.len(),
                );
                x.confidence = guarded
                    .iter()
                    .map(|o| o.calls[c].confidence)
                    .fold(info.confidence, f64::min);
                let peer = guarded[0];
                x.evidence = vec![
                    m.call_line(c),
                    format!(
                        "peer: {} after {}",
                        peer.call_line(c),
                        peer.calls[c].guard.clone().flatten().unwrap_or_default()
                    ),
                ];
                x.counterexamples = first_three(
                    read.iter()
                        .filter(|o| o.calls[c].guard == Some(None))
                        .map(|o| o.target.clone())
                        .collect(),
                );
                out.push(finish(x, m, false));
            }
        }
        for (kind, conf) in &m.effects {
            let reach = others
                .iter()
                .filter(|o| o.effects.contains_key(kind))
                .count();
            if reach as f64 > (1.0 - support) * others.len() as f64 {
                continue;
            }
            let mut x = claim(
                Kind::ExtraEffect,
                m,
                kind.clone(),
                others.len() - reach,
                others.len(),
            );
            x.confidence = *conf;
            x.counterexamples = first_three(
                others
                    .iter()
                    .filter(|o| o.effects.contains_key(kind))
                    .map(|o| o.target.clone())
                    .collect(),
            );
            x.uncertainty
                .push("the effect may be what sets the member apart by design".into());
            out.push(finish(x, m, false));
        }
    }
    // options and guards as group norms
    for c in &all_calls {
        let read: Vec<&Member> = members
            .iter()
            .filter(|m| m.calls.get(*c).is_some_and(|x| x.options.is_some()))
            .collect();
        let opts: BTreeSet<&String> = read
            .iter()
            .flat_map(|m| m.calls[*c].options.as_ref().unwrap())
            .collect();
        for o in opts {
            let k = read
                .iter()
                .filter(|m| m.calls[*c].options.as_ref().unwrap().contains(o))
                .count();
            if read.len() > min_peers && k >= needed(read.len()) {
                norms.push(Norm {
                    kind: "option",
                    subject: format!("{c} with {o}"),
                    support: k,
                    of: read.len(),
                });
            }
        }
        let read: Vec<&Member> = members
            .iter()
            .filter(|m| m.calls.get(*c).is_some_and(|x| x.guard.is_some()))
            .collect();
        let k = read
            .iter()
            .filter(|m| matches!(m.calls[*c].guard, Some(Some(_))))
            .count();
        if read.len() > min_peers && k >= needed(read.len()) {
            norms.push(Norm {
                kind: "guard",
                subject: format!("{c} after a guard"),
                support: k,
                of: read.len(),
            });
        }
    }
    let lines = |m: &Member| m.symbol.range.end_line - m.symbol.range.start_line + 1;
    let median_lines = median(members.iter().map(|m| lines(m) as f64).collect());
    let median_callees = median(members.iter().map(|m| m.calls.len() as f64).collect());
    for m in members {
        let mut why = Vec::new();
        if lines(m) >= MIN_LINES && lines(m) as f64 >= COMPLEXITY_FACTOR * median_lines {
            why.push(format!("{} lines vs median {median_lines}", lines(m)));
        }
        if m.calls.len() >= MIN_CALLEES
            && m.calls.len() as f64 >= COMPLEXITY_FACTOR * median_callees
        {
            why.push(format!(
                "{} callees vs median {median_callees}",
                m.calls.len()
            ));
        }
        if why.is_empty() {
            continue;
        }
        let mut x = claim(Kind::Complexity, m, why.join(", "), n - 1, n - 1);
        x.uncertainty
            .push("size alone does not make the member wrong".into());
        x.status = Support::Partial;
        out.push(x);
    }
    norms
}

// ---------------------------------------------------------------- sibling propagation

/// A verified property of an exemplar a sibling may lack.
#[derive(Clone, Debug, PartialEq)]
pub enum Property {
    /// It calls the callee.
    Call(String),
    /// Its first call (lowest line) is to the callee.
    Leading(String),
    /// A condition decides whether its call to the callee runs (the condition, as file:line text).
    Guard(String, String),
    /// It passes the option to the callee.
    Option(String, String),
    /// It is wrapped by a decorator the project defines.
    Wrapper(String),
    /// It reaches the effect kind within EFFECT_DEPTH calls, at the confidence of the facts.
    Effect(String, f64),
}

impl Property {
    pub fn kind(&self) -> &'static str {
        match self {
            Property::Call(_) => "call",
            Property::Leading(_) => "leading",
            Property::Guard(..) => "guard",
            Property::Option(..) => "option",
            Property::Wrapper(_) => "wrapper",
            Property::Effect(..) => "effect",
        }
    }

    pub fn subject(&self) -> String {
        match self {
            Property::Call(c) => c.clone(),
            Property::Leading(c) => format!("{c} first"),
            Property::Guard(c, _) => format!("{c} after a guard"),
            Property::Option(c, o) => format!("{c} with {o}"),
            Property::Wrapper(d) => format!("@{d}"),
            Property::Effect(k, _) => k.clone(),
        }
    }

    /// The callee the property is about, when it is about a call.
    fn callee(&self) -> Option<&str> {
        match self {
            Property::Call(c) | Property::Leading(c) | Property::Guard(c, _) => Some(c),
            Property::Option(c, _) => Some(c),
            _ => None,
        }
    }
}

/// How a sibling breaks one property of the exemplar.
#[derive(Clone, Debug, PartialEq)]
pub struct Divergence {
    /// Index of the property in SiblingReport::properties.
    pub property: usize,
    /// missing-call, late-call, unguarded-call, missing-option, missing-wrapper, missing-effect
    pub kind: &'static str,
    pub subject: String,
    /// Lowest provenance confidence of the facts it rests on.
    pub confidence: f64,
    pub status: Support,
    pub uncertainty: Vec<String>,
    /// The sibling's and the exemplar's lines it rests on (file:line text).
    pub evidence: Vec<String>,
    /// Lines of the sibling it points at.
    pub lines: Vec<i64>,
}

/// One structurally related peer of the exemplar and how it differs.
#[derive(Clone, Debug, PartialEq)]
pub struct Sibling {
    pub symbol: SymbolFact,
    pub target: String,
    /// The relations that make it a sibling.
    pub relations: Vec<String>,
    pub divergences: Vec<Divergence>,
    /// Properties whose facts were not read for it: not compared.
    pub unread: Vec<String>,
    /// Calls skim could not resolve: (line, name).
    pub unresolved: Vec<(i64, String)>,
}

impl Sibling {
    /// The least settled status of its divergences.
    pub fn status(&self) -> Option<Support> {
        self.divergences
            .iter()
            .map(|d| d.status)
            .max_by_key(|s| unsettled(*s))
    }
}

fn unsettled(s: Support) -> u8 {
    match s {
        Support::Supported => 0,
        Support::Partial => 1,
        Support::Inconclusive => 2,
        Support::Contradicted => 3,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SiblingReport {
    pub exemplar: SymbolFact,
    pub properties: Vec<Property>,
    /// (property, file:line text it rests on in the exemplar)
    pub property_lines: Vec<Option<(i64, String)>>,
    /// Siblings compared that have each property.
    pub shared: Vec<usize>,
    /// Each relation with the siblings it gives (before exclusions).
    pub relations: Vec<(String, usize)>,
    /// Every sibling compared, in target order.
    pub siblings: Vec<Sibling>,
    pub excluded: Vec<(String, &'static str)>,
    pub omissions: Vec<String>,
}

/// A decorator a project symbol defines (its name, or qualified name, is the decorator without arguments).
fn project_wrapper(decorator: &str, symbols: &[SymbolFact]) -> bool {
    let name = decorator.split('(').next().unwrap_or(decorator).trim();
    symbols
        .iter()
        .any(|s| s.kind != "module" && (s.name == name || s.id.rsplit('#').next() == Some(name)))
}

/// Sibling propagation: the peers the facts relate to an exemplar a user confirmed (the handlers of its entry-point
/// group, the overrides of its base method, the symbols wrapped by the same project decorator) compared with its
/// verified properties: calls, the call it leads with, the guards and options of its calls, its project wrappers and
/// the effects it reaches. Each divergence is a hypothesis with its support status: inconclusive when an unresolved
/// call of the sibling may hide what it lacks, partial when the facts it rests on are uncertain; properties whose facts
/// were not read for a sibling are not compared and say so. Never a finding: check, its gates and exit codes do not
/// use it.
pub fn siblings(
    store: &Store,
    graph: &CallGraph,
    inputs: &Inputs,
    exemplar: SymbolFact,
) -> Result<SiblingReport> {
    let files = store.list_files()?;
    let languages: HashMap<String, String> = files
        .iter()
        .map(|f| (f.path.clone(), f.language.clone()))
        .collect();
    let language = |f: &str| languages.get(f).cloned().unwrap_or_default();
    let mut related: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut relations: Vec<(String, usize)> = Vec::new();
    for (label, ids) in raw_groups(store, &languages, inputs.project)? {
        if !ids.contains(&exemplar.id) {
            continue;
        }
        let others: Vec<&String> = ids.iter().filter(|id| **id != exemplar.id).collect();
        for id in &others {
            related
                .entry((*id).clone())
                .or_default()
                .push(label.clone());
        }
        relations.push((label, others.len()));
    }
    let symbols = store.symbols()?;
    let wrappers: Vec<&String> = exemplar
        .decorators
        .iter()
        .filter(|d| project_wrapper(d, &symbols))
        .collect();
    for d in &wrappers {
        let label = format!("wrapped by @{d}");
        let others: Vec<&SymbolFact> = symbols
            .iter()
            .filter(|s| s.id != exemplar.id && s.decorators.contains(d))
            .collect();
        for s in &others {
            related.entry(s.id.clone()).or_default().push(label.clone());
        }
        relations.push((label, others.len()));
    }
    let e = member(
        graph,
        store,
        inputs.source,
        &language(&exemplar.file),
        exemplar.clone(),
    )?;
    let mut omissions = Vec::new();
    if relations.is_empty() {
        omissions.push(format!(
            "{}: in no entry-point group, override group or project wrapper: no sibling",
            e.target
        ));
    }
    if !e.statements {
        omissions.push(format!(
            "{}: no statement analysis for its language: its guards and options are not propagated",
            e.target
        ));
    }
    if !e.unresolved.is_empty() {
        omissions.push(format!(
            "{}: unresolved calls ({}): what they reach is not propagated",
            e.target,
            e.unresolved
                .iter()
                .map(|(l, n)| format!("{n} at line {l}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut properties = Vec::new();
    let mut property_lines = Vec::new();
    let leading = e.leading();
    for (c, info) in &e.calls {
        let at = Some((info.line, e.call_line(c)));
        properties.push(Property::Call(c.clone()));
        property_lines.push(at.clone());
        if leading.contains(c) && e.calls.len() > 1 {
            properties.push(Property::Leading(c.clone()));
            property_lines.push(at.clone());
        }
        if let Some(Some(g)) = &info.guard {
            properties.push(Property::Guard(c.clone(), g.clone()));
            property_lines.push(at.clone());
        }
        for o in info.options.iter().flatten() {
            properties.push(Property::Option(c.clone(), o.clone()));
            property_lines.push(at.clone());
        }
    }
    for d in &wrappers {
        properties.push(Property::Wrapper((*d).clone()));
        property_lines.push(None);
    }
    for (k, conf) in &e.effects {
        properties.push(Property::Effect(k.clone(), *conf));
        property_lines.push(None);
    }
    let mut shared = vec![0; properties.len()];
    let mut out = Vec::new();
    let mut excluded = Vec::new();
    let mut generated_files: HashMap<String, bool> = HashMap::new();
    for (id, rel) in related {
        let file = file_of(&id);
        let target = display_target(&id);
        if !(inputs.scope)(file) {
            continue;
        }
        if (inputs.is_test)(file) {
            excluded.push((target, "test file"));
            continue;
        }
        if *generated_files
            .entry(file.to_string())
            .or_insert_with(|| (inputs.read)(file).is_some_and(|t| generated(&t)))
        {
            excluded.push((target, "generated file"));
            continue;
        }
        let Some(symbol) = graph.symbol(&id)? else {
            continue;
        };
        let m = member(graph, store, inputs.source, &language(file), symbol.clone())?;
        let mut sibling = Sibling {
            symbol,
            target,
            relations: rel,
            divergences: vec![],
            unread: vec![],
            unresolved: m.unresolved.clone(),
        };
        for (i, p) in properties.iter().enumerate() {
            match diverges(i, p, &e, &m) {
                Compared::Has => shared[i] += 1,
                Compared::Covered => {}
                Compared::Unread(what) => sibling.unread.push(what),
                Compared::Diverges(d) => sibling.divergences.push(d),
            }
        }
        out.push(sibling);
    }
    Ok(SiblingReport {
        exemplar,
        properties,
        property_lines,
        shared,
        relations,
        siblings: out,
        excluded,
        omissions,
    })
}

enum Compared {
    Has,
    /// A divergence of the property's call already says it.
    Covered,
    Unread(String),
    Diverges(Divergence),
}

/// How sibling m compares with property p of exemplar e.
fn diverges(i: usize, p: &Property, e: &Member, m: &Member) -> Compared {
    let theirs = p.callee().map(|c| (&e.calls[c], m.calls.get(c)));
    let mut d = Divergence {
        property: i,
        kind: "",
        subject: p.subject(),
        confidence: 1.0,
        status: Support::Supported,
        uncertainty: vec![],
        evidence: vec![],
        lines: vec![],
    };
    let exemplar_line = |c: &str| format!("exemplar: {}", e.call_line(c));
    let missing = match (p, theirs) {
        (Property::Call(c), Some((_, None))) if m.reaches.contains(c) => return Compared::Has,
        (Property::Call(c), Some((ex, None))) => {
            d.kind = "missing-call";
            d.confidence = ex.confidence;
            d.evidence.push(exemplar_line(c));
            true
        }
        (Property::Call(_), _) => return Compared::Has,
        (_, Some((_, None))) => {
            let c = p.callee().unwrap_or_default();
            if m.reaches.contains(c) {
                return Compared::Unread(format!(
                    "{}: {c} is reached through another call",
                    p.subject()
                ));
            }
            return Compared::Covered;
        }
        (Property::Leading(c), Some((ex, Some(mine)))) => {
            let first = m.leading();
            if first.contains(c) {
                return Compared::Has;
            }
            d.kind = "late-call";
            d.subject = format!("{c} after another call");
            d.confidence = ex.confidence.min(mine.confidence);
            if let Some(f) = first.iter().next() {
                d.evidence.push(format!("first: {}", m.call_line(f)));
                d.lines.push(m.calls[*f].line);
            }
            d.evidence.push(format!("then: {}", m.call_line(c)));
            d.evidence.push(exemplar_line(c));
            d.lines.push(mine.line);
            false
        }
        (Property::Guard(c, g), Some((ex, Some(mine)))) => match &mine.guard {
            Some(Some(_)) => return Compared::Has,
            None => return Compared::Unread(format!("the condition before {c}")),
            Some(None) => {
                d.kind = "unguarded-call";
                d.subject = format!("{c} without a guard");
                d.confidence = ex.confidence.min(mine.confidence);
                d.evidence.push(m.call_line(c));
                d.evidence.push(format!("{} after {g}", exemplar_line(c)));
                d.lines.push(mine.line);
                false
            }
        },
        (Property::Option(c, o), Some((ex, Some(mine)))) => match &mine.options {
            Some(opts) if opts.contains(o) => return Compared::Has,
            None => return Compared::Unread(format!("the options passed to {c}")),
            Some(_) => {
                d.kind = "missing-option";
                d.subject = format!("{c} without {o}");
                d.confidence = ex.confidence.min(mine.confidence);
                d.evidence.push(m.call_line(c));
                d.evidence.push(exemplar_line(c));
                d.lines.push(mine.line);
                false
            }
        },
        (Property::Wrapper(w), _) => {
            if m.decorators.contains(&format!("@{w}")) {
                return Compared::Has;
            }
            d.kind = "missing-wrapper";
            d.lines.push(m.symbol.range.start_line);
            false
        }
        (Property::Effect(k, conf), _) => {
            if m.effects.contains_key(k) {
                return Compared::Has;
            }
            d.kind = "missing-effect";
            d.confidence = *conf;
            d.uncertainty.push(format!(
                "effects are followed {EFFECT_DEPTH} calls deep from the sibling"
            ));
            true
        }
        (_, None) => unreachable!("a call property names a callee"),
    };
    // only gaps in the facts lower the status; a low confidence is stated, never counted
    if !d.uncertainty.is_empty() {
        d.status = Support::Partial;
    }
    if d.confidence < STRONG_CONFIDENCE {
        d.uncertainty.push(format!(
            "the calls are resolved at confidence {}",
            skim_core::js::to_fixed(d.confidence, 2)
        ));
    }
    if missing && !m.unresolved.is_empty() {
        d.uncertainty.push(format!(
            "the sibling has unresolved calls ({}), which may reach it",
            m.unresolved
                .iter()
                .map(|(l, n)| format!("{n} at line {l}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        d.status = Support::Inconclusive;
    }
    Compared::Diverges(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_keyword_arguments_or_object_literal_keys() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(
            options_of(
                "python",
                "self.save(x, retries=3, timeout=f(a, b=1), key='a,b')"
            ),
            set(&["key", "retries", "timeout"])
        );
        assert_eq!(options_of("python", "f(a == b, c)"), set(&[]));
        assert_eq!(
            options_of(
                "typescript",
                "fetch(url, { method: 'POST', signal, headers: { a: 1 } })"
            ),
            set(&["headers", "method", "signal"])
        );
        assert_eq!(callee_name("jobs.py#Job.save"), "save");
        assert_eq!(callee_name("ext:node:fs#readFile"), "readFile");
    }
}
