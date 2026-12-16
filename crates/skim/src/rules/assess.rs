//! Owner, risk and triage of findings, for routing and prioritizing (src/rules/assess.ts).

use std::collections::HashMap;

use super::owners::{Owner, Owners};
use super::taint::symbol_at;
use super::triage::{TriageEntry, load_triage, triage_map};
use crate::decide::decide::{CurrentVerdict, current_verdict};
use crate::js::{self, Value};
use crate::model::{FindingFact, SymbolFact};
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::source::SourceView;
use crate::store::Store;
use crate::workspace::Workspace;

/// A finding with what routing and prioritizing need; none of it is part of the finding id.
#[derive(Clone, Debug)]
pub struct AssessedFinding {
    pub finding: FindingFact,
    pub verdict: Option<CurrentVerdict>,
    pub owner: Option<Owner>,
    /// 0-100: severity weight x reachability x confidence.
    pub risk: i64,
    pub reachable: bool,
    pub triage: Option<TriageEntry>,
}

const UNREACHED: f64 = 0.5;

fn severity_weight(severity: &str) -> f64 {
    match severity {
        "error" => 1.0,
        "warning" => 0.6,
        _ => 0.3,
    }
}

fn se(e: impl ToString) -> String {
    e.to_string()
}

fn confidence_at(v: &Value, path: &[&str]) -> f64 {
    let mut cur = Some(v);
    for k in path {
        cur = cur.and_then(Value::as_object).and_then(|o| o.get(k));
    }
    cur.and_then(Value::as_f64).unwrap_or(1.0)
}

/// Lowest provenance confidence named in the evidence (the finding's own and its effect's); 1 when none is.
fn evidence_confidence(f: &FindingFact) -> f64 {
    1f64.min(confidence_at(&f.evidence, &["provenance", "confidence"]))
        .min(confidence_at(
            &f.evidence,
            &["effect", "provenance", "confidence"],
        ))
}

pub struct AssessContext<'a, 'w> {
    pub ws: &'a Workspace,
    pub store: &'a Store,
    pub graph: &'a CallGraph<'a>,
    pub source: &'a SourceView<'w>,
    pub decision_enabled: bool,
}

/// Owner, risk and triage for each finding, sorted by risk (highest first), then id. Reachable: the evidence says so
/// (vulnerabilities), or the backward slice from the innermost symbol at the finding reaches an entry point.
/// Confidence is P(real) of a current decision verdict when there is one.
pub fn assess(
    findings: &[FindingFact],
    ctx: &AssessContext,
) -> Result<Vec<AssessedFinding>, String> {
    let owners = Owners::new(ctx.ws)?;
    owners.prefetch(
        &findings
            .iter()
            .map(|f| f.location.file.as_str())
            .collect::<Vec<_>>(),
    );
    let triage = triage_map(load_triage(&ctx.ws.root)?);
    let mut symbols: HashMap<String, Vec<SymbolFact>> = HashMap::new();
    let mut reachable_from: HashMap<String, bool> = HashMap::new();
    let is_entry = |id: &str| -> Result<bool, crate::error::Error> {
        Ok(!ctx.graph.entry_points_of(id)?.is_empty())
    };
    let mut out = Vec::new();
    for f in findings {
        let stated = f
            .evidence
            .as_object()
            .and_then(|o| o.get("reachability"))
            .and_then(Value::as_str);
        let reach = if let Some(s) = stated {
            s == "reachable"
        } else {
            if !symbols.contains_key(&f.location.file) {
                symbols.insert(
                    f.location.file.clone(),
                    ctx.store.list_symbols(Some(&f.location.file)).map_err(se)?,
                );
            }
            match symbol_at(&symbols[&f.location.file], f.location.start_line) {
                None => false,
                Some(s) => {
                    if !reachable_from.contains_key(&s.id) {
                        let reached = ctx
                            .graph
                            .traverse(
                                &s.id,
                                Direction::Callers,
                                DEFAULT_DEPTH,
                                Some(&is_entry),
                                false,
                            )
                            .map_err(se)?;
                        let mut any = false;
                        for r in &reached {
                            if is_entry(&r.id).map_err(se)? {
                                any = true;
                                break;
                            }
                        }
                        reachable_from.insert(s.id.clone(), any);
                    }
                    reachable_from[&s.id]
                }
            }
        };
        let verdict = if ctx.decision_enabled {
            current_verdict(f, ctx.store, ctx.ws, ctx.source).map_err(se)?
        } else {
            None
        };
        let confidence = match &verdict {
            Some(v) if !v.stale => v.verdict.probability,
            _ => evidence_confidence(f),
        };
        let risk = js::math_round(
            100.0
                * severity_weight(&f.severity)
                * (if reach { 1.0 } else { UNREACHED })
                * confidence,
        ) as i64;
        out.push(AssessedFinding {
            finding: f.clone(),
            verdict,
            owner: owners.of(&f.location.file)?,
            risk,
            reachable: reach,
            triage: triage.get(&f.id).cloned(),
        });
    }
    out.sort_by(|a, b| {
        b.risk
            .cmp(&a.risk)
            .then_with(|| js::cmp_utf16(&a.finding.id, &b.finding.id))
    });
    Ok(out)
}
