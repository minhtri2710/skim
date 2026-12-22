//! Neighborhood and symbol search results (src/slice/query.ts).

use std::collections::HashMap;

use super::graph::{CallGraph, Direction, Neighbor, Reached};
use super::target::display_target;
use crate::error::Result;
use crate::nav::files::normalize_scope;
use crate::nav::surface::route_text;
use crate::store::Store;
use skim_core::js::{self, Object, Value};
use skim_core::model::SymbolFact;

#[derive(Clone, Debug, PartialEq)]
pub struct Via {
    pub kind: String,
    pub line: i64,
    pub dispatch: bool,
    /// The step crosses a service link (an HTTP call into a route's handler, a publish into a consumer); file is where
    /// the call or publish is, confidence the link's own.
    pub link: bool,
    pub file: String,
    pub source: String,
    pub confidence: f64,
    /// For a link: the route ("bill POST /bills") or topic ("topic orders") it goes through.
    pub endpoint: String,
    /// For a link: the other routes the same call matched equally well (its confidence is split across them), sorted.
    pub also: Vec<String>,
}

impl Via {
    fn of(graph: &CallGraph, n: &Neighbor) -> Result<Via> {
        let e = &n.edge;
        let (endpoint, also) = if !n.link {
            (String::new(), vec![])
        } else if e.kind == "calls-route" {
            (
                route_text(&e.to_id).to_string(),
                graph
                    .route_ties(e)?
                    .iter()
                    .map(|k| route_text(k).to_string())
                    .collect(),
            )
        } else {
            (format!("topic {}", e.provenance.detail), vec![])
        };
        Ok(Via {
            kind: e.kind.clone(),
            line: e.provenance.start_line,
            dispatch: n.dispatch,
            link: n.link,
            file: e.provenance.file.clone(),
            source: e.provenance.source.clone(),
            confidence: e.provenance.confidence,
            endpoint,
            also,
        })
    }

    /// "calls at line 5", "calls (dispatch) at line 5", "calls-route (service link) at a/b.ts:5 [0.8] to pay POST
    /// /pay", or with a tie "... [0.3] to t1 POST /dup, also matches t2 POST /dup".
    pub fn text(&self) -> String {
        if self.link {
            format!(
                "{} (service link) at {}:{} [{}] to {}{}",
                self.kind,
                self.file,
                self.line,
                js::number_to_string(self.confidence),
                self.endpoint,
                if self.also.is_empty() {
                    String::new()
                } else {
                    format!(", also matches {}", self.also.join(", "))
                }
            )
        } else {
            format!(
                "{}{}{} at line {}",
                self.kind,
                if self.dispatch { " (dispatch)" } else { "" },
                if self.registration() {
                    " (registration, not a call)"
                } else {
                    ""
                },
                self.line
            )
        }
    }

    /// The step registers a handler (a route or a queue consumer) rather than calling it.
    pub fn registration(&self) -> bool {
        crate::slice::graph::REGISTRATION_KINDS.contains(&self.kind.as_str())
    }

    pub fn to_js(&self) -> Value {
        let mut x = Object::new();
        x.insert("kind".into(), Value::str(self.kind.clone()));
        x.insert("line".into(), Value::Number(self.line as f64));
        x.insert("dispatch".into(), Value::Bool(self.dispatch));
        x.insert("file".into(), Value::str(self.file.clone()));
        x.insert("source".into(), Value::str(self.source.clone()));
        x.insert("confidence".into(), Value::Number(self.confidence));
        x.insert("link".into(), Value::Bool(self.link));
        if self.link {
            x.insert("endpoint".into(), Value::str(self.endpoint.clone()));
            x.insert(
                "alsoMatches".into(),
                Value::Array(self.also.iter().map(|a| Value::str(a.clone())).collect()),
            );
        }
        Value::Object(x)
    }
}

/// A service link on the path to a hit: the step that reached target.
#[derive(Clone, Debug, PartialEq)]
pub struct LinkStep {
    pub target: String,
    pub via: Via,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryHit {
    pub target: String,
    pub kind: String,
    pub depth: usize,
    /// Edge kind, place and confidence of the step that reached this symbol.
    pub via: Option<Via>,
    pub path: Vec<String>,
    /// Lowest edge confidence on the path from the start.
    pub confidence: f64,
    /// The service links on the path, nearest the start first (the last may be via itself).
    pub links: Vec<LinkStep>,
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
            self.via.as_ref().map_or(Value::Null, Via::to_js),
        );
        o.insert(
            "path".into(),
            Value::Array(self.path.iter().map(|p| Value::str(p.clone())).collect()),
        );
        o.insert("confidence".into(), Value::Number(self.confidence));
        o.insert(
            "links".into(),
            Value::Array(self.links.iter().map(LinkStep::to_js).collect()),
        );
        o.insert("changed".into(), Value::Bool(self.changed));
        Value::Object(o)
    }

    /// The service links on the path before the step that reached this symbol, as text; empty when there are none.
    pub fn through(&self) -> String {
        let before: Vec<String> = self
            .links
            .iter()
            .filter(|l| l.target != self.target)
            .map(|l| format!("{} reaching {}", l.via.text(), l.target))
            .collect();
        if before.is_empty() {
            String::new()
        } else {
            format!(
                "  (path confidence {} through {})",
                js::number_to_string(self.confidence),
                before.join("; ")
            )
        }
    }
}

impl LinkStep {
    pub fn to_js(&self) -> Value {
        let Value::Object(mut o) = self.via.to_js() else {
            unreachable!("via is an object")
        };
        o.insert("target".into(), Value::str(self.target.clone()));
        Value::Object(o)
    }
}

/// The step of each reached symbol as a Via, and the service links on the path to it.
pub fn steps_of(
    graph: &CallGraph,
    reached: &[Reached],
) -> Result<HashMap<String, (Via, Vec<LinkStep>)>> {
    let mut out: HashMap<String, (Via, Vec<LinkStep>)> = HashMap::new();
    // breadth-first order: a symbol's predecessor on its path is always earlier
    for r in reached {
        let Some(n) = &r.via else { continue };
        let via = Via::of(graph, n)?;
        let mut links = r
            .path
            .len()
            .checked_sub(2)
            .and_then(|i| out.get(&r.path[i]))
            .map_or_else(Vec::new, |p| p.1.clone());
        if via.link {
            links.push(LinkStep {
                target: display_target(&r.id),
                via: via.clone(),
            });
        }
        out.insert(r.id.clone(), (via, links));
    }
    Ok(out)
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
    let mut steps = steps_of(graph, reached)?;
    let mut hits = Vec::new();
    for r in reached.iter().filter(|r| r.id != start) {
        let s = graph.symbol(&r.id)?.expect("reached symbol");
        let (via, links) = steps.remove(&r.id).expect("a reached symbol has a step");
        hits.push(QueryHit {
            target: display_target(&r.id),
            kind: s.kind.clone(),
            depth: r.depth,
            via: Some(via),
            path: r.path.iter().map(|p| display_target(p)).collect(),
            confidence: r.confidence,
            links,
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

/// Symbols under scope a query names or describes, best first: the search_symbols matches by call-graph prior within
/// their tiers, then the symbols whose name, container, path, signature or doc comment has words of the query, by BM25
/// relevance plus prior (Store::ranked_symbols). The best limit and how many match in all.
pub fn ranked_symbols(
    store: &Store,
    query: &str,
    limit: i64,
    scope: &str,
) -> Result<(Vec<SymbolHit>, i64)> {
    let (symbols, total) = store.ranked_symbols(query, &normalize_scope(scope), limit)?;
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
