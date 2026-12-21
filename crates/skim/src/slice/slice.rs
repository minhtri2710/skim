//! Forward and backward slices over the call graph (src/slice/slice.ts).

use super::graph::{CallGraph, Direction, Reached};
use super::source::SourceView;
use super::stmt::IntraSlice;
use super::target::display_target;
use crate::error::Result;
use skim_core::js::{Object, Value};
use skim_core::model::{EffectFact, EntryPointFact, Range};
use skim_core::output::packet::Citation;

pub const DEFAULT_DEPTH: usize = 12;

#[derive(Clone, Debug, PartialEq)]
pub struct SliceEffect {
    pub kind: String,
    pub operation: String,
    pub target: String,
    pub idempotent: bool,
    /// "<file>:<line>" of the call site.
    pub at: String,
    pub source: String,
    pub confidence: f64,
    pub detail: String,
    /// Statement-level slice of the call site, when requested.
    pub intra: Option<IntraSlice>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SliceVia {
    pub kind: String,
    pub file: String,
    pub line: i64,
    pub source: String,
    pub confidence: f64,
    pub dispatch: bool,
    pub link: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EntryRef {
    pub kind: String,
    pub detail: String,
    pub retryable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SliceEntry {
    /// User-facing target "<relpath>:<qualifiedName>".
    pub target: String,
    pub file: String,
    pub range: Range,
    pub kind: String,
    pub signature: String,
    pub depth: usize,
    pub reason: String,
    /// Targets from the slice start to this entry.
    pub path: Vec<String>,
    /// How this entry was reached: the edge kind and the line it sits on, with provenance; link marks a service link.
    pub via: Option<SliceVia>,
    /// Lowest edge confidence on the path from the start.
    pub confidence: f64,
    pub effects: Vec<SliceEffect>,
    pub entry_points: Vec<EntryRef>,
    /// The entry's source lines (a module only the line it acts on), verified against the index.
    pub source: Citation,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slice {
    pub direction: &'static str,
    pub start: String,
    pub entries: Vec<SliceEntry>,
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

fn st(s: &str) -> Value {
    Value::str(s.to_string())
}

impl SliceEffect {
    pub fn to_js(&self) -> Value {
        let mut f = vec![
            ("kind", st(&self.kind)),
            ("operation", st(&self.operation)),
            ("target", st(&self.target)),
            ("idempotent", Value::Bool(self.idempotent)),
            ("at", st(&self.at)),
            (
                "provenance",
                obj(vec![
                    ("source", st(&self.source)),
                    ("confidence", Value::Number(self.confidence)),
                    ("detail", st(&self.detail)),
                ]),
            ),
        ];
        if let Some(i) = &self.intra {
            f.push(("intra", i.to_js()));
        }
        obj(f)
    }
}

impl EntryRef {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("kind", st(&self.kind)),
            ("detail", st(&self.detail)),
            ("retryable", Value::Bool(self.retryable)),
        ])
    }
}

impl SliceEntry {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("target", st(&self.target)),
            ("file", st(&self.file)),
            ("range", self.range.to_js()),
            ("kind", st(&self.kind)),
            ("signature", st(&self.signature)),
            ("depth", Value::Number(self.depth as f64)),
            ("reason", st(&self.reason)),
            (
                "path",
                Value::Array(self.path.iter().map(|p| st(p)).collect()),
            ),
            (
                "via",
                self.via.as_ref().map_or(Value::Null, |v| {
                    obj(vec![
                        ("kind", st(&v.kind)),
                        ("file", st(&v.file)),
                        ("line", Value::Number(v.line as f64)),
                        ("source", st(&v.source)),
                        ("confidence", Value::Number(v.confidence)),
                        ("dispatch", Value::Bool(v.dispatch)),
                        ("link", Value::Bool(v.link)),
                    ])
                }),
            ),
            ("confidence", Value::Number(self.confidence)),
            (
                "effects",
                Value::Array(self.effects.iter().map(SliceEffect::to_js).collect()),
            ),
            (
                "entryPoints",
                Value::Array(self.entry_points.iter().map(EntryRef::to_js).collect()),
            ),
            ("snippet", st(&self.source.numbered().join("\n"))),
        ])
    }
}

impl Slice {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("direction", st(self.direction)),
            ("start", st(&self.start)),
            (
                "entries",
                Value::Array(self.entries.iter().map(SliceEntry::to_js).collect()),
            ),
        ])
    }
}

fn slice_effect(e: &EffectFact) -> SliceEffect {
    SliceEffect {
        kind: e.kind.clone(),
        operation: e.operation.clone(),
        target: e.target.clone(),
        idempotent: e.idempotent,
        at: format!("{}:{}", e.provenance.file, e.call_site.start_line),
        source: e.provenance.source.clone(),
        confidence: e.provenance.confidence,
        detail: e.provenance.detail.clone(),
        intra: None,
    }
}

pub fn entry_refs(eps: &[EntryPointFact]) -> Vec<EntryRef> {
    eps.iter()
        .map(|e| EntryRef {
            kind: e.kind.clone(),
            detail: e.detail.clone(),
            retryable: e.retryable,
        })
        .collect()
}

fn effect_label(e: &EffectFact) -> String {
    format!(
        "{} {} {}{}",
        e.kind,
        e.operation,
        e.target,
        if e.idempotent { " (idempotent)" } else { "" }
    )
}

fn entry(
    graph: &CallGraph,
    source: &SourceView,
    r: &Reached,
    reason: String,
    with_intra: bool,
) -> Result<SliceEntry> {
    let s = graph.symbol(&r.id)?.expect("reached symbol");
    let mut effects = Vec::new();
    for e in graph.effects_of(&r.id)? {
        let mut fx = slice_effect(&e);
        if with_intra {
            fx.intra = source.effect_slice(&s, &e)?;
        }
        effects.push(fx);
    }
    let via = r.via.as_ref().map(|v| SliceVia {
        kind: v.edge.kind.clone(),
        file: v.edge.provenance.file.clone(),
        line: v.edge.provenance.start_line,
        source: v.edge.provenance.source.clone(),
        confidence: v.edge.provenance.confidence,
        dispatch: v.dispatch,
        link: v.link,
    });
    // Module symbols span the whole file; show only the line they act on.
    let cited = if s.kind == "module" {
        let l = via.as_ref().map_or(1, |v| v.line) as usize;
        source.cite(&s.file, l, l)?
    } else {
        source.cite_symbol(&s, s.range.start_line as usize, s.range.end_line as usize)?
    };
    Ok(SliceEntry {
        target: display_target(&r.id),
        file: s.file.clone(),
        range: s.range,
        kind: s.kind.clone(),
        signature: s.signature.clone(),
        depth: r.depth,
        reason,
        path: r.path.iter().map(|p| display_target(p)).collect(),
        via,
        confidence: r.confidence,
        effects,
        entry_points: entry_refs(&graph.entry_points_of(&r.id)?),
        source: cited,
    })
}

fn order(mut entries: Vec<SliceEntry>) -> Vec<SliceEntry> {
    entries.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| skim_core::js::cmp_utf16(&a.target, &b.target))
    });
    entries
}

fn labels(effects: &[EffectFact]) -> String {
    effects
        .iter()
        .map(effect_label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Forward slice: the start and every function on a call path from it to a side effect, across service links (an
/// HTTP call into the handler of the route it calls, a queue publish into its consumers). Branches that reach no
/// effect are pruned. With intra, each effect carries its statement-level slice.
pub fn forward_slice(
    graph: &CallGraph,
    source: &SourceView,
    start: &str,
    depth: usize,
    intra: bool,
) -> Result<Slice> {
    let reached = graph.traverse(start, Direction::Callees, depth, None, true)?;
    let mut keep = std::collections::HashSet::from([start.to_string()]);
    for r in &reached {
        if !graph.effects_of(&r.id)?.is_empty() {
            keep.extend(r.path.iter().cloned());
        }
    }
    let mut entries = Vec::new();
    for r in reached.iter().filter(|r| keep.contains(&r.id)) {
        let own = graph.effects_of(&r.id)?;
        let reason = match (r.id == start, own.is_empty()) {
            (true, false) => format!("start; performs {}", labels(&own)),
            (true, true) => "start".to_string(),
            (false, false) => format!("performs {}", labels(&own)),
            (false, true) => "on a call path to an effect".to_string(),
        };
        entries.push(entry(graph, source, r, reason, intra)?);
    }
    Ok(Slice {
        direction: "forward",
        start: display_target(start),
        entries: order(entries),
    })
}

/// Backward slice: callers of the start, transitively, stopping at entry points except across service links (the
/// callers of a route handler's route and the publishers to a consumer, in other services).
pub fn backward_slice(
    graph: &CallGraph,
    source: &SourceView,
    start: &str,
    depth: usize,
) -> Result<Slice> {
    let is_entry = |id: &str| -> Result<bool> { Ok(!graph.entry_points_of(id)?.is_empty()) };
    let reached = graph.traverse(start, Direction::Callers, depth, Some(&is_entry), true)?;
    let mut entries = Vec::new();
    for r in &reached {
        let eps = graph.entry_points_of(&r.id)?;
        let reason = if !eps.is_empty() {
            format!(
                "entry point: {}",
                eps.iter()
                    .map(|e| format!(
                        "{} {}{}",
                        e.kind,
                        e.detail,
                        if e.retryable { " (retryable)" } else { "" }
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        } else if r.id == start {
            "start".to_string()
        } else {
            format!("calls {}", display_target(&r.path[r.path.len() - 2]))
        };
        entries.push(entry(graph, source, r, reason, false)?);
    }
    Ok(Slice {
        direction: "backward",
        start: display_target(start),
        entries: order(entries),
    })
}
