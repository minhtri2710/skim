//! Dependency graph at symbol, module or project level, as dot, mermaid or json (src/graph/graph.ts).

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::error::{Result, target};
use crate::nav::context::NavContext;
use crate::rules::imports::import_edges;
use crate::slice::target::{display_target, normalize_file, resolve_target};
use skim_core::js::{self, Value};
use skim_core::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GraphLevel {
    Symbol,
    Module,
    Project,
}

impl GraphLevel {
    pub fn parse(s: &str) -> Option<GraphLevel> {
        match s {
            "symbol" => Some(GraphLevel::Symbol),
            "module" => Some(GraphLevel::Module),
            "project" => Some(GraphLevel::Project),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            GraphLevel::Symbol => "symbol",
            GraphLevel::Module => "module",
            GraphLevel::Project => "project",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GraphFormat {
    Dot,
    Mermaid,
    Json,
}

impl GraphFormat {
    pub fn parse(s: &str) -> Option<GraphFormat> {
        match s {
            "dot" => Some(GraphFormat::Dot),
            "mermaid" => Some(GraphFormat::Mermaid),
            "json" => Some(GraphFormat::Json),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    /// The project (module and symbol level) or "" for the implicit project.
    pub group: String,
}

#[derive(Clone)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    /// Number of import or call sites the edge stands for.
    pub weight: usize,
}

pub struct GraphData {
    pub level: GraphLevel,
    pub focus: Option<String>,
    pub depth: Option<usize>,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

impl GraphData {
    pub fn to_js(&self) -> Value {
        obj(vec![
            ("level", Value::str(self.level.name())),
            (
                "focus",
                self.focus.clone().map_or(Value::Null, Value::String),
            ),
            (
                "depth",
                self.depth.map_or(Value::Null, |d| Value::Number(d as f64)),
            ),
            (
                "nodes",
                Value::Array(
                    self.nodes
                        .iter()
                        .map(|n| {
                            obj(vec![
                                ("id", Value::str(n.id.clone())),
                                ("label", Value::str(n.label.clone())),
                                ("group", Value::str(n.group.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "edges",
                Value::Array(
                    self.edges
                        .iter()
                        .map(|e| {
                            obj(vec![
                                ("from", Value::str(e.from.clone())),
                                ("to", Value::str(e.to.clone())),
                                ("weight", Value::Number(e.weight as f64)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

const SYMBOL_EDGES: &[&str] = &["calls", "instantiates", "references"];

/// Nodes and edges in first-seen order.
struct Full {
    nodes: Vec<GraphNode>,
    edges: Vec<GraphEdge>,
}

fn add_edge(
    edges: &mut Vec<GraphEdge>,
    index: &mut HashMap<(String, String), usize>,
    from: &str,
    to: &str,
) {
    if from == to {
        return;
    }
    match index.get(&(from.to_string(), to.to_string())) {
        Some(i) => edges[*i].weight += 1,
        None => {
            index.insert((from.to_string(), to.to_string()), edges.len());
            edges.push(GraphEdge {
                from: from.into(),
                to: to.into(),
                weight: 1,
            });
        }
    }
}

fn full_graph(ctx: &NavContext, level: GraphLevel) -> Result<Full> {
    let project_of = |file: &str| {
        ctx.workspace
            .project_of(file)
            .map_or(String::new(), |p| p.name.clone())
    };
    let mut nodes: Vec<GraphNode> = Vec::new();
    let mut known: HashSet<String> = HashSet::new();
    let mut edges: Vec<GraphEdge> = Vec::new();
    let mut index = HashMap::new();
    let mut push = |nodes: &mut Vec<GraphNode>, n: GraphNode| {
        if known.insert(n.id.clone()) {
            nodes.push(n);
        } else if let Some(x) = nodes.iter_mut().find(|x| x.id == n.id) {
            *x = n;
        }
    };
    match level {
        GraphLevel::Symbol => {
            for s in ctx.store.list_symbols(None)? {
                if s.kind != "module" {
                    push(
                        &mut nodes,
                        GraphNode {
                            id: s.id.clone(),
                            label: display_target(&s.id),
                            group: project_of(&s.file),
                        },
                    );
                }
            }
            for e in ctx.store.list_edges(None)? {
                if SYMBOL_EDGES.contains(&e.kind.as_str())
                    && known.contains(&e.from_id)
                    && known.contains(&e.to_id)
                {
                    add_edge(&mut edges, &mut index, &e.from_id, &e.to_id);
                }
            }
        }
        GraphLevel::Module => {
            for s in ctx
                .store
                .list_symbols(None)?
                .into_iter()
                .filter(|s| s.kind == "module")
            {
                push(
                    &mut nodes,
                    GraphNode {
                        id: s.file.clone(),
                        label: s.file.clone(),
                        group: project_of(&s.file),
                    },
                );
            }
            for e in import_edges(&ctx.store.list_edges(Some("imports"))?) {
                if let Some(to) = &e.to_file
                    && known.contains(to)
                {
                    add_edge(&mut edges, &mut index, &e.from, to);
                }
            }
        }
        GraphLevel::Project => {
            for p in &ctx.workspace.projects {
                push(
                    &mut nodes,
                    GraphNode {
                        id: p.name.clone(),
                        label: if p.name.is_empty() {
                            "(root)".into()
                        } else {
                            p.name.clone()
                        },
                        group: p.name.clone(),
                    },
                );
            }
            for e in import_edges(&ctx.store.list_edges(Some("imports"))?) {
                if let Some(to) = &e.to_file {
                    add_edge(
                        &mut edges,
                        &mut index,
                        &project_of(&e.from),
                        &project_of(to),
                    );
                }
            }
        }
    }
    Ok(Full { nodes, edges })
}

/// Node id of the focus target at a level: a symbol target, a file (or the file of a target), or a project name.
fn focus_id(
    ctx: &NavContext,
    level: GraphLevel,
    focus: &str,
    nodes: &[GraphNode],
) -> Result<String> {
    match level {
        GraphLevel::Symbol => {
            let symbol = resolve_target(ctx.store, ctx.workspace, focus)?.symbol;
            if symbol.kind == "module" {
                return target(format!(
                    "focus \"{focus}\" names a module; use --level module or a symbol target"
                ));
            }
            Ok(symbol.id)
        }
        GraphLevel::Module => {
            // a file, or a target inside it ("src/db.ts:saveOrder" focuses src/db.ts)
            let stripped = skim_core::re!(r":[^:/]+$").replace_first(focus, "");
            let candidates = [
                normalize_file(focus, ctx.workspace),
                normalize_file(&stripped, ctx.workspace),
            ];
            match candidates
                .iter()
                .find(|c| nodes.iter().any(|n| &n.id == *c))
            {
                Some(f) => Ok(f.clone()),
                None => target(format!("\"{}\" is not an analyzed module", candidates[1])),
            }
        }
        GraphLevel::Project => {
            if !nodes.iter().any(|n| n.id == focus) {
                return target(format!(
                    "no workspace project \"{focus}\"; projects: {}",
                    nodes
                        .iter()
                        .map(|n| n.label.clone())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            Ok(focus.to_string())
        }
    }
}

/// Nodes within depth hops of the focus, following edges in both directions.
fn neighborhood(start: &str, depth: usize, edges: &[GraphEdge]) -> HashSet<String> {
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in edges {
        adj.entry(&e.from).or_default().push(&e.to);
        adj.entry(&e.to).or_default().push(&e.from);
    }
    let mut seen: HashSet<String> = HashSet::from([start.to_string()]);
    let mut frontier = vec![start.to_string()];
    let mut d = 0;
    while d < depth && !frontier.is_empty() {
        let mut next = Vec::new();
        for n in &frontier {
            for m in adj.get(n.as_str()).into_iter().flatten() {
                if seen.insert(m.to_string()) {
                    next.push(m.to_string());
                }
            }
        }
        frontier = next;
        d += 1;
    }
    seen
}

/// Dependency graph at one level, whole or around a focus, with nodes and edges in sorted order.
pub fn build_graph(
    ctx: &NavContext,
    level: GraphLevel,
    focus: Option<&str>,
    depth: usize,
) -> Result<GraphData> {
    let full = full_graph(ctx, level)?;
    let (mut nodes, mut edges) = (full.nodes, full.edges);
    let mut focus_node = None;
    if let Some(f) = focus {
        let id = focus_id(ctx, level, f, &nodes)?;
        let keep = neighborhood(&id, depth, &edges);
        nodes.retain(|n| keep.contains(&n.id));
        edges.retain(|e| keep.contains(&e.from) && keep.contains(&e.to));
        focus_node = Some(id);
    }
    nodes.sort_by(|a, b| js::cmp_utf16(&a.id, &b.id));
    edges.sort_by(|a, b| js::cmp_utf16(&a.from, &b.from).then_with(|| js::cmp_utf16(&a.to, &b.to)));
    Ok(GraphData {
        level,
        focus: focus_node,
        depth: focus.map(|_| depth),
        nodes,
        edges,
    })
}

fn dot_string(s: &str) -> String {
    format!(
        "\"{}\"",
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

pub fn to_dot(g: &GraphData) -> String {
    let mut lines = vec![
        "digraph skim {".to_string(),
        "  rankdir=LR;".into(),
        "  node [shape=box];".into(),
    ];
    for n in &g.nodes {
        lines.push(format!(
            "  {} [label={}{}];",
            dot_string(&n.id),
            dot_string(&n.label),
            if g.focus.as_deref() == Some(&n.id) {
                ", style=bold"
            } else {
                ""
            }
        ));
    }
    for e in &g.edges {
        lines.push(format!(
            "  {} -> {}{};",
            dot_string(&e.from),
            dot_string(&e.to),
            if e.weight > 1 {
                format!(" [label=\"{}\"]", e.weight)
            } else {
                String::new()
            }
        ));
    }
    lines.push("}".into());
    lines.join("\n")
}

/// Mermaid flowchart; node ids are positional (n0, n1, ...) because Mermaid ids cannot hold paths.
pub fn to_mermaid(g: &GraphData) -> String {
    let ids: BTreeMap<&str, String> = g
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), format!("n{i}")))
        .collect();
    let mut lines = vec!["graph LR".to_string()];
    for n in &g.nodes {
        lines.push(format!(
            "  {}[\"{}\"]",
            ids[n.id.as_str()],
            n.label.replace('"', "#quot;")
        ));
    }
    for e in &g.edges {
        lines.push(format!(
            "  {} -->{} {}",
            ids[e.from.as_str()],
            if e.weight > 1 {
                format!("|{}|", e.weight)
            } else {
                String::new()
            },
            ids[e.to.as_str()]
        ));
    }
    if let Some(f) = &g.focus {
        lines.push(format!("  style {} stroke-width:3px", ids[f.as_str()]));
    }
    lines.join("\n")
}

pub fn render_graph(g: &GraphData, format: GraphFormat) -> String {
    match format {
        GraphFormat::Dot => to_dot(g),
        GraphFormat::Mermaid => to_mermaid(g),
        GraphFormat::Json => g.to_js().to_json_pretty(),
    }
}

/// The graph as a packet: the diagram (mermaid or dot) as the section, the graph itself as data.
pub fn graph_packet(
    ctx: &NavContext,
    level: GraphLevel,
    focus: Option<&str>,
    depth: usize,
    format: GraphFormat,
) -> Result<Packet> {
    let g = build_graph(ctx, level, focus, depth)?;
    let edge_sources: std::collections::BTreeSet<String> = ctx
        .store
        .list_edges(if level == GraphLevel::Symbol {
            None
        } else {
            Some("imports")
        })?
        .into_iter()
        .map(|e| e.provenance.source)
        .collect();
    let mut sources: Vec<String> = edge_sources.into_iter().collect();
    js::sort_strings(&mut sources);
    let evidence = sources
        .iter()
        .map(|s| EvidenceSource::new(s, 1.0))
        .collect();
    let mut next = Vec::new();
    if let Some(f) = &g.focus {
        if level == GraphLevel::Module {
            next.push(NextStep::new("deps", vec![("file", Value::str(f.clone()))]));
        }
        if level == GraphLevel::Symbol {
            next.push(NextStep::new(
                "callers",
                vec![("target", Value::str(display_target(f)))],
            ));
        }
    }
    let where_ = match &g.focus {
        None => String::new(),
        Some(f) => {
            let shown = if level == GraphLevel::Symbol {
                display_target(f)
            } else if f.is_empty() {
                "(root)".to_string()
            } else {
                f.clone()
            };
            format!(
                " around {shown} (depth {})",
                g.depth.map_or(String::from("null"), |d| d.to_string())
            )
        }
    };
    Ok(Packet {
        title: format!(
            "{} graph{where_}: {} nodes, {} edges",
            level.name(),
            g.nodes.len(),
            g.edges.len()
        ),
        sections: vec![Section {
            title: match format {
                GraphFormat::Dot => "Graphviz dot",
                GraphFormat::Mermaid => "Mermaid",
                GraphFormat::Json => "JSON",
            }
            .into(),
            priority: 1,
            lines: render_graph(&g, format)
                .split('\n')
                .map(String::from)
                .collect(),
            essential: false,
            citations: Vec::new(),
            claim: None,
            ..Section::default()
        }],
        evidence,
        caveats: vec![
            STATIC_CAVEAT.into(),
            if level == GraphLevel::Symbol {
                "edges are resolved calls, instantiations and references between project symbols"
                    .into()
            } else {
                "edges are resolved imports between project modules; external packages are omitted"
                    .into()
            },
        ],
        next,
        data: g.to_js(),
    })
}
