//! Architecture drift of a change, as advice: never a finding, never an exit code (src/review/drift.ts).

use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;

use crate::error::Result;
use crate::git::{Repo, try_git};
use crate::link::services::service_of;
use crate::rules::imports::import_edges;
use crate::store::Store;
use skim_core::js::{self, Value};
use skim_core::output::packet::obj;

/// Commits of history read for co-change evidence, and the largest commit counted (bulk changes say nothing).
const COMMITS: usize = 300;
const FILES_PER_COMMIT: usize = 30;
const MIN_SHARED: usize = 3;
const MIN_SHARE: f64 = 0.5;
const MAX_PER_FILE: usize = 3;
/// Hotspots and concentration name at most this many files each.
const DRIFT_LIMIT: usize = 10;
/// A file reaching this many importers, imported files or kinds of side effect is a concentration point.
const CONCENTRATION_DEPENDENTS: usize = 15;
const CONCENTRATION_IMPORTS: usize = 15;
const CONCENTRATION_EFFECT_KINDS: usize = 3;

pub struct ServiceDependency {
    pub from: String,
    pub to: String,
    pub change: &'static str,
    /// Import edges carrying it at head (added) or at base (removed).
    pub imports: usize,
    pub example: String,
}

pub struct Hotspot {
    pub file: String,
    pub dependents_before: usize,
    pub dependents_after: usize,
}

pub struct Concentration {
    pub file: String,
    /// What crossed its threshold with this change.
    pub reasons: Vec<String>,
}

pub struct CoChange {
    pub file: String,
    /// A file that changed together with it in history but not in this change.
    pub partner: String,
    /// Commits touching both, of the commits touching file.
    pub shared: usize,
    pub of: usize,
}

pub struct ArchitectureDrift {
    pub service_dependencies: Vec<ServiceDependency>,
    pub hotspots: Vec<Hotspot>,
    pub concentration: Vec<Concentration>,
    pub co_change: Vec<CoChange>,
    /// What the drift could not see: no git history, a shallow clone, the history bound.
    pub limits: Vec<String>,
}

impl ArchitectureDrift {
    pub fn to_js(&self) -> Value {
        let n = |x: usize| Value::Number(x as f64);
        let s = |x: &str| Value::str(x);
        obj(vec![
            (
                "serviceDependencies",
                Value::Array(
                    self.service_dependencies
                        .iter()
                        .map(|d| {
                            obj(vec![
                                ("from", s(&d.from)),
                                ("to", s(&d.to)),
                                ("change", s(d.change)),
                                ("imports", n(d.imports)),
                                ("example", s(&d.example)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "hotspots",
                Value::Array(
                    self.hotspots
                        .iter()
                        .map(|h| {
                            obj(vec![
                                ("file", s(&h.file)),
                                ("dependentsBefore", n(h.dependents_before)),
                                ("dependentsAfter", n(h.dependents_after)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "concentration",
                Value::Array(
                    self.concentration
                        .iter()
                        .map(|c| {
                            obj(vec![
                                ("file", s(&c.file)),
                                (
                                    "reasons",
                                    Value::Array(c.reasons.iter().map(|r| s(r)).collect()),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "coChange",
                Value::Array(
                    self.co_change
                        .iter()
                        .map(|c| {
                            obj(vec![
                                ("file", s(&c.file)),
                                ("partner", s(&c.partner)),
                                ("shared", n(c.shared)),
                                ("of", n(c.of)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "limits",
                Value::Array(self.limits.iter().map(|l| s(l)).collect()),
            ),
        ])
    }
}

struct FileMetrics {
    dependents: HashMap<String, usize>,
    imports: HashMap<String, usize>,
    effect_kinds: HashMap<String, usize>,
    /// (from service, to service) -> import count and the smallest example.
    services: IndexMap<(String, String), (usize, String)>,
}

fn metrics(store: &Store) -> Result<FileMetrics> {
    let edges: Vec<_> = import_edges(&store.list_edges(Some("imports"))?)
        .into_iter()
        .filter(|e| e.to_file.as_ref().is_some_and(|t| *t != e.from))
        .collect();
    let mut pairs: IndexMap<(String, String), ()> = IndexMap::new();
    for e in &edges {
        pairs.insert((e.from.clone(), e.to_file.clone().expect("a file")), ());
    }
    let mut dependents: HashMap<String, usize> = HashMap::new();
    let mut imports: HashMap<String, usize> = HashMap::new();
    for (from, to) in pairs.keys() {
        *dependents.entry(to.clone()).or_default() += 1;
        *imports.entry(from.clone()).or_default() += 1;
    }
    let mut kinds: HashMap<String, HashSet<String>> = HashMap::new();
    for e in store.list_effects()? {
        kinds
            .entry(e.provenance.file.clone())
            .or_default()
            .insert(e.kind.clone());
    }
    let services = store.list_services()?;
    let mut across: IndexMap<(String, String), (usize, String)> = IndexMap::new();
    if services.len() > 1 {
        for e in &edges {
            let to_file = e.to_file.as_ref().expect("a file");
            let from = service_of(&services, &e.from)?.name.clone();
            let to = service_of(&services, to_file)?.name.clone();
            if from == to {
                continue;
            }
            let example = format!("{}:{} -> {}", e.from, e.edge.provenance.start_line, to_file);
            let cur = across.get(&(from.clone(), to.clone()));
            let best = match cur {
                Some((_, c)) if js::cmp_utf16(&example, c).is_ge() => c.clone(),
                _ => example,
            };
            let n = cur.map_or(0, |c| c.0) + 1;
            across.insert((from, to), (n, best));
        }
    }
    Ok(FileMetrics {
        dependents,
        imports,
        effect_kinds: kinds.into_iter().map(|(f, s)| (f, s.len())).collect(),
        services: across,
    })
}

/// Commits of the history before base touching each file, and the commits shared by two files, over at most COMMITS
/// commits; commits touching more files than FILES_PER_COMMIT are skipped.
fn co_changes(
    repo: &Repo,
    base: &str,
    to_logical: &dyn Fn(&str) -> Option<String>,
    changed: &HashSet<String>,
    limits: &mut Vec<String>,
) -> Result<Vec<CoChange>> {
    if try_git(&repo.top, &["rev-parse", "--is-shallow-repository"])?.as_deref() == Some("true") {
        limits.push("co-change: the clone is shallow, so the history is cut short".into());
    }
    let count = format!("-n{COMMITS}");
    let Some(log) = try_git(
        &repo.top,
        &[
            "-c",
            "core.quotepath=off",
            "log",
            "--no-merges",
            "--no-renames",
            &count,
            "--name-only",
            "--format=%x00",
            base,
        ],
    )?
    else {
        limits.push("co-change: no git history could be read".into());
        return Ok(vec![]);
    };
    let commits: Vec<Vec<String>> = log
        .split('\0')
        .map(|c| {
            let mut seen: IndexMap<String, ()> = IndexMap::new();
            for l in c.split('\n').map(js::trim).filter(|l| !l.is_empty()) {
                if let Some(f) = to_logical(l) {
                    seen.insert(f, ());
                }
            }
            seen.into_keys().collect::<Vec<_>>()
        })
        .filter(|files| !files.is_empty())
        .collect();
    if commits.len() == COMMITS {
        limits.push(format!(
            "co-change: only the last {COMMITS} commits before the base are read"
        ));
    }
    let mut touches: HashMap<&str, usize> = HashMap::new();
    let mut together: HashMap<&str, HashMap<&str, usize>> = HashMap::new();
    let mut skipped = 0;
    for files in &commits {
        if files.len() > FILES_PER_COMMIT {
            skipped += 1;
            continue;
        }
        for f in files {
            if !changed.contains(f) {
                continue;
            }
            *touches.entry(f).or_default() += 1;
            let m = together.entry(f).or_default();
            for g in files {
                if g != f {
                    *m.entry(g).or_default() += 1;
                }
            }
        }
    }
    if skipped > 0 {
        limits.push(format!("co-change: {skipped} commit(s) touching more than {FILES_PER_COMMIT} files are not counted"));
    }
    let mut out = Vec::new();
    let mut sorted: Vec<&String> = changed.iter().collect();
    sorted.sort_by(|a, b| js::cmp_utf16(a, b));
    for file in sorted {
        let of = touches.get(file.as_str()).copied().unwrap_or(0);
        let mut partners: Vec<(&str, usize)> = together
            .get(file.as_str())
            .map(|m| m.iter().map(|(g, n)| (*g, *n)).collect())
            .unwrap_or_default();
        partners.retain(|(g, n)| {
            !changed.contains(*g) && *n >= MIN_SHARED && *n as f64 / of as f64 >= MIN_SHARE
        });
        partners.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| js::cmp_utf16(a.0, b.0)));
        for (partner, shared) in partners.into_iter().take(MAX_PER_FILE) {
            out.push(CoChange {
                file: file.clone(),
                partner: partner.to_string(),
                shared,
                of,
            });
        }
    }
    Ok(out)
}

/// Where to read co-change history: the repository, the base revision and the path mapping.
pub struct CoChangeSource<'a> {
    pub repo: &'a Repo,
    pub base: &'a str,
    pub to_logical: &'a dyn Fn(&str) -> Option<String>,
}

/// Architecture drift of a change, as advice (never a finding, never an exit code): cross-service import dependencies
/// added or removed, files whose importers grew, files the change makes a concentration point (many importers, many
/// imports, several kinds of side effect), and files that usually change with the changed ones but not this time.
/// Every metric counts distinct files from the stores; co-change reads a bounded history before base.
pub fn architecture_drift(
    base_store: &Store,
    head_store: &Store,
    changed: &[String],
    co: Option<CoChangeSource>,
) -> Result<ArchitectureDrift> {
    let before = metrics(base_store)?;
    let after = metrics(head_store)?;
    let mut service_dependencies: Vec<ServiceDependency> = Vec::new();
    for (k, v) in &after.services {
        if !before.services.contains_key(k) {
            service_dependencies.push(ServiceDependency {
                from: k.0.clone(),
                to: k.1.clone(),
                change: "added",
                imports: v.0,
                example: v.1.clone(),
            });
        }
    }
    for (k, v) in &before.services {
        if !after.services.contains_key(k) {
            service_dependencies.push(ServiceDependency {
                from: k.0.clone(),
                to: k.1.clone(),
                change: "removed",
                imports: v.0,
                example: v.1.clone(),
            });
        }
    }
    service_dependencies
        .sort_by(|a, b| js::cmp_utf16(&a.from, &b.from).then_with(|| js::cmp_utf16(&a.to, &b.to)));
    let mut hotspots: Vec<Hotspot> = after
        .dependents
        .iter()
        .map(|(file, n)| Hotspot {
            file: file.clone(),
            dependents_before: before.dependents.get(file).copied().unwrap_or(0),
            dependents_after: *n,
        })
        .filter(|h| h.dependents_after > h.dependents_before)
        .collect();
    hotspots.sort_by(|a, b| {
        let grew = |h: &Hotspot| h.dependents_after as i64 - h.dependents_before as i64;
        grew(b)
            .cmp(&grew(a))
            .then_with(|| b.dependents_after.cmp(&a.dependents_after))
            .then_with(|| js::cmp_utf16(&a.file, &b.file))
    });
    hotspots.truncate(DRIFT_LIMIT);
    let mut concentration: Vec<Concentration> = Vec::new();
    let mut files: Vec<String> = after
        .dependents
        .keys()
        .chain(after.imports.keys())
        .chain(after.effect_kinds.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut files);
    for file in files {
        let mut reasons = Vec::new();
        let mut crossed =
            |a: &HashMap<String, usize>, b: &HashMap<String, usize>, limit: usize, what: &str| {
                let (a, b) = (
                    a.get(&file).copied().unwrap_or(0),
                    b.get(&file).copied().unwrap_or(0),
                );
                if a >= limit && b < limit {
                    reasons.push(format!("{what} {b} -> {a}"));
                }
            };
        crossed(
            &after.dependents,
            &before.dependents,
            CONCENTRATION_DEPENDENTS,
            "importers",
        );
        crossed(
            &after.imports,
            &before.imports,
            CONCENTRATION_IMPORTS,
            "imported files",
        );
        crossed(
            &after.effect_kinds,
            &before.effect_kinds,
            CONCENTRATION_EFFECT_KINDS,
            "kinds of side effect",
        );
        if !reasons.is_empty() {
            concentration.push(Concentration { file, reasons });
        }
    }
    let mut limits = Vec::new();
    let co_change = match co {
        None => vec![],
        Some(c) => co_changes(
            c.repo,
            c.base,
            c.to_logical,
            &changed.iter().cloned().collect(),
            &mut limits,
        )?,
    };
    concentration.truncate(DRIFT_LIMIT);
    Ok(ArchitectureDrift {
        service_dependencies,
        hotspots,
        concentration,
        co_change,
        limits,
    })
}
