//! Call-graph queries (neighbors, call_path) and slices (forward, backward, intra).

use std::collections::HashSet;

use crate::error::{Result, target};
use crate::lang::{is_typescript_family, language_of};
use crate::nav::context::{ast, symbol_evidence};
use crate::slice::claims;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::query::{LinkStep, QueryHit, query_hits, steps_of};
use crate::slice::slice::{Slice, backward_slice, forward_slice};
use crate::slice::source::{Compiler, NO_STATEMENTS_CAVEAT, SourceView};
use crate::slice::stmt::IntraSlice;
use crate::slice::target::{display_target, line_target, resolve_target};
use crate::store::Store;
use skim_core::js::Value;
use skim_core::output::packet::{EvidenceSource, Item, Packet, STATIC_CAVEAT, Section, obj};

use super::{Session, ev, intra_lines, n, num, packet, st, step, strs};

// ---------------------------------------------------------------- graph queries

pub fn neighbors(
    session: &Session,
    target_text: &str,
    direction: Direction,
    depth: usize,
) -> Result<Packet> {
    let symbol = resolve_target(&session.store, &session.workspace, target_text)?.symbol;
    let target = display_target(&symbol.id);
    let graph = CallGraph::new(&session.store);
    let reached = graph.traverse(&symbol.id, direction, depth, None, true)?;
    let hits = query_hits(&graph, &symbol.id, &reached, &session.changed()?)?;
    let mut evidence = vec![ast()];
    evidence.extend(
        reached
            .iter()
            .filter_map(|r| r.via.as_ref().map(|v| ev(&v.edge.provenance))),
    );
    let callers = direction == Direction::Callers;
    let claim = if callers {
        claims::callers(&graph, &symbol, &reached)?
    } else {
        claims::callees(&graph, &reached, depth, hits.len())?
    };
    let lines: Vec<String> = if hits.is_empty() {
        vec!["none in the project".into()]
    } else {
        hits.iter()
            .map(|h| {
                let v = h.via.as_ref().expect("step");
                format!(
                    "{}{}{}  [{}] via {}{}",
                    "  ".repeat(h.depth - 1),
                    h.target,
                    if h.changed { " (changed)" } else { "" },
                    h.kind,
                    v.text(),
                    h.through()
                )
            })
            .collect()
    };
    let mut next = Vec::new();
    if let Some(f) = hits.first() {
        next.push(step("context", vec![("target", st(f.target.clone()))]));
    }
    next.push(step(
        if callers { "callers" } else { "callees" },
        vec![("target", st(target.clone())), ("depth", num(depth + 1))],
    ));
    next.push(step(
        "slice",
        vec![
            ("target", st(target.clone())),
            ("mode", st(if callers { "backward" } else { "forward" })),
        ],
    ));
    Ok(packet(
        format!(
            "{} of {target} (depth {depth})",
            if callers { "callers" } else { "callees" }
        ),
        vec![
            Section::new(
                format!(
                    "{} ({})",
                    if callers { "Callers" } else { "Callees" },
                    hits.len()
                ),
                lines,
            )
            .require(hits.is_empty().then_some(0))
            .items(&[], 0, 0..hits.len())
            .claim(claim),
        ],
        evidence,
        vec![STATIC_CAVEAT.into()],
        next,
        Value::Array(hits.iter().map(QueryHit::to_js).collect()),
    ))
}

/// The shortest call path between two symbols, and whether there is one.
pub fn call_path(
    session: &Session,
    from_text: &str,
    to_text: &str,
    depth: usize,
) -> Result<(Packet, bool)> {
    let from = resolve_target(&session.store, &session.workspace, from_text)?.symbol;
    let to = resolve_target(&session.store, &session.workspace, to_text)?.symbol;
    let graph = CallGraph::new(&session.store);
    // breadth-first: the first time the target is reached is along a shortest path
    let reached = graph.traverse(&from.id, Direction::Callees, depth, None, true)?;
    let found = reached.iter().find(|r| r.id == to.id);
    let path: Option<Vec<String>> =
        found.map(|f| f.path.iter().map(|p| display_target(p)).collect());
    let (from_t, to_t) = (display_target(&from.id), display_target(&to.id));
    let mut evidence = Vec::new();
    if let Some(f) = found {
        evidence.push(ast());
        evidence.extend(
            reached
                .iter()
                .filter(|r| f.path.contains(&r.id))
                .filter_map(|r| r.via.as_ref().map(|v| ev(&v.edge.provenance))),
        );
    }
    let claim = claims::path(&graph, &reached, depth, found)?;
    let mut steps = steps_of(&graph, &reached)?;
    let links = found.map(|f| steps.remove(&f.id).expect("a reached symbol has a step").1);
    let lines = match (found, &links) {
        (Some(f), Some(links)) => {
            let mut lines: Vec<String> = f
                .path
                .iter()
                .enumerate()
                .map(|(i, id)| {
                    let t = display_target(id);
                    let link = links
                        .iter()
                        .find(|l| l.target == t)
                        .map(|l| format!("  via {}", l.via.text()))
                        .unwrap_or_default();
                    format!("{}{t}{link}", if i == 0 { "" } else { "-> " })
                })
                .collect();
            if !links.is_empty() {
                lines.push(format!(
                    "path confidence {}: {} service link{} on the way",
                    n(f.confidence),
                    links.len(),
                    if links.len() == 1 { "" } else { "s" }
                ));
            }
            lines
        }
        _ => vec![format!("no call path within depth {depth}")],
    };
    let next = if found.is_some() {
        vec![step(
            "slice",
            vec![
                ("target", st(from_t.clone())),
                ("mode", st("forward")),
                ("effects", Value::Bool(true)),
            ],
        )]
    } else {
        vec![step(
            "callers",
            vec![("target", st(to_t.clone())), ("depth", num(3))],
        )]
    };
    let data = obj(vec![
        ("from", st(from_t.clone())),
        ("to", st(to_t.clone())),
        ("path", path.as_ref().map_or(Value::Null, |p| strs(p))),
        (
            "confidence",
            found.map_or(Value::Null, |f| Value::Number(f.confidence)),
        ),
        (
            "links",
            links.as_ref().map_or(Value::Null, |l| {
                Value::Array(l.iter().map(LinkStep::to_js).collect())
            }),
        ),
    ]);
    Ok((
        packet(
            format!("call path {from_t} -> {to_t}"),
            vec![{
                let all = 0..lines.len();
                Section::new("Path", lines).require(all).claim(claim)
            }],
            evidence,
            vec![STATIC_CAVEAT.into()],
            next,
            data,
        ),
        path.is_some(),
    ))
}

// ---------------------------------------------------------------- slices

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SliceMode {
    Forward,
    Backward,
    Intra,
}

impl SliceMode {
    pub fn parse(s: &str) -> Option<SliceMode> {
        match s {
            "forward" => Some(SliceMode::Forward),
            "backward" => Some(SliceMode::Backward),
            "intra" => Some(SliceMode::Intra),
            _ => None,
        }
    }
}

/// One section per entry, showing it whole; each effect line (with its statement slice) shows that effect. A budget
/// keeps the entries performing effects before the others (each names its whole path), and their effect lines before
/// the other optional lines.
fn slice_sections(slice: &Slice) -> Vec<Section> {
    slice
        .entries
        .iter()
        .enumerate()
        .map(|(at, e)| {
            let entry = at.to_string();
            let mut effect_lines: Vec<(usize, usize)> = Vec::new();
            let mut heads: Vec<usize> = Vec::new();
            let mut lines = vec![format!("reason: {}", e.reason)];
            if e.depth > 0 {
                lines.push(format!("path: {}", e.path.join(" -> ")));
            }
            if let Some(v) = &e.via {
                let at = if v.link {
                    line_target(&v.file, v.line, v.line)
                } else {
                    format!("line {}", v.line)
                };
                lines.push(format!(
                    "via {}{}{}{} at {at} [{} {}]; path confidence {}",
                    v.kind,
                    if v.dispatch { " (dispatch)" } else { "" },
                    if crate::slice::graph::REGISTRATION_KINDS.contains(&v.kind.as_str()) {
                        " (registration, not a call)"
                    } else {
                        ""
                    },
                    if v.link { " (service link)" } else { "" },
                    v.source,
                    n(v.confidence),
                    n(e.confidence)
                ));
            }
            for (k, fx) in e.effects.iter().enumerate() {
                heads.push(lines.len());
                effect_lines.push((lines.len(), k));
                lines.push(format!(
                    "effect: {} {} {} at {} [{} {}]",
                    fx.kind,
                    fx.operation,
                    fx.target,
                    fx.at,
                    fx.source,
                    n(fx.confidence)
                ));
                if let Some(i) = &fx.intra {
                    for l in intra_lines(i) {
                        effect_lines.push((lines.len(), k));
                        lines.push(format!("  {l}"));
                    }
                }
            }
            let cited = !e.effects.iter().any(|fx| fx.intra.is_some());
            if cited {
                lines.extend(e.source.numbered());
            }
            Section {
                title: format!(
                    "{} [{}] lines {}-{}, depth {}",
                    e.target, e.kind, e.range.start_line, e.range.end_line, e.depth
                ),
                lines,
                citations: if cited {
                    vec![e.source.clone()]
                } else {
                    vec![]
                },
                items: effect_lines
                    .iter()
                    .map(|&(l, k)| (Some(l), Item::new(&["entries", &entry, "effects"], k)))
                    .collect(),
                priority: if e.effects.is_empty() { 0 } else { 1 },
                ..Section::default()
            }
            // the line naming each effect first: it keeps the effect whole in the data, its statement slice included
            .prefer(heads.into_iter().map(|l| vec![l]))
            .whole(Item::new(&["entries"], at))
        })
        .collect()
}

pub fn slice(
    session: &Session,
    compiler: &Compiler,
    target_text: &str,
    mode: SliceMode,
    depth: usize,
    effects: bool,
) -> Result<Packet> {
    let resolved = resolve_target(&session.store, &session.workspace, target_text)?;
    let (symbol, lines) = (resolved.symbol, resolved.lines);
    let graph = CallGraph::new(&session.store);
    let source = SourceView::kept(
        &session.workspace,
        &session.store,
        session.generation(),
        compiler,
    );
    if mode == SliceMode::Intra {
        let Some(lines) = lines else {
            return target("an intra slice needs a <relpath>:<line> target");
        };
        if !source.has_statements(&symbol.file) {
            return target(format!(
                "no intra slice for {}: {NO_STATEMENTS_CAVEAT}",
                symbol.file
            ));
        }
        let (a, b) = (lines.start as usize, lines.end as usize);
        let mut slices = Vec::new();
        for l in a..=b {
            slices.extend(source.line_slices(&symbol, l)?);
        }
        let t = line_target(&symbol.file, a as i64, b as i64);
        if slices.is_empty() {
            return target(format!("no call starts on {t}"));
        }
        let ts = display_target(&symbol.id);
        return Ok(packet(
            format!("intra slice of {t}"),
            slices.iter().map(|s| Section::new(format!("{}: {}", line_target(&symbol.file, s.sink.start_line as i64, s.sink.end_line as i64), s.sink.text), intra_lines(s))).collect(),
            vec![symbol_evidence(&symbol.file), EvidenceSource::new(if is_typescript_family(language_of(&symbol.file)) { "type" } else { "scope" }, 1.0)],
            vec![STATIC_CAVEAT.into(), "statement slice inside one function: values from callers enter through parameters, values from module scope are listed as inputs".into()],
            vec![step("context", vec![("target", st(ts.clone()))]), step("slice", vec![("target", st(ts)), ("mode", st("backward"))])],
            obj(vec![("target", st(t)), ("slices", Value::Array(slices.iter().map(IntraSlice::to_js).collect()))]),
        ));
    }
    let forward = mode == SliceMode::Forward;
    let result = if forward {
        forward_slice(&graph, &source, &symbol.id, depth, effects)?
    } else {
        backward_slice(&graph, &source, &symbol.id, depth)?
    };
    let mut evidence = vec![ast()];
    for e in &result.entries {
        if let Some(v) = &e.via {
            evidence.push(EvidenceSource::new(&v.source, v.confidence));
        }
        evidence.extend(
            e.effects
                .iter()
                .map(|fx| EvidenceSource::new(&fx.source, fx.confidence)),
        );
    }
    let mut next = Vec::new();
    if forward {
        next.push(step(
            "slice",
            vec![
                ("target", st(result.start.clone())),
                ("mode", st("backward")),
            ],
        ));
        for e in &result.entries {
            if !e.effects.is_empty() && e.target != result.start {
                next.push(step("context", vec![("target", st(e.target.clone()))]));
            }
        }
    } else {
        for e in &result.entries {
            if !e.entry_points.is_empty() {
                next.push(step(
                    "slice",
                    vec![
                        ("target", st(e.target.clone())),
                        ("mode", st("forward")),
                        ("effects", Value::Bool(true)),
                    ],
                ));
            }
        }
        next.push(step("context", vec![("target", st(result.start.clone()))]));
    }
    let mut caveats = vec![STATIC_CAVEAT.to_string()];
    if forward {
        caveats.push("branches without side effects are pruned".into());
    }
    if effects
        && result
            .entries
            .iter()
            .any(|e| !source.has_statements(&e.file))
    {
        caveats.push(NO_STATEMENTS_CAVEAT.into());
    }
    let mut data = result.to_js();
    if forward {
        let open = open_calls(&graph, &session.store, &symbol.id, depth)?;
        let effectless = result.entries.iter().all(|e| e.effects.is_empty());
        if !open.unresolved.is_empty() {
            let mut listed: Vec<String> = open.unresolved.iter().take(5).cloned().collect();
            if open.unresolved.len() > 5 {
                listed.push(format!("{} more", open.unresolved.len() - 5));
            }
            caveats.push(format!(
                "{} call{} on the way not resolved, which may perform effects: {}",
                open.unresolved.len(),
                if open.unresolved.len() == 1 { "" } else { "s" },
                listed.join("; ")
            ));
        }
        if open.cut {
            caveats.push(format!(
                "the walk stopped at depth {depth} with calls left: effects beyond it are not listed"
            ));
        }
        if effectless && open.unresolved.is_empty() && !open.cut {
            caveats.push(format!(
                "no indexed side effect is reachable from this symbol: effects are indexed for the calls the catalog knows, and calls the index could not bind (through parameters, computed values or names without a definition) are not followed{}",
                if open.external.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; external calls on the way the catalog does not classify: {}",
                        open.external.join(", ")
                    )
                }
            ));
        }
        if let Value::Object(o) = &mut data {
            o.insert(
                "unresolvedCalls".into(),
                Value::Array(open.unresolved.into_iter().map(Value::str).collect()),
            );
            o.insert("depthCut".into(), Value::Bool(open.cut));
        }
    } else if result.entries.len() == 1 {
        caveats.push("no project caller found".into());
    }
    Ok(packet(
        format!(
            "{} slice from {} ({} symbols)",
            if forward { "forward" } else { "backward" },
            result.start,
            result.entries.len()
        ),
        slice_sections(&result),
        evidence,
        caveats,
        next,
        data,
    ))
}

struct OpenCalls {
    /// "<file>:<line> <callee>" of each call the index could not resolve, on a walk from the start.
    unresolved: Vec<String>,
    /// The walk reached the depth limit at a symbol that calls further.
    cut: bool,
    /// External callees ("ext:<module>#<name>") on the walk, sorted and distinct.
    external: Vec<String>,
}

/// What a forward walk cannot see: calls left unresolved in the symbols it reaches, and whether the depth limit cut
/// it short. Either makes "no effect reachable" unproven.
fn open_calls(graph: &CallGraph, store: &Store, start: &str, depth: usize) -> Result<OpenCalls> {
    let mut out = OpenCalls {
        unresolved: Vec::new(),
        cut: false,
        external: Vec::new(),
    };
    let reached = graph.traverse(start, Direction::Callees, depth, None, true)?;
    let seen: HashSet<&str> = reached.iter().map(|r| r.id.as_str()).collect();
    for r in &reached {
        let calls = store.edges_from(&r.id, Some(&["calls", "instantiates"]))?;
        for e in &calls {
            if let Some(name) = e.to_id.strip_prefix("unresolved:") {
                out.unresolved.push(format!(
                    "{}:{} {name}",
                    e.provenance.file, e.provenance.start_line
                ));
            } else if e.to_id.starts_with("ext:") && !out.external.contains(&e.to_id) {
                out.external.push(e.to_id.clone());
            }
        }
        out.cut |= r.depth == depth
            && calls.iter().any(|e| {
                !seen.contains(e.to_id.as_str())
                    && !e.to_id.starts_with("unresolved:")
                    && !e.to_id.starts_with("ext:")
            });
    }
    out.external.sort();
    Ok(out)
}
