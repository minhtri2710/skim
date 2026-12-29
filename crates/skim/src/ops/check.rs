//! Blast radius, static rule checks, triage and OSV vulnerability audit.

use std::collections::{HashMap, HashSet};

use crate::blast::blast::{BlastReport, Classification};
use crate::blast::git::{Revision, default_base, rev_parse};
use crate::decide::ask::{Judgement, judge_findings};
use crate::decide::provider::System1;
use crate::error::{Result, target};
use crate::nav::context::ast;
use crate::review::change::{analyze_change, base_findings, diff_findings};
use crate::rules::assess::{AssessContext, AssessedFinding, assess};
use crate::rules::check::{CheckPhases, run_check_phases, run_checks};
use crate::rules::owners::Owner;
use crate::rules::rule::{matches_rule, severity_order};
use crate::rules::triage::{TRIAGE_FILE, TRIAGE_STATUSES, TriageEntry, load_triage, save_triage};
use crate::rules::unused::{dynamic_member_targets, toggle};
use crate::scan::audit::run_audit;
use crate::scan::iac::TERRAFORM_CAVEAT;
use crate::scan::on_secret;
use crate::slice::graph::CallGraph;
use crate::slice::source::SourceView;
use crate::slice::target::{display_target, line_target};
use skim_core::js::{self, Value};
use skim_core::model::FindingFact;
use skim_core::output::packet::{
    Claim, EvidenceSource, Item, NextStep, Packet, STATIC_CAVEAT, Section, obj,
};

use super::{Session, field, n, num, packet, st, step, strs};

// ---------------------------------------------------------------- blast

/// Before and after of a changed signature; with all, also the one signature of an added, removed or unchanged symbol.
pub fn signature_lines(sig: &(Option<String>, Option<String>), all: bool) -> Vec<String> {
    if let (Some(b), Some(a)) = (&sig.0, &sig.1)
        && b != a
    {
        return vec![format!("signature: {b}"), format!("       -> {a}")];
    }
    if !all {
        return vec![];
    }
    match (&sig.0, &sig.1) {
        (_, Some(a)) if !a.is_empty() => vec![format!("signature: {a}")],
        (Some(b), _) if !b.is_empty() => vec![format!("signature was: {b}")],
        _ => vec![],
    }
}

/// Base commit of a change: the given ref, else the merge-base with origin/main or main, else HEAD~1.
pub fn resolve_base(session: &Session, base_ref: Option<&str>) -> Result<String> {
    Ok(match base_ref {
        None => default_base(&session.root)?,
        Some(r) => rev_parse(&session.root, r)?,
    })
}

pub fn head_revision(session: &Session, head_ref: Option<&str>) -> Result<Revision> {
    Ok(match head_ref {
        None => Revision::Worktree,
        Some(r) => Revision::Commit(rev_parse(&session.root, r)?),
    })
}

pub fn blast(
    session: &Session,
    base_ref: Option<&str>,
    head_ref: Option<&str>,
) -> Result<(Packet, Classification)> {
    let base = resolve_base(session, base_ref)?;
    let head = head_revision(session, head_ref)?;
    let change = analyze_change(&session.change_context(), &base, &head, false)?;
    let c = change.report.classification;
    Ok((blast_packet(&change.report), c))
}

pub fn blast_sections(report: &BlastReport) -> Vec<Section> {
    let mut out = vec![Section::new(
        "Summary",
        std::iter::once(format!(
            "{}: {} source files, {} symbols changed, {} entry points changed{}, {} test files affected",
            report.classification.name(),
            report.changed_files.len(),
            report.symbols.len(),
            report.entry_points.len(),
            if report.links.is_empty() { String::new() } else { format!(", {} cross-service contracts broken", report.links.len()) },
            report.tests.len()
        ))
        .chain(report.changed_files.iter().cloned())
        .collect(),
    )];
    out.push(Section {
        title: "Lost".into(),
        lines: report.lost.lines(),
        priority: 5,
        essential: true,
        ..Section::default()
    });
    for l in &report.links {
        out.push(Section::new(
            format!("{} {} {}", l.classification.name(), l.change, l.subject),
            std::iter::once(format!("- {}", l.reason))
                .chain(
                    l.consumers
                        .iter()
                        .map(|c| format!("consumer: {} {} at {}", c.service, c.target, c.at)),
                )
                .collect(),
        ));
    }
    for e in &report.entry_points {
        out.push(Section::new(
            format!(
                "{} entry point {}: {} {}",
                e.classification.name(),
                e.change,
                e.kind,
                e.detail
            ),
            vec![format!("handler: {}", e.target)],
        ));
    }
    if !report.tests.is_empty() {
        out.push(Section {
            title: format!("Affected tests ({}, nearest first)", report.tests.len()),
            priority: 2,
            essential: false,
            lines: report
                .tests
                .iter()
                .map(|t| match &t.via {
                    None => format!("{}  {} by the change", t.file, t.change),
                    Some(via) => format!(
                        "{}  reaches {via} at depth {} [confidence {}] via {}",
                        t.file,
                        t.depth,
                        n(t.confidence),
                        t.path.join(" -> ")
                    ),
                })
                .collect(),
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
    }
    for c in &report.symbols {
        let mut lines = vec![format!("changed lines: {}", c.lines)];
        lines.extend(c.reasons.iter().map(|r| format!("- {r}")));
        lines.extend(signature_lines(&c.signature, false));
        if !c.external_dependents.is_empty() {
            lines.push(format!("used by: {}", c.external_dependents.join(", ")));
        }
        lines.extend(c.entry_points.iter().map(|e| {
            format!(
                "entry: {}{} via {} [confidence {}]",
                e.detail,
                if e.retryable { " (retryable)" } else { "" },
                e.path.join(" -> "),
                n(e.confidence)
            )
        }));
        lines.extend(c.tests.iter().map(|t| {
            format!(
                "test: {} at depth {} [confidence {}]",
                t.target,
                t.depth,
                n(t.confidence)
            )
        }));
        lines.extend(
            c.effects_transitive
                .iter()
                .map(|e| format!("effect: {} {} {}", e.kind, e.operation, e.target)),
        );
        lines.extend(
            c.effects_added
                .iter()
                .map(|e| format!("+ effect: {} {} {}", e.kind, e.operation, e.target)),
        );
        lines.extend(
            c.effects_removed
                .iter()
                .map(|e| format!("- effect: {} {} {}", e.kind, e.operation, e.target)),
        );
        out.push(Section::new(
            format!(
                "{} {} {} [{}{}]",
                c.classification.name(),
                c.change,
                c.target,
                c.kind,
                if c.exported { ", exported" } else { "" }
            ),
            lines,
        ));
    }
    out
}

pub fn blast_next(report: &BlastReport) -> Vec<NextStep> {
    let mut next = Vec::new();
    for l in &report.links {
        for c in &l.consumers {
            next.push(step("context", vec![("target", st(c.at.clone()))]));
        }
    }
    for c in &report.symbols {
        if c.classification == Classification::Safe {
            continue;
        }
        if c.signature.1.is_none() {
            for d in &c.external_dependents {
                next.push(step("context", vec![("target", st(d.clone()))]));
            }
        } else if c.classification == Classification::Breaking {
            next.push(step(
                "callers",
                vec![("target", st(c.target.clone())), ("depth", num(2))],
            ));
        } else {
            next.push(step(
                "slice",
                vec![
                    ("target", st(c.target.clone())),
                    (
                        "mode",
                        st(if c.effects_transitive.is_empty() {
                            "backward"
                        } else {
                            "forward"
                        }),
                    ),
                ],
            ));
        }
    }
    next.push(step("check", vec![]));
    next
}

pub const BASE_CAVEAT: &str =
    "the base revision is analyzed with the currently installed node_modules";

/// Short label of a revision for titles: 12 hex digits of a sha, or the label itself.
pub fn short_rev(label: &str) -> String {
    if skim_core::re!(r"^[0-9a-f]{40}$").test(label) {
        label[..12].to_string()
    } else {
        label.to_string()
    }
}

fn blast_packet(report: &BlastReport) -> Packet {
    packet(
        format!(
            "blast radius {}..{}: {}",
            short_rev(&report.base),
            short_rev(&report.head),
            report.classification.name()
        ),
        blast_sections(report),
        vec![
            EvidenceSource::new("git", 1.0),
            ast(),
            EvidenceSource::new("type", 1.0),
        ],
        vec![STATIC_CAVEAT.into(), BASE_CAVEAT.into()],
        blast_next(report),
        report.to_js(),
    )
}

// ---------------------------------------------------------------- check

#[derive(Default)]
pub struct CheckOptions {
    pub rule: Option<String>,
    /// System-1 consent of this invocation (CLI --system1 only): verdicts are shown, never used by risk or gates.
    pub system1: Option<System1>,
    pub new_since: Option<String>,
    /// Also show triaged findings, with their status.
    pub all: bool,
    /// Only findings this owner (exact, case-insensitive) owns.
    pub owner: Option<String>,
    pub min_risk: i64,
}

pub fn assessed_js(a: &AssessedFinding) -> Value {
    let Value::Object(mut o) = a.finding.to_js() else {
        unreachable!("a finding is an object")
    };
    o.insert(
        "owner".into(),
        a.owner.as_ref().map_or(Value::Null, |v| v.to_js()),
    );
    o.insert("risk".into(), Value::Number(a.risk as f64));
    o.insert("reachable".into(), Value::Bool(a.reachable));
    o.insert(
        "triage".into(),
        a.triage.as_ref().map_or(Value::Null, |v| v.to_js()),
    );
    Value::Object(o)
}

/// Findings that fail a gate: errors without a triage decision.
pub fn open_errors(findings: &[AssessedFinding]) -> usize {
    findings
        .iter()
        .filter(|f| f.finding.severity == "error" && f.triage.is_none())
        .count()
}

pub struct CheckResult {
    pub packet: Packet,
    pub findings: Vec<AssessedFinding>,
}

/// Static rules: findings, risk and gates never depend on a model. With new_since, only findings the revision did not
/// have are reported. With System-1 consent, the shown findings (secrets excepted) also get a verdict, cached by its
/// request identity, as advice beside them.
pub fn check(session: &Session, opts: &CheckOptions) -> Result<CheckResult> {
    let ws = &session.workspace;
    let graph = CallGraph::new(&session.store);
    let source = SourceView::new(ws, &session.store);
    let current = run_checks(ws, &session.store, &ws.root, &graph, None)?;
    let since = match &opts.new_since {
        None => None,
        Some(r) => Some(rev_parse(&session.root, r)?),
    };
    let scoped: Vec<FindingFact> = match &since {
        None => current.clone(),
        Some(s) => {
            diff_findings(&base_findings(&session.change_context(), s)?, &current).introduced
        }
    };
    let mut all = Vec::new();
    for f in scoped.iter() {
        if matches_rule(f, opts.rule.as_deref())? {
            all.push(f.clone());
        }
    }
    let assessed = assess(
        &all,
        &AssessContext {
            ws,
            store: &session.store,
            graph: &graph,
        },
    )?;
    let owner = opts.owner.as_ref().map(|o| js::to_lower(o));
    let selected: Vec<AssessedFinding> = assessed
        .iter()
        .filter(|f| {
            owner.as_ref().is_none_or(|o| {
                f.owner
                    .as_ref()
                    .is_some_and(|ow| ow.owners.iter().any(|x| &js::to_lower(x) == o))
            }) && f.risk >= opts.min_risk
        })
        .cloned()
        .collect();
    let shown: Vec<AssessedFinding> = if opts.all {
        selected.clone()
    } else {
        selected
            .iter()
            .filter(|f| f.triage.is_none())
            .cloned()
            .collect()
    };
    // only what is shown is judged: filters and triage narrow what is sent
    let judged: HashMap<String, Judgement> = match &opts.system1 {
        None => HashMap::new(),
        Some(s) => {
            let findings: Vec<FindingFact> = shown.iter().map(|a| a.finding.clone()).collect();
            judge_findings(&findings, s, &session.store, ws, &source)?
        }
    };
    let mut evidence = vec![EvidenceSource::new("rule", 1.0)];
    let mut next: Vec<NextStep> = Vec::new();
    let mut sections: Vec<Section> = Vec::new();
    for a in &shown {
        let f = &a.finding;
        let e = &f.evidence;
        let provenance_of = |v: &Value| -> Option<EvidenceSource> {
            Some(EvidenceSource::new(
                field(v, "source")?.as_str()?,
                field(v, "confidence")?.as_f64()?,
            ))
        };
        if let Some(p) = field(e, "effect")
            .and_then(|x| field(x, "provenance"))
            .and_then(provenance_of)
        {
            evidence.push(p);
        }
        if let Some(p) = field(e, "provenance").and_then(provenance_of) {
            evidence.push(p);
        }
        let mut lines = vec![f.message.clone()];
        let path = field(e, "path").and_then(Value::as_array).unwrap_or(&[]);
        if !path.is_empty() {
            lines.push(format!(
                "path: {}",
                path.iter()
                    .map(|p| format!(
                        "{} ({})",
                        field(p, "target").map(js::to_display).unwrap_or_default(),
                        field(p, "at").map(js::to_display).unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ));
        }
        let steps = field(e, "steps").and_then(Value::as_array).unwrap_or(&[]);
        if !steps.is_empty() {
            lines.push(format!(
                "flow: {}",
                steps
                    .iter()
                    .map(js::to_display)
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ));
        }
        if let Some(j) = judged.get(&f.id) {
            lines.push(j.line());
        }
        let owner = match &a.owner {
            Some(o) if o.is_unknown() => format!("unknown ({})", o.detail),
            Some(o) => format!(
                "{} ({})",
                o.owners.join(" "),
                if o.source == "codeowners" {
                    o.detail.clone()
                } else {
                    format!("git blame, {}", o.detail)
                }
            ),
            None => "none".to_string(),
        };
        lines.push(format!(
            "risk: {} ({}); owner: {owner}",
            a.risk,
            if a.reachable {
                "reachable from an entry point"
            } else {
                "not reached from an entry point"
            }
        ));
        if let Some(t) = &a.triage {
            lines.push(format!(
                "triage: {}{}{}",
                t.status,
                t.by.as_ref()
                    .map(|b| format!(" by {b}"))
                    .unwrap_or_default(),
                if t.note.is_empty() {
                    String::new()
                } else {
                    format!(": {}", t.note)
                }
            ));
        }
        lines.push(format!("id: {}", f.id));
        if let Some(t) = field(e, "entryPoint")
            .and_then(|x| field(x, "target"))
            .and_then(Value::as_str)
        {
            next.push(step(
                "slice",
                vec![
                    ("target", st(t)),
                    ("mode", st("forward")),
                    ("effects", Value::Bool(true)),
                ],
            ));
        } else if let Some(m) = field(e, "members")
            .and_then(Value::as_array)
            .and_then(|m| m.first())
            .and_then(Value::as_str)
        {
            next.push(step("outline", vec![("file", st(m))]));
        } else if on_secret(f) {
            // reading a secret's line would print the value the finding redacts
        } else {
            next.push(step(
                "context",
                vec![(
                    "target",
                    st(line_target(
                        &f.location.file,
                        f.location.start_line,
                        f.location.start_line,
                    )),
                )],
            ));
        }
        sections.push(
            Section::new(
                format!(
                    "{} {} {}{}",
                    f.severity,
                    f.rule_id,
                    line_target(
                        &f.location.file,
                        f.location.start_line,
                        f.location.start_line
                    ),
                    a.triage
                        .as_ref()
                        .map(|t| format!(" [{}]", t.status))
                        .unwrap_or_default()
                ),
                lines,
            )
            .whole(Item::new(&["findings"], sections.len()))
            .claim(finding_claim(f)),
        );
    }
    let count = |s: &str| shown.iter().filter(|f| f.finding.severity == s).count();
    let counts = format!(
        "{} error, {} warning, {} note",
        count("error"),
        count("warning"),
        count("note")
    );
    let hidden_triaged = selected.len() - shown.len();
    let hidden_filtered = assessed.len() - selected.len();
    let mut caveats = vec![STATIC_CAVEAT.to_string()];
    if let Some(s) = &opts.system1 {
        let count = |status: &str| judged.values().filter(|j| j.status() == status).count();
        caveats.push(format!(
            "System-1 {} at {}{}: {} answered, {} cached, {} planned, {} skipped, {} failed; verdicts are advice over static evidence and change no confidence, claim status, risk, gate or exit code",
            s.label(),
            s.url(),
            if s.dry_run { " (dry run: nothing sent)" } else { "" },
            count("answered"),
            count("cached"),
            count("planned"),
            count("skipped"),
            count("failed")
        ));
    }
    if hidden_triaged > 0 {
        caveats.push(format!(
            "{hidden_triaged} triaged finding(s) hidden ({TRIAGE_FILE}); --all shows them"
        ));
    }
    if hidden_filtered > 0 {
        caveats.push(format!(
            "{hidden_filtered} finding(s) outside the owner or risk filter"
        ));
    }
    let unknown = assessed
        .iter()
        .filter(|f| f.owner.as_ref().is_some_and(Owner::is_unknown))
        .count();
    if unknown > 0 {
        let mut text = format!(
            "the owner of {unknown} finding(s) is unknown, as git blame could not read the history of their files"
        );
        if owner.is_some() {
            text += "; the owner filter leaves them out";
        }
        if let Some(hint) = crate::git::fetch_hint(&ws.root) {
            text += &format!("; {hint}");
        }
        caveats.push(text);
    }
    caveats.push("risk = severity weight x reachability from entry points (1, else 0.5) x confidence of the evidence; a ranking, not a probability".into());
    if shown
        .iter()
        .any(|f| f.finding.rule_id.starts_with("iac:tf-"))
    {
        caveats.push(TERRAFORM_CAVEAT.into());
    }
    if shown.iter().any(|f| on_secret(&f.finding)) {
        caveats.push("secret values are redacted: at most their first 4 characters and their length are shown".into());
    }
    let dynamic = if toggle(&ws.config, "unusedClassMember").is_some()
        || toggle(&ws.config, "unusedEnumMember").is_some()
    {
        dynamic_member_targets(&session.store)?
    } else {
        vec![]
    };
    if !dynamic.is_empty() {
        caveats.push(format!("unused members not checked in {} class(es) or enum(s) read by a computed member name: {}", dynamic.len(), dynamic.iter().map(|d| display_target(d)).collect::<Vec<_>>().join(", ")));
    }
    if let Some(s) = &since {
        caveats.push(format!(
            "only findings absent at {} ({} existing finding(s) not shown); {BASE_CAVEAT}",
            short_rev(s),
            current.len() - scoped.len()
        ));
    }
    let data = obj(vec![
        (
            "findings",
            Value::Array(
                shown
                    .iter()
                    .map(|a| {
                        let Value::Object(mut o) = assessed_js(a) else {
                            unreachable!("an assessed finding is an object")
                        };
                        if let Some(j) = judged.get(&a.finding.id) {
                            o.insert("decision".into(), j.to_js());
                        }
                        Value::Object(o)
                    })
                    .collect(),
            ),
        ),
        (
            "hidden",
            obj(vec![
                ("triaged", num(hidden_triaged)),
                ("filtered", num(hidden_filtered)),
            ]),
        ),
    ]);
    let p = packet(
        format!(
            "check: {} {}findings ({counts}){}",
            shown.len(),
            if since.is_none() { "" } else { "new " },
            opts.rule
                .as_ref()
                .map(|r| format!(" for rule {r}"))
                .unwrap_or_default()
        ),
        if sections.is_empty() {
            vec![Section::new("Findings", vec!["no findings".into()])]
        } else {
            sections
        },
        evidence,
        caveats,
        next,
        data,
    );
    Ok(CheckResult {
        packet: p,
        findings: shown,
    })
}

/// What a finding's own evidence leaves open: the rule names what it could not see (a hop without statement analysis
/// may hold the guard it looks for), so the finding is inconclusive there. Severity, risk, triage and System-1 verdicts
/// never change it.
fn finding_claim(f: &FindingFact) -> Claim {
    let gaps = field(&f.evidence, "uncertainty")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Claim::unless(gaps, skim_core::output::packet::Support::Inconclusive)
}

// ---------------------------------------------------------------- triage

/// Records a triage decision for the single current finding whose id starts with prefix in .skim-triage.yaml
/// (status "open" removes it). The only command that writes a project file.
pub fn triage(
    session: &Session,
    prefix: &str,
    status: &str,
    note: &str,
    by: Option<&str>,
) -> Result<Packet> {
    if !TRIAGE_STATUSES.contains(&status) && status != "open" {
        let all: Vec<&str> = TRIAGE_STATUSES.iter().copied().chain(["open"]).collect();
        return target(format!(
            "unknown triage status \"{status}\"; use {}",
            all.join(", ")
        ));
    }
    let prefix = js::to_lower(prefix);
    if prefix.len() < 4 {
        return target("give at least 4 characters of the finding id");
    }
    let mut entries: Vec<TriageEntry> = load_triage(&session.root)?;
    let graph = CallGraph::new(&session.store);
    let current = run_checks(
        &session.workspace,
        &session.store,
        &session.workspace.root,
        &graph,
        None,
    )?;
    // triaged findings that no longer exist can still be reopened
    let mut ids: Vec<String> = Vec::new();
    for id in current
        .iter()
        .map(|f| f.id.as_str())
        .chain(entries.iter().map(|e| e.id.as_str()))
    {
        if id.starts_with(&prefix) && !ids.iter().any(|x| x == id) {
            ids.push(id.to_string());
        }
    }
    if ids.len() != 1 {
        return target(if ids.is_empty() {
            format!("no finding id starts with {prefix}; skim check --all lists them")
        } else {
            format!(
                "{} finding ids start with {prefix}; give more characters",
                ids.len()
            )
        });
    }
    let id = ids.remove(0);
    let finding = current.iter().find(|f| f.id == id);
    entries.retain(|e| e.id != id);
    if status != "open" {
        entries.push(TriageEntry {
            id: id.clone(),
            status: status.to_string(),
            note: note.to_string(),
            by: by.map(String::from),
        });
    }
    save_triage(&session.root, &entries)?;
    let where_ = match finding {
        Some(f) => format!(
            "{} {}",
            f.rule_id,
            line_target(
                &f.location.file,
                f.location.start_line,
                f.location.start_line
            )
        ),
        None => "a finding that no longer exists".to_string(),
    };
    Ok(packet(
        format!(
            "triage: {} {}",
            &id[..12.min(id.len())],
            if status == "open" {
                "reopened".to_string()
            } else {
                format!("marked {status}")
            }
        ),
        vec![Section::new(
            "Finding",
            vec![
                where_,
                format!("id: {id}"),
                format!("written to {TRIAGE_FILE}; commit it to share the decision"),
            ],
        )],
        vec![EvidenceSource::new("rule", 1.0)],
        vec![],
        vec![step("check", vec![("all", Value::Bool(true))])],
        obj(vec![
            ("id", st(id.clone())),
            (
                "ruleId",
                st(finding.map(|f| f.rule_id.clone()).unwrap_or_default()),
            ),
            ("status", st(status)),
            ("file", st(TRIAGE_FILE)),
        ]),
    ))
}

// ---------------------------------------------------------------- audit

pub struct AuditResult {
    pub packet: Packet,
    pub has_errors: bool,
}

/// Queries OSV for the locked packages (the only network use besides System-1 named by --system1), caches the results
/// under .skim/osv, and reports the vulnerability findings with reachability.
pub fn audit(session: &Session, refresh: bool) -> Result<AuditResult> {
    let run = run_audit(&session.workspace, refresh)?;
    let graph = CallGraph::new(&session.store);
    let mut findings: Vec<FindingFact> = run_check_phases(
        &session.workspace,
        &session.store,
        &session.workspace.root,
        &graph,
        CheckPhases::VULN,
        None,
    )?
    .into_iter()
    .filter(|f| f.rule_id.starts_with("vuln:"))
    .collect();
    findings.sort_by_key(|f| severity_order(&f.severity));
    let reach = |f: &FindingFact| {
        field(&f.evidence, "reachability")
            .map(js::to_display)
            .unwrap_or_default()
    };
    let mut lockfiles: Vec<String> = run
        .packages
        .iter()
        .map(|p| p.file.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut lockfiles);
    let reachable = findings.iter().filter(|f| reach(f) == "reachable").count();
    let mut sections = vec![Section {
        title: "Summary".into(),
        priority: 5,
        essential: false,
        lines: vec![
            format!(
                "{} locked packages in {} lockfiles: {}",
                run.packages.len(),
                lockfiles.len(),
                if lockfiles.is_empty() {
                    "none found".to_string()
                } else {
                    lockfiles.join(", ")
                }
            ),
            format!(
                "{} vulnerabilities, {reachable} reachable from entry points",
                findings.len()
            ),
            format!(
                "OSV requests: {} batch, {} records{}",
                run.stats.batch_requests,
                run.stats.vuln_requests,
                run.oldest_fetch
                    .as_ref()
                    .map(|o| format!("; oldest cached result {}", &o[..10.min(o.len())]))
                    .unwrap_or_default()
            ),
        ],
        citations: Vec::new(),
        claim: None,
        ..Section::default()
    }];
    for f in &findings {
        let url = field(&f.evidence, "osv")
            .and_then(|o| field(o, "url"))
            .map(js::to_display)
            .unwrap_or_default();
        sections.push(Section {
            title: format!(
                "{} {} {}",
                f.severity,
                f.rule_id,
                line_target(
                    &f.location.file,
                    f.location.start_line,
                    f.location.start_line
                )
            ),
            priority: if reach(f) == "reachable" { 4 } else { 2 },
            essential: false,
            lines: vec![f.message.clone(), format!("details: {url}")],
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
    }
    let mut importers: Vec<String> = Vec::new();
    for f in findings.iter().filter(|f| reach(f) == "reachable") {
        for i in field(&f.evidence, "importers")
            .and_then(Value::as_array)
            .unwrap_or(&[])
        {
            let s = js::to_display(i);
            if !importers.contains(&s) {
                importers.push(s);
            }
        }
    }
    let errors = findings.iter().filter(|f| f.severity == "error").count();
    let mut caveats = vec![
        "uses the network: OSV (SKIM_OSV_URL or https://api.osv.dev); skim check reports these findings from the cache without network".to_string(),
        "reachability is by import: a package counts as reachable when entry points reach code in a module that imports it, not a specific vulnerable function".to_string(),
    ];
    if !refresh {
        caveats.push("cached OSV results are reused; --refresh queries again".into());
    }
    let data = obj(vec![
        ("packages", num(run.packages.len())),
        ("lockfiles", strs(&lockfiles)),
        (
            "requests",
            obj(vec![
                ("batch", num(run.stats.batch_requests)),
                ("vulns", num(run.stats.vuln_requests)),
            ]),
        ),
        (
            "findings",
            Value::Array(findings.iter().map(FindingFact::to_js).collect()),
        ),
    ]);
    Ok(AuditResult {
        packet: packet(
            format!(
                "audit: {} vulnerable package versions ({errors} high or critical)",
                findings.len()
            ),
            sections,
            vec![EvidenceSource::new("scan", 1.0)],
            caveats,
            importers
                .iter()
                .take(2)
                .map(|f| step("deps", vec![("file", st(f.clone()))]))
                .collect(),
            data,
        ),
        has_errors: errors > 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::open;
    use crate::tmpdir::TmpDir;
    use skim_core::model::Location;

    #[test]
    fn triage_recomputes_findings_and_ignores_stale_store_rows() {
        let root = TmpDir::canonical("ops-triage-stale");
        std::fs::write(
            root.join("a.ts"),
            "export const ok = 1;
",
        )
        .unwrap();
        let store = open(&root.to_string_lossy()).unwrap();
        let mut session = Session::new(&root.to_string_lossy(), store).unwrap();
        session.refresh().unwrap();

        // Seed a stale finding in SQLite that no longer exists in the current workspace.
        let stale = FindingFact {
            id: "deadbeef1234567890".into(),
            rule_id: "unused:file".into(),
            severity: "warning".into(),
            message: "stale finding".into(),
            location: Location {
                file: "a.ts".into(),
                start_line: 1,
                end_line: 1,
            },
            evidence: Value::Null,
        };
        session.store.upsert_finding(&stale).unwrap();

        // triage must recompute current findings instead of trusting the stale row.
        let err = triage(&session, "deadbeef", "false-positive", "stale", None).unwrap_err();
        assert!(
            err.to_string()
                .contains("no finding id starts with deadbeef"),
            "expected stale finding to be rejected, got: {err}"
        );
        assert!(
            !root.join(TRIAGE_FILE).exists(),
            "stale finding must not be written to {TRIAGE_FILE}"
        );
    }
}
