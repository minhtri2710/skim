//! Blast radius of a change: symbols, entry points, service links and tests a diff affects (src/blast/blast.ts).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use super::git::{FileDiff, LineRange};
use crate::error::Result;
use crate::link::services::service_of;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::target::{display_target, line_target};
use crate::store::Store;
use skim_core::js::{self, Value};
use skim_core::model::{EdgeFact, EffectFact, EntryPointFact, RouteFact, SymbolFact, route_key};
use skim_core::output::packet::obj;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    Safe,
    Watch,
    Breaking,
}

impl Classification {
    pub fn name(self) -> &'static str {
        match self {
            Classification::Safe => "SAFE",
            Classification::Watch => "WATCH",
            Classification::Breaking => "BREAKING",
        }
    }

    fn rank(self) -> i32 {
        self as i32
    }

    pub fn exit_code(self) -> i32 {
        self.rank()
    }
}

fn worse(a: Classification, b: Classification) -> Classification {
    if a.rank() >= b.rank() { a } else { b }
}

const REACH_DEPTH: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct EffectSummary {
    pub kind: String,
    pub operation: String,
    pub target: String,
    pub idempotent: bool,
}

impl EffectSummary {
    fn to_js(&self) -> Value {
        obj(vec![
            ("kind", Value::str(self.kind.clone())),
            ("operation", Value::str(self.operation.clone())),
            ("target", Value::str(self.target.clone())),
            ("idempotent", Value::Bool(self.idempotent)),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct ReachingEntry {
    pub target: String,
    pub detail: String,
    pub retryable: bool,
    pub path: Vec<String>,
    pub confidence: f64,
}

#[derive(Clone, Debug)]
pub struct ReachingTest {
    pub file: String,
    pub target: String,
    pub depth: usize,
    pub confidence: f64,
    pub path: Vec<String>,
}

pub struct SymbolChange {
    pub classification: Classification,
    pub change: &'static str,
    pub target: String,
    pub kind: String,
    pub exported: bool,
    /// Changed lines in head (or base for removed symbols), as a pasteable target.
    pub lines: String,
    pub reasons: Vec<String>,
    /// Signature in base and head; None where the symbol does not exist.
    pub signature: (Option<String>, Option<String>),
    /// Callers and readers in other files (base graph for removed symbols).
    pub external_dependents: Vec<String>,
    /// Entry points that reach this symbol, nearest first, then most confident, then by target.
    pub entry_points: Vec<ReachingEntry>,
    /// Test files whose code reaches this symbol: the nearest test symbol of each file.
    pub tests: Vec<ReachingTest>,
    pub effects_added: Vec<EffectSummary>,
    pub effects_removed: Vec<EffectSummary>,
    pub effects_transitive: Vec<EffectSummary>,
}

/// A test file the change affects: changed, added or deleted itself (depth 0), or reaching a changed symbol.
#[derive(Clone, Debug)]
pub struct AffectedTest {
    pub file: String,
    pub change: &'static str,
    /// The changed symbol it reaches, or None for a test file that changed itself.
    pub via: Option<String>,
    pub depth: usize,
    pub confidence: f64,
    /// From the test symbol to the changed symbol.
    pub path: Vec<String>,
}

pub struct EntryPointChange {
    pub classification: Classification,
    pub change: &'static str,
    pub kind: String,
    pub detail: String,
    pub target: String,
}

#[derive(Clone)]
pub struct Consumer {
    pub service: String,
    pub target: String,
    pub at: String,
}

/// A contract another service depends on, changed in a way that breaks it.
pub struct LinkChange {
    pub classification: Classification,
    pub change: &'static str,
    /// "payments POST /payments" or "topic orders.created".
    pub subject: String,
    pub reason: String,
    pub consumers: Vec<Consumer>,
}

pub struct BlastReport {
    pub base: String,
    pub head: String,
    pub classification: Classification,
    pub changed_files: Vec<String>,
    pub symbols: Vec<SymbolChange>,
    pub entry_points: Vec<EntryPointChange>,
    pub links: Vec<LinkChange>,
    /// Ranked: nearest first, then most confident, then by file.
    pub tests: Vec<AffectedTest>,
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

fn opt(s: &Option<String>) -> Value {
    s.clone().map_or(Value::Null, Value::String)
}

impl BlastReport {
    pub fn to_js(&self) -> Value {
        let effects =
            |v: &[EffectSummary]| Value::Array(v.iter().map(EffectSummary::to_js).collect());
        obj(vec![
            ("base", Value::str(self.base.clone())),
            ("head", Value::str(self.head.clone())),
            ("classification", Value::str(self.classification.name())),
            ("changedFiles", strs(&self.changed_files)),
            (
                "symbols",
                Value::Array(
                    self.symbols
                        .iter()
                        .map(|s| {
                            obj(vec![
                                ("classification", Value::str(s.classification.name())),
                                ("change", Value::str(s.change)),
                                ("target", Value::str(s.target.clone())),
                                ("kind", Value::str(s.kind.clone())),
                                ("exported", Value::Bool(s.exported)),
                                ("lines", Value::str(s.lines.clone())),
                                ("reasons", strs(&s.reasons)),
                                (
                                    "signature",
                                    obj(vec![
                                        ("before", opt(&s.signature.0)),
                                        ("after", opt(&s.signature.1)),
                                    ]),
                                ),
                                ("externalDependents", strs(&s.external_dependents)),
                                (
                                    "entryPoints",
                                    Value::Array(
                                        s.entry_points
                                            .iter()
                                            .map(|e| {
                                                obj(vec![
                                                    ("target", Value::str(e.target.clone())),
                                                    ("detail", Value::str(e.detail.clone())),
                                                    ("retryable", Value::Bool(e.retryable)),
                                                    ("path", strs(&e.path)),
                                                    ("confidence", Value::Number(e.confidence)),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
                                (
                                    "tests",
                                    Value::Array(
                                        s.tests
                                            .iter()
                                            .map(|t| {
                                                obj(vec![
                                                    ("file", Value::str(t.file.clone())),
                                                    ("target", Value::str(t.target.clone())),
                                                    ("depth", Value::Number(t.depth as f64)),
                                                    ("confidence", Value::Number(t.confidence)),
                                                    ("path", strs(&t.path)),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
                                (
                                    "effects",
                                    obj(vec![
                                        ("added", effects(&s.effects_added)),
                                        ("removed", effects(&s.effects_removed)),
                                        ("transitive", effects(&s.effects_transitive)),
                                    ]),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "entryPoints",
                Value::Array(
                    self.entry_points
                        .iter()
                        .map(|e| {
                            obj(vec![
                                ("classification", Value::str(e.classification.name())),
                                ("change", Value::str(e.change)),
                                ("kind", Value::str(e.kind.clone())),
                                ("detail", Value::str(e.detail.clone())),
                                ("target", Value::str(e.target.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "links",
                Value::Array(
                    self.links
                        .iter()
                        .map(|l| {
                            obj(vec![
                                ("classification", Value::str(l.classification.name())),
                                ("change", Value::str(l.change)),
                                ("subject", Value::str(l.subject.clone())),
                                ("reason", Value::str(l.reason.clone())),
                                (
                                    "consumers",
                                    Value::Array(
                                        l.consumers
                                            .iter()
                                            .map(|c| {
                                                obj(vec![
                                                    ("service", Value::str(c.service.clone())),
                                                    ("target", Value::str(c.target.clone())),
                                                    ("at", Value::str(c.at.clone())),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "tests",
                Value::Array(
                    self.tests
                        .iter()
                        .map(|t| {
                            obj(vec![
                                ("file", Value::str(t.file.clone())),
                                ("change", Value::str(t.change)),
                                ("via", opt(&t.via)),
                                ("depth", Value::Number(t.depth as f64)),
                                ("confidence", Value::Number(t.confidence)),
                                ("path", strs(&t.path)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

fn summary(e: &EffectFact) -> EffectSummary {
    EffectSummary {
        kind: e.kind.clone(),
        operation: e.operation.clone(),
        target: e.target.clone(),
        idempotent: e.idempotent,
    }
}

fn effect_key(e: &EffectSummary) -> String {
    format!("{}|{}|{}|{}", e.kind, e.operation, e.target, e.idempotent)
}

fn unique_effects(list: Vec<EffectSummary>) -> Vec<EffectSummary> {
    let by_key: IndexMap<String, EffectSummary> =
        list.into_iter().map(|e| (effect_key(&e), e)).collect();
    let mut keys: Vec<&String> = by_key.keys().collect();
    keys.sort_by(|a, b| js::cmp_utf16(a, b));
    keys.into_iter().map(|k| by_key[k].clone()).collect()
}

fn overlaps(s: &SymbolFact, r: &LineRange) -> Option<LineRange> {
    if r.end < s.range.start_line || r.start > s.range.end_line {
        return None;
    }
    Some(LineRange {
        start: r.start.max(s.range.start_line),
        end: r.end.min(s.range.end_line),
    })
}

fn entry_key(e: &EntryPointFact) -> String {
    format!("{}|{}", e.kind, e.detail)
}

struct Side<'a> {
    store: &'a Store,
    graph: CallGraph<'a>,
    symbols: HashMap<String, SymbolFact>,
}

fn side(store: &Store) -> Result<Side<'_>> {
    Ok(Side {
        store,
        graph: CallGraph::new(store),
        symbols: store
            .list_symbols(None)?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect(),
    })
}

/// Ranking of impact paths: nearest first, then most confident, then by the given key.
fn rank_impact(a: (usize, f64, &str), b: (usize, f64, &str)) -> Ordering {
    a.0.cmp(&b.0)
        .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal))
        .then_with(|| js::cmp_utf16(a.2, b.2))
}

fn id_prefix(id: &str) -> &str {
    match id.find('#') {
        Some(i) => &id[..i],
        None => &id[..id.len().saturating_sub(1)],
    }
}

struct BlastAnalyzer<'a> {
    base: Side<'a>,
    head: Side<'a>,
    is_test: &'a dyn Fn(&str) -> bool,
}

impl BlastAnalyzer<'_> {
    /// Symbols in other files that call, read, name as a type or import or re-export the symbol.
    fn external_dependents(&self, s: &Side, sym: &SymbolFact) -> Result<Vec<String>> {
        let mut ids: IndexMap<String, ()> = s
            .graph
            .neighbors(&sym.id, Direction::Dependents, false)?
            .into_iter()
            .map(|n| (n.id, ()))
            .collect();
        for r in s.store.refs_to(&sym.id)? {
            ids.insert(r.from_id, ());
        }
        let mut users: Vec<SymbolFact> = Vec::new();
        for id in ids.keys() {
            if let Some(d) = s.graph.symbol(id)?
                && d.file != sym.file
            {
                users.push(d);
            }
        }
        // an import or re-export stands for its file only when nothing else in that file uses the symbol
        let files: HashSet<&str> = users
            .iter()
            .filter(|d| d.kind != "module")
            .map(|d| d.file.as_str())
            .collect();
        let mut out: Vec<String> = users
            .iter()
            .filter(|d| d.kind != "module" || !files.contains(d.file.as_str()))
            .map(|d| display_target(&d.id))
            .collect();
        js::sort_strings(&mut out);
        Ok(out)
    }

    fn reaching_entry_points(&self, s: &Side, id: &str) -> Result<Vec<ReachingEntry>> {
        let is_entry = |x: &str| -> Result<bool> { Ok(!s.graph.entry_points_of(x)?.is_empty()) };
        let mut rows: Vec<(ReachingEntry, usize)> = Vec::new();
        for r in s.graph.traverse(
            id,
            Direction::Dependents,
            REACH_DEPTH,
            Some(&is_entry),
            true,
        )? {
            for e in s.graph.entry_points_of(&r.id)? {
                rows.push((
                    ReachingEntry {
                        target: display_target(&r.id),
                        detail: format!("{} {}", e.kind, e.detail),
                        retryable: e.retryable,
                        path: r.path.iter().rev().map(|p| display_target(p)).collect(),
                        confidence: r.confidence,
                    },
                    r.depth,
                ));
            }
        }
        rows.sort_by(|a, b| {
            rank_impact(
                (
                    a.1,
                    a.0.confidence,
                    &format!("{}\0{}", a.0.target, a.0.detail),
                ),
                (
                    b.1,
                    b.0.confidence,
                    &format!("{}\0{}", b.0.target, b.0.detail),
                ),
            )
        });
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// The nearest symbol of each test file that reaches the symbol, across service links.
    fn reaching_tests(&self, s: &Side, id: &str) -> Result<Vec<ReachingTest>> {
        let mut nearest: IndexMap<String, ReachingTest> = IndexMap::new();
        for r in s
            .graph
            .traverse(id, Direction::Dependents, REACH_DEPTH, None, true)?
        {
            let Some(sym) = s.graph.symbol(&r.id)? else {
                continue;
            };
            if r.id == id || !(self.is_test)(&sym.file) {
                continue;
            }
            let hit = ReachingTest {
                file: sym.file.clone(),
                target: display_target(&r.id),
                depth: r.depth,
                confidence: r.confidence,
                path: r.path.iter().rev().map(|p| display_target(p)).collect(),
            };
            let better = match nearest.get(&sym.file) {
                None => true,
                Some(best) => {
                    rank_impact(
                        (hit.depth, hit.confidence, &hit.target),
                        (best.depth, best.confidence, &best.target),
                    ) == Ordering::Less
                }
            };
            if better {
                nearest.insert(sym.file.clone(), hit);
            }
        }
        let mut out: Vec<ReachingTest> = nearest.into_values().collect();
        out.sort_by(|a, b| {
            rank_impact(
                (a.depth, a.confidence, &a.file),
                (b.depth, b.confidence, &b.file),
            )
        });
        Ok(out)
    }

    fn transitive(&self, s: &Side, id: &str) -> Result<Vec<EffectSummary>> {
        Ok(unique_effects(
            s.graph
                .transitive_effects(id, REACH_DEPTH)?
                .iter()
                .map(|t| summary(&t.effect))
                .collect(),
        ))
    }

    fn symbol_change(
        &self,
        change: &'static str,
        before: Option<&SymbolFact>,
        after: Option<&SymbolFact>,
        lines: String,
    ) -> Result<SymbolChange> {
        let sym = after.or(before).expect("a symbol");
        let s = if after.is_some() {
            &self.head
        } else {
            &self.base
        };
        let mut reasons: Vec<String> = Vec::new();
        let mut classification = Classification::Safe;
        let own = |x: &Side, f: Option<&SymbolFact>| -> Result<Vec<EffectSummary>> {
            Ok(unique_effects(match f {
                Some(f) => x.graph.effects_of(&f.id)?.iter().map(summary).collect(),
                None => vec![],
            }))
        };
        let before_fx = own(&self.base, before)?;
        let after_fx = own(&self.head, after)?;
        let before_keys: HashSet<String> = before_fx.iter().map(effect_key).collect();
        let after_keys: HashSet<String> = after_fx.iter().map(effect_key).collect();
        let added: Vec<EffectSummary> = after_fx
            .iter()
            .filter(|e| !before_keys.contains(&effect_key(e)))
            .cloned()
            .collect();
        let removed: Vec<EffectSummary> = before_fx
            .iter()
            .filter(|e| !after_keys.contains(&effect_key(e)))
            .cloned()
            .collect();
        let external = match before {
            Some(b) => self.external_dependents(&self.base, b)?,
            None => vec![],
        };
        let signature_changed =
            matches!((before, after), (Some(b), Some(a)) if b.signature != a.signature);
        let was_exported = before.is_some_and(|b| b.exported);

        if was_exported && change == "removed" && !external.is_empty() {
            classification = Classification::Breaking;
            reasons.push(format!(
                "exported symbol removed while {} symbol(s) in other files use it",
                external.len()
            ));
        }
        if was_exported && signature_changed && !external.is_empty() {
            classification = Classification::Breaking;
            reasons.push(format!(
                "exported signature changed while {} symbol(s) in other files use it",
                external.len()
            ));
        }
        if was_exported && after.is_some_and(|a| !a.exported) && !external.is_empty() {
            classification = Classification::Breaking;
            reasons.push("symbol is no longer exported while other files use it".into());
        }
        let entry_points = self.reaching_entry_points(s, &sym.id)?;
        let tests = self.reaching_tests(s, &sym.id)?;
        let transitive = self.transitive(s, &sym.id)?;
        if !entry_points.is_empty() {
            classification = worse(classification, Classification::Watch);
            reasons.push(format!(
                "reachable from {} entry point(s)",
                entry_points.len()
            ));
        }
        if !transitive.is_empty() {
            classification = worse(classification, Classification::Watch);
            reasons.push(format!(
                "performs {} side effect(s) directly or through callees",
                transitive.len()
            ));
        }
        if !added.is_empty() || !removed.is_empty() {
            classification = worse(classification, Classification::Watch);
            reasons.push(format!(
                "own effects changed (+{} -{})",
                added.len(),
                removed.len()
            ));
        }
        if reasons.is_empty() {
            reasons.push("no exported contract, entry point or side effect involved".into());
        }
        Ok(SymbolChange {
            classification,
            change,
            target: display_target(&sym.id),
            kind: sym.kind.clone(),
            exported: sym.exported,
            lines,
            reasons,
            signature: (
                before.map(|b| b.signature.clone()),
                after.map(|a| a.signature.clone()),
            ),
            external_dependents: external,
            entry_points,
            tests,
            effects_added: added,
            effects_removed: removed,
            effects_transitive: transitive,
        })
    }

    /// Innermost symbols of a file overlapping changed lines; a parent is kept only for lines its children do not cover.
    fn touched(&self, symbols: &[SymbolFact], ranges: &[LineRange]) -> IndexMap<String, String> {
        let mut out: IndexMap<String, String> = IndexMap::new();
        for r in ranges {
            let mut line = r.start;
            while line <= r.end.min(1_000_000) {
                let mut best: Option<&SymbolFact> = None;
                for s in symbols {
                    if s.range.start_line > line || s.range.end_line < line {
                        continue;
                    }
                    if best.is_none_or(|b| {
                        s.range.end_line - s.range.start_line
                            <= b.range.end_line - b.range.start_line
                    }) {
                        best = Some(s);
                    }
                }
                let Some(best) = best else { break };
                let hit = overlaps(best, r).expect("the line is inside the symbol");
                if !out.contains_key(&best.id) {
                    out.insert(best.id.clone(), line_target(&best.file, hit.start, hit.end));
                }
                line += 1;
            }
        }
        out
    }

    /// Cross-service contracts: a route other services call that is gone, whose declared contract or handler
    /// signature changed, and topic links from a publisher to a consumer in another service that no longer hold.
    fn link_changes(&self) -> Result<Vec<LinkChange>> {
        let services = self.base.store.list_services()?;
        if services.len() < 2 {
            return Ok(vec![]);
        }
        let svc = |symbol_id: &str| -> Result<String> {
            Ok(service_of(&services, id_prefix(symbol_id))?.name.clone())
        };
        let consumer = |e: &EdgeFact| -> Result<Consumer> {
            Ok(Consumer {
                service: svc(&e.from_id)?,
                target: display_target(&e.from_id),
                at: line_target(
                    &e.provenance.file,
                    e.provenance.start_line,
                    e.provenance.start_line,
                ),
            })
        };
        let group = |routes: Vec<RouteFact>| {
            let mut out: IndexMap<String, Vec<RouteFact>> = IndexMap::new();
            for r in routes {
                out.entry(route_key(&r.service, &r.method, &r.path))
                    .or_default()
                    .push(r);
            }
            out
        };
        let base_routes = group(self.base.store.list_routes()?);
        let head_routes = group(self.head.store.list_routes()?);
        let mut callers: IndexMap<String, Vec<EdgeFact>> = IndexMap::new();
        for e in self.base.store.list_edges(Some("calls-route"))? {
            callers.entry(e.to_id.clone()).or_default().push(e);
        }
        let mut out: Vec<LinkChange> = Vec::new();
        let none: Vec<RouteFact> = Vec::new();
        for (key, edges) in &callers {
            let before = base_routes.get(key).unwrap_or(&none);
            let service = before.first().map(|r| r.service.clone());
            let mut external: Vec<Consumer> = Vec::new();
            for e in edges {
                if Some(svc(&e.from_id)?) != service {
                    external.push(consumer(e)?);
                }
            }
            let Some(service) = service else { continue };
            if external.is_empty() {
                continue;
            }
            let subject = key["route:".len()..].to_string();
            let after = head_routes.get(key).unwrap_or(&none);
            let mut push = |change: &'static str, reason: String| {
                out.push(LinkChange {
                    classification: Classification::Breaking,
                    change,
                    subject: subject.clone(),
                    reason,
                    consumers: external.clone(),
                })
            };
            if after.is_empty() {
                push(
                    "route-removed",
                    format!(
                        "route no longer served or declared by {service} while {} call site(s) in other services use it",
                        external.len()
                    ),
                );
                continue;
            }
            if before.iter().any(|r| !r.handler_id.is_empty())
                && after.iter().all(|r| r.handler_id.is_empty())
            {
                let declared = after
                    .iter()
                    .map(|r| {
                        format!(
                            "declared in {}:{}",
                            r.provenance.file, r.provenance.start_line
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                push(
                    "route-removed",
                    format!(
                        "no handler serves the route any more ({declared}) while {} call site(s) in other services use it",
                        external.len()
                    ),
                );
                continue;
            }
            let hashes = |rs: &[RouteFact]| {
                let mut v: Vec<String> = rs
                    .iter()
                    .filter(|r| !r.schema_hash.is_empty())
                    .map(|r| format!("{}|{}", r.provenance.file, r.schema_hash))
                    .collect();
                js::sort_strings(&mut v);
                v.join(",")
            };
            if hashes(before) != hashes(after) {
                push("contract-changed", "declared request or response contract changed (OpenAPI parameters, request body or responses)".into());
            }
            for r in before {
                if r.handler_id.is_empty() {
                    continue;
                }
                if let (Some(a), Some(b)) = (
                    self.base.symbols.get(&r.handler_id),
                    self.head.symbols.get(&r.handler_id),
                ) && a.signature != b.signature
                {
                    push(
                        "handler-changed",
                        format!(
                            "handler {} signature changed: {} -> {}",
                            display_target(&r.handler_id),
                            a.signature,
                            b.signature
                        ),
                    );
                }
            }
        }
        let head_links: HashSet<String> = self
            .head
            .store
            .list_edges(Some("publishes-to"))?
            .into_iter()
            .map(|e| format!("{}|{}|{}", e.from_id, e.to_id, e.provenance.detail))
            .collect();
        let mut by_topic: IndexMap<String, Vec<EdgeFact>> = IndexMap::new();
        for e in self.base.store.list_edges(Some("publishes-to"))? {
            if svc(&e.from_id)? == svc(&e.to_id)?
                || head_links.contains(&format!(
                    "{}|{}|{}",
                    e.from_id, e.to_id, e.provenance.detail
                ))
            {
                continue;
            }
            by_topic
                .entry(e.provenance.detail.clone())
                .or_default()
                .push(e);
        }
        for (topic, edges) in &by_topic {
            let mut consumers: IndexMap<String, Consumer> = IndexMap::new();
            for e in edges {
                consumers.insert(e.from_id.clone(), consumer(e)?);
            }
            let lost: IndexMap<String, ()> = edges
                .iter()
                .map(|e| (display_target(&e.to_id), ()))
                .collect();
            out.push(LinkChange {
                classification: Classification::Breaking,
                change: "topic-unlinked",
                subject: format!("topic {topic}"),
                reason: format!(
                    "publisher and consumer no longer meet on {topic} (consumer {})",
                    lost.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
                consumers: consumers.into_values().collect(),
            });
        }
        out.sort_by(|a, b| {
            js::cmp_utf16(&a.subject, &b.subject).then_with(|| js::cmp_utf16(a.change, b.change))
        });
        Ok(out)
    }

    fn analyze(
        &self,
        diffs: &[FileDiff],
        base_label: &str,
        head_label: &str,
    ) -> Result<BlastReport> {
        let mut changes: Vec<SymbolChange> = Vec::new();
        let mut changed_files: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        for d in diffs {
            let before_syms = match &d.old_path {
                Some(p) => self.base.store.list_symbols(Some(p))?,
                None => vec![],
            };
            let after_syms = match &d.new_path {
                Some(p) => self.head.store.list_symbols(Some(p))?,
                None => vec![],
            };
            if before_syms.is_empty() && after_syms.is_empty() {
                continue;
            }
            changed_files.insert(
                d.new_path
                    .clone()
                    .or_else(|| d.old_path.clone())
                    .expect("a path"),
            );
            let before_by_id: HashMap<&str, &SymbolFact> =
                before_syms.iter().map(|s| (s.id.as_str(), s)).collect();
            let after_by_id: HashSet<&str> = after_syms.iter().map(|s| s.id.as_str()).collect();
            let touched_after = self.touched(&after_syms, &d.new_ranges);
            let touched_before = self.touched(&before_syms, &d.old_ranges);
            let removed: Vec<&SymbolFact> = before_syms
                .iter()
                .filter(|s| !after_by_id.contains(s.id.as_str()))
                .collect();
            let added: Vec<&SymbolFact> = after_syms
                .iter()
                .filter(|s| !before_by_id.contains_key(s.id.as_str()))
                .collect();
            // an unchanged body under a new id (e.g. an anonymous callback that moved lines) is a move, not a change
            let same_body = |a: &SymbolFact, b: &SymbolFact| {
                a.kind == b.kind && a.body_hash == b.body_hash && a.signature == b.signature
            };
            let mut moved_from: IndexMap<String, &SymbolFact> = IndexMap::new();
            for a in &added {
                let taken: Vec<&str> = moved_from.values().map(|s| s.id.as_str()).collect();
                if let Some(m) = removed
                    .iter()
                    .find(|r| same_body(r, a) && !taken.contains(&r.id.as_str()))
                {
                    moved_from.insert(a.id.clone(), m);
                }
            }
            let moved_old: HashSet<&str> = moved_from.values().map(|s| s.id.as_str()).collect();
            for r in &removed {
                if moved_old.contains(r.id.as_str()) {
                    continue;
                }
                let lines = touched_before
                    .get(&r.id)
                    .cloned()
                    .unwrap_or_else(|| line_target(&r.file, r.range.start_line, r.range.end_line));
                changes.push(self.symbol_change("removed", Some(r), None, lines)?);
            }
            for a in &after_syms {
                let lines = touched_after
                    .get(&a.id)
                    .cloned()
                    .unwrap_or_else(|| line_target(&a.file, a.range.start_line, a.range.end_line));
                match before_by_id.get(a.id.as_str()) {
                    None => {
                        if !moved_from.contains_key(&a.id) {
                            changes.push(self.symbol_change("added", None, Some(a), lines)?);
                        }
                    }
                    Some(before) => {
                        if before.body_hash != a.body_hash
                            || before.signature != a.signature
                            || before.exported != a.exported
                        {
                            changes.push(self.symbol_change(
                                "modified",
                                Some(before),
                                Some(a),
                                lines,
                            )?);
                        }
                    }
                }
            }
        }

        let mut entry_changes: Vec<EntryPointChange> = Vec::new();
        let base_entries: IndexMap<String, EntryPointFact> = self
            .base
            .store
            .list_entry_points()?
            .into_iter()
            .map(|e| (entry_key(&e), e))
            .collect();
        let head_entries: IndexMap<String, EntryPointFact> = self
            .head
            .store
            .list_entry_points()?
            .into_iter()
            .map(|e| (entry_key(&e), e))
            .collect();
        for (key, e) in &base_entries {
            if !head_entries.contains_key(key) {
                entry_changes.push(EntryPointChange {
                    classification: Classification::Breaking,
                    change: "removed",
                    kind: e.kind.clone(),
                    detail: e.detail.clone(),
                    target: display_target(&e.symbol_id),
                });
            }
        }
        for (key, e) in &head_entries {
            if !base_entries.contains_key(key) {
                entry_changes.push(EntryPointChange {
                    classification: Classification::Watch,
                    change: "added",
                    kind: e.kind.clone(),
                    detail: e.detail.clone(),
                    target: display_target(&e.symbol_id),
                });
            }
        }
        let order = |a: (Classification, &str), b: (Classification, &str)| {
            b.0.rank()
                .cmp(&a.0.rank())
                .then_with(|| js::cmp_utf16(a.1, b.1))
        };
        changes.sort_by(|a, b| order((a.classification, &a.target), (b.classification, &b.target)));
        entry_changes.sort_by(|a, b| {
            order((a.classification, &a.target), (b.classification, &b.target))
                .then_with(|| js::cmp_utf16(&a.detail, &b.detail))
        });
        let links = self.link_changes()?;
        let classification = changes
            .iter()
            .map(|c| c.classification)
            .chain(entry_changes.iter().map(|c| c.classification))
            .chain(links.iter().map(|c| c.classification))
            .fold(Classification::Safe, worse);
        let mut changed: Vec<String> = changed_files.into_iter().collect();
        js::sort_strings(&mut changed);
        let tests = self.affected_tests(diffs, &changes)?;
        Ok(BlastReport {
            base: base_label.into(),
            head: head_label.into(),
            classification,
            changed_files: changed,
            symbols: changes,
            entry_points: entry_changes,
            links,
            tests,
        })
    }

    /// Test files changed by the diff, then those reaching a changed symbol, one row per file (its nearest reach).
    fn affected_tests(
        &self,
        diffs: &[FileDiff],
        changes: &[SymbolChange],
    ) -> Result<Vec<AffectedTest>> {
        let mut out: IndexMap<String, AffectedTest> = IndexMap::new();
        for d in diffs {
            let file = d
                .new_path
                .clone()
                .or_else(|| d.old_path.clone())
                .expect("a path");
            let indexed = match &d.old_path {
                Some(p) if self.base.store.get_file(p)?.is_some() => true,
                _ => match &d.new_path {
                    Some(p) => self.head.store.get_file(p)?.is_some(),
                    None => false,
                },
            };
            if !(self.is_test)(&file) || !indexed {
                continue;
            }
            let change = if d.new_path.is_none() {
                "deleted"
            } else if d.old_path.is_none() {
                "added"
            } else {
                "modified"
            };
            out.insert(
                file.clone(),
                AffectedTest {
                    file,
                    change,
                    via: None,
                    depth: 0,
                    confidence: 1.0,
                    path: vec![],
                },
            );
        }
        let key = |t: &AffectedTest| {
            format!(
                "{}\0{}",
                t.file,
                t.via.clone().unwrap_or_else(|| "null".into())
            )
        };
        for c in changes {
            for t in &c.tests {
                let hit = AffectedTest {
                    file: t.file.clone(),
                    change: "reaches",
                    via: Some(c.target.clone()),
                    depth: t.depth,
                    confidence: t.confidence,
                    path: t.path.clone(),
                };
                let better = match out.get(&t.file) {
                    None => true,
                    Some(best) => {
                        rank_impact(
                            (hit.depth, hit.confidence, &key(&hit)),
                            (best.depth, best.confidence, &key(best)),
                        ) == Ordering::Less
                    }
                };
                if better {
                    out.insert(t.file.clone(), hit);
                }
            }
        }
        let mut v: Vec<AffectedTest> = out.into_values().collect();
        v.sort_by(|a, b| {
            rank_impact(
                (a.depth, a.confidence, &a.file),
                (b.depth, b.confidence, &b.file),
            )
        });
        Ok(v)
    }
}

/// is_test tells test files (by logical path) apart: they are the tests a change affects.
pub fn blast_radius(
    base_store: &Store,
    head_store: &Store,
    diffs: &[FileDiff],
    base_label: &str,
    head_label: &str,
    is_test: &dyn Fn(&str) -> bool,
) -> Result<BlastReport> {
    BlastAnalyzer {
        base: side(base_store)?,
        head: side(head_store)?,
        is_test,
    }
    .analyze(diffs, base_label, head_label)
}
