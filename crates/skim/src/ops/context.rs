//! Context packets: source, callers, callees, side effects and flow map for a target.

use crate::error::Result;
use crate::nav::context::symbol_evidence;
use crate::nav::outline::effect_text;
use crate::slice::claims;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::query::{QueryHit, query_hits};
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::source::{Compiler, NO_STATEMENTS_CAVEAT, SourceView};
use crate::slice::stmt::{FlowNode, IntraSlice};
use crate::slice::target::{display_target, line_target, resolve_target};
use skim_core::js::Value;
use skim_core::model::SymbolFact;
use skim_core::output::packet::{
    Citation, Claim, EvidenceSource, Item, NextStep, Packet, STATIC_CAVEAT, Section, obj,
};

use super::{Session, ev, intra_lines, n, num, packet, st, step};

// ---------------------------------------------------------------- context

struct ExternalCall {
    target: String,
    lines: Vec<i64>,
    source: String,
    confidence: f64,
}

struct ContextGraph {
    evidence: Vec<EvidenceSource>,
    callers: Vec<QueryHit>,
    callees: Vec<QueryHit>,
    external: Vec<ExternalCall>,
    own: Vec<skim_core::model::EffectFact>,
    transitive: Vec<crate::slice::graph::EffectPath>,
    entry_points: Vec<skim_core::model::EntryPointFact>,
    caller_claim: Claim,
    callee_claim: Claim,
    effect_claim: Claim,
}

fn context_graph(
    session: &Session,
    graph: &CallGraph,
    symbol: &SymbolFact,
) -> Result<ContextGraph> {
    let mut evidence = vec![symbol_evidence(&symbol.file)];
    let caller_steps = graph.traverse(&symbol.id, Direction::Callers, 1, None, true)?;
    let callee_steps = graph.traverse(&symbol.id, Direction::Callees, 1, None, true)?;
    let changed = session.changed()?;
    let callers = query_hits(graph, &symbol.id, &caller_steps, &changed)?;
    let callees = query_hits(graph, &symbol.id, &callee_steps, &changed)?;
    for r in caller_steps.iter().chain(&callee_steps) {
        if let Some(v) = &r.via {
            evidence.push(ev(&v.edge.provenance));
        }
    }
    let mut external: Vec<ExternalCall> = Vec::new();
    for e in session.store.edges_from(&symbol.id, None)? {
        if (e.kind != "calls" && e.kind != "instantiates") || graph.symbol(&e.to_id)?.is_some() {
            continue;
        }
        let i = match external.iter().position(|x| x.target == e.to_id) {
            Some(i) => i,
            None => {
                external.push(ExternalCall {
                    target: e.to_id.clone(),
                    lines: vec![],
                    source: e.provenance.source.clone(),
                    confidence: e.provenance.confidence,
                });
                external.len() - 1
            }
        };
        external[i].lines.push(e.provenance.start_line);
        evidence.push(ev(&e.provenance));
    }
    let own = graph.effects_of(&symbol.id)?;
    let transitive: Vec<_> = graph
        .transitive_effects(&symbol.id, DEFAULT_DEPTH)?
        .into_iter()
        .filter(|t| t.effect.symbol_id != symbol.id)
        .collect();
    for e in own.iter().chain(transitive.iter().map(|t| &t.effect)) {
        evidence.push(ev(&e.provenance));
    }
    let entry_points = graph.entry_points_of(&symbol.id)?;
    Ok(ContextGraph {
        caller_claim: claims::callers(graph, symbol, &caller_steps)?,
        callee_claim: claims::callees(graph, &callee_steps, 1, callees.len() + external.len())?,
        effect_claim: claims::effects(graph, &symbol.id)?,
        evidence,
        callers,
        callees,
        external,
        own,
        transitive,
        entry_points,
    })
}

fn symbol_section(symbol: &SymbolFact, g: &ContextGraph) -> Section {
    let mut lines = vec![format!(
        "{}  [{}{}] lines {}-{}",
        display_target(&symbol.id),
        symbol.kind,
        if symbol.exported { ", exported" } else { "" },
        symbol.range.start_line,
        symbol.range.end_line
    )];
    if !symbol.signature.is_empty() {
        lines.push(format!("signature: {}", symbol.signature));
    }
    let entries_from = lines.len();
    lines.extend(g.entry_points.iter().map(|e| {
        format!(
            "entry point: {} {}{}",
            e.kind,
            e.detail,
            if e.retryable { " (retryable)" } else { "" }
        )
    }));
    Section {
        title: "Symbol".into(),
        lines,
        priority: 3,
        essential: true,
        required: vec![0],
        ..Section::default()
    }
    .items(&["entryPoints"], entries_from, 0..g.entry_points.len())
}

/// The flow nodes of each guard: a decision with the throws and returns under it, which a budget must keep. The last
/// return of the body is the normal exit, not a guard.
fn guard_nodes(flow: &[FlowNode]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    for (i, d) in flow
        .iter()
        .enumerate()
        .filter(|(_, f)| f.kind == "decision")
    {
        let exits: Vec<usize> = flow[i + 1..]
            .iter()
            .take_while(|f| f.depth > d.depth)
            .enumerate()
            .filter(|(_, f)| matches!(f.kind, "throw" | "return"))
            .map(|(k, _)| i + 1 + k)
            .collect();
        if !exits.is_empty() {
            out.push([i].into_iter().chain(exits).collect());
        }
    }
    out
}

fn hit_line(h: &QueryHit) -> String {
    let v = h.via.as_ref().expect("a reached symbol has a step");
    format!(
        "{}{}  via {}{}",
        h.target,
        if h.changed { " (changed)" } else { "" },
        v.text(),
        h.through()
    )
}

fn graph_sections(g: &ContextGraph) -> Vec<Section> {
    let mut callee_lines: Vec<String> = g.callees.iter().map(hit_line).collect();
    callee_lines.extend(g.external.iter().map(|x| {
        format!(
            "{}  at line{} {} [{} {}]",
            x.target,
            if x.lines.len() > 1 { "s" } else { "" },
            x.lines
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            x.source,
            n(x.confidence)
        )
    }));
    let mut effect_lines: Vec<String> = g
        .own
        .iter()
        .map(|e| {
            format!(
                "own: {} at {}:{} [{} {}]",
                effect_text(e),
                e.provenance.file,
                e.call_site.start_line,
                e.provenance.source,
                n(e.provenance.confidence)
            )
        })
        .collect();
    effect_lines.extend(g.transitive.iter().map(|t| {
        format!(
            "via {}: {}",
            t.path
                .iter()
                .map(|p| display_target(p))
                .collect::<Vec<_>>()
                .join(" -> "),
            effect_text(&t.effect)
        )
    }));
    vec![
        Section::new(
            format!("Callers ({})", g.callers.len()),
            if g.callers.is_empty() {
                vec!["none in the project".into()]
            } else {
                g.callers.iter().map(hit_line).collect()
            },
        )
        .require([0])
        .items(&["callers"], 0, 0..g.callers.len())
        .claim(g.caller_claim.clone()),
        Section::new(
            format!("Callees ({})", g.callees.len() + g.external.len()),
            callee_lines,
        )
        .items(&["callees"], 0, 0..g.callees.len())
        .items(&["externalCalls"], g.callees.len(), 0..g.external.len())
        .claim(g.callee_claim.clone()),
        Section {
            title: "Effects".into(),
            lines: effect_lines,
            priority: 1,
            ..Section::default()
        }
        .items(&["effects", "own"], 0, 0..g.own.len())
        .items(
            &["effects", "transitive"],
            g.own.len(),
            0..g.transitive.len(),
        )
        .claim(g.effect_claim.clone()),
    ]
    .into_iter()
    .filter(|s| !s.lines.is_empty())
    .collect()
}

fn graph_data(g: &ContextGraph) -> Vec<(&'static str, Value)> {
    vec![
        (
            "entryPoints",
            Value::Array(
                g.entry_points
                    .iter()
                    .map(|e| {
                        obj(vec![
                            ("kind", st(e.kind.clone())),
                            ("detail", st(e.detail.clone())),
                            ("retryable", Value::Bool(e.retryable)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "callers",
            Value::Array(g.callers.iter().map(QueryHit::to_js).collect()),
        ),
        (
            "callees",
            Value::Array(g.callees.iter().map(QueryHit::to_js).collect()),
        ),
        (
            "externalCalls",
            Value::Array(
                g.external
                    .iter()
                    .map(|x| {
                        obj(vec![
                            ("target", st(x.target.clone())),
                            (
                                "lines",
                                Value::Array(
                                    x.lines.iter().map(|l| Value::Number(*l as f64)).collect(),
                                ),
                            ),
                            ("source", st(x.source.clone())),
                            ("confidence", Value::Number(x.confidence)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "effects",
            obj(vec![
                (
                    "own",
                    Value::Array(g.own.iter().map(|e| st(effect_text(e))).collect()),
                ),
                (
                    "transitive",
                    Value::Array(
                        g.transitive
                            .iter()
                            .map(|t| {
                                obj(vec![
                                    ("effect", st(effect_text(&t.effect))),
                                    (
                                        "path",
                                        Value::Array(
                                            t.path.iter().map(|p| st(display_target(p))).collect(),
                                        ),
                                    ),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ]),
        ),
    ]
}

fn context_next(target: &str, symbol: &SymbolFact, g: &ContextGraph) -> Vec<NextStep> {
    let mut next = Vec::new();
    if g.own.len() + g.transitive.len() > 0 {
        next.push(step(
            "slice",
            vec![
                ("target", st(target)),
                ("mode", st("forward")),
                ("effects", Value::Bool(true)),
            ],
        ));
    }
    next.push(step(
        "slice",
        vec![("target", st(target)), ("mode", st("backward"))],
    ));
    if !g.callers.is_empty() {
        next.push(step(
            "callers",
            vec![("target", st(target)), ("depth", num(3))],
        ));
    }
    next.push(step("outline", vec![("file", st(symbol.file.clone()))]));
    next
}

/// What a search match needs of a context: the symbol, its callers, callees and effects, without reading source.
pub(super) fn match_summary(
    session: &Session,
    graph: &CallGraph,
    symbol: &SymbolFact,
) -> Result<Packet> {
    let target = display_target(&symbol.id);
    let g = context_graph(session, graph, symbol)?;
    let mut sections = vec![symbol_section(symbol, &g)];
    sections.extend(graph_sections(&g));
    let mut next = vec![step("context", vec![("target", st(target.clone()))])];
    next.extend(context_next(&target, symbol, &g));
    let mut data = vec![("target", st(target.clone())), ("symbol", symbol.to_js())];
    data.extend(graph_data(&g));
    Ok(packet(
        format!("summary of {target}"),
        sections,
        g.evidence,
        vec![STATIC_CAVEAT.into()],
        next,
        obj(data),
    ))
}

pub fn context(session: &Session, compiler: &Compiler, target_text: &str) -> Result<Packet> {
    let resolved = resolve_target(&session.store, &session.workspace, target_text)?;
    let source = SourceView::kept(
        &session.workspace,
        &session.store,
        session.generation(),
        compiler,
    );
    let graph = CallGraph::new(&session.store);
    let mut p = context_of(
        session,
        &graph,
        &resolved.symbol,
        resolved.lines.map(|l| (l.start as usize, l.end as usize)),
        &source,
    )?;
    resolved.annotate(&mut p, target_text);
    Ok(p)
}

pub(super) fn context_of(
    session: &Session,
    graph: &CallGraph,
    symbol: &SymbolFact,
    lines: Option<(usize, usize)>,
    source: &SourceView,
) -> Result<Packet> {
    let target = display_target(&symbol.id);
    let g = context_graph(session, graph, symbol)?;
    let flow = source.flow(symbol)?;
    let mut slices: Vec<IntraSlice> = Vec::new();
    if let Some((a, b)) = lines {
        for l in a..=b {
            slices.extend(source.line_slices(symbol, l)?);
        }
    }
    let is_module = symbol.kind == "module";
    let (src_start, src_end) = if is_module {
        (
            lines.map_or(1, |l| l.0),
            lines.map_or(symbol.range.end_line as usize, |l| l.1),
        )
    } else {
        (
            symbol.range.start_line as usize,
            symbol.range.end_line as usize,
        )
    };
    let guards = guard_nodes(&flow);
    // the source lines and flow nodes of each of its own effects: after the guards, what a budget keeps first
    let in_source = |a: usize, b: usize| (a..=b).filter(|l| (src_start..=src_end).contains(l));
    let effect_lines: Vec<Vec<usize>> = g
        .own
        .iter()
        .map(|e| {
            in_source(
                e.call_site.start_line as usize,
                e.call_site.end_line as usize,
            )
            .map(|l| l - src_start)
            .collect()
        })
        .collect();
    let effect_nodes: Vec<Vec<usize>> = g
        .own
        .iter()
        .map(|e| {
            let at = e.call_site.start_line as usize;
            flow.iter()
                .enumerate()
                .filter(|(_, f)| f.kind != "entry" && (f.start_line..=f.end_line).contains(&at))
                .map(|(i, _)| i)
                .collect()
        })
        .collect();
    let mut sections: Vec<Section> = vec![
        symbol_section(symbol, &g),
        Section {
            priority: -2,
            ..Section::cited(
                format!(
                    "Source {}",
                    line_target(&symbol.file, src_start as i64, src_end as i64)
                ),
                source.cite_symbol(symbol, src_start, src_end)?,
                Citation::numbered,
            )
        }
        .require(
            guards
                .iter()
                .flatten()
                .flat_map(|&i| in_source(flow[i].start_line, flow[i].end_line))
                .map(|l| l - src_start),
        )
        .prefer(effect_lines),
        Section {
            title: "Flow".into(),
            priority: -1,
            essential: false,
            lines: flow
                .iter()
                .map(|f| {
                    let mut parts: Vec<String> = Vec::new();
                    if !f.reads.is_empty() {
                        parts.push(format!("reads {}", f.reads.join(", ")));
                    }
                    if !f.writes.is_empty() {
                        parts.push(format!("writes {}", f.writes.join(", ")));
                    }
                    if !f.calls.is_empty() {
                        parts.push(format!("calls {}", f.calls.join(", ")));
                    }
                    format!(
                        "{}{} L{}{}: {}{}",
                        "  ".repeat(f.depth),
                        f.kind,
                        f.start_line,
                        if f.end_line != f.start_line {
                            format!("-{}", f.end_line)
                        } else {
                            String::new()
                        },
                        f.label,
                        if parts.is_empty() {
                            String::new()
                        } else {
                            format!("  {{{}}}", parts.join("; "))
                        }
                    )
                })
                .collect(),
            ..Section::default()
        }
        .prefer(guards.into_iter().chain(effect_nodes))
        .items(&["flow"], 0, 0..flow.len()),
    ];
    for (i, s) in slices.iter().enumerate() {
        sections.push(
            Section {
                title: format!(
                    "Statement slice of {}: {}",
                    line_target(
                        &symbol.file,
                        s.sink.start_line as i64,
                        s.sink.end_line as i64
                    ),
                    s.sink.text
                ),
                lines: intra_lines(s),
                priority: 2,
                ..Section::default()
            }
            .whole(Item::new(&["slices"], i)),
        );
    }
    sections.extend(graph_sections(&g));
    sections.retain(|s| !s.lines.is_empty());
    let mut data = vec![("target", st(target.clone())), ("symbol", symbol.to_js())];
    data.extend(graph_data(&g));
    data.push((
        "flow",
        Value::Array(flow.iter().map(|f| f.to_js()).collect()),
    ));
    data.push((
        "slices",
        Value::Array(slices.iter().map(IntraSlice::to_js).collect()),
    ));
    let next = context_next(&target, symbol, &g);
    Ok(packet(
        format!("context of {target}"),
        sections,
        g.evidence,
        if source.has_statements(&symbol.file) {
            vec![STATIC_CAVEAT.into()]
        } else {
            vec![STATIC_CAVEAT.into(), NO_STATEMENTS_CAVEAT.into()]
        },
        next,
        obj(data),
    ))
}
