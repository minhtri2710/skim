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
use crate::rules::rule::rule_family;
use crate::scan::audit::vuln_findings;
use crate::scan::conceal::Concealer;
use crate::scan::run::scan_findings;
use crate::slice::graph::CallGraph;
use crate::slice::source::SourceView;
use crate::store::{Store, StoreError};
use crate::workspace::Workspace;
use skim_core::model::FindingFact;

/// Which rule phases to evaluate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckPhases {
    pub arch: bool,
    pub packages: bool,
    pub unused: bool,
    pub idempotency: bool,
    pub taint: bool,
    pub patterns: bool,
    pub scan: bool,
    pub vuln: bool,
    pub services: bool,
}

impl CheckPhases {
    pub const ALL: Self = Self {
        arch: true,
        packages: true,
        unused: true,
        idempotency: true,
        taint: true,
        patterns: true,
        scan: true,
        vuln: true,
        services: true,
    };

    pub const NONE: Self = Self {
        arch: false,
        packages: false,
        unused: false,
        idempotency: false,
        taint: false,
        patterns: false,
        scan: false,
        vuln: false,
        services: false,
    };

    pub const VULN: Self = Self {
        vuln: true,
        ..Self::NONE
    };

    pub fn is_all(self) -> bool {
        self == Self::ALL
    }

    pub fn is_empty(self) -> bool {
        self == Self::NONE
    }

    /// The single phase that produces findings of `rule_id` (full id or family), or `None` for unknown ids.
    pub fn for_rule(rule_id: &str) -> Option<Self> {
        let family = rule_family(rule_id).ok()?.id;
        Some(match family {
            "forbidden" | "no-circular" | "layers" | "allowed" | "reachable" => Self {
                arch: true,
                ..Self::NONE
            },
            "deprecated" | "undeclared" | "dev-in-prod" | "types" => Self {
                packages: true,
                ..Self::NONE
            },
            "unused" => Self {
                unused: true,
                ..Self::NONE
            },
            "idempotency" => Self {
                idempotency: true,
                ..Self::NONE
            },
            "taint" => Self {
                taint: true,
                ..Self::NONE
            },
            "pattern" => Self {
                patterns: true,
                ..Self::NONE
            },
            "secrets" | "iac" => Self {
                scan: true,
                ..Self::NONE
            },
            "vuln" => Self::VULN,
            "shared-database"
            | "unowned-service"
            | "deprecated-api"
            | "unmatched-route-call"
            | "orphan-topic"
            | "openapi-drift"
            | "service-boundary" => Self {
                services: true,
                ..Self::NONE
            },
            _ => return None,
        })
    }
}

/// Evaluates only the selected rule phases without mutating the `findings` table in `store`.
/// Use `run_checks` when evaluating all phases and persisting the full snapshot to SQLite.
pub fn run_check_phases(
    ws: &Workspace,
    store: &Store,
    cache_root: &str,
    graph: &CallGraph,
    phases: CheckPhases,
    beside: Option<&Store>,
) -> Result<Vec<FindingFact>, String> {
    if phases.is_empty() {
        return Ok(Vec::new());
    }
    let config = &ws.config;
    let source = SourceView::new(ws, store);
    // unused and the package rules only read the index: with a file-backed index they run beside the other phases
    // on their own connections, and their findings join in the same order
    let unused_reader = if phases.unused {
        store.reader().map_err(|e| e.to_string())?
    } else {
        None
    };
    let packages_reader = if phases.packages {
        store.reader().map_err(|e| e.to_string())?
    } else {
        None
    };
    let (unused_result, packages_result, rest) = std::thread::scope(|scope| {
        let unused = unused_reader.map(|s| scope.spawn(move || unused_findings(ws, &s, config)));
        let packages =
            packages_reader.map(|s| scope.spawn(move || package_findings(&s, ws, config)));
        let rest = run_rest(ws, store, cache_root, graph, &source, phases, beside);
        (
            unused.map(|h| h.join().expect("unused phase")),
            packages.map(|h| h.join().expect("packages phase")),
            rest,
        )
    });
    let (taint, idempotency, patterns, arch, scan, vuln, services) = rest?;
    let unused = if phases.unused {
        match unused_result {
            Some(r) => r?,
            None => unused_findings(ws, store, config)?,
        }
    } else {
        Vec::new()
    };
    let packages = if phases.packages {
        match packages_result {
            Some(r) => r?,
            None => package_findings(store, ws, config)?,
        }
    } else {
        Vec::new()
    };
    let mut findings: Vec<FindingFact> = Vec::new();
    findings.extend(arch);
    findings.extend(packages);
    findings.extend(unused);
    findings.extend(idempotency);
    findings.extend(taint);
    findings.extend(patterns);
    findings.extend(scan);
    findings.extend(vuln);
    findings.extend(services);
    if !findings.is_empty() {
        let concealer = Concealer::over(ws, store)?;
        for f in &mut findings {
            concealer.finding(f)?;
        }
    }
    Ok(findings)
}

/// Evaluates every rule on the current index and replaces the stored findings in one transaction. Vulnerability
/// findings come from the OSV cache under cache_root (the workspace's own .skim; skim audit fills it), never the
/// network. graph is the call graph of the store's current facts (a session passes the one it keeps). beside: the index
/// of another revision, whose results are taken where they are the same (see taint_findings).
pub fn run_checks(
    ws: &Workspace,
    store: &Store,
    cache_root: &str,
    graph: &CallGraph,
    beside: Option<&Store>,
) -> Result<Vec<FindingFact>, String> {
    let findings = run_check_phases(ws, store, cache_root, graph, CheckPhases::ALL, beside)?;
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

type Rest = (
    Vec<FindingFact>,
    Vec<FindingFact>,
    Vec<FindingFact>,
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
    phases: CheckPhases,
    beside: Option<&Store>,
) -> Result<Rest, String> {
    let config = &ws.config;
    let taint = if phases.taint {
        taint_findings(ws, store, source, config, beside)?.findings
    } else {
        Vec::new()
    };
    let idempotency = if phases.idempotency {
        idempotency_findings(graph, source, config)?
    } else {
        Vec::new()
    };
    let patterns = if phases.patterns {
        pattern_findings(ws, store, source, config)?.findings
    } else {
        Vec::new()
    };
    // the rules that read statements through the compiler are done: free its programs before the rest run
    source.release();
    let mut arch: Vec<FindingFact> = Vec::new();
    if phases.arch {
        arch.extend(forbidden_findings(store, config)?);
        arch.extend(layer_findings(store, config)?);
        arch.extend(cycle_findings(store, config)?);
        arch.extend(allowed_findings(store, config)?);
        arch.extend(reachable_findings(store, config)?);
    }
    let scan = if phases.scan {
        scan_findings(ws, store)?.findings
    } else {
        Vec::new()
    };
    let vuln = if phases.vuln {
        vuln_findings(ws, store, graph, cache_root)?
    } else {
        Vec::new()
    };
    let services = if phases.services {
        service_findings(ws, store, config)?
    } else {
        Vec::new()
    };
    Ok((taint, idempotency, patterns, arch, scan, vuln, services))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::rule::RULES;
    use crate::tmpdir::TmpDir;

    #[test]
    fn for_rule_covers_every_rule_family() {
        for family in RULES {
            let p = CheckPhases::for_rule(family.id)
                .unwrap_or_else(|| panic!("missing phase mapping for family {}", family.id));
            let count = usize::from(p.arch)
                + usize::from(p.packages)
                + usize::from(p.unused)
                + usize::from(p.idempotency)
                + usize::from(p.taint)
                + usize::from(p.patterns)
                + usize::from(p.scan)
                + usize::from(p.vuln)
                + usize::from(p.services);
            assert_eq!(
                count, 1,
                "family {} should map to exactly 1 phase",
                family.id
            );
        }
        assert_eq!(
            CheckPhases::for_rule("forbidden:ui-to-db"),
            Some(CheckPhases {
                arch: true,
                ..CheckPhases::NONE
            })
        );
        assert_eq!(
            CheckPhases::for_rule("vuln:GHSA-1234"),
            Some(CheckPhases::VULN)
        );
        assert_eq!(CheckPhases::for_rule("does-not-exist"), None);
    }

    #[test]
    fn run_check_phases_subset_does_not_overwrite_stored_findings() {
        let tmp = TmpDir::canonical("check-phases");
        std::fs::write(
            tmp.join("tsconfig.json"),
            r#"{"compilerOptions":{"types":[]}}"#,
        )
        .unwrap();
        std::fs::write(tmp.join("a.ts"), "export const unusedExport = 1;\n").unwrap();
        let ws = crate::workspace::load_workspace(tmp.to_str().unwrap()).unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
        let graph = CallGraph::new(&store);

        // Full run populates the store.
        let full = run_checks(&ws, &store, &ws.root, &graph, None).unwrap();
        assert!(!full.is_empty(), "expected at least one unused finding");
        assert_eq!(store.list_findings().unwrap().len(), full.len());

        // Running only the vuln phase returns no vuln findings and leaves stored findings intact.
        let only_vuln =
            run_check_phases(&ws, &store, &ws.root, &graph, CheckPhases::VULN, None).unwrap();
        assert!(only_vuln.is_empty());
        assert_eq!(store.list_findings().unwrap().len(), full.len());

        // Running only the unused phase returns the unused findings.
        let only_unused = run_check_phases(
            &ws,
            &store,
            &ws.root,
            &graph,
            CheckPhases {
                unused: true,
                ..CheckPhases::NONE
            },
            None,
        )
        .unwrap();
        assert!(only_unused.iter().all(|f| f.rule_id.starts_with("unused:")));
        assert!(!only_unused.is_empty());
    }
}
