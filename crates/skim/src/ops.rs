//! The operations the CLI and the MCP server share: one session over one workspace, and one packet per question
//! (src/ops.ts).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::blast::blast::{BlastReport, Classification};
use crate::blast::git::{LineRange, Revision, default_base, diff, path_map, rev_parse};
use crate::decide::decide::{EnabledDecisionConfig, decide_findings};
use crate::error::{Result, target};
use crate::git::{repo_of, try_git};
use crate::guide::GUIDE;
use crate::index::frontend::Native;
use crate::index::{IndexReport, index_workspace};
use crate::js::{self, Object, Value};
use crate::lang::{is_typescript_family, language_of};
use crate::model::{FindingFact, Provenance, SymbolFact};
use crate::nav::context::{NavContext, ast, symbol_evidence};
use crate::nav::deps::deps;
use crate::nav::discover::{DiscoverIn, DiscoverOptions, discover};
use crate::nav::files::{in_scope, normalize_scope, workspace_files};
use crate::nav::map::repo_map;
use crate::nav::outline::{effect_text, outline};
use crate::nav::overview::overview;
use crate::output::packet::{EvidenceSource, NextStep, Packet, STATIC_CAVEAT, Section, obj};
use crate::refs::refs::refs;
use crate::review::change::{ChangeContext, analyze_change, base_findings, diff_findings};
use crate::rules::assess::{AssessContext, AssessedFinding, assess};
use crate::rules::check::run_checks;
use crate::rules::rule::{matches_rule, severity_order};
use crate::rules::triage::{TRIAGE_FILE, TRIAGE_STATUSES, TriageEntry, load_triage, save_triage};
use crate::rules::unused::{dynamic_member_targets, toggle};
use crate::scan::audit::run_audit;
use crate::scan::iac::TERRAFORM_CAVEAT;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::query::{QueryHit, query_hits, search_symbols};
use crate::slice::slice::{DEFAULT_DEPTH, Slice, backward_slice, forward_slice};
use crate::slice::source::{NO_STATEMENTS_CAVEAT, SourceView};
use crate::slice::stmt::IntraSlice;
use crate::slice::target::{
    display_target, line_target, normalize_file, parse_target, resolve_target,
};
use crate::store::Store;
use crate::workspace::{Workspace, load_workspace};

/// A NavContext over a session, with its call graph, bound to the given names.
macro_rules! nav {
    ($session:expr, $graph:ident, $ctx:ident) => {
        let $graph = $crate::slice::graph::CallGraph::new(&$session.store);
        let $ctx = $crate::nav::context::NavContext {
            store: &$session.store,
            workspace: &$session.workspace,
            graph: &$graph,
        };
    };
}

pub type ChangedRanges = Arc<HashMap<String, Vec<LineRange>>>;

/// Facts of one workspace, refreshed incrementally before every read. Every refresh reloads the workspace file and
/// .skim-rules.yaml, so a long-running MCP server sees edits to either.
pub struct Session {
    pub root: String,
    pub store: Store,
    pub workspace: Workspace,
    /// Advances whenever a refresh changes the indexed facts: what was derived from them before is stale.
    pub generation: u64,
    changes: Mutex<Option<(String, ChangedRanges)>>,
}

impl Session {
    pub fn new(root: &str, store: Store) -> Result<Session> {
        Ok(Session {
            root: root.to_string(),
            store,
            workspace: load_workspace(root)?,
            generation: 0,
            changes: Mutex::new(None),
        })
    }

    pub fn refresh(&mut self) -> Result<IndexReport> {
        self.workspace = load_workspace(&self.root)?;
        let report = index_workspace(&self.workspace, &self.store, &Native)?;
        if !report.reextracted.is_empty() || !report.removed.is_empty() {
            self.generation += 1;
        }
        Ok(report)
    }

    /// Runs f with a navigation context over this session's store, workspace and call graph.
    pub fn with_nav<R>(&self, f: impl FnOnce(&crate::nav::context::NavContext) -> R) -> R {
        nav!(self, graph, ctx);
        f(&ctx)
    }

    pub fn change_context(&self) -> ChangeContext<'_> {
        ChangeContext {
            root: &self.root,
            store: &self.store,
            workspace: &self.workspace,
        }
    }

    /// The lines changed against HEAD (staged, unstaged, untracked) per file. Cached per index generation and HEAD;
    /// outside git or before the first commit nothing is changed.
    fn changed_ranges(&self) -> Result<Option<ChangedRanges>> {
        let Some(head) = try_git(
            &self.root,
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
        )?
        else {
            return Ok(None);
        };
        let key = format!("{}|{head}", self.generation);
        let mut cache = self.changes.lock().expect("changes cache");
        if cache.as_ref().map(|c| c.0 != key).unwrap_or(true) {
            let mut ranges: HashMap<String, Vec<LineRange>> = HashMap::new();
            match repo_of(&self.root) {
                Ok(repo) => match diff(
                    &repo,
                    &path_map(&self.workspace, &repo),
                    &head,
                    &Revision::Worktree,
                ) {
                    Ok(diffs) => {
                        for d in diffs {
                            if let Some(p) = d.new_path {
                                ranges.insert(p, d.new_ranges);
                            }
                        }
                    }
                    Err(crate::git::GitError::Failed(_)) => {}
                    Err(e) => return Err(e.into()),
                },
                Err(crate::git::GitError::Failed(_)) => {}
                Err(e) => return Err(e.into()),
            }
            *cache = Some((key, Arc::new(ranges)));
        }
        Ok(cache.as_ref().map(|c| c.1.clone()))
    }

    /// Whether a symbol overlaps uncommitted changes.
    pub fn changed(&self) -> Result<impl Fn(&SymbolFact) -> bool + use<>> {
        let ranges = self.changed_ranges()?;
        Ok(move |s: &SymbolFact| {
            ranges
                .as_ref()
                .and_then(|r| r.get(&s.file))
                .is_some_and(|rs| {
                    rs.iter()
                        .any(|r| r.start <= s.range.end_line && r.end >= s.range.start_line)
                })
        })
    }
}

pub fn st(s: impl Into<String>) -> Value {
    Value::String(s.into())
}

pub fn num(n: usize) -> Value {
    Value::Number(n as f64)
}

pub fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

fn ev(p: &Provenance) -> EvidenceSource {
    EvidenceSource::new(&p.source, p.confidence)
}

fn n(x: f64) -> String {
    js::number_to_string(x)
}

fn intra_lines(s: &IntraSlice) -> Vec<String> {
    let mut lines: Vec<String> = s
        .lines
        .iter()
        .map(|l| {
            format!(
                "{:>4}{} [{}] {}",
                l.start_line,
                if l.end_line != l.start_line {
                    format!("-{}", l.end_line)
                } else {
                    String::new()
                },
                l.reason.as_str(),
                l.text
            )
        })
        .collect();
    if !s.inputs.is_empty() {
        lines.push(format!("inputs from outside: {}", s.inputs.join(", ")));
    }
    lines
}

fn step(tool: &'static str, args: Vec<(&str, Value)>) -> NextStep {
    NextStep::new(tool, args)
}

fn packet(
    title: String,
    sections: Vec<Section>,
    evidence: Vec<EvidenceSource>,
    caveats: Vec<String>,
    next: Vec<NextStep>,
    data: Value,
) -> Packet {
    Packet {
        title,
        sections,
        evidence,
        caveats,
        next,
        data,
    }
}

fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

// ---------------------------------------------------------------- index, search

pub fn index_packet(r: &IndexReport) -> Packet {
    let mut sections = vec![Section::new(
        "Summary",
        vec![
            format!(
                "files: {} scanned, {} re-extracted, {} removed",
                r.scanned,
                r.reextracted.len(),
                r.removed.len()
            ),
            format!(
                "facts: {} symbols, {} edges, {} effects, {} entry points",
                r.symbols, r.edges, r.effects, r.entry_points
            ),
            format!(
                "services: {}, routes: {}, cross-service links: {}",
                r.services, r.routes, r.links
            ),
        ],
    )];
    if !r.reextracted.is_empty() {
        sections.push(Section::new("Re-extracted", r.reextracted.clone()));
    }
    if !r.removed.is_empty() {
        sections.push(Section::new("Removed", r.removed.clone()));
    }
    packet(
        "index".into(),
        sections,
        vec![],
        r.warnings.iter().chain(&r.caveats).cloned().collect(),
        vec![step("check", vec![]), step("guide", vec![])],
        r.to_js(),
    )
}

pub fn symbol_search(session: &Session, query: &str, limit: i64) -> Result<Packet> {
    let (hits, total) = search_symbols(&session.store, query, limit, "")?;
    let shown = hits.len() as i64;
    let lines: Vec<String> = if hits.is_empty() {
        vec!["no matches".into()]
    } else {
        hits.iter()
            .map(|h| {
                format!(
                    "{}  [{}{}] lines {}{}",
                    h.target,
                    h.kind,
                    if h.exported { ", exported" } else { "" },
                    h.lines,
                    if h.signature.is_empty() {
                        String::new()
                    } else {
                        format!("  {}", h.signature)
                    }
                )
            })
            .collect()
    };
    let next = match hits.first() {
        Some(f) => vec![
            step("context", vec![("target", st(f.target.clone()))]),
            step(
                "outline",
                vec![(
                    "file",
                    st(f.target[..f.target.rfind(':').unwrap_or(f.target.len())].to_string()),
                )],
            ),
        ],
        None => vec![],
    };
    Ok(packet(
        format!("symbols matching \"{query}\""),
        vec![Section::new(
            format!(
                "Matches ({})",
                if total > shown {
                    format!("{shown} of {total}")
                } else {
                    shown.to_string()
                }
            ),
            lines,
        )],
        if hits.is_empty() { vec![] } else { vec![ast()] },
        if total > shown {
            vec![format!(
                "{} more matches beyond the limit of {limit}; raise --limit or refine the query",
                total - shown
            )]
        } else {
            vec![]
        },
        next,
        Value::Array(hits.iter().map(|h| h.to_js()).collect()),
    ))
}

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
    own: Vec<crate::model::EffectFact>,
    transitive: Vec<crate::slice::graph::EffectPath>,
    entry_points: Vec<crate::model::EntryPointFact>,
}

fn context_graph(
    session: &Session,
    graph: &CallGraph,
    symbol: &SymbolFact,
) -> Result<ContextGraph> {
    let mut evidence = vec![symbol_evidence(&symbol.file)];
    let caller_steps = graph.traverse(&symbol.id, Direction::Callers, 1, None, false)?;
    let callee_steps = graph.traverse(&symbol.id, Direction::Callees, 1, None, false)?;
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
    }
}

fn hit_line(h: &QueryHit) -> String {
    let v = h.via.as_ref().expect("a reached symbol has a step");
    format!(
        "{}{}  via {}{} at line {}",
        h.target,
        if h.changed { " (changed)" } else { "" },
        v.kind,
        if v.dispatch { " (dispatch)" } else { "" },
        v.line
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
        ),
        Section::new(
            format!("Callees ({})", g.callees.len() + g.external.len()),
            callee_lines,
        ),
        Section {
            title: "Effects".into(),
            lines: effect_lines,
            priority: 1,
            essential: false,
        },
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
fn match_summary(session: &Session, graph: &CallGraph, symbol: &SymbolFact) -> Result<Packet> {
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

pub fn context(session: &Session, target_text: &str) -> Result<Packet> {
    let resolved = resolve_target(&session.store, &session.workspace, target_text)?;
    let source = SourceView::kept(&session.workspace, session.generation);
    let graph = CallGraph::new(&session.store);
    context_of(
        session,
        &graph,
        &resolved.symbol,
        resolved.lines.map(|l| (l.start as usize, l.end as usize)),
        &source,
    )
}

fn context_of(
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
    let mut sections: Vec<Section> = vec![
        symbol_section(symbol, &g),
        Section {
            title: format!(
                "Source {}",
                line_target(&symbol.file, src_start as i64, src_end as i64)
            ),
            lines: source
                .snippet(&symbol.file, src_start, src_end)
                .split('\n')
                .map(String::from)
                .collect(),
            priority: -2,
            essential: false,
        },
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
        },
    ];
    for s in &slices {
        sections.push(Section {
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
            essential: false,
        });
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
    let reached = graph.traverse(&symbol.id, direction, depth, None, false)?;
    let hits = query_hits(&graph, &symbol.id, &reached, &session.changed()?)?;
    let mut evidence = vec![ast()];
    evidence.extend(
        reached
            .iter()
            .filter_map(|r| r.via.as_ref().map(|v| ev(&v.edge.provenance))),
    );
    let callers = direction == Direction::Callers;
    let lines: Vec<String> = if hits.is_empty() {
        vec!["none in the project".into()]
    } else {
        hits.iter()
            .map(|h| {
                let v = h.via.as_ref().expect("step");
                format!(
                    "{}{}{}  [{}] via {}{} at line {}",
                    "  ".repeat(h.depth - 1),
                    h.target,
                    if h.changed { " (changed)" } else { "" },
                    h.kind,
                    v.kind,
                    if v.dispatch { " (dispatch)" } else { "" },
                    v.line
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
        vec![Section::new(
            format!(
                "{} ({})",
                if callers { "Callers" } else { "Callees" },
                hits.len()
            ),
            lines,
        )],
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
    let reached = graph.traverse(&from.id, Direction::Callees, depth, None, false)?;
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
    let lines = match &path {
        Some(p) => p
            .iter()
            .enumerate()
            .map(|(i, t)| format!("{}{t}", if i == 0 { "" } else { "-> " }))
            .collect(),
        None => vec![format!("no call path within depth {depth}")],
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
    ]);
    Ok((
        packet(
            format!("call path {from_t} -> {to_t}"),
            vec![Section::new("Path", lines)],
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

fn slice_sections(slice: &Slice) -> Vec<Section> {
    slice
        .entries
        .iter()
        .map(|e| {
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
                    "via {}{}{} at {at} [{} {}]; path confidence {}",
                    v.kind,
                    if v.dispatch { " (dispatch)" } else { "" },
                    if v.link { " (service link)" } else { "" },
                    v.source,
                    n(v.confidence),
                    n(e.confidence)
                ));
            }
            for fx in &e.effects {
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
                    lines.extend(intra_lines(i).into_iter().map(|l| format!("  {l}")));
                }
            }
            if !e.effects.iter().any(|fx| fx.intra.is_some()) {
                lines.extend(e.snippet.split('\n').map(String::from));
            }
            Section::new(
                format!(
                    "{} [{}] lines {}-{}, depth {}",
                    e.target, e.kind, e.range.start_line, e.range.end_line, e.depth
                ),
                lines,
            )
        })
        .collect()
}

pub fn slice(
    session: &Session,
    target_text: &str,
    mode: SliceMode,
    depth: usize,
    effects: bool,
) -> Result<Packet> {
    let resolved = resolve_target(&session.store, &session.workspace, target_text)?;
    let (symbol, lines) = (resolved.symbol, resolved.lines);
    let graph = CallGraph::new(&session.store);
    let source = SourceView::kept(&session.workspace, session.generation);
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
    if result.entries.len() == 1 {
        caveats.push(
            if forward {
                "no side effect is reachable from this symbol"
            } else {
                "no project caller found"
            }
            .into(),
        );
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
        result.to_js(),
    ))
}

// ---------------------------------------------------------------- blast

/// Before and after of a changed signature; with all, also the one signature of an added, removed or unchanged symbol.
pub fn signature_lines(sig: &(Option<String>, Option<String>), all: bool) -> Vec<String> {
    if let (Some(b), Some(a)) = (&sig.0, &sig.1)
        && b != a
    {
        return vec![format!("signature: {b}"), format!("       -> {a}")];
    }
    if !all {
        return vec![];
    }
    match (&sig.0, &sig.1) {
        (_, Some(a)) if !a.is_empty() => vec![format!("signature: {a}")],
        (Some(b), _) if !b.is_empty() => vec![format!("signature was: {b}")],
        _ => vec![],
    }
}

/// Base commit of a change: the given ref, else the merge-base with origin/main or main, else HEAD~1.
pub fn resolve_base(session: &Session, base_ref: Option<&str>) -> Result<String> {
    Ok(match base_ref {
        None => default_base(&session.root)?,
        Some(r) => rev_parse(&session.root, r)?,
    })
}

pub fn head_revision(session: &Session, head_ref: Option<&str>) -> Result<Revision> {
    Ok(match head_ref {
        None => Revision::Worktree,
        Some(r) => Revision::Commit(rev_parse(&session.root, r)?),
    })
}

pub fn blast(
    session: &Session,
    base_ref: Option<&str>,
    head_ref: Option<&str>,
) -> Result<(Packet, Classification)> {
    let base = resolve_base(session, base_ref)?;
    let head = head_revision(session, head_ref)?;
    let change = analyze_change(&session.change_context(), &base, &head, false)?;
    let c = change.report.classification;
    Ok((blast_packet(&change.report), c))
}

pub fn blast_sections(report: &BlastReport) -> Vec<Section> {
    let mut out = vec![Section::new(
        "Summary",
        std::iter::once(format!(
            "{}: {} source files, {} symbols changed, {} entry points changed{}, {} test files affected",
            report.classification.name(),
            report.changed_files.len(),
            report.symbols.len(),
            report.entry_points.len(),
            if report.links.is_empty() { String::new() } else { format!(", {} cross-service contracts broken", report.links.len()) },
            report.tests.len()
        ))
        .chain(report.changed_files.iter().cloned())
        .collect(),
    )];
    for l in &report.links {
        out.push(Section::new(
            format!("{} {} {}", l.classification.name(), l.change, l.subject),
            std::iter::once(format!("- {}", l.reason))
                .chain(
                    l.consumers
                        .iter()
                        .map(|c| format!("consumer: {} {} at {}", c.service, c.target, c.at)),
                )
                .collect(),
        ));
    }
    for e in &report.entry_points {
        out.push(Section::new(
            format!(
                "{} entry point {}: {} {}",
                e.classification.name(),
                e.change,
                e.kind,
                e.detail
            ),
            vec![format!("handler: {}", e.target)],
        ));
    }
    if !report.tests.is_empty() {
        out.push(Section {
            title: format!("Affected tests ({}, nearest first)", report.tests.len()),
            priority: 2,
            essential: false,
            lines: report
                .tests
                .iter()
                .map(|t| match &t.via {
                    None => format!("{}  {} by the change", t.file, t.change),
                    Some(via) => format!(
                        "{}  reaches {via} at depth {} [confidence {}] via {}",
                        t.file,
                        t.depth,
                        n(t.confidence),
                        t.path.join(" -> ")
                    ),
                })
                .collect(),
        });
    }
    for c in &report.symbols {
        let mut lines = vec![format!("changed lines: {}", c.lines)];
        lines.extend(c.reasons.iter().map(|r| format!("- {r}")));
        lines.extend(signature_lines(&c.signature, false));
        if !c.external_dependents.is_empty() {
            lines.push(format!("used by: {}", c.external_dependents.join(", ")));
        }
        lines.extend(c.entry_points.iter().map(|e| {
            format!(
                "entry: {}{} via {} [confidence {}]",
                e.detail,
                if e.retryable { " (retryable)" } else { "" },
                e.path.join(" -> "),
                n(e.confidence)
            )
        }));
        lines.extend(c.tests.iter().map(|t| {
            format!(
                "test: {} at depth {} [confidence {}]",
                t.target,
                t.depth,
                n(t.confidence)
            )
        }));
        lines.extend(
            c.effects_transitive
                .iter()
                .map(|e| format!("effect: {} {} {}", e.kind, e.operation, e.target)),
        );
        lines.extend(
            c.effects_added
                .iter()
                .map(|e| format!("+ effect: {} {} {}", e.kind, e.operation, e.target)),
        );
        lines.extend(
            c.effects_removed
                .iter()
                .map(|e| format!("- effect: {} {} {}", e.kind, e.operation, e.target)),
        );
        out.push(Section::new(
            format!(
                "{} {} {} [{}{}]",
                c.classification.name(),
                c.change,
                c.target,
                c.kind,
                if c.exported { ", exported" } else { "" }
            ),
            lines,
        ));
    }
    out
}

pub fn blast_next(report: &BlastReport) -> Vec<NextStep> {
    let mut next = Vec::new();
    for l in &report.links {
        for c in &l.consumers {
            next.push(step("context", vec![("target", st(c.at.clone()))]));
        }
    }
    for c in &report.symbols {
        if c.classification == Classification::Safe {
            continue;
        }
        if c.change == "removed" {
            for d in &c.external_dependents {
                next.push(step("context", vec![("target", st(d.clone()))]));
            }
        } else if c.classification == Classification::Breaking {
            next.push(step(
                "callers",
                vec![("target", st(c.target.clone())), ("depth", num(2))],
            ));
        } else {
            next.push(step(
                "slice",
                vec![
                    ("target", st(c.target.clone())),
                    (
                        "mode",
                        st(if c.effects_transitive.is_empty() {
                            "backward"
                        } else {
                            "forward"
                        }),
                    ),
                ],
            ));
        }
    }
    next.push(step("check", vec![]));
    next
}

pub const BASE_CAVEAT: &str =
    "the base revision is analyzed with the currently installed node_modules";

/// Short label of a revision for titles: 12 hex digits of a sha, or the label itself.
pub fn short_rev(label: &str) -> String {
    if crate::re!(r"^[0-9a-f]{40}$").test(label) {
        label[..12].to_string()
    } else {
        label.to_string()
    }
}

fn blast_packet(report: &BlastReport) -> Packet {
    packet(
        format!(
            "blast radius {}..{}: {}",
            short_rev(&report.base),
            short_rev(&report.head),
            report.classification.name()
        ),
        blast_sections(report),
        vec![
            EvidenceSource::new("git", 1.0),
            ast(),
            EvidenceSource::new("type", 1.0),
        ],
        vec![STATIC_CAVEAT.into(), BASE_CAVEAT.into()],
        blast_next(report),
        report.to_js(),
    )
}

// ---------------------------------------------------------------- check

#[derive(Default)]
pub struct CheckOptions {
    pub rule: Option<String>,
    pub hide_rejected: bool,
    pub new_since: Option<String>,
    /// Also show triaged findings, with their status.
    pub all: bool,
    /// Only findings this owner (exact, case-insensitive) owns.
    pub owner: Option<String>,
    pub min_risk: i64,
}

pub fn assessed_js(a: &AssessedFinding) -> Value {
    let Value::Object(mut o) = a.finding.to_js() else {
        unreachable!("a finding is an object")
    };
    o.insert(
        "verdict".into(),
        a.verdict.as_ref().map_or(Value::Null, |v| v.to_js()),
    );
    o.insert(
        "owner".into(),
        a.owner.as_ref().map_or(Value::Null, |v| v.to_js()),
    );
    o.insert("risk".into(), Value::Number(a.risk as f64));
    o.insert("reachable".into(), Value::Bool(a.reachable));
    o.insert(
        "triage".into(),
        a.triage.as_ref().map_or(Value::Null, |v| v.to_js()),
    );
    Value::Object(o)
}

/// Findings that fail a gate: errors without a triage decision.
pub fn open_errors(findings: &[AssessedFinding]) -> usize {
    findings
        .iter()
        .filter(|f| f.finding.severity == "error" && f.triage.is_none())
        .count()
}

pub struct CheckResult {
    pub packet: Packet,
    pub findings: Vec<AssessedFinding>,
}

/// Static rules; with decision.enabled, the decision model judges each finding without a current cached verdict
/// first. With new_since, only findings the revision did not have are reported.
pub fn check(session: &Session, opts: &CheckOptions) -> Result<CheckResult> {
    let ws = &session.workspace;
    let decision = EnabledDecisionConfig::from_rules(&ws.config);
    let graph = CallGraph::new(&session.store);
    let source = SourceView::new(ws);
    let current = run_checks(ws, &session.store, &ws.root, &graph)?;
    let since = match &opts.new_since {
        None => None,
        Some(r) => Some(rev_parse(&session.root, r)?),
    };
    let scoped: Vec<FindingFact> = match &since {
        None => current.clone(),
        Some(s) => {
            diff_findings(&base_findings(&session.change_context(), s)?, &current).introduced
        }
    };
    let mut all = Vec::new();
    for f in scoped.iter() {
        if matches_rule(f, opts.rule.as_deref())? {
            all.push(f.clone());
        }
    }
    if let Some(d) = &decision {
        decide_findings(&all, &session.store, ws, &source, d)?;
    }
    // with the decision model off, stored verdicts are ignored too: the output is static only
    let assessed = assess(
        &all,
        &AssessContext {
            ws,
            store: &session.store,
            graph: &graph,
            source: &source,
            decision_enabled: decision.is_some(),
        },
    )?;
    let owner = opts.owner.as_ref().map(|o| js::to_lower(o));
    let selected: Vec<AssessedFinding> = assessed
        .iter()
        .filter(|f| {
            owner.as_ref().is_none_or(|o| {
                f.owner
                    .as_ref()
                    .is_some_and(|ow| ow.owners.iter().any(|x| &js::to_lower(x) == o))
            }) && f.risk >= opts.min_risk
        })
        .cloned()
        .collect();
    // a stale verdict judged different evidence, so it never hides a finding
    let unrejected: Vec<AssessedFinding> = selected
        .iter()
        .filter(|f| {
            !(opts.hide_rejected
                && f.verdict
                    .as_ref()
                    .is_some_and(|v| v.verdict.verdict == "rejected" && !v.stale))
        })
        .cloned()
        .collect();
    let shown: Vec<AssessedFinding> = if opts.all {
        unrejected.clone()
    } else {
        unrejected
            .iter()
            .filter(|f| f.triage.is_none())
            .cloned()
            .collect()
    };
    let mut evidence = vec![EvidenceSource::new("rule", 1.0)];
    let mut next: Vec<NextStep> = Vec::new();
    let mut sections: Vec<Section> = Vec::new();
    for a in &shown {
        let f = &a.finding;
        let e = &f.evidence;
        let provenance_of = |v: &Value| -> Option<EvidenceSource> {
            Some(EvidenceSource::new(
                field(v, "source")?.as_str()?,
                field(v, "confidence")?.as_f64()?,
            ))
        };
        if let Some(p) = field(e, "effect")
            .and_then(|x| field(x, "provenance"))
            .and_then(provenance_of)
        {
            evidence.push(p);
        }
        if let Some(p) = field(e, "provenance").and_then(provenance_of) {
            evidence.push(p);
        }
        if let Some(v) = &a.verdict
            && !v.stale
        {
            evidence.push(EvidenceSource::new("decision", v.confidence()));
        }
        let mut lines = vec![f.message.clone()];
        let path = field(e, "path").and_then(Value::as_array).unwrap_or(&[]);
        if !path.is_empty() {
            lines.push(format!(
                "path: {}",
                path.iter()
                    .map(|p| format!(
                        "{} ({})",
                        field(p, "target").map(js::to_display).unwrap_or_default(),
                        field(p, "at").map(js::to_display).unwrap_or_default()
                    ))
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ));
        }
        let steps = field(e, "steps").and_then(Value::as_array).unwrap_or(&[]);
        if !steps.is_empty() {
            lines.push(format!(
                "flow: {}",
                steps
                    .iter()
                    .map(js::to_display)
                    .collect::<Vec<_>>()
                    .join(" -> ")
            ));
        }
        if let Some(v) = &a.verdict {
            lines.push(format!(
                "decision: {} P(real)={} by {}{}",
                v.verdict.verdict,
                js::to_fixed(v.verdict.probability, 2),
                v.verdict.model,
                if v.stale {
                    " (stale: judged different evidence)"
                } else {
                    ""
                }
            ));
        }
        let owner = match &a.owner {
            Some(o) => format!(
                "{} ({})",
                o.owners.join(" "),
                if o.source == "codeowners" {
                    o.detail.clone()
                } else {
                    format!("git blame, {}", o.detail)
                }
            ),
            None => "none".to_string(),
        };
        lines.push(format!(
            "risk: {} ({}); owner: {owner}",
            a.risk,
            if a.reachable {
                "reachable from an entry point"
            } else {
                "not reached from an entry point"
            }
        ));
        if let Some(t) = &a.triage {
            lines.push(format!(
                "triage: {}{}{}",
                t.status,
                t.by.as_ref()
                    .map(|b| format!(" by {b}"))
                    .unwrap_or_default(),
                if t.note.is_empty() {
                    String::new()
                } else {
                    format!(": {}", t.note)
                }
            ));
        }
        lines.push(format!("id: {}", f.id));
        if let Some(t) = field(e, "entryPoint")
            .and_then(|x| field(x, "target"))
            .and_then(Value::as_str)
        {
            next.push(step(
                "slice",
                vec![
                    ("target", st(t)),
                    ("mode", st("forward")),
                    ("effects", Value::Bool(true)),
                ],
            ));
        } else if let Some(m) = field(e, "members")
            .and_then(Value::as_array)
            .and_then(|m| m.first())
            .and_then(Value::as_str)
        {
            next.push(step("outline", vec![("file", st(m))]));
        } else if f.rule_id.starts_with("secrets:") {
            // reading a secret's line would print the value the finding redacts
        } else {
            next.push(step(
                "context",
                vec![(
                    "target",
                    st(line_target(
                        &f.location.file,
                        f.location.start_line,
                        f.location.start_line,
                    )),
                )],
            ));
        }
        sections.push(Section::new(
            format!(
                "{} {} {}{}",
                f.severity,
                f.rule_id,
                line_target(
                    &f.location.file,
                    f.location.start_line,
                    f.location.start_line
                ),
                a.triage
                    .as_ref()
                    .map(|t| format!(" [{}]", t.status))
                    .unwrap_or_default()
            ),
            lines,
        ));
    }
    let count = |s: &str| shown.iter().filter(|f| f.finding.severity == s).count();
    let counts = format!(
        "{} error, {} warning, {} note",
        count("error"),
        count("warning"),
        count("note")
    );
    let hidden_rejected = selected.len() - unrejected.len();
    let hidden_triaged = unrejected.len() - shown.len();
    let hidden_filtered = assessed.len() - selected.len();
    let mut caveats = vec![STATIC_CAVEAT.to_string()];
    if decision.is_some() {
        caveats
            .push("verdicts are probabilities from a decision model over static evidence".into());
    } else if opts.hide_rejected {
        caveats.push("hide-rejected has no effect: the decision model is off (decision.enabled in .skim-rules.yaml)".into());
    }
    if hidden_rejected > 0 {
        caveats.push(format!(
            "{hidden_rejected} finding(s) hidden as rejected by the decision model"
        ));
    }
    if hidden_triaged > 0 {
        caveats.push(format!(
            "{hidden_triaged} triaged finding(s) hidden ({TRIAGE_FILE}); --all shows them"
        ));
    }
    if hidden_filtered > 0 {
        caveats.push(format!(
            "{hidden_filtered} finding(s) outside the owner or risk filter"
        ));
    }
    caveats.push("risk = severity weight x reachability from entry points (1, else 0.5) x confidence (decision P(real) when judged); a ranking, not a probability".into());
    if shown
        .iter()
        .any(|f| f.finding.rule_id.starts_with("iac:tf-"))
    {
        caveats.push(TERRAFORM_CAVEAT.into());
    }
    if shown
        .iter()
        .any(|f| f.finding.rule_id.starts_with("secrets:"))
    {
        caveats.push("secret values are redacted to their first 4 characters and length".into());
    }
    let dynamic = if toggle(&ws.config, "unusedClassMember").is_some()
        || toggle(&ws.config, "unusedEnumMember").is_some()
    {
        dynamic_member_targets(&session.store)?
    } else {
        vec![]
    };
    if !dynamic.is_empty() {
        caveats.push(format!("unused members not checked in {} class(es) or enum(s) read by a computed member name: {}", dynamic.len(), dynamic.iter().map(|d| display_target(d)).collect::<Vec<_>>().join(", ")));
    }
    if let Some(s) = &since {
        caveats.push(format!(
            "only findings absent at {} ({} existing finding(s) not shown); {BASE_CAVEAT}",
            short_rev(s),
            current.len() - scoped.len()
        ));
    }
    let data = obj(vec![
        (
            "findings",
            Value::Array(shown.iter().map(assessed_js).collect()),
        ),
        (
            "hidden",
            obj(vec![
                ("rejected", num(hidden_rejected)),
                ("triaged", num(hidden_triaged)),
                ("filtered", num(hidden_filtered)),
            ]),
        ),
    ]);
    let p = packet(
        format!(
            "check: {} {}findings ({counts}){}",
            shown.len(),
            if since.is_none() { "" } else { "new " },
            opts.rule
                .as_ref()
                .map(|r| format!(" for rule {r}"))
                .unwrap_or_default()
        ),
        if sections.is_empty() {
            vec![Section::new("Findings", vec!["no findings".into()])]
        } else {
            sections
        },
        evidence,
        caveats,
        next,
        data,
    );
    Ok(CheckResult {
        packet: p,
        findings: shown,
    })
}

// ---------------------------------------------------------------- triage

/// Records a triage decision for the single current finding whose id starts with prefix in .skim-triage.yaml
/// (status "open" removes it). The only command that writes a project file.
pub fn triage(
    session: &Session,
    prefix: &str,
    status: &str,
    note: &str,
    by: Option<&str>,
) -> Result<Packet> {
    if !TRIAGE_STATUSES.contains(&status) && status != "open" {
        let all: Vec<&str> = TRIAGE_STATUSES.iter().copied().chain(["open"]).collect();
        return target(format!(
            "unknown triage status \"{status}\"; use {}",
            all.join(", ")
        ));
    }
    let mut entries: Vec<TriageEntry> = load_triage(&session.root)?;
    let prefix = js::to_lower(prefix);
    let graph = CallGraph::new(&session.store);
    let current = run_checks(
        &session.workspace,
        &session.store,
        &session.workspace.root,
        &graph,
    )?;
    // triaged findings that no longer exist can still be reopened
    let mut ids: Vec<String> = Vec::new();
    for id in current
        .iter()
        .map(|f| f.id.clone())
        .chain(entries.iter().map(|e| e.id.clone()))
    {
        if id.starts_with(&prefix) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    if prefix.len() < 4 || ids.len() != 1 {
        return target(if prefix.len() < 4 {
            "give at least 4 characters of the finding id".to_string()
        } else if ids.is_empty() {
            format!("no finding id starts with {prefix}; skim check --all lists them")
        } else {
            format!(
                "{} finding ids start with {prefix}; give more characters",
                ids.len()
            )
        });
    }
    let id = ids.remove(0);
    let finding = current.iter().find(|f| f.id == id);
    entries.retain(|e| e.id != id);
    if status != "open" {
        entries.push(TriageEntry {
            id: id.clone(),
            status: status.to_string(),
            note: note.to_string(),
            by: by.map(String::from),
        });
    }
    save_triage(&session.root, &entries)?;
    let where_ = match finding {
        Some(f) => format!(
            "{} {}",
            f.rule_id,
            line_target(
                &f.location.file,
                f.location.start_line,
                f.location.start_line
            )
        ),
        None => "a finding that no longer exists".to_string(),
    };
    Ok(packet(
        format!(
            "triage: {} {}",
            &id[..12.min(id.len())],
            if status == "open" {
                "reopened".to_string()
            } else {
                format!("marked {status}")
            }
        ),
        vec![Section::new(
            "Finding",
            vec![
                where_,
                format!("id: {id}"),
                format!("written to {TRIAGE_FILE}; commit it to share the decision"),
            ],
        )],
        vec![EvidenceSource::new("rule", 1.0)],
        vec![],
        vec![step("check", vec![("all", Value::Bool(true))])],
        obj(vec![
            ("id", st(id.clone())),
            (
                "ruleId",
                st(finding.map(|f| f.rule_id.clone()).unwrap_or_default()),
            ),
            ("status", st(status)),
            ("file", st(TRIAGE_FILE)),
        ]),
    ))
}

// ---------------------------------------------------------------- audit

pub struct AuditResult {
    pub packet: Packet,
    pub has_errors: bool,
}

/// Queries OSV for the locked packages (the only network use besides the opt-in decision model), caches the results
/// under .skim/osv, and reports the vulnerability findings with reachability.
pub fn audit(session: &Session, refresh: bool) -> Result<AuditResult> {
    let run = run_audit(&session.workspace, refresh)?;
    let graph = CallGraph::new(&session.store);
    let all = run_checks(
        &session.workspace,
        &session.store,
        &session.workspace.root,
        &graph,
    )?;
    let mut findings: Vec<FindingFact> = all
        .into_iter()
        .filter(|f| f.rule_id.starts_with("vuln:"))
        .collect();
    findings.sort_by_key(|f| severity_order(&f.severity));
    let reach = |f: &FindingFact| {
        field(&f.evidence, "reachability")
            .map(js::to_display)
            .unwrap_or_default()
    };
    let mut lockfiles: Vec<String> = run
        .packages
        .iter()
        .map(|p| p.file.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut lockfiles);
    let reachable = findings.iter().filter(|f| reach(f) == "reachable").count();
    let mut sections = vec![Section {
        title: "Summary".into(),
        priority: 5,
        essential: false,
        lines: vec![
            format!(
                "{} locked packages in {} lockfiles: {}",
                run.packages.len(),
                lockfiles.len(),
                if lockfiles.is_empty() {
                    "none found".to_string()
                } else {
                    lockfiles.join(", ")
                }
            ),
            format!(
                "{} vulnerabilities, {reachable} reachable from entry points",
                findings.len()
            ),
            format!(
                "OSV requests: {} batch, {} records{}",
                run.stats.batch_requests,
                run.stats.vuln_requests,
                run.oldest_fetch
                    .as_ref()
                    .map(|o| format!("; oldest cached result {}", &o[..10.min(o.len())]))
                    .unwrap_or_default()
            ),
        ],
    }];
    for f in &findings {
        let url = field(&f.evidence, "osv")
            .and_then(|o| field(o, "url"))
            .map(js::to_display)
            .unwrap_or_default();
        sections.push(Section {
            title: format!(
                "{} {} {}",
                f.severity,
                f.rule_id,
                line_target(
                    &f.location.file,
                    f.location.start_line,
                    f.location.start_line
                )
            ),
            priority: if reach(f) == "reachable" { 4 } else { 2 },
            essential: false,
            lines: vec![f.message.clone(), format!("details: {url}")],
        });
    }
    let mut importers: Vec<String> = Vec::new();
    for f in findings.iter().filter(|f| reach(f) == "reachable") {
        for i in field(&f.evidence, "importers")
            .and_then(Value::as_array)
            .unwrap_or(&[])
        {
            let s = js::to_display(i);
            if !importers.contains(&s) {
                importers.push(s);
            }
        }
    }
    let errors = findings.iter().filter(|f| f.severity == "error").count();
    let mut caveats = vec![
        "uses the network: OSV (SKIM_OSV_URL or https://api.osv.dev); skim check reports these findings from the cache without network".to_string(),
        "reachability is by import: a package counts as reachable when entry points reach code in a module that imports it, not a specific vulnerable function".to_string(),
    ];
    if !refresh {
        caveats.push("cached OSV results are reused; --refresh queries again".into());
    }
    let data = obj(vec![
        ("packages", num(run.packages.len())),
        ("lockfiles", strs(&lockfiles)),
        (
            "requests",
            obj(vec![
                ("batch", num(run.stats.batch_requests)),
                ("vulns", num(run.stats.vuln_requests)),
            ]),
        ),
        (
            "findings",
            Value::Array(findings.iter().map(FindingFact::to_js).collect()),
        ),
    ]);
    Ok(AuditResult {
        packet: packet(
            format!(
                "audit: {} vulnerable package versions ({errors} high or critical)",
                findings.len()
            ),
            sections,
            vec![EvidenceSource::new("scan", 1.0)],
            caveats,
            importers
                .iter()
                .take(2)
                .map(|f| step("deps", vec![("file", st(f.clone()))]))
                .collect(),
            data,
        ),
        has_errors: errors > 0,
    })
}

// ---------------------------------------------------------------- explore

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExploreDepth {
    Brief,
    Deep,
}

impl ExploreDepth {
    pub const NAMES: &'static [&'static str] = &["brief", "deep"];

    pub fn parse(s: &str) -> Option<ExploreDepth> {
        match s {
            "brief" => Some(ExploreDepth::Brief),
            "deep" => Some(ExploreDepth::Deep),
            _ => None,
        }
    }

    /// Token budget of an explore answer when none is given.
    pub fn budget(self) -> usize {
        match self {
            ExploreDepth::Brief => 2048,
            ExploreDepth::Deep => 6144,
        }
    }

    fn symbols(self) -> usize {
        match self {
            ExploreDepth::Brief => 8,
            ExploreDepth::Deep => 25,
        }
    }

    fn matches(self) -> usize {
        match self {
            ExploreDepth::Brief => 1,
            ExploreDepth::Deep => 2,
        }
    }
}

pub struct ExploreOptions {
    pub query: Option<String>,
    pub scope: String,
    pub depth: ExploreDepth,
    /// The answer's token budget: the repo map gets a share of it.
    pub budget: usize,
}

/// One packet of a combined answer; weight raises its sections' priority, so compaction drops the lighter parts first.
struct Part {
    name: String,
    packet: Packet,
    weight: i64,
}

fn part(name: impl Into<String>, packet: Packet, weight: i64) -> Part {
    Part {
        name: name.into(),
        packet,
        weight,
    }
}

fn combine(
    title: String,
    kind: &str,
    query: &Option<String>,
    scope: &str,
    parts: Vec<Part>,
) -> Packet {
    let mut caveats: Vec<String> = Vec::new();
    for c in parts.iter().flat_map(|p| p.packet.caveats.iter()) {
        if !caveats.contains(c) {
            caveats.push(c.clone());
        }
    }
    let mut data_parts = Object::new();
    for p in &parts {
        data_parts.insert(p.name.clone(), p.packet.data.clone());
    }
    Packet {
        title,
        sections: parts
            .iter()
            .flat_map(|p| {
                p.packet.sections.iter().map(move |s| Section {
                    title: format!("{}: {}", p.name, s.title),
                    lines: s.lines.clone(),
                    priority: s.priority + p.weight,
                    essential: s.essential,
                })
            })
            .collect(),
        evidence: parts
            .iter()
            .flat_map(|p| p.packet.evidence.iter().cloned())
            .collect(),
        caveats,
        next: parts
            .iter()
            .flat_map(|p| p.packet.next.iter().cloned())
            .collect(),
        data: obj(vec![
            ("kind", st(kind)),
            (
                "query",
                query.as_ref().map_or(Value::Null, |q| st(q.clone())),
            ),
            ("scope", st(scope)),
            ("parts", Value::Object(data_parts)),
        ]),
    }
}

/// How many symbols of an ambiguous name an explore answer lists.
const AMBIGUOUS_SHOWN: i64 = 10;

enum Explored {
    Symbol {
        symbol: SymbolFact,
        lines: Option<(usize, usize)>,
        outside: bool,
    },
    Ambiguous {
        symbols: Vec<SymbolFact>,
        total: i64,
    },
    Search,
}

/// What a query names. A target in an indexed file is one symbol even outside the scope (flagged: it was named
/// explicitly), and a misspelled name fails with the file's candidates. Otherwise the scope applies first: the one
/// symbol under it whose name or qualified name is the query (case-sensitive), else the one symbol under it the
/// query matches at all; several with that exact name are ambiguous; anything else is a search.
fn explored_symbol(session: &Session, query: &str, scope: &str) -> Result<Explored> {
    if query.contains(':') {
        let file = parse_target(query, &session.workspace).ok().map(|t| t.file);
        if let Some(file) = file
            && session.store.get_file(&file)?.is_some()
        {
            let r = resolve_target(&session.store, &session.workspace, query)?;
            let outside = !in_scope(&r.symbol.file, scope);
            return Ok(Explored::Symbol {
                symbol: r.symbol,
                lines: r.lines.map(|l| (l.start as usize, l.end as usize)),
                outside,
            });
        }
    }
    let (symbols, total) = session.store.symbols_named(query, scope, AMBIGUOUS_SHOWN)?;
    if total == 1 {
        return Ok(Explored::Symbol {
            symbol: symbols.into_iter().next().expect("one"),
            lines: None,
            outside: false,
        });
    }
    if total > 1 {
        return Ok(Explored::Ambiguous { symbols, total });
    }
    let (any, total) = session
        .store
        .search_symbols(&js::to_lower(query), scope, 1)?;
    Ok(if total == 1 {
        Explored::Symbol {
            symbol: any.into_iter().next().expect("one"),
            lines: None,
            outside: false,
        }
    } else {
        Explored::Search
    })
}

/// Exported symbols of a file by direct callers, with their own and transitive side effects (followed only for those shown).
fn exported_symbols(ctx: &NavContext, file: &str, depth: ExploreDepth) -> Result<Packet> {
    let graph = ctx.graph;
    struct Row {
        target: String,
        kind: String,
        id: String,
        callers: Vec<crate::slice::graph::Neighbor>,
    }
    let mut rows: Vec<Row> = Vec::new();
    for s in ctx
        .store
        .list_symbols(Some(file))?
        .into_iter()
        .filter(|s| s.exported && s.kind != "module")
    {
        rows.push(Row {
            target: display_target(&s.id),
            kind: s.kind.clone(),
            callers: graph.neighbors(&s.id, Direction::Callers, false)?,
            id: s.id,
        });
    }
    rows.sort_by(|a, b| {
        b.callers
            .len()
            .cmp(&a.callers.len())
            .then_with(|| js::cmp_utf16(&a.target, &b.target))
    });
    let total = rows.len();
    rows.truncate(depth.symbols());
    let mut lines = Vec::new();
    let mut data = Vec::new();
    let mut evidence = vec![symbol_evidence(file)];
    for r in &rows {
        let mut effects: Vec<String> = Vec::new();
        let own = graph.effects_of(&r.id)?;
        let trans = graph.transitive_effects(&r.id, DEFAULT_DEPTH)?;
        for e in own.iter().chain(trans.iter().map(|t| &t.effect)) {
            let t = effect_text(e);
            if !effects.contains(&t) {
                effects.push(t);
            }
        }
        lines.push(format!(
            "{}  [{}] {} caller{}{}",
            r.target,
            r.kind,
            r.callers.len(),
            if r.callers.len() == 1 { "" } else { "s" },
            if effects.is_empty() {
                String::new()
            } else {
                format!("; effects: {}", effects.join(", "))
            }
        ));
        evidence.extend(r.callers.iter().map(|c| ev(&c.edge.provenance)));
        data.push(obj(vec![
            ("target", st(r.target.clone())),
            ("kind", st(r.kind.clone())),
            ("callers", num(r.callers.len())),
            ("effects", strs(&effects)),
        ]));
    }
    let next = match rows.first() {
        Some(f) => vec![
            step("context", vec![("target", st(f.target.clone()))]),
            step(
                "callers",
                vec![("target", st(f.target.clone())), ("depth", num(2))],
            ),
        ],
        None => vec![],
    };
    Ok(packet(
        format!("exported symbols of {file}"),
        vec![Section::new(
            format!("Exported symbols by callers ({total})"),
            if lines.is_empty() {
                vec!["no exported symbols".into()]
            } else {
                lines
            },
        )],
        evidence,
        if total > rows.len() {
            vec![format!(
                "{} less-called exported symbols not shown",
                total - rows.len()
            )]
        } else {
            vec![]
        },
        next,
        Value::Array(data),
    ))
}

/// The symbols an ambiguous name names, as targets to pass back.
fn ambiguity(query: &str, scope: &str, symbols: &[SymbolFact], total: i64) -> Packet {
    let where_ = if scope.is_empty() {
        String::new()
    } else {
        format!(" under {scope}")
    };
    packet(
        format!("\"{query}\" names {total} symbols{where_}"),
        vec![Section {
            title: format!("Symbols named {query} ({total})"),
            priority: 3,
            essential: true,
            lines: symbols
                .iter()
                .map(|s| {
                    format!(
                        "{}  [{}{}] lines {}-{}",
                        display_target(&s.id),
                        s.kind,
                        if s.exported { ", exported" } else { "" },
                        s.range.start_line,
                        s.range.end_line
                    )
                })
                .collect(),
        }],
        vec![],
        vec![format!(
            "\"{query}\" names {total} symbols{where_}{}; none is chosen: pass one target, or narrow the scope",
            if total > symbols.len() as i64 {
                format!(" (the first {} by target listed)", symbols.len())
            } else {
                String::new()
            }
        )],
        symbols
            .iter()
            .take(2)
            .map(|s| step("explore", vec![("query", st(display_target(&s.id)))]))
            .collect(),
        obj(vec![
            ("query", st(query)),
            ("total", Value::Number(total as f64)),
            (
                "targets",
                Value::Array(symbols.iter().map(|s| st(display_target(&s.id))).collect()),
            ),
        ]),
    )
}

/// One entry point for navigation, in a single refreshed session: no query gives a brief of the repository or a
/// directory (overview and repo map) or of a file (outline, imports and dependents, exported symbols by callers and
/// effects); a query naming one symbol gives its context, with its references and its file's imports when deep; any
/// other query gives the discover matches, a repo map around them and the callers, callees and effects of the best
/// matches (for a name of several symbols, those symbols first, none chosen).
pub fn explore(session: &Session, opts: &ExploreOptions) -> Result<Packet> {
    let scope = normalize_scope(&if opts.scope.is_empty() {
        String::new()
    } else {
        normalize_file(&opts.scope, &session.workspace)
    });
    let query = opts
        .query
        .as_deref()
        .map(|q| js::trim(q).to_string())
        .filter(|q| !q.is_empty());
    let map_budget = 256.max(opts.budget / 2);
    nav!(session, graph, ctx);
    let Some(query) = query else {
        if !scope.is_empty() && workspace_files(&session.workspace)?.contains(&scope) {
            let mut parts = vec![part("outline", outline(&ctx, &scope)?, 10)];
            if session.store.get_file(&scope)?.is_some() {
                parts.push(part("deps", deps(&ctx, &scope)?, 0));
                parts.push(part(
                    "exports",
                    exported_symbols(&ctx, &scope, opts.depth)?,
                    5,
                ));
            }
            return Ok(combine(
                format!("explore {scope}"),
                "file",
                &opts.query,
                &scope,
                parts,
            ));
        }
        let indexed = session.store.files_with_symbols(&scope)?;
        let mut parts = vec![part("overview", overview(&ctx, &scope)?, 10)];
        if !indexed.is_empty() {
            let focus = indexed.join(",");
            parts.push(part(
                "map",
                repo_map(
                    &ctx,
                    if scope.is_empty() { None } else { Some(&focus) },
                    map_budget,
                )?,
                0,
            ));
        }
        return Ok(combine(
            format!(
                "explore {}",
                if scope.is_empty() {
                    "the repository"
                } else {
                    &scope
                }
            ),
            "repo",
            &opts.query,
            &scope,
            parts,
        ));
    };
    match explored_symbol(session, &query, &scope)? {
        Explored::Symbol {
            symbol,
            lines,
            outside,
        } => {
            let target = display_target(&symbol.id);
            let source = SourceView::kept(&session.workspace, session.generation);
            let mut parts = vec![part(
                "context",
                context_of(session, &graph, &symbol, lines, &source)?,
                10,
            )];
            if opts.depth == ExploreDepth::Deep {
                parts.push(part("refs", refs(&ctx, &target, "all")?, 0));
                parts.push(part("deps", deps(&ctx, &symbol.file)?, -5));
            }
            let mut p = combine(
                format!("explore {target}"),
                "symbol",
                &opts.query,
                &scope,
                parts,
            );
            if outside {
                p.caveats.insert(
                    0,
                    format!(
                        "the target {target} lies outside the scope {scope}: answered as named"
                    ),
                );
            }
            Ok(p)
        }
        other => {
            let found = discover(
                &ctx,
                &query,
                &DiscoverOptions {
                    within: DiscoverIn::All,
                    regex: false,
                    scope: &scope,
                },
            )?;
            let (kind, mut parts) = match &other {
                Explored::Ambiguous { symbols, total } => (
                    "ambiguous",
                    vec![part(
                        "ambiguous",
                        ambiguity(&query, &scope, symbols, *total),
                        20,
                    )],
                ),
                _ => ("search", vec![]),
            };
            let top_targets: Vec<String> = field(&found.data, "symbols")
                .and_then(Value::as_array)
                .unwrap_or(&[])
                .iter()
                .take(opts.depth.matches())
                .filter_map(|h| field(h, "target").and_then(Value::as_str).map(String::from))
                .collect();
            parts.push(part("discover", found, 10));
            let mut top = Vec::new();
            for t in &top_targets {
                top.push(resolve_target(&session.store, &session.workspace, t)?.symbol);
            }
            for s in &top {
                parts.push(part(
                    format!("match {}", display_target(&s.id)),
                    match_summary(session, &graph, s)?,
                    0,
                ));
            }
            if !top.is_empty() {
                parts.push(part(
                    "map",
                    repo_map(
                        &ctx,
                        Some(
                            &top.iter()
                                .map(|s| display_target(&s.id))
                                .collect::<Vec<_>>()
                                .join(","),
                        ),
                        map_budget / 2,
                    )?,
                    -10,
                ));
            }
            Ok(combine(
                format!(
                    "explore \"{query}\"{}",
                    if scope.is_empty() {
                        String::new()
                    } else {
                        format!(" under {scope}")
                    }
                ),
                kind,
                &opts.query,
                &scope,
                parts,
            ))
        }
    }
}

// ---------------------------------------------------------------- guide

pub fn guide() -> Packet {
    packet(
        "skim guide".into(),
        vec![Section::new(
            "Usage",
            GUIDE.trim_end().split('\n').map(String::from).collect(),
        )],
        vec![],
        vec![],
        vec![],
        obj(vec![("guide", st(GUIDE))]),
    )
}
