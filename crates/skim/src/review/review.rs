//! One evidence packet for a change under review (src/review/review.ts).

use crate::blast::git::{Revision, path_map, rev_parse, untracked_files};
use crate::error::{Error, Result};
use crate::nav::outline::outline;
use crate::ops::{
    BASE_CAVEAT, Session, blast_next, blast_sections, num, resolve_base, short_rev,
    signature_lines, st,
};
use crate::review::change::analyze_change;
use crate::review::drift::ArchitectureDrift;
use crate::slice::target::line_target;
use skim_core::js::Value;
use skim_core::model::FindingFact;
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

/// worktree: staged and unstaged changes and untracked files against HEAD; staged: the git index against HEAD;
/// branch: the working tree against the merge-base.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReviewMode {
    Worktree,
    Staged,
    Branch,
}

impl ReviewMode {
    pub fn parse(s: &str) -> Option<ReviewMode> {
        match s {
            "worktree" => Some(ReviewMode::Worktree),
            "staged" => Some(ReviewMode::Staged),
            "branch" => Some(ReviewMode::Branch),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ReviewMode::Worktree => "worktree",
            ReviewMode::Staged => "staged",
            ReviewMode::Branch => "branch",
        }
    }
}

const UNTRACKED_OUTLINE_LINES: usize = 30;

/// The drift as one advice section, or none when nothing drifted.
fn drift_section(d: &ArchitectureDrift) -> Vec<Section> {
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    let mut lines: Vec<String> = Vec::new();
    lines.extend(d.service_dependencies.iter().map(|s| {
        format!(
            "service dependency {}: {} -> {} ({} import{}, e.g. {})",
            s.change,
            s.from,
            s.to,
            s.imports,
            plural(s.imports),
            s.example
        )
    }));
    lines.extend(d.hotspots.iter().map(|h| {
        format!(
            "importers grew: {} {} -> {}",
            h.file, h.dependents_before, h.dependents_after
        )
    }));
    lines.extend(
        d.concentration
            .iter()
            .map(|c| format!("concentration: {} ({})", c.file, c.reasons.join(", "))),
    );
    lines.extend(d.co_change.iter().map(|c| {
        format!(
            "usually changes with {} but not changed: {} ({} of {} commits)",
            c.file, c.partner, c.shared, c.of
        )
    }));
    if lines.is_empty() {
        return vec![];
    }
    lines.extend(d.limits.iter().map(|l| format!("limit: {l}")));
    vec![Section {
        title: "Architecture drift (advice, not findings)".into(),
        lines,
        priority: 2,
        essential: false,
        citations: Vec::new(),
        claim: None,
        ..Section::default()
    }]
}

fn finding_line(f: &FindingFact) -> String {
    format!(
        "{} {} {}: {}",
        f.severity,
        f.rule_id,
        line_target(
            &f.location.file,
            f.location.start_line,
            f.location.start_line
        ),
        f.message
    )
}

pub struct ReviewResult {
    pub packet: Packet,
    pub exit_code: i32,
}

/// One evidence packet for a change under review: what changed, how far it reaches, and which findings it adds or removes.
pub fn review(session: &Session, mode: ReviewMode) -> Result<ReviewResult> {
    let base = if mode == ReviewMode::Branch {
        resolve_base(session, None)?
    } else {
        rev_parse(&session.root, "HEAD")?
    };
    let head = if mode == ReviewMode::Staged {
        Revision::Staged
    } else {
        Revision::Worktree
    };
    let change = analyze_change(&session.change_context(), &base, &head, true)?;
    let report = &change.report;
    let findings = &change.findings;
    let untracked = if head == Revision::Worktree {
        untracked_files(&change.repo, &path_map(&session.workspace, &change.repo))?
    } else {
        vec![]
    };
    let graph = crate::slice::graph::CallGraph::new(&session.store);
    let ctx = crate::nav::context::NavContext::new(&session.store, &session.workspace, &graph);
    let mut outlines: Vec<(String, Vec<String>)> = Vec::new();
    for file in &untracked {
        match outline(&ctx, file) {
            Ok(p) => outlines.push((
                file.clone(),
                p.sections
                    .iter()
                    .flat_map(|s| s.lines.iter().cloned())
                    .take(UNTRACKED_OUTLINE_LINES)
                    .collect(),
            )),
            Err(Error::Target(m)) => outlines.push((file.clone(), vec![m])),
            Err(e) => return Err(e),
        }
    }
    let drift = change
        .drift
        .as_ref()
        .expect("a review analyzes findings and drift");
    let mut summary = vec![
        format!(
            "{}: {} source files, {} symbols changed, {} entry points changed",
            report.classification.name(),
            report.changed_files.len(),
            report.symbols.len(),
            report.entry_points.len()
        ),
        format!("affected tests: {}", report.tests.len()),
        format!(
            "findings: {} introduced, {} resolved{}",
            findings.introduced.len(),
            findings.resolved.len(),
            if findings.moved > 0 {
                format!(", {} moved with the code", findings.moved)
            } else {
                String::new()
            }
        ),
    ];
    if !untracked.is_empty() {
        summary.push(format!("untracked: {} files", untracked.len()));
    }
    let mut sections = vec![Section {
        title: "Summary".into(),
        lines: summary,
        priority: 5,
        essential: false,
        citations: Vec::new(),
        claim: None,
        ..Section::default()
    }];
    let mut blast = blast_sections(report).into_iter().skip(1);
    sections.extend(blast.next());
    if !findings.introduced.is_empty() {
        sections.push(Section {
            title: format!("Introduced findings ({})", findings.introduced.len()),
            lines: findings.introduced.iter().map(finding_line).collect(),
            priority: 4,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
    }
    if !findings.resolved.is_empty() {
        sections.push(Section {
            title: format!("Resolved findings ({})", findings.resolved.len()),
            lines: findings.resolved.iter().map(finding_line).collect(),
            priority: 1,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
    }
    sections.push(Section {
        title: format!("Changed symbols ({})", report.symbols.len()),
        priority: 3,
        essential: false,
        lines: if report.symbols.is_empty() {
            vec!["no symbol changed".into()]
        } else {
            report
                .symbols
                .iter()
                .flat_map(|c| {
                    std::iter::once(format!(
                        "{} {} {} [{}{}] {}",
                        c.classification.name(),
                        c.change,
                        c.target,
                        c.kind,
                        if c.exported { ", exported" } else { "" },
                        c.lines
                    ))
                    .chain(
                        signature_lines(&c.signature, true)
                            .into_iter()
                            .map(|l| format!("  {l}")),
                    )
                })
                .collect()
        },
        citations: Vec::new(),
        claim: None,
        ..Section::default()
    });
    sections.extend(drift_section(drift));
    for (file, lines) in &outlines {
        sections.push(Section {
            title: format!("Untracked {file}"),
            lines: lines.clone(),
            priority: 2,
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        });
    }
    sections.extend(blast);
    let mut next: Vec<NextStep> = findings
        .introduced
        .iter()
        .take(2)
        .map(|f| {
            NextStep::new(
                "context",
                vec![(
                    "target",
                    st(line_target(
                        &f.location.file,
                        f.location.start_line,
                        f.location.start_line,
                    )),
                )],
            )
        })
        .collect();
    next.extend(blast_next(report));
    let data = obj(vec![
        ("mode", st(mode.name())),
        ("base", st(base.clone())),
        ("head", st(report.head.clone())),
        ("classification", st(report.classification.name())),
        ("changedFiles", crate::ops::strs(&report.changed_files)),
        ("lost", report.lost.to_js()),
        (
            "untracked",
            Value::Array(
                outlines
                    .iter()
                    .map(|(f, l)| {
                        obj(vec![
                            ("file", st(f.clone())),
                            ("outline", crate::ops::strs(l)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "symbols",
            report
                .to_js()
                .as_object()
                .and_then(|o| o.get("symbols"))
                .cloned()
                .unwrap_or(Value::Null),
        ),
        (
            "tests",
            report
                .to_js()
                .as_object()
                .and_then(|o| o.get("tests"))
                .cloned()
                .unwrap_or(Value::Null),
        ),
        (
            "findings",
            obj(vec![
                (
                    "introduced",
                    Value::Array(findings.introduced.iter().map(FindingFact::to_js).collect()),
                ),
                (
                    "resolved",
                    Value::Array(findings.resolved.iter().map(FindingFact::to_js).collect()),
                ),
                ("moved", num(findings.moved)),
            ]),
        ),
        ("drift", drift.to_js()),
    ]);
    let title = format!(
        "review of {} against {}: {}",
        match mode {
            ReviewMode::Staged => "staged changes",
            ReviewMode::Branch => "the branch",
            ReviewMode::Worktree => "the working tree",
        },
        short_rev(&base),
        report.classification.name()
    );
    let packet = Packet {
        title,
        sections,
        evidence: vec![
            EvidenceSource::new("git", 1.0),
            EvidenceSource::new("rule", 1.0),
            EvidenceSource::new("ast", 1.0),
        ],
        caveats: vec![STATIC_CAVEAT.into(), BASE_CAVEAT.into()],
        next,
        data,
    };
    Ok(ReviewResult {
        exit_code: change_exit_code(report.classification.exit_code(), &findings.introduced),
        packet,
    })
}

/// Exit code of a review or ci run: the blast code, raised to 1 when the change introduces an error finding.
pub fn change_exit_code(blast_code: i32, introduced: &[FindingFact]) -> i32 {
    blast_code.max(if introduced.iter().any(|f| f.severity == "error") {
        1
    } else {
        0
    })
}

#[allow(dead_code)]
const _: &str = BASE_CAVEAT;
