//! Neighborhood and symbol search results (src/slice/query.ts).

use super::graph::{CallGraph, Direction, Reached};
use super::target::display_target;
use crate::error::Result;
use crate::js::{self, Object, Value};
use crate::model::SymbolFact;
use crate::nav::files::normalize_scope;
use crate::store::Store;

#[derive(Clone, Debug, PartialEq)]
pub struct Via {
    pub kind: String,
    pub line: i64,
    pub dispatch: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryHit {
    pub target: String,
    pub kind: String,
    pub depth: usize,
    /// Edge kind and line of the step that reached this symbol.
    pub via: Option<Via>,
    pub path: Vec<String>,
    /// True when the symbol overlaps uncommitted working-tree changes.
    pub changed: bool,
}

impl QueryHit {
    pub fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert("target".into(), Value::str(self.target.clone()));
        o.insert("kind".into(), Value::str(self.kind.clone()));
        o.insert("depth".into(), Value::Number(self.depth as f64));
        o.insert(
            "via".into(),
            self.via.as_ref().map_or(Value::Null, |v| {
                let mut x = Object::new();
                x.insert("kind".into(), Value::str(v.kind.clone()));
                x.insert("line".into(), Value::Number(v.line as f64));
                x.insert("dispatch".into(), Value::Bool(v.dispatch));
                Value::Object(x)
            }),
        );
        o.insert(
            "path".into(),
            Value::Array(self.path.iter().map(|p| Value::str(p.clone())).collect()),
        );
        o.insert("changed".into(), Value::Bool(self.changed));
        Value::Object(o)
    }
}

pub fn neighborhood(
    graph: &CallGraph,
    start: &str,
    direction: Direction,
    depth: usize,
) -> Result<Vec<QueryHit>> {
    query_hits(
        graph,
        start,
        &graph.traverse(start, direction, depth, None, false)?,
        &|_| false,
    )
}

/// The symbols a traversal from start reached: nearest first, then changed ones, then by target.
pub fn query_hits(
    graph: &CallGraph,
    start: &str,
    reached: &[Reached],
    changed: &dyn Fn(&SymbolFact) -> bool,
) -> Result<Vec<QueryHit>> {
    let mut hits = Vec::new();
    for r in reached.iter().filter(|r| r.id != start) {
        let s = graph.symbol(&r.id)?.expect("reached symbol");
        hits.push(QueryHit {
            target: display_target(&r.id),
            kind: s.kind.clone(),
            depth: r.depth,
            via: r.via.as_ref().map(|v| Via {
                kind: v.edge.kind.clone(),
                line: v.edge.provenance.start_line,
                dispatch: v.dispatch,
            }),
            path: r.path.iter().map(|p| display_target(p)).collect(),
            changed: changed(&s),
        });
    }
    hits.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then(b.changed.cmp(&a.changed))
            .then_with(|| js::cmp_utf16(&a.target, &b.target))
    });
    Ok(hits)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SymbolHit {
    pub target: String,
    pub kind: String,
    pub lines: String,
    pub exported: bool,
    pub signature: String,
}

impl SymbolHit {
    pub fn to_js(&self) -> Value {
        let mut o = Object::new();
        o.insert("target".into(), Value::str(self.target.clone()));
        o.insert("kind".into(), Value::str(self.kind.clone()));
        o.insert("lines".into(), Value::str(self.lines.clone()));
        o.insert("exported".into(), Value::Bool(self.exported));
        o.insert("signature".into(), Value::str(self.signature.clone()));
        Value::Object(o)
    }
}

/// Symbols under scope whose name, qualified name or path matches the query (case-insensitive): the best limit
/// (exact name, then name prefix, then path substring, ties by id) and how many match in all. The scope applies
/// before the limit, so a scoped match is never crowded out by matches elsewhere.
pub fn search_symbols(
    store: &Store,
    query: &str,
    limit: i64,
    scope: &str,
) -> Result<(Vec<SymbolHit>, i64)> {
    let (symbols, total) =
        store.search_symbols(&js::to_lower(query), &normalize_scope(scope), limit)?;
    Ok((symbols.iter().map(symbol_hit).collect(), total))
}

pub fn symbol_hit(s: &SymbolFact) -> SymbolHit {
    SymbolHit {
        target: display_target(&s.id),
        kind: s.kind.clone(),
        lines: format!("{}-{}", s.range.start_line, s.range.end_line),
        exported: s.exported,
        signature: s.signature.clone(),
    }
}
