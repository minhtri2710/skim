//! Evaluates every rule on the current index (src/rules/check.ts).

use super::arch::{
    allowed_findings, cycle_findings, forbidden_findings, layer_findings, reachable_findings,
};
use super::idempotency::idempotency_findings;
use super::packages::package_findings;
use super::pattern::pattern_findings;
use super::services::service_findings;
use super::taint::taint_findings;
use super::unused::unused_findings;
use crate::model::FindingFact;
use crate::scan::audit::vuln_findings;
use crate::scan::run::scan_findings;
use crate::slice::graph::CallGraph;
use crate::slice::source::SourceView;
use crate::store::{Store, StoreError};
use crate::workspace::Workspace;

/// Evaluates every rule on the current index and replaces the stored findings in one transaction. Vulnerability
/// findings come from the OSV cache under cache_root (the workspace's own .skim; skim audit fills it), never the
/// network. graph is the call graph of the store's current facts (a session passes the one it keeps).
pub fn run_checks(
    ws: &Workspace,
    store: &Store,
    cache_root: &str,
    graph: &CallGraph,
) -> Result<Vec<FindingFact>, String> {
    let config = &ws.config;
    let source = SourceView::new(ws);
    let taint = taint_findings(ws, store, &source, config)?;
    let idempotency = idempotency_findings(graph, &source, config)?;
    let patterns = pattern_findings(ws, store, &source, config)?;
    // the rules that read statements through the compiler are done: free its programs before the rest run
    source.release();
    let mut findings: Vec<FindingFact> = Vec::new();
    findings.extend(forbidden_findings(store, config)?);
    findings.extend(layer_findings(store, config)?);
    findings.extend(cycle_findings(store, config)?);
    findings.extend(allowed_findings(store, config)?);
    findings.extend(reachable_findings(store, config)?);
    findings.extend(package_findings(store, ws, config)?);
    findings.extend(unused_findings(ws, store, config)?);
    findings.extend(idempotency);
    findings.extend(taint.findings);
    findings.extend(patterns.findings);
    findings.extend(scan_findings(ws, store)?.findings);
    findings.extend(vuln_findings(ws, store, graph, cache_root)?);
    findings.extend(service_findings(ws, store, config)?);
    store
        .transaction(|| -> Result<(), StoreError> {
            store.delete_all_findings()?;
            for f in &findings {
                store.upsert_finding(f)?;
            }
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    store.list_findings().map_err(|e| e.to_string())
}
