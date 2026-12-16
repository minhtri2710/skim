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
    // unused and the package rules only read the index: with a file-backed index they run beside the other phases
    // on their own connections, and their findings join in the same order
    let unused_reader = store.reader().map_err(|e| e.to_string())?;
    let packages_reader = store.reader().map_err(|e| e.to_string())?;
    let (unused_result, packages_result, rest) = std::thread::scope(|scope| {
        let unused = unused_reader.map(|s| scope.spawn(move || unused_findings(ws, &s, config)));
        let packages =
            packages_reader.map(|s| scope.spawn(move || package_findings(&s, ws, config)));
        let rest = run_rest(ws, store, cache_root, graph, &source);
        (
            unused.map(|h| h.join().expect("unused phase")),
            packages.map(|h| h.join().expect("packages phase")),
            rest,
        )
    });
    let (taint, idempotency, patterns, arch, scan, vuln, services) = rest?;
    let unused = match unused_result {
        Some(r) => r?,
        None => unused_findings(ws, store, config)?,
    };
    let packages = match packages_result {
        Some(r) => r?,
        None => package_findings(store, ws, config)?,
    };
    let mut findings: Vec<FindingFact> = Vec::new();
    findings.extend(arch);
    findings.extend(packages);
    findings.extend(unused);
    findings.extend(idempotency);
    findings.extend(taint.findings);
    findings.extend(patterns.findings);
    findings.extend(scan);
    findings.extend(vuln);
    findings.extend(services);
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

use crate::rules::cache::PhaseFindings;

type Rest = (
    PhaseFindings<FindingFact>,
    Vec<FindingFact>,
    PhaseFindings<FindingFact>,
    Vec<FindingFact>,
    Vec<FindingFact>,
    Vec<FindingFact>,
    Vec<FindingFact>,
);

/// The phases that share the main connection, the compiler and the call graph.
fn run_rest(
    ws: &Workspace,
    store: &Store,
    cache_root: &str,
    graph: &CallGraph,
    source: &SourceView,
) -> Result<Rest, String> {
    let config = &ws.config;
    let taint = taint_findings(ws, store, source, config)?;
    let idempotency = idempotency_findings(graph, source, config)?;
    let patterns = pattern_findings(ws, store, source, config)?;
    // the rules that read statements through the compiler are done: free its programs before the rest run
    source.release();
    let mut arch: Vec<FindingFact> = Vec::new();
    arch.extend(forbidden_findings(store, config)?);
    arch.extend(layer_findings(store, config)?);
    arch.extend(cycle_findings(store, config)?);
    arch.extend(allowed_findings(store, config)?);
    arch.extend(reachable_findings(store, config)?);
    let scan = scan_findings(ws, store)?.findings;
    let vuln = vuln_findings(ws, store, graph, cache_root)?;
    let services = service_findings(ws, store, config)?;
    Ok((taint, idempotency, patterns, arch, scan, vuln, services))
}
