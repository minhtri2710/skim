//! Peer-difference radar, change-design radar and System-1 targeted questions.

use std::collections::HashMap;

use crate::blast::git::Revision;
use crate::decide::ask::{
    Judgement, candidate_id, judge_candidates, target_request, unchanged, within_caps,
};
use crate::decide::provider::{Answer, Question, System1};
use crate::error::Result;
use crate::nav::context::ast;
use crate::nav::files::{in_scope, normalize_scope};
use crate::review::change::analyze_change;
use crate::scan::conceal::Concealer;
use crate::slice::graph::CallGraph;
use crate::slice::source::SourceView;
use skim_core::js::{self, Object, Value};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

use super::check::{BASE_CAVEAT, head_revision, resolve_base, short_rev};
use super::{Session, num, packet, st, strs};

// ---------------------------------------------------------------- radar

pub const RADAR_VIEWS: &[&str] = &[
    "outliers",
    "peers",
    "hygiene",
    "complexity",
    "change",
    "siblings",
];
/// Commits of a change's range listed with their subjects; the rest are counted.
pub const CHANGE_COMMITS: usize = 20;

/// Peer differences over the indexed facts (rules::radar), as one view: outliers (members breaking a norm of their
/// group: strong anomalies, then hypotheses, then expected exceptions), peers (each group with its denominator, norms
/// and exclusions), hygiene (functions with one body, production before test-only copies) or complexity (measured
/// complexity at a convention, the most called functions and import hubs, then members far larger than their group,
/// rules::radar::complexity). Offline and
/// read-only: radar anomalies are statistical, never findings, and no gate or exit code depends on them. With System-1
/// consent (CLI --system1 only) the outliers view also asks P(real) about each shown anomaly, in bounded batches with
/// a verdict cached per candidate: advice beside the static claim, never a change to it. The second value counts the
/// candidates whose System-1 request failed. With a goal, the view's candidates are ranked by it instead
/// (radar_by_goal).
pub fn radar(
    session: &Session,
    view: &str,
    scope: &str,
    goal: Option<(&str, usize)>,
    system1: Option<&System1>,
) -> Result<(Packet, usize)> {
    use crate::rules::radar::{Candidate, Inputs, radar, radar_with_complexity};
    if !RADAR_VIEWS.contains(&view) || matches!(view, "change" | "siblings") {
        return Err(crate::error::Error::Usage(format!(
            "radar view must be {}",
            RADAR_VIEWS.join(", ")
        )));
    }
    if let Some((g, _)) = goal {
        if view == "peers" {
            return Err(crate::error::Error::Usage(
                "radar --goal ranks candidates: use it with outliers, hygiene or complexity".into(),
            ));
        }
        crate::rules::goal::check_goal(g).map_err(crate::error::Error::Usage)?;
    } else if system1.is_some() && view != "outliers" {
        return Err(crate::error::Error::Usage(
            "radar --system1 judges anomalies: use it with the outliers view".into(),
        ));
    }
    let ws = &session.workspace;
    let scope = normalize_scope(scope);
    let graph = CallGraph::new(&session.store);
    let source = SourceView::new(ws, &session.store);
    let tests = ws.config.tests();
    let read = |f: &str| {
        ws.abs_path(f)
            .ok()
            .and_then(|p| crate::fsx::read_utf8(std::path::Path::new(&p)).ok())
    };
    let project = |f: &str| ws.project_of(f).map_or(String::new(), |p| p.name.clone());
    let inputs = Inputs {
        scope: &|f| in_scope(f, &scope),
        is_test: &|f| tests.why(f),
        read: &read,
        project: &project,
        source: &source,
        member: None,
    };
    let settings = &ws.config.radar;
    let (report, measured) = if view == "complexity" && goal.is_none() {
        let (r, m) = radar_with_complexity(&session.store, &graph, settings, &inputs)?;
        (r, Some(m))
    } else {
        (radar(&session.store, &graph, settings, &inputs)?, None)
    };
    let shown: Vec<&Candidate> = report
        .candidates
        .iter()
        .filter(|c| view != "peers" && c.kind.view() == view)
        .collect();
    if let Some((g, limit)) = goal {
        return radar_by_goal(
            session,
            view,
            &scope,
            &shown,
            &report.omissions,
            g,
            limit,
            system1,
        );
    }
    // expected exceptions are not asked about: the repository already explains them
    let judged: HashMap<String, Judgement> = match system1 {
        None => HashMap::new(),
        Some(s) => {
            let asked: Vec<&Candidate> = shown
                .iter()
                .copied()
                .filter(|c| c.expected.is_none())
                .collect();
            judge_candidates(&asked, s, &session.store, ws, &source)?
        }
    };
    let line = |c: &Candidate| {
        let mut s = if c.kind == crate::rules::radar::Kind::Duplicate {
            format!(
                "{} {}: {} ({})",
                c.kind.name(),
                c.target,
                c.subject,
                c.group
            )
        } else {
            format!(
                "{} {}: {} ({} of {} peers{}, confidence {})",
                c.kind.name(),
                c.target,
                c.subject,
                c.support,
                c.of,
                if c.counterexamples.is_empty() {
                    String::new()
                } else {
                    format!("; also {}", c.counterexamples.join(", "))
                },
                js::to_fixed(c.confidence, 2)
            )
        };
        if let Some(note) = &c.expected {
            s.push_str(&format!("; expected: {note}"));
        } else if !c.uncertainty.is_empty() {
            s.push_str(&format!("; {}", c.uncertainty.join("; ")));
        }
        s.push_str(&format!("\n  status: {}", c.status.name()));
        for e in &c.evidence {
            s.push_str(&format!("\n  {e}"));
        }
        if let Some(j) = judged.get(&candidate_id(c)) {
            s.push_str(&format!("\n  {}", j.line()));
        }
        s
    };
    let pick = |f: &dyn Fn(&Candidate) -> bool| -> Vec<String> {
        shown.iter().copied().filter(|c| f(c)).map(line).collect()
    };
    let mut sections = Vec::new();
    match view {
        "outliers" => {
            let strong = pick(&|c| c.strong && c.expected.is_none());
            sections.push(Section {
                title: format!("Strong anomalies ({})", strong.len()),
                lines: if strong.is_empty() {
                    vec!["none: no well-supported break of a group norm on precise facts".into()]
                } else {
                    strong
                },
                priority: 3,
                essential: true,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            });
            let weak = pick(&|c| !c.strong && c.expected.is_none());
            sections.push(Section::new(format!("Hypotheses ({})", weak.len()), weak));
            let expected = pick(&|c| c.expected.is_some());
            if !expected.is_empty() {
                sections.push(Section::new(
                    format!("Expected ({})", expected.len()),
                    expected,
                ));
            }
        }
        "peers" => {
            for g in &report.groups {
                let mut lines = vec![format!(
                    "{} distinct member(s): {}",
                    g.n,
                    g.members.join(", ")
                )];
                for n in &g.norms {
                    lines.push(format!(
                        "norm {}: {} ({} of {})",
                        n.kind, n.subject, n.support, n.of
                    ));
                }
                if !g.excluded.is_empty() {
                    lines.push(format!(
                        "excluded: {}",
                        g.excluded
                            .iter()
                            .map(|(t, why)| format!("{t} ({why})"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                if !g.unresolved.is_empty() {
                    lines.push(format!(
                        "with unresolved calls: {}",
                        g.unresolved.join(", ")
                    ));
                }
                sections.push(Section::new(g.label.clone(), lines));
            }
            if sections.is_empty() {
                sections.push(Section::new(
                    "Groups",
                    vec!["no peer group in scope".into()],
                ));
            }
        }
        "hygiene" => {
            let production = pick(&|c| c.group != "tests only");
            sections.push(Section::new(
                format!("Duplicates in production ({})", production.len()),
                bounded(production),
            ));
            let tests = pick(&|c| c.group == "tests only");
            sections.push(Section::new(
                format!("Duplicates in tests only ({})", tests.len()),
                bounded(tests),
            ));
        }
        _ => {
            let m = measured.as_ref().expect("measured for the complexity view");
            sections.push(Section::new(
                format!("Measured at a convention ({})", m.over.len()),
                bounded(m.over.iter().map(measured_line).collect()),
            ));
            sections.push(Section::new(
                format!("Most called ({})", m.called.len()),
                bounded(m.called.iter().map(measured_line).collect()),
            ));
            sections.push(Section::new(
                format!("Import hubs ({})", m.hubs.len()),
                bounded(
                    m.hubs
                        .iter()
                        .map(|h| {
                            format!(
                                "{}: imported by {} production file(s) and {} test file(s), imports {}",
                                h.file, h.importers, h.test_importers, h.imports
                            )
                        })
                        .collect(),
                ),
            ));
            let peers = pick(&|_| true);
            sections.push(Section::new(
                format!("Peer outliers ({})", peers.len()),
                bounded(peers),
            ));
            sections.push(Section::new(
                "Group medians",
                report
                    .groups
                    .iter()
                    .map(|g| {
                        format!(
                            "{}: {} lines, {} callees",
                            g.label, g.median_lines, g.median_callees
                        )
                    })
                    .collect(),
            ));
        }
    }
    let mut omissions = report.omissions.clone();
    if let Some(m) = &measured {
        omissions.push(format!(
            "complexity: {} production and {} test function(s) measured; {} test function(s) at a convention are not listed",
            m.measured, m.measured_tests, m.tests_over
        ));
        omissions.extend(m.omissions.iter().cloned());
    }
    if !omissions.is_empty() {
        sections.push(Section::new("Omissions", omissions.clone()));
    }
    let mut evidence: Vec<EvidenceSource> = vec![EvidenceSource::new("rule", 1.0)];
    for c in &shown {
        evidence.push(EvidenceSource::new("scope", c.confidence));
    }
    let candidate_js = |c: &Candidate| {
        let decision = judged
            .get(&candidate_id(c))
            .map_or(Value::Null, Judgement::to_js);
        obj(vec![
            ("kind", st(c.kind.name())),
            ("group", st(c.group.clone())),
            ("target", st(c.target.clone())),
            ("subject", st(c.subject.clone())),
            ("support", num(c.support)),
            ("of", num(c.of)),
            ("counterexamples", strs(&c.counterexamples)),
            ("confidence", Value::Number(c.confidence)),
            ("strong", Value::Bool(c.strong)),
            ("status", st(c.status.name())),
            ("uncertainty", strs(&c.uncertainty)),
            ("evidence", strs(&c.evidence)),
            (
                "expected",
                c.expected.clone().map_or(Value::Null, Value::String),
            ),
            ("decision", decision),
        ])
    };
    let groups_js = Value::Array(
        report
            .groups
            .iter()
            .map(|g| {
                obj(vec![
                    ("label", st(g.label.clone())),
                    ("n", num(g.n)),
                    ("members", strs(&g.members)),
                    (
                        "norms",
                        Value::Array(
                            g.norms
                                .iter()
                                .map(|n| {
                                    obj(vec![
                                        ("kind", st(n.kind)),
                                        ("subject", st(n.subject.clone())),
                                        ("support", num(n.support)),
                                        ("of", num(n.of)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                    (
                        "excluded",
                        Value::Array(
                            g.excluded
                                .iter()
                                .map(|(t, why)| {
                                    obj(vec![("target", st(t.clone())), ("why", st(*why))])
                                })
                                .collect(),
                        ),
                    ),
                    ("unresolved", strs(&g.unresolved)),
                ])
            })
            .collect(),
    );
    let next: Vec<NextStep> = shown
        .iter()
        .filter(|c| c.strong && c.expected.is_none())
        .take(3)
        .map(|c| NextStep::new("context", vec![("target", st(c.target.clone()))]))
        .collect();
    let failed = judged.values().filter(|j| j.status() == "failed").count();
    Ok((
        Packet {
            title: format!("radar {view}: peer differences"),
            sections,
            evidence,
            caveats: {
                let mut c = vec![
                STATIC_CAVEAT.to_string(),
                "radar reports statistical anomalies against peer groups, not defects: skim check findings and gates do not use them".into(),
            ];
                if let Some(s) = system1 {
                    let count =
                        |status: &str| judged.values().filter(|j| j.status() == status).count();
                    c.push(format!(
                    "System-1 {} at {}{}: {} answered, {} cached, {} planned, {} skipped, {} failed; verdicts are advice beside the static claim and change no candidate, strength or gate",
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
                c
            },
            next,
            data: obj(vec![
                ("view", st(view)),
                ("groups", groups_js),
                (
                    "candidates",
                    Value::Array(shown.iter().map(|c| candidate_js(c)).collect()),
                ),
                ("omissions", strs(&omissions)),
                (
                    "measured",
                    measured.as_ref().map_or(Value::Null, measured_js),
                ),
            ]),
        },
        failed,
    ))
}

/// Lines a radar section lists; the rest are counted on one more line.
const SECTION_LINES: usize = 20;

fn bounded(mut lines: Vec<String>) -> Vec<String> {
    if lines.is_empty() {
        return vec!["none".into()];
    }
    if lines.len() > SECTION_LINES {
        let rest = lines.len() - SECTION_LINES;
        lines.truncate(SECTION_LINES);
        lines.push(format!("and {rest} more"));
    }
    lines
}

fn measured_line(m: &crate::rules::radar::Measured) -> String {
    let x = &m.metrics;
    let over = m.over();
    format!(
        "{} ({} lines): cyclomatic {}, cognitive {}, nesting {}{}; callers {} (+{} test), registrations {}, callees {} (+{} unresolved)\n  {}:{}",
        m.target,
        m.lines,
        x.cyclomatic,
        x.cognitive,
        x.nesting,
        if over.is_empty() {
            String::new()
        } else {
            format!(" (convention: {})", over.join(", "))
        },
        m.callers,
        m.test_callers,
        m.registrations,
        m.callees,
        m.unresolved,
        m.file,
        m.line
    )
}

/// The measured data, each list cut to the lines the text shows.
fn measured_js(r: &crate::rules::radar::ComplexityReport) -> Value {
    let item = |m: &crate::rules::radar::Measured| {
        obj(vec![
            ("target", st(m.target.clone())),
            ("file", st(m.file.clone())),
            ("line", Value::Number(m.line as f64)),
            ("lines", Value::Number(m.lines as f64)),
            ("cyclomatic", num(m.metrics.cyclomatic as usize)),
            ("cognitive", num(m.metrics.cognitive as usize)),
            ("nesting", num(m.metrics.nesting as usize)),
            ("conventions", strs(&m.over())),
            ("callers", num(m.callers)),
            ("testCallers", num(m.test_callers)),
            ("registrations", num(m.registrations)),
            ("callees", num(m.callees)),
            ("unresolved", num(m.unresolved)),
        ])
    };
    let list = |v: &[crate::rules::radar::Measured]| {
        Value::Array(v.iter().take(SECTION_LINES).map(item).collect())
    };
    obj(vec![
        ("over", list(&r.over)),
        ("overTotal", num(r.over.len())),
        ("called", list(&r.called)),
        ("calledTotal", num(r.called.len())),
        (
            "hubs",
            Value::Array(
                r.hubs
                    .iter()
                    .take(SECTION_LINES)
                    .map(|h| {
                        obj(vec![
                            ("file", st(h.file.clone())),
                            ("importers", num(h.importers)),
                            ("testImporters", num(h.test_importers)),
                            ("imports", num(h.imports)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("hubsTotal", num(r.hubs.len())),
        ("functions", num(r.measured)),
        ("testFunctions", num(r.measured_tests)),
        ("testsAtConvention", num(r.tests_over)),
        (
            "unmeasured",
            obj(vec![
                ("bodyless", num(r.unmeasured.bodyless)),
                ("syntaxError", num(r.unmeasured.syntax_error.len())),
                ("unmatched", num(r.unmeasured.unmatched.len())),
                (
                    "noMeasurer",
                    obj(r
                        .unmeasured
                        .no_measurer
                        .iter()
                        .map(|(k, v)| (k.as_str(), num(*v)))
                        .collect()),
                ),
            ]),
        ),
    ])
}

// ---------------------------------------------------------------- sibling propagation

/// Sibling propagation from an exemplar the user confirmed (rules::radar::siblings): the structurally related peers
/// that lack or break one of its verified properties, each a hypothesis with its support status, the sibling's and the
/// exemplar's source lines (verified citations) and its unresolved calls; siblings that keep every property, and the
/// properties shared, are counted. Offline and read-only, never a finding: no gate or exit code depends on it.
pub fn radar_siblings(session: &Session, target: &str, scope: &str) -> Result<Packet> {
    use crate::rules::radar::{Inputs, Property, siblings};
    use crate::slice::target::{display_target, resolve_target};
    use skim_core::output::packet::{Claim, Support};
    let ws = &session.workspace;
    let scope = normalize_scope(scope);
    let resolved = resolve_target(&session.store, ws, target)?;
    let graph = CallGraph::new(&session.store);
    let source = SourceView::new(ws, &session.store);
    let tests = ws.config.tests();
    let read = |f: &str| {
        ws.abs_path(f)
            .ok()
            .and_then(|p| crate::fsx::read_utf8(std::path::Path::new(&p)).ok())
    };
    let project = |f: &str| ws.project_of(f).map_or(String::new(), |p| p.name.clone());
    let r = siblings(
        &session.store,
        &graph,
        &Inputs {
            scope: &|f| in_scope(f, &scope),
            is_test: &|f| tests.why(f),
            read: &read,
            project: &project,
            source: &source,
            member: None,
        },
        resolved.symbol.clone(),
    )?;
    let exemplar = display_target(&r.exemplar.id);
    let (start, end) = (
        r.exemplar.range.start_line as usize,
        r.exemplar.range.end_line as usize,
    );
    let mut sections = vec![
        Section {
            title: "Exemplar".into(),
            lines: vec![format!(
                "{exemplar}  [{}] lines {start}-{end}: confirmed by the user, compared as given",
                r.exemplar.kind
            )],
            essential: true,
            priority: 4,
            ..Section::default()
        }
        .require([0]),
    ];
    let properties: Vec<String> = r
        .properties
        .iter()
        .zip(&r.property_lines)
        .zip(&r.shared)
        .map(|((p, at), k)| {
            format!(
                "{} {}{} ({k} of {} siblings have it)",
                p.kind(),
                p.subject(),
                at.as_ref()
                    .map_or(String::new(), |(_, t)| format!(" at {t}")),
                r.siblings.len()
            )
        })
        .collect();
    let n_props = properties.len();
    sections.push(
        Section::new(
            format!("Properties ({n_props})"),
            if properties.is_empty() {
                vec!["none: no call, wrapper or effect to propagate".into()]
            } else {
                properties
            },
        )
        .items(&["properties"], 0, 0..n_props),
    );
    let mut i = 0;
    let mut diverging = Vec::new();
    for (si, s) in r.siblings.iter().enumerate() {
        if s.divergences.is_empty() {
            continue;
        }
        let status = s.status().unwrap_or(Support::Supported);
        let reasons: Vec<String> = s
            .divergences
            .iter()
            .flat_map(|d| d.uncertainty.iter().cloned())
            .fold(Vec::new(), |mut v, u| {
                if !v.contains(&u) {
                    v.push(u);
                }
                v
            });
        let mut lines = vec![format!(
            "relations: {}; a hypothesis, not a finding",
            s.relations.join(", ")
        )];
        for d in &s.divergences {
            lines.push(format!("{} {} [{}]", d.kind, d.subject, d.status.name()));
            for e in &d.evidence {
                lines.push(format!("  {e}"));
            }
        }
        if !s.unread.is_empty() {
            lines.push(format!("not compared: {}", s.unread.join("; ")));
        }
        let n = lines.len();
        let mut section = Section {
            title: format!("Sibling {}", s.target),
            lines,
            priority: 2,
            ..Section::default()
        }
        .require(0..n)
        .whole(skim_core::output::packet::Item::new(&["siblings"], i));
        // the sibling's own lines, verified against the index
        let s_start = s.symbol.range.start_line as usize;
        let s_end = s.symbol.range.end_line as usize;
        let c = source.cite_symbol(&s.symbol, s_start, s_end)?;
        let cited = c.numbered();
        let from = section.lines.len();
        section.lines.extend(cited);
        section.citations = vec![c];
        let pointed: Vec<usize> = s
            .divergences
            .iter()
            .flat_map(|d| d.lines.iter())
            .filter(|l| (s_start as i64..=s_end as i64).contains(l))
            .map(|l| from + (*l as usize - s_start))
            .collect();
        section = section.require(pointed);
        section = section.claim(Claim::unless(
            if status == Support::Supported {
                vec![]
            } else {
                reasons
            },
            status,
        ));
        sections.push(section);
        diverging.push(si);
        i += 1;
    }
    // a sibling keeps every property only when each was compared; one with no divergence but a property not read
    // is listed with what was not compared
    let compliant: Vec<&str> = r
        .siblings
        .iter()
        .filter(|s| s.divergences.is_empty() && s.unread.is_empty())
        .map(|s| s.target.as_str())
        .collect();
    let unread: Vec<&crate::rules::radar::Sibling> = r
        .siblings
        .iter()
        .filter(|s| s.divergences.is_empty() && !s.unread.is_empty())
        .collect();
    sections.push(Section::new(
        format!("Keeping every property ({})", compliant.len()),
        if compliant.is_empty() {
            vec!["none".into()]
        } else {
            vec![compliant.join(", ")]
        },
    ));
    if !unread.is_empty() {
        sections.push(Section::new(
            format!("No divergence, not all compared ({})", unread.len()),
            unread
                .iter()
                .map(|s| format!("{}: not compared: {}", s.target, s.unread.join("; ")))
                .collect(),
        ));
    }
    let unresolved: Vec<String> = r
        .siblings
        .iter()
        .filter(|s| !s.unresolved.is_empty())
        .map(|s| {
            format!(
                "{}: {}",
                s.target,
                s.unresolved
                    .iter()
                    .map(|(l, n)| format!("{n} at line {l}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    let mut omissions = r.omissions.clone();
    for (t, why) in &r.excluded {
        omissions.push(format!("{t}: excluded ({why})"));
    }
    if !unresolved.is_empty() {
        sections.push(Section::new(
            format!("Unresolved calls ({})", unresolved.len()),
            unresolved.clone(),
        ));
    }
    if !omissions.is_empty() {
        sections.push(Section::new("Omissions", omissions.clone()));
    }
    let mut evidence = vec![EvidenceSource::new("rule", 1.0)];
    for si in &diverging {
        for d in &r.siblings[*si].divergences {
            evidence.push(EvidenceSource::new("scope", d.confidence));
        }
    }
    let sibling_js = |s: &crate::rules::radar::Sibling| {
        obj(vec![
            ("target", st(s.target.clone())),
            ("relations", strs(&s.relations)),
            ("status", s.status().map_or(Value::Null, |x| st(x.name()))),
            (
                "divergences",
                Value::Array(
                    s.divergences
                        .iter()
                        .map(|d| {
                            obj(vec![
                                ("kind", st(d.kind)),
                                ("subject", st(d.subject.clone())),
                                ("status", st(d.status.name())),
                                ("confidence", Value::Number(d.confidence)),
                                ("uncertainty", strs(&d.uncertainty)),
                                ("evidence", strs(&d.evidence)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("notCompared", strs(&s.unread)),
            (
                "unresolved",
                Value::Array(
                    s.unresolved
                        .iter()
                        .map(|(l, n)| {
                            obj(vec![("line", num(*l as usize)), ("name", st(n.clone()))])
                        })
                        .collect(),
                ),
            ),
        ])
    };
    let next: Vec<NextStep> = diverging
        .iter()
        .take(3)
        .map(|si| {
            NextStep::new(
                "context",
                vec![("target", st(r.siblings[*si].target.clone()))],
            )
        })
        .collect();
    Ok(packet(
        format!("radar siblings of {exemplar}"),
        sections,
        evidence,
        vec![
            STATIC_CAVEAT.to_string(),
            "sibling propagation compares structurally related peers with an exemplar you confirmed: divergences are hypotheses, never findings; skim check, its gates and exit codes do not use them".into(),
        ],
        next,
        obj(vec![
            ("view", st("siblings")),
            ("exemplar", st(exemplar.clone())),
            (
                "relations",
                Value::Array(
                    r.relations
                        .iter()
                        .map(|(l, k)| obj(vec![("label", st(l.clone())), ("siblings", num(*k))]))
                        .collect(),
                ),
            ),
            (
                "properties",
                Value::Array(
                    r.properties
                        .iter()
                        .zip(&r.shared)
                        .map(|(p, k)| {
                            obj(vec![
                                ("kind", st(p.kind())),
                                ("subject", st(p.subject())),
                                ("shared", num(*k)),
                                (
                                    "confidence",
                                    match p {
                                        Property::Effect(_, c) => Value::Number(*c),
                                        _ => Value::Null,
                                    },
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "siblings",
                Value::Array(diverging.iter().map(|si| sibling_js(&r.siblings[*si])).collect()),
            ),
            ("compliant", strs(&compliant.iter().map(|s| s.to_string()).collect::<Vec<_>>())),
            (
                "partlyCompared",
                Value::Array(
                    unread
                        .iter()
                        .map(|s| {
                            obj(vec![
                                ("target", st(s.target.clone())),
                                ("notCompared", strs(&s.unread)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("omissions", strs(&omissions)),
        ]),
    ))
}

/// The default and largest number of candidates radar --goal ranks and shows (and, with --system1, asks about).
pub const GOAL_LIMIT: usize = 10;
pub const MAX_GOAL_LIMIT: usize = 50;

/// One view's candidates ranked by a goal (rules::goal): direct matches reached from an entry point, best first, at most
/// limit; then direct matches no entry point reaches, then incidental matches, neither ranked. Expected exceptions are
/// not ranked. Each line keeps the candidate's position in radar's own order. With System-1 consent the shown ranked
/// candidates are asked whether they bear on the goal and reordered by P(relevant), answered ones first; the static
/// rank stays beside each.
#[allow(clippy::too_many_arguments)]
fn radar_by_goal(
    session: &Session,
    view: &str,
    scope: &str,
    shown: &[&crate::rules::radar::Candidate],
    omissions: &[String],
    goal: &str,
    limit: usize,
    system1: Option<&System1>,
) -> Result<(Packet, usize)> {
    use crate::decide::ask::{judge_relevance, relevance_id};
    use crate::rules::goal::{ENTRY_DEPTH, Ranked, rank_by_goal};
    let ws = &session.workspace;
    let graph = CallGraph::new(&session.store);
    let pool: Vec<&crate::rules::radar::Candidate> = shown
        .iter()
        .copied()
        .filter(|c| c.expected.is_none())
        .collect();
    let expected = shown.len() - pool.len();
    let g = rank_by_goal(&session.store, ws, &graph, &pool, goal)?;
    let top: Vec<&Ranked> = g.ranked.iter().take(limit).collect();
    let judged: HashMap<String, Judgement> = match system1 {
        None => HashMap::new(),
        Some(s) => {
            let asked: Vec<&crate::rules::radar::Candidate> =
                top.iter().map(|r| r.candidate).collect();
            judge_relevance(
                &asked,
                goal,
                s,
                &session.store,
                ws,
                &SourceView::new(ws, &session.store),
            )?
        }
    };
    let verdict = |r: &Ranked| judged.get(&relevance_id(r.candidate, goal));
    // static rank of each shown candidate, then the order System-1 gives: answered by P(relevant), then the rest
    let mut order: Vec<(usize, &Ranked)> = top.iter().copied().enumerate().collect();
    if system1.is_some() {
        let p = |r: &Ranked| match verdict(r) {
            Some(Judgement::Verdict { fact, .. }) => Some(fact.probability),
            _ => None,
        };
        order.sort_by(|a, b| match (p(a.1), p(b.1)) {
            (Some(x), Some(y)) => y.total_cmp(&x).then(a.0.cmp(&b.0)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.0.cmp(&b.0),
        });
    }
    let line = |rank: Option<(usize, usize)>, r: &Ranked| {
        let c = r.candidate;
        let mut s = match rank {
            Some((now, fixed)) if now != fixed => {
                format!("{now}. (static {fixed}) ")
            }
            Some((now, _)) => format!("{now}. "),
            None => String::new(),
        };
        s.push_str(&format!(
            "{} {}: {} (radar #{}, {} goal word(s) in claim or member, score {}, words {} in {})",
            c.kind.name(),
            c.target,
            c.subject,
            r.baseline,
            r.direct_words,
            js::to_fixed(r.score, 3),
            r.words.join(", "),
            r.columns.join(", ")
        ));
        if r.direct_words > 0 {
            s.push_str(&format!(
                "\n  {}",
                r.entry.clone().unwrap_or_else(|| format!(
                    "no indexed entry point reaches it within {ENTRY_DEPTH} callers"
                ))
            ));
        }
        if let Some(j) = verdict(r) {
            s.push_str(&format!(
                "\n  {}",
                j.line().replacen("P(real)", "P(relevant)", 1)
            ));
        }
        s
    };
    let ranked_lines: Vec<String> = order
        .iter()
        .enumerate()
        .map(|(now, (fixed, r))| line(Some((now + 1, fixed + 1)), r))
        .collect();
    let bounded = |rs: &[Ranked]| -> Vec<String> {
        let mut v: Vec<String> = rs.iter().take(limit).map(|r| line(None, r)).collect();
        if rs.len() > limit {
            v.push(format!("... {} more", rs.len() - limit));
        }
        v
    };
    let mut sections = vec![Section {
        title: format!("Ranked for the goal ({} of {})", top.len(), g.ranked.len()),
        lines: if ranked_lines.is_empty() {
            vec!["none: no candidate's claim or member matches a goal word and is reached from an entry point".into()]
        } else {
            ranked_lines
        },
        priority: 3,
        essential: true,
        citations: Vec::new(),
        claim: None,
        ..Section::default()
    }];
    if !g.unreached.is_empty() {
        sections.push(Section::new(
            format!("Not reached from an entry point ({})", g.unreached.len()),
            bounded(&g.unreached),
        ));
    }
    if !g.incidental.is_empty() {
        sections.push(Section::new(
            format!(
                "Incidental matches, not ranked ({}): goal words only in a kind, path, group or peer line",
                g.incidental.len()
            ),
            bounded(&g.incidental),
        ));
    }
    if !omissions.is_empty() {
        sections.push(Section::new("Omissions", omissions.to_vec()));
    }
    let mut caveats = vec![
        STATIC_CAVEAT.to_string(),
        "radar reports statistical anomalies against peer groups, not defects: skim check findings and gates do not use them".into(),
        format!(
            "goal rank: offline, by the distinct goal words in each candidate's claim (its subject) or member (name, signature, doc), then BM25 over those and its context (kind, group, entry points) and the rest (path, peer lines) plus the member's call-graph prior, then radar's order; only claim or member matches are ranked, and only when an indexed entry point reaches the member within {ENTRY_DEPTH} callers (in a project with no entry point indexed, a library: when an exported symbol does)"
        ),
        format!(
            "goal words: {}{}; scope: {}; {} of {} {view} candidates matched, {} expected exceptions not ranked",
            g.words.join(" "),
            if g.truncated {
                " (the goal has more distinct words: only these were used)"
            } else {
                ""
            },
            if scope.is_empty() { "whole index" } else { scope },
            pool.len() - g.unmatched,
            pool.len(),
            expected
        ),
    ];
    if g.ranked.len() > limit {
        caveats.push(format!(
            "showing the best {limit} of {} ranked candidates (--limit, at most {MAX_GOAL_LIMIT})",
            g.ranked.len()
        ));
    }
    let ties = g
        .ranked
        .iter()
        .filter(|r| {
            g.ranked
                .first()
                .is_some_and(|t| (t.direct_words, t.score) == (r.direct_words, r.score))
        })
        .count();
    if ties > 1 {
        caveats.push(format!(
            "ambiguous goal: {ties} candidates tie at the best score; they keep radar's order"
        ));
    }
    if let Some(s) = system1 {
        let count = |status: &str| judged.values().filter(|j| j.status() == status).count();
        caveats.push(format!(
            "System-1 {} at {}{}: asked whether each shown ranked candidate bears on the goal; {} answered, {} cached, {} planned, {} skipped, {} failed; answered ones are reordered by P(relevant) with the static rank beside them, and change no candidate, strength or gate",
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
    let ranked_js = |rank: Option<(usize, usize)>, r: &Ranked| {
        let c = r.candidate;
        let mut v = vec![
            ("kind", st(c.kind.name())),
            ("group", st(c.group.clone())),
            ("target", st(c.target.clone())),
            ("subject", st(c.subject.clone())),
            ("support", num(c.support)),
            ("of", num(c.of)),
            ("confidence", Value::Number(c.confidence)),
            ("strong", Value::Bool(c.strong)),
            ("evidence", strs(&c.evidence)),
            ("baseline", num(r.baseline)),
            ("directWords", num(r.direct_words)),
            ("score", Value::Number(r.score)),
            ("prior", Value::Number(r.prior)),
            ("words", strs(&r.words)),
            (
                "columns",
                Value::Array(r.columns.iter().map(|c| st(*c)).collect()),
            ),
            ("entry", r.entry.clone().map_or(Value::Null, Value::String)),
        ];
        if let Some((now, fixed)) = rank {
            v.insert(0, ("rank", num(now)));
            v.insert(1, ("staticRank", num(fixed)));
        }
        if system1.is_some() {
            v.push(("decision", verdict(r).map_or(Value::Null, Judgement::to_js)));
        }
        obj(v)
    };
    let failed = judged.values().filter(|j| j.status() == "failed").count();
    let next: Vec<NextStep> = order
        .iter()
        .take(3)
        .map(|(_, r)| NextStep::new("context", vec![("target", st(r.candidate.target.clone()))]))
        .collect();
    let mut evidence = vec![EvidenceSource::new("rule", 1.0)];
    for (_, r) in &order {
        evidence.push(EvidenceSource::new("scope", r.candidate.confidence));
    }
    Ok((
        Packet {
            title: format!("radar {view} by goal: {goal}"),
            sections,
            evidence,
            caveats,
            next,
            data: obj(vec![
                ("view", st(view)),
                (
                    "goal",
                    obj(vec![
                        ("text", st(goal)),
                        ("words", strs(&g.words)),
                        ("truncated", Value::Bool(g.truncated)),
                        ("queries", num(g.queries)),
                        ("limit", num(limit)),
                    ]),
                ),
                (
                    "ranked",
                    Value::Array(
                        order
                            .iter()
                            .enumerate()
                            .map(|(now, (fixed, r))| ranked_js(Some((now + 1, fixed + 1)), r))
                            .collect(),
                    ),
                ),
                ("rankedTotal", num(g.ranked.len())),
                (
                    "unreached",
                    Value::Array(
                        g.unreached
                            .iter()
                            .take(limit)
                            .map(|r| ranked_js(None, r))
                            .collect(),
                    ),
                ),
                ("unreachedTotal", num(g.unreached.len())),
                (
                    "incidental",
                    Value::Array(
                        g.incidental
                            .iter()
                            .take(limit)
                            .map(|r| ranked_js(None, r))
                            .collect(),
                    ),
                ),
                ("incidentalTotal", num(g.incidental.len())),
                ("unmatched", num(g.unmatched)),
                ("expected", num(expected)),
                ("omissions", strs(omissions)),
            ]),
        },
        failed,
    ))
}
// ---------------------------------------------------------------- ask

/// Design-review candidates of one change (review::change_radar): base (--base, else the merge-base with origin/main
/// or main, else HEAD~1) against head (--head, else the working tree), under scope. Offline and read-only: the
/// candidates are hypotheses with their facts, lines, project context and uncertainty, never findings, and no gate
/// or exit code depends on them. With System-1 consent (CLI --system1 only) each candidate not marked expected is
/// asked its check's question, in bounded batches with a verdict cached per candidate. The second value counts the
/// candidates whose System-1 request failed.
pub fn radar_change(
    session: &Session,
    base_ref: Option<&str>,
    head_ref: Option<&str>,
    scope: &str,
    system1: Option<&System1>,
) -> Result<(Packet, usize)> {
    use crate::blast::git::{commits, revision_label};
    use crate::decide::ask::{change_files, change_id, judge_changes};
    use crate::review::change_radar::{ChangeCandidate, Check, Inputs, change_radar};
    let ws = &session.workspace;
    let scope = normalize_scope(scope);
    let base = resolve_base(session, base_ref)?;
    let head = head_revision(session, head_ref)?;
    let change = analyze_change(&session.change_context(), &base, &head, false)?;
    let (log, total) = commits(&change.repo, &base, &head, CHANGE_COMMITS)?;
    let moved = &change.renames;
    let tests = ws.config.tests();
    let settings = &ws.config.radar.change;
    let report = change_radar(&Inputs {
        change: &change,
        head: change.head(&session.store),
        settings,
        is_test: &|f| tests.why(f).is_some(),
        scope: &|f| in_scope(f, &scope),
    })?;
    let range = format!(
        "{}..{}",
        short_rev(&base),
        short_rev(&revision_label(&head))
    );
    let source = SourceView::new(ws, &session.store);
    let judged: HashMap<String, Judgement> = match system1 {
        None => HashMap::new(),
        Some(s) => {
            let asked: Vec<&ChangeCandidate> = report
                .candidates
                .iter()
                .filter(|c| c.expected.is_none())
                .collect();
            let subjects: Vec<&str> = log.iter().take(5).map(|(_, x)| x.as_str()).collect();
            let described = format!(
                "{range}, {total} commit(s){}",
                if subjects.is_empty() {
                    String::new()
                } else {
                    format!(": {}", subjects.join("; "))
                }
            );
            let concealer = Concealer::new(session)?;
            concealer.learn(
                &[Revision::Commit(base.clone()), head.clone()],
                &change_files(&asked),
            )?;
            judge_changes(
                &asked,
                &described,
                head == Revision::Worktree,
                s,
                &concealer,
                &source,
            )?
        }
    };
    let line = |c: &ChangeCandidate| {
        let mut s = format!("{}: {}", c.target, c.subject);
        if !c.facts.is_empty() {
            let facts: Vec<String> = c.facts.iter().map(|(k, v)| format!("{k} {v}")).collect();
            s.push_str(&format!(" ({})", facts.join(", ")));
        }
        if let Some(note) = &c.expected {
            s.push_str(&format!("; expected: {note}"));
        } else if !c.uncertainty.is_empty() {
            s.push_str(&format!("; {}", c.uncertainty.join("; ")));
        }
        s.push_str(&format!("\n  status: {}", c.status().name()));
        for e in &c.evidence {
            s.push_str(&format!("\n  {e}"));
        }
        for x in &c.context {
            s.push_str(&format!("\n  context: {x}"));
        }
        if let Some(j) = judged.get(&change_id(c)) {
            s.push_str(&format!("\n  {}", j.line()));
        }
        s
    };
    let mut summary = vec![format!(
        "{range}: {total} commit(s), {} changed file(s), {} renamed",
        change.diffs.len(),
        moved.len()
    )];
    summary.extend(
        log.iter()
            .map(|(sha, subject)| format!("{} {subject}", &sha[..12.min(sha.len())])),
    );
    if total > log.len() {
        summary.push(format!(
            "... {} older commit(s) not listed",
            total - log.len()
        ));
    }
    summary.extend(moved.iter().map(|(a, b)| format!("renamed {a} -> {b}")));
    let mut sections = vec![Section {
        title: "Change".into(),
        lines: summary,
        priority: 1,
        essential: false,
        citations: Vec::new(),
        claim: None,
        ..Section::default()
    }];
    let open: Vec<&ChangeCandidate> = report
        .candidates
        .iter()
        .filter(|c| c.expected.is_none())
        .collect();
    for check in Check::ALL {
        let mine: Vec<String> = open
            .iter()
            .copied()
            .filter(|c| c.check == check)
            .map(line)
            .collect();
        if !mine.is_empty() {
            sections.push(Section {
                title: format!("{} ({})", check.name(), mine.len()),
                lines: mine,
                priority: 3,
                essential: true,
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            });
        }
    }
    if open.is_empty() {
        sections.push(Section {
            title: "Candidates (0)".into(),
            lines: vec!["none: no check matched the change".into()],
            priority: 3,
            essential: true,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
    }
    let expected: Vec<String> = report
        .candidates
        .iter()
        .filter(|c| c.expected.is_some())
        .map(|c| format!("{} {}", c.check.name(), line(c)))
        .collect();
    if !expected.is_empty() {
        sections.push(Section::new(
            format!("Expected ({})", expected.len()),
            expected,
        ));
    }
    if !report.omissions.is_empty() {
        sections.push(Section::new("Omissions", report.omissions.clone()));
    }
    let mut caveats = vec![
        STATIC_CAVEAT.to_string(),
        "change radar lists design-review hypotheses with the facts they rest on, not defects: skim check findings, gates and exit codes do not use them".into(),
        "candidates come from the net change base..head, not each commit: a state added and removed inside the range is not seen; commit subjects are context only (radar change --base <c>~1 --head <c> reviews one commit)".into(),
        BASE_CAVEAT.into(),
    ];
    if settings.stage.is_none() {
        caveats.push("radar.change.stage is not set in .skim-rules.yaml (prelaunch or published): whether released consumers need a compatibility path is unknown".into());
    }
    if let Some(s) = system1 {
        let count = |status: &str| judged.values().filter(|j| j.status() == status).count();
        caveats.push(format!(
            "System-1 {} at {}{}: {} answered, {} cached, {} planned, {} skipped, {} failed; verdicts are advice beside the static claim and change no candidate or gate",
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
    let candidate_js = |c: &ChangeCandidate| {
        let mut facts = Object::new();
        for (k, v) in &c.facts {
            facts.insert(k.to_string(), Value::Number(*v as f64));
        }
        obj(vec![
            ("check", st(c.check.name())),
            ("target", st(c.target.clone())),
            ("subject", st(c.subject.clone())),
            ("facts", Value::Object(facts)),
            ("evidence", strs(&c.evidence)),
            ("context", strs(&c.context)),
            ("status", st(c.status().name())),
            ("uncertainty", strs(&c.uncertainty)),
            (
                "expected",
                c.expected.clone().map_or(Value::Null, Value::String),
            ),
            (
                "decision",
                judged
                    .get(&change_id(c))
                    .map_or(Value::Null, Judgement::to_js),
            ),
        ])
    };
    let next: Vec<NextStep> = open
        .iter()
        .filter(|c| c.member.is_some())
        .take(3)
        .map(|c| NextStep::new("context", vec![("target", st(c.target.clone()))]))
        .collect();
    let failed = judged.values().filter(|j| j.status() == "failed").count();
    let listed = Value::Array(
        log.iter()
            .map(|(sha, subject)| {
                obj(vec![
                    ("sha", st(sha.clone())),
                    ("subject", st(subject.clone())),
                ])
            })
            .collect(),
    );
    let renamed = Value::Array(
        moved
            .iter()
            .map(|(a, b)| obj(vec![("from", st(a.clone())), ("to", st(b.clone()))]))
            .collect(),
    );
    Ok((
        packet(
            format!("radar change {range}: {} candidate(s)", open.len()),
            sections,
            vec![EvidenceSource::new("git", 1.0), ast()],
            caveats,
            next,
            obj(vec![
                ("view", st("change")),
                ("base", st(base.clone())),
                ("head", st(revision_label(&head))),
                (
                    "stage",
                    settings.stage.clone().map_or(Value::Null, Value::String),
                ),
                (
                    "commits",
                    obj(vec![("total", num(total)), ("listed", listed)]),
                ),
                ("renames", renamed),
                (
                    "candidates",
                    Value::Array(report.candidates.iter().map(candidate_js).collect()),
                ),
                ("omissions", strs(&report.omissions)),
            ]),
        ),
        failed,
    ))
}

/// Asks System-1 the questions about each target (a symbol or a line span of an indexed file), one request per target
/// carrying every question. Identical requests are sent once. Every file must be unchanged since it was indexed, before
/// sending and when the answer arrives; the caps are checked before anything is sent. A dry run shows each request
/// body and its estimated tokens and sends nothing. Each request succeeds or fails on its own; the second value counts
/// the failures. Answers are not cached: the same question asked again is asked again.
pub fn ask(
    session: &Session,
    s: &System1,
    targets: &[String],
    questions: &[Question],
) -> Result<(Packet, usize)> {
    let ws = &session.workspace;
    let source = SourceView::new(ws, &session.store);
    let mut requests: Vec<crate::decide::ask::Request> = Vec::new();
    for t in targets {
        let r = target_request(&session.store, ws, &source, t, questions, s)?;
        unchanged(&session.store, ws, &r.files).map_err(crate::error::Error::Other)?;
        if !requests.iter().any(|x| x.input_hash == r.input_hash) {
            requests.push(r);
        }
    }
    let refs: Vec<&crate::decide::ask::Request> = requests.iter().collect();
    within_caps(s, &refs).map_err(crate::error::Error::Other)?;
    let tokens: usize = requests.iter().map(|r| r.tokens).sum();
    let mut sections = Vec::new();
    let mut failed = 0;
    let mut results = Vec::new();
    let provenance = |r: &crate::decide::ask::Request| {
        obj(vec![
            ("source", st("decision")),
            ("provider", st(s.provider.name())),
            ("model", st(s.model.clone())),
            ("endpoint", st(s.url())),
            ("inputHash", st(r.input_hash.clone())),
            ("files", strs(&r.files)),
        ])
    };
    if s.dry_run {
        for r in &requests {
            sections.push(Section::new(
                format!("{} (dry run: about {} input tokens)", r.subject, r.tokens),
                vec![format!("POST {}", s.url()), r.body.clone()],
            ));
            let Value::Object(mut o) = r.to_js() else {
                unreachable!("a request is an object")
            };
            o.insert("status".into(), st("planned"));
            results.push(Value::Object(o));
        }
    } else {
        let replies = crate::decide::ask::send(s, &refs);
        for (r, reply) in requests.iter().zip(replies) {
            let reply = reply.and_then(|x| unchanged(&session.store, ws, &r.files).map(|_| x));
            let mut o = Object::new();
            o.insert("subject".into(), st(r.subject.clone()));
            o.insert("provenance".into(), provenance(r));
            match reply {
                Ok(reply) => {
                    let mut lines = Vec::new();
                    let mut answers = Vec::new();
                    for (q, a) in r.questions.iter().zip(&reply.answers) {
                        let (text, js) = match a {
                            Answer::Predicate(p) => (
                                format!("P(yes)={}", js::to_fixed(*p, 2)),
                                obj(vec![
                                    ("type", st("predicate")),
                                    ("probability", Value::Number(*p)),
                                ]),
                            ),
                            Answer::Choice {
                                choice,
                                confidence,
                                probabilities,
                            } => (
                                format!(
                                    "{choice} (confidence {}; {})",
                                    js::to_fixed(*confidence, 2),
                                    probabilities
                                        .iter()
                                        .map(|(o, p)| format!("{o} {}", js::to_fixed(*p, 2)))
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                ),
                                obj(vec![
                                    ("type", st("choice")),
                                    ("choice", st(choice.clone())),
                                    ("confidence", Value::Number(*confidence)),
                                    (
                                        "probabilities",
                                        Value::Array(
                                            probabilities
                                                .iter()
                                                .map(|(o, p)| {
                                                    obj(vec![
                                                        ("value", st(o.clone())),
                                                        ("probability", Value::Number(*p)),
                                                    ])
                                                })
                                                .collect(),
                                        ),
                                    ),
                                ]),
                            ),
                            Answer::Refusal => {
                                ("refused".to_string(), obj(vec![("type", st("refusal"))]))
                            }
                        };
                        let instructions = match q {
                            Question::Predicate { instructions, .. }
                            | Question::Choice { instructions, .. } => instructions,
                        };
                        lines.push(format!("{}: {instructions} -> {text}", q.name()));
                        let Value::Object(mut a) = js else {
                            unreachable!("an answer is an object")
                        };
                        a.insert("name".into(), st(q.name()));
                        answers.push(Value::Object(a));
                    }
                    lines.push(format!(
                        "by {} at {}; input {}",
                        s.label(),
                        s.url(),
                        reply
                            .input_tokens
                            .map_or("tokens not reported".to_string(), |t| format!("{t} tokens"))
                    ));
                    o.insert("status".into(), st("answered"));
                    o.insert("answers".into(), Value::Array(answers));
                    o.insert(
                        "inputTokens".into(),
                        reply
                            .input_tokens
                            .map_or(Value::Null, |t| Value::Number(t as f64)),
                    );
                    sections.push(Section::new(r.subject.clone(), lines));
                }
                Err(e) => {
                    failed += 1;
                    o.insert("status".into(), st("failed"));
                    o.insert("reason".into(), st(e.clone()));
                    sections.push(Section::new(format!("{} (failed)", r.subject), vec![e]));
                }
            }
            results.push(Value::Object(o));
        }
    }
    let caveats = vec![
        format!(
            "System-1 {} at {}: {} request(s), about {tokens} input tokens{}",
            s.label(),
            s.url(),
            requests.len(),
            if s.dry_run { "; dry run: nothing was sent" } else { "" }
        ),
        "answers are probabilities from a decision model over the quoted source, not analysis facts; recognized secret values were redacted before sending".into(),
        "advice only: skim states no confidence, support or completeness for freeform questions, and a failed or planned request is no answer".into(),
    ];
    Ok((
        Packet {
            title: format!(
                "ask: {} question(s) about {} target(s){}",
                questions.len(),
                requests.len(),
                if failed > 0 {
                    format!(", {failed} failed")
                } else {
                    String::new()
                }
            ),
            sections,
            evidence: vec![],
            caveats,
            next: vec![],
            data: obj(vec![
                ("provider", st(s.provider.name())),
                ("model", st(s.model.clone())),
                ("endpoint", st(s.url())),
                ("dryRun", Value::Bool(s.dry_run)),
                ("tokens", num(tokens)),
                ("results", Value::Array(results)),
            ]),
        },
        failed,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_section_lists_twenty_lines_and_counts_the_rest() {
        let lines = |n: usize| (0..n).map(|i| i.to_string()).collect::<Vec<_>>();
        assert_eq!(bounded(vec![]), ["none"]);
        assert_eq!(bounded(lines(20)), lines(20));
        let mut cut = lines(20);
        cut.push("and 5 more".into());
        assert_eq!(bounded(lines(25)), cut);
    }
}
