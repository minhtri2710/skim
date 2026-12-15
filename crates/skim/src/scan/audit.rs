//! Vulnerability findings from the OSV cache and the audit run that fills it (src/scan/audit.ts). Only run_audit
//! uses the network, and only the audit command calls it.

use std::collections::{BTreeSet, HashSet};

use super::lockfiles::{Ecosystem, LockedPackage, is_lockfile, parse_lockfile};
use super::osv::{self, Level, OsvCache, OsvStats, PackageQuery, fixed_versions, severity_of};
use crate::js::{self, Value};
use crate::model::{FindingFact, Location, finding_id};
use crate::nav::files::{read_text, workspace_files};
use crate::rules::imports::import_edges;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::slice::DEFAULT_DEPTH;
use crate::store::Store;
use crate::workspace::Workspace;

/// reachable: a project module imports the package and code in that module is reached from an entry point;
/// imported: imported, but no entry point reaches the importing modules; not-imported: no project module imports
/// it by that name (a transitive dependency, or an import name that differs from the package name).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reachability {
    Reachable,
    Imported,
    NotImported,
}

impl Reachability {
    pub fn as_str(self) -> &'static str {
        match self {
            Reachability::Reachable => "reachable",
            Reachability::Imported => "imported",
            Reachability::NotImported => "not-imported",
        }
    }
}

fn severity(level: Level) -> &'static str {
    match level {
        Level::Critical | Level::High => "error",
        Level::Moderate => "warning",
        Level::Low | Level::Unknown => "note",
    }
}

/// Pinned packages of every discovered lockfile, sorted by file and line.
pub fn locked_packages(ws: &Workspace) -> Result<Vec<LockedPackage>, String> {
    let mut out = Vec::new();
    for file in workspace_files(ws)?.into_iter().filter(|f| is_lockfile(f)) {
        if let Some(text) = read_text(ws, &file) {
            out.extend(parse_lockfile(&file, &text)?);
        }
    }
    Ok(out)
}

/// Whether an import name is the package: npm exact, crates with _ for -, PyPI/RubyGems normalized, Go by module prefix.
fn import_matches(ecosystem: Ecosystem, name: &str, imported: &str) -> bool {
    let norm = |s: &str| crate::re!(r"[-_.]+", "g").replace_all(&js::to_lower(s), "_");
    match ecosystem {
        Ecosystem::Npm => imported == name,
        Ecosystem::Go => imported == name || imported.starts_with(&format!("{name}/")),
        Ecosystem::Crates => imported == name.replace('-', "_"),
        Ecosystem::PyPi | Ecosystem::RubyGems => {
            let first = crate::re!(r"[./]")
                .split(imported)
                .into_iter()
                .next()
                .flatten()
                .unwrap_or_default();
            norm(&first) == norm(name)
        }
    }
}

/// Files with code reached from any entry point (the entry points' own files included).
fn reached_files(graph: &CallGraph) -> Result<HashSet<String>, String> {
    let mut out = HashSet::new();
    for e in graph.all_entry_points().map_err(|e| e.to_string())? {
        for r in graph
            .traverse(&e.symbol_id, Direction::Callees, DEFAULT_DEPTH, None, false)
            .map_err(|e| e.to_string())?
        {
            // JS r.id.slice(0, r.id.indexOf("#")): without a "#", all but the last character
            let end =
                r.id.find('#')
                    .unwrap_or_else(|| r.id.char_indices().last().map_or(0, |(i, _)| i));
            out.insert(r.id[..end].to_string());
        }
    }
    Ok(out)
}

struct Reach {
    state: Reachability,
    importers: Vec<String>,
}

fn reachability(
    imports: &[crate::rules::imports::ImportEdge],
    pkg: &LockedPackage,
    graph: &CallGraph,
    reached: &mut Option<HashSet<String>>,
) -> Result<Reach, String> {
    let importers: BTreeSet<&str> = imports
        .iter()
        .filter(|e| {
            e.to_package
                .as_deref()
                .is_some_and(|p| import_matches(pkg.ecosystem, &pkg.name, p))
        })
        .map(|e| e.from.as_str())
        .collect();
    let mut importers: Vec<String> = importers.into_iter().map(str::to_string).collect();
    js::sort_strings(&mut importers);
    if importers.is_empty() {
        return Ok(Reach {
            state: Reachability::NotImported,
            importers,
        });
    }
    if reached.is_none() {
        *reached = Some(reached_files(graph)?);
    }
    let files = reached.as_ref().unwrap();
    let state = if importers.iter().any(|f| files.contains(f)) {
        Reachability::Reachable
    } else {
        Reachability::Imported
    };
    Ok(Reach { state, importers })
}

fn obj(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(
        fields
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    )
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(k))
}

fn opt_str(v: &Value, k: &str) -> Value {
    get(v, k)
        .and_then(Value::as_str)
        .map_or(Value::Null, Value::str)
}

/// Vulnerability findings from the OSV cache only (no network): every locked package with a cached query result,
/// one finding per OSV id, with severity, fixed versions and reachability. Packages without a cached result are
/// reported by audit's caveat, not guessed.
pub fn vuln_findings(
    ws: &Workspace,
    store: &Store,
    graph: &CallGraph,
    cache_root: &str,
) -> Result<Vec<FindingFact>, String> {
    let cache = OsvCache::new(cache_root);
    let imports = import_edges(
        &store
            .list_edges(Some("imports"))
            .map_err(|e| e.to_string())?,
    );
    let mut reached: Option<HashSet<String>> = None;
    let mut out = Vec::new();
    for pkg in locked_packages(ws)? {
        let query = PackageQuery {
            ecosystem: pkg.ecosystem,
            name: pkg.name.clone(),
            version: pkg.version.clone(),
        };
        let Some(result) = cache.query(&query) else {
            continue;
        };
        if result.ids.is_empty() {
            continue;
        }
        let reach = reachability(&imports, &pkg, graph, &mut reached)?;
        for id in &result.ids {
            let Some(record) = cache.vuln(id) else {
                continue;
            };
            let v = &record.vuln;
            let sev = severity_of(v);
            let fixed = fixed_versions(v, &query);
            let rule_id = format!("vuln:{id}");
            let location = Location {
                file: pkg.file.clone(),
                start_line: pkg.line,
                end_line: pkg.line,
            };
            let where_ = match reach.state {
                Reachability::Reachable => format!(
                    "reachable: imported by {}, which entry points reach",
                    reach.importers.join(", ")
                ),
                Reachability::Imported => format!(
                    "imported by {}, not reached from an entry point",
                    reach.importers.join(", ")
                ),
                Reachability::NotImported => {
                    "not imported by project code (transitive or differently named)".to_string()
                }
            };
            let summary = get(v, "summary")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(id);
            let fix = if fixed.is_empty() {
                "no fixed version".to_string()
            } else {
                format!("fixed in {}", fixed.join(", "))
            };
            let ver = format!("{}:{}@{}", pkg.ecosystem.osv_name(), pkg.name, pkg.version);
            out.push(FindingFact {
                id: finding_id(&rule_id, &location, &[ver]),
                rule_id,
                severity: severity(sev.level).into(),
                message: format!(
                    "{} {} ({}): {summary} [{}]; {fix}; {where_}",
                    pkg.name,
                    pkg.version,
                    pkg.ecosystem.osv_name(),
                    sev.level.as_str()
                ),
                location,
                evidence: obj(vec![
                    (
                        "package",
                        obj(vec![
                            ("ecosystem", Value::str(pkg.ecosystem.osv_name())),
                            ("name", Value::str(pkg.name.clone())),
                            ("version", Value::str(pkg.version.clone())),
                        ]),
                    ),
                    (
                        "osv",
                        obj(vec![
                            ("id", Value::str(id.clone())),
                            (
                                "aliases",
                                get(v, "aliases").cloned().unwrap_or(Value::Array(vec![])),
                            ),
                            ("summary", opt_str(v, "summary")),
                            ("modified", opt_str(v, "modified")),
                            (
                                "url",
                                Value::str(format!("https://osv.dev/vulnerability/{id}")),
                            ),
                        ]),
                    ),
                    (
                        "severity",
                        obj(vec![
                            ("level", Value::str(sev.level.as_str())),
                            ("source", Value::str(sev.source.clone())),
                        ]),
                    ),
                    ("fixed", strs(&fixed)),
                    ("reachability", Value::str(reach.state.as_str())),
                    ("importers", strs(&reach.importers)),
                    ("fetchedAt", Value::str(result.fetched_at.clone())),
                    (
                        "provenance",
                        obj(vec![
                            ("source", Value::str("scan")),
                            ("confidence", Value::Number(1.0)),
                            ("detail", Value::str("OSV")),
                        ]),
                    ),
                ]),
            });
        }
    }
    Ok(out)
}

pub struct AuditRun {
    pub packages: Vec<LockedPackage>,
    pub stats: OsvStats,
    /// Oldest fetch time of the query results used.
    pub oldest_fetch: Option<String>,
}

/// Queries OSV for every locked package (cache first unless refresh) and caches every vulnerability record.
pub fn run_audit(ws: &Workspace, refresh: bool) -> Result<AuditRun, String> {
    let packages = locked_packages(ws)?;
    let cache = OsvCache::new(&ws.root);
    let mut stats = OsvStats::default();
    let base = osv::base_url();
    let queries: Vec<PackageQuery> = packages
        .iter()
        .map(|p| PackageQuery {
            ecosystem: p.ecosystem,
            name: p.name.clone(),
            version: p.version.clone(),
        })
        .collect();
    let results = osv::query_packages(&base, &cache, &queries, refresh, &mut stats)?;
    let ids: Vec<String> = results.iter().flat_map(|r| r.ids.clone()).collect();
    osv::fetch_vulns(&base, &cache, &ids, refresh, &mut stats)?;
    let mut times: Vec<String> = results.iter().map(|r| r.fetched_at.clone()).collect();
    js::sort_strings(&mut times);
    Ok(AuditRun {
        packages,
        stats,
        oldest_fetch: times.into_iter().next(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::testserver::serve;

    fn project(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("skim-audit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("package-lock.json"), "{\n  \"packages\": {\n    \"node_modules/left-pad\": {\"version\": \"1.0.0\"},\n    \"node_modules/clean\": {\"version\": \"2.0.0\"}\n  }\n}\n").unwrap();
        std::fs::write(d.join("package.json"), "{\"name\":\"p\"}\n").unwrap();
        std::fs::write(
            d.join("tsconfig.json"),
            "{\"compilerOptions\":{\"strict\":true}}\n",
        )
        .unwrap();
        std::fs::write(d.join("src/main.ts"), "import leftPad from \"left-pad\";\nexport function main(): string { return leftPad(\"x\"); }\n").unwrap();
        std::fs::canonicalize(&d).unwrap()
    }

    #[test]
    fn audit_fills_the_cache_and_findings_come_from_it_offline() {
        let mock = serve(|method, path, body| {
            match (method, path) {
            ("POST", "/v1/querybatch") => {
                let parsed = js::parse_json(body).unwrap();
                let rows: Vec<&str> = get(&parsed, "queries")
                    .and_then(Value::as_array)
                    .unwrap()
                    .iter()
                    .map(|q| if get(get(q, "package").unwrap(), "name").and_then(Value::as_str) == Some("left-pad") { r#"{"vulns":[{"id":"GHSA-pad"}]}"# } else { "{}" })
                    .collect();
                (200, format!(r#"{{"results":[{}]}}"#, rows.join(",")))
            }
            ("GET", "/v1/vulns/GHSA-pad") => (200, r#"{"id":"GHSA-pad","summary":"pads badly","database_specific":{"severity":"HIGH"},"affected":[{"package":{"ecosystem":"npm","name":"left-pad"},"ranges":[{"type":"SEMVER","events":[{"fixed":"1.0.1"}]}]}]}"#.to_string()),
            _ => (404, "no".into()),
        }
        });
        let root = project("flow");
        let ws = crate::workspace::load_workspace(root.to_str().unwrap()).unwrap();
        let store = crate::store::open_database(":memory:").unwrap();
        crate::index::index_workspace(&ws, &store, &crate::index::frontend::Native).unwrap();
        let graph = CallGraph::new(&store);
        // nothing cached yet: no findings, no network
        assert!(
            vuln_findings(&ws, &store, &graph, &ws.root)
                .unwrap()
                .is_empty()
        );
        let packages = locked_packages(&ws).unwrap();
        assert_eq!(
            packages.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["clean", "left-pad"]
        );
        let cache = OsvCache::new(&ws.root);
        let mut stats = OsvStats::default();
        let queries: Vec<PackageQuery> = packages
            .iter()
            .map(|p| PackageQuery {
                ecosystem: p.ecosystem,
                name: p.name.clone(),
                version: p.version.clone(),
            })
            .collect();
        let results = osv::query_packages(&mock.url, &cache, &queries, false, &mut stats).unwrap();
        osv::fetch_vulns(
            &mock.url,
            &cache,
            &results
                .iter()
                .flat_map(|r| r.ids.clone())
                .collect::<Vec<_>>(),
            false,
            &mut stats,
        )
        .unwrap();
        assert_eq!((stats.batch_requests, stats.vuln_requests), (1, 1));
        let findings = vuln_findings(&ws, &store, &graph, &ws.root).unwrap();
        assert_eq!(findings.len(), 1);
        let f = &findings[0];
        assert_eq!(
            (
                f.rule_id.as_str(),
                f.severity.as_str(),
                f.location.file.as_str(),
                f.location.start_line
            ),
            ("vuln:GHSA-pad", "error", "package-lock.json", 3)
        );
        assert_eq!(
            f.message,
            "left-pad 1.0.0 (npm): pads badly [high]; fixed in 1.0.1; imported by src/main.ts, not reached from an entry point"
        );
        assert_eq!(
            get(&f.evidence, "reachability").and_then(Value::as_str),
            Some("imported")
        );
        let _ = std::fs::remove_dir_all(root);
    }
}
