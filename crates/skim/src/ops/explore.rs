//! Explore routing, domain terms verification and agent guide.

use crate::error::{Error, Result};
use crate::guide::GUIDE;
use crate::nav::context::{NavContext, symbol_evidence};
use crate::nav::deps::deps;
use crate::nav::discover::{DiscoverIn, DiscoverOptions, discover};
use crate::nav::files::{in_scope, normalize_scope, workspace_files};
use crate::nav::map::repo_map;
use crate::nav::outline::{effect_text, outline};
use crate::nav::overview::overview;
use crate::nav::route::{Class, Route, Strategy, text_class};
use crate::nav::show::show;
use crate::refs::refs::refs;
use crate::slice::graph::Direction;
use crate::slice::slice::DEFAULT_DEPTH;
use crate::slice::source::{Compiler, SourceView};
use crate::slice::target::{
    ResolvedTarget, Via, declared_term, display_target, normalize_file, parse_target,
    resolve_target, term_statuses, term_symbols,
};
use skim_core::js::{self, Object, Value};
use skim_core::model::SymbolFact;
use skim_core::output::packet::{EvidenceSource, Item, Packet, Section, obj};

use super::context::{context_of, match_summary};
use super::{Session, ev, nav, num, packet, st, step, strs};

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
    let mut caveats = Vec::new();
    let mut data_parts = Object::new();
    let mut sections = Vec::new();
    let mut evidence = Vec::new();
    let mut next = Vec::new();
    for Part {
        name,
        packet,
        weight,
    } in parts
    {
        for c in packet.caveats {
            if !caveats.contains(&c) {
                caveats.push(c);
            }
        }
        sections.extend(packet.sections.into_iter().map(|s| {
            Section {
                title: format!("{name}: {}", s.title),
                priority: s.priority + weight,
                items: s
                    .items
                    .into_iter()
                    .map(|(l, i)| (l, i.under(&name).under("parts")))
                    .collect(),
                ..s
            }
        }));
        evidence.extend(packet.evidence);
        next.extend(packet.next);
        data_parts.insert(name, packet.data);
    }
    Packet {
        title,
        sections,
        evidence,
        caveats,
        next,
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
        via: Via,
        route: Route,
    },
    /// A workspace file: its brief.
    File {
        file: String,
        outside: bool,
    },
    /// "<file>:<lines|heading|key>" of a workspace file without indexed symbols: shown verified.
    Shown {
        file: String,
        outside: bool,
    },
    /// A declared term of several targets: each is a match, none chosen.
    Term {
        term: crate::config::Term,
        symbols: Vec<SymbolFact>,
    },
    Ambiguous {
        symbols: Vec<SymbolFact>,
        total: i64,
    },
    Search(Route),
}

/// What a query names. A workspace file is that file, and a target in an indexed file one symbol, even outside the
/// scope (flagged: it was named explicitly); a misspelled name fails with the file's candidates, and a target in a
/// workspace file without indexed symbols is shown as show reads it. Otherwise the scope applies first: the one
/// symbol under it whose name or qualified name is the query (case-sensitive); several with that exact name are
/// ambiguous. A query no symbol of the workspace has as its name is then a declared term (its one target, flagged when
/// outside the scope, or its several targets, none chosen; a term whose targets do not resolve is an error naming it),
/// else the one symbol under it whose name is the query without diacritics, else the one symbol under it the query
/// matches at all; anything else is a search.
fn explored_symbol(session: &Session, query: &str, scope: &str) -> Result<Explored> {
    let files = workspace_files(&session.workspace)?;
    let file = normalize_file(query, &session.workspace);
    if files.contains(&file) {
        return Ok(Explored::File {
            outside: !in_scope(&file, scope),
            file,
        });
    }
    if query.contains(':') {
        let file = parse_target(query, &session.workspace).ok().map(|t| t.file);
        if let Some(file) = file.filter(|f| files.contains(f)) {
            if session.store.get_file(&file)?.is_none() {
                return Ok(Explored::Shown {
                    outside: !in_scope(&file, scope),
                    file,
                });
            }
            let r = resolve_target(&session.store, &session.workspace, query)?;
            let outside = !in_scope(&r.symbol.file, scope);
            return Ok(Explored::Symbol {
                symbol: r.symbol,
                lines: r.lines.map(|l| (l.start as usize, l.end as usize)),
                outside,
                via: r.via,
                route: Route::new(Class::Target, Strategy::Direct),
            });
        }
    }
    let (symbols, total) = session.store.symbols_named(query, scope, AMBIGUOUS_SHOWN)?;
    if total == 1 {
        return Ok(Explored::Symbol {
            symbol: symbols.into_iter().next().expect("one"),
            lines: None,
            outside: false,
            via: Via::Named,
            route: Route::new(Class::Name, Strategy::Direct),
        });
    }
    if total > 1 {
        return Ok(Explored::Ambiguous { symbols, total });
    }
    if let Some(term) = declared_term(&session.store, &session.workspace, query)? {
        let mut symbols = term_symbols(&session.store, &session.workspace, query, term)?
            .map_err(Error::Target)?;
        if symbols.len() == 1 {
            let symbol = symbols.pop().expect("one");
            return Ok(Explored::Symbol {
                outside: !in_scope(&symbol.file, scope),
                symbol,
                lines: None,
                via: Via::Term(term.phrase.clone()),
                route: Route::new(Class::Term, Strategy::Direct),
            });
        }
        return Ok(Explored::Term {
            term: term.clone(),
            symbols,
        });
    }
    let mut folded = session.store.symbols_folded(query, scope)?;
    if folded.len() == 1 {
        return Ok(Explored::Symbol {
            symbol: folded.pop().expect("one"),
            lines: None,
            outside: false,
            via: Via::Folded,
            route: Route::new(Class::Name, Strategy::Direct),
        });
    }
    let (any, total) = session
        .store
        .search_symbols(&js::to_lower(query), scope, 1)?;
    Ok(if total == 1 {
        Explored::Symbol {
            symbol: any.into_iter().next().expect("one"),
            lines: None,
            outside: false,
            via: Via::Named,
            route: Route::new(text_class(query), Strategy::Direct).fallback(format!(
                "no symbol is named \"{query}\"; the name of one symbol contains it"
            )),
        }
    } else {
        let class = text_class(query);
        let route = match class {
            Class::Natural => Route::new(class, Strategy::Hybrid),
            Class::Identifier => Route::new(class, Strategy::Lexical).fallback(format!(
                "no symbol{} is named \"{query}\" or a declared term",
                if scope.is_empty() {
                    String::new()
                } else {
                    format!(" under {scope}")
                }
            )),
            _ => Route::new(class, Strategy::Lexical),
        };
        Explored::Search(route)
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
        vec![
            Section::new(
                format!("Exported symbols by callers ({total})"),
                if lines.is_empty() {
                    vec!["no exported symbols".into()]
                } else {
                    lines
                },
            )
            .items(&[], 0, 0..rows.len()),
        ],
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

/// The targets of a declared term of several, each a match, none chosen.
fn term_packet(term: &crate::config::Term, symbols: &[SymbolFact]) -> Packet {
    let targets: Vec<String> = symbols.iter().map(|s| display_target(&s.id)).collect();
    packet(
        format!(
            "the term \"{}\" names {} symbols",
            term.phrase,
            symbols.len()
        ),
        vec![
            Section {
                title: format!("Declared term {} ({})", term.phrase, symbols.len()),
                priority: 3,
                essential: true,
                lines: symbols
                    .iter()
                    .map(|s| {
                        format!(
                            "{}  [{}] lines {}-{}  (declared-term)",
                            display_target(&s.id),
                            s.kind,
                            s.range.start_line,
                            s.range.end_line
                        )
                    })
                    .collect(),
                ..Section::default()
            }
            .items(&["targets"], 0, 0..symbols.len()),
        ],
        vec![EvidenceSource::new("declared-term", 1.0)],
        vec![format!(
            "\"{}\" is a term declared in {} for {} targets; none is chosen{}",
            term.phrase,
            crate::config::RULES_FILE,
            symbols.len(),
            term.note
                .as_ref()
                .map_or(String::new(), |n| format!(" (note: {n})"))
        )],
        targets
            .iter()
            .take(2)
            .map(|t| step("explore", vec![("query", st(t.clone()))]))
            .collect(),
        obj(vec![
            ("phrase", st(term.phrase.clone())),
            ("source", st("declared-term")),
            (
                "targets",
                Value::Array(targets.iter().map(|t| st(t.clone())).collect()),
            ),
        ]),
    )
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
        vec![
            Section {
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
                citations: Vec::new(),
                claim: None,
                ..Section::default()
            }
            .items(&["targets"], 0, 0..symbols.len()),
        ],
        vec![],
        vec![format!(
            "\"{query}\" names {total} symbols{where_}{}; none is chosen: pass one target, or narrow the scope",
            if total > symbols.len() as i64 {
                format!(" (the first {} by call-graph rank listed)", symbols.len())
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
pub fn explore(session: &Session, compiler: &Compiler, opts: &ExploreOptions) -> Result<Packet> {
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
            return file_brief(&ctx, &scope, opts, &scope);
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
    let outside_caveat = |p: &mut Packet, what: &str| {
        p.caveats.insert(
            0,
            format!("the target {what} lies outside the scope {scope}: answered as named"),
        )
    };
    let (mut p, route) = match explored_symbol(session, &query, &scope)? {
        Explored::File { file, outside } => {
            let mut p = file_brief(&ctx, &file, opts, &scope)?;
            if outside {
                outside_caveat(&mut p, &file);
            }
            (p, Route::new(Class::File, Strategy::Direct))
        }
        Explored::Shown { file, outside } => {
            let mut p = combine(
                format!("explore {query}"),
                "show",
                &opts.query,
                &scope,
                vec![part("show", show(&ctx, &query)?, 10)],
            );
            if outside {
                outside_caveat(&mut p, &query);
            }
            (
                p,
                Route::new(Class::Target, Strategy::Direct)
                    .fallback(format!("{file} has no indexed symbols: its text is shown")),
            )
        }
        Explored::Symbol {
            symbol,
            lines,
            outside,
            via,
            route,
        } => {
            let target = display_target(&symbol.id);
            let resolved = ResolvedTarget {
                symbol: symbol.clone(),
                lines: None,
                via,
            };
            let source = SourceView::kept(
                &session.workspace,
                &session.store,
                session.generation(),
                compiler,
            );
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
                outside_caveat(&mut p, &target);
            }
            resolved.annotate(&mut p, &query);
            (p, route)
        }
        other => {
            let found = discover(
                &ctx,
                &query,
                &DiscoverOptions {
                    within: DiscoverIn::All,
                    regex: false,
                    scope: &scope,
                    embed: None,
                },
            )?;
            let (kind, mut parts, route) = match &other {
                Explored::Ambiguous { symbols, total } => (
                    "ambiguous",
                    vec![part(
                        "ambiguous",
                        ambiguity(&query, &scope, symbols, *total),
                        20,
                    )],
                    Route::new(Class::Name, Strategy::Lexical)
                        .fallback(format!("\"{query}\" names {total} symbols; none is chosen")),
                ),
                Explored::Term { term, symbols } => (
                    "term",
                    vec![part("term", term_packet(term, symbols), 20)],
                    Route::new(Class::Term, Strategy::Term),
                ),
                Explored::Search(route) => ("search", vec![], route.clone()),
                _ => unreachable!("answered above"),
            };
            parts.push(part("discover", found.packet, 10));
            let mut top = match &other {
                Explored::Term { symbols, .. } => symbols.clone(),
                _ => Vec::new(),
            };
            let cap = opts.depth.matches().max(top.len());
            for hit in &found.symbols {
                if top.len() >= cap {
                    break;
                }
                let s = resolve_target(&session.store, &session.workspace, &hit.target)?.symbol;
                if !top.iter().any(|t| t.id == s.id) {
                    top.push(s);
                }
            }
            for s in &top {
                parts.push(part(
                    format!("match {}", display_target(&s.id)),
                    match_summary(session, &graph, s)?,
                    0,
                ));
            }
            // only a description is ranked by the graph: a name or a literal is answered by its matches alone
            if route.strategy == Strategy::Hybrid && !top.is_empty() {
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
            (
                combine(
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
                ),
                route,
            )
        }
    };
    route.annotate(&mut p);
    Ok(p)
}

/// The brief of one workspace file: its outline, and for an indexed file its imports and dependents and its exported
/// symbols by callers and effects.
fn file_brief(ctx: &NavContext, file: &str, opts: &ExploreOptions, scope: &str) -> Result<Packet> {
    let mut parts = vec![part("outline", outline(ctx, file)?, 10)];
    if ctx.store.get_file(file)?.is_some() {
        parts.push(part("deps", deps(ctx, file)?, 0));
        parts.push(part("exports", exported_symbols(ctx, file, opts.depth)?, 5));
    }
    Ok(combine(
        format!("explore {file}"),
        "file",
        &opts.query,
        scope,
        parts,
    ))
}

// ---------------------------------------------------------------- terms

/// The declared terms (terms in .skim-rules.yaml) against the index: each with the symbols its targets name, or why a
/// target names none; and whether any term has a problem (stale, missing, ambiguous, shadowed, duplicate).
pub fn terms(session: &Session) -> Result<(Packet, bool)> {
    let statuses = term_statuses(&session.store, &session.workspace)?;
    let problems = statuses.iter().filter(|s| s.status() != "ok").count();
    let mut sections = Vec::new();
    let mut data = Vec::new();
    for (n, t) in statuses.iter().enumerate() {
        let status = t.status();
        let mut lines = vec![format!("status: {status}")];
        if let Some(s) = &t.shadowed_by {
            lines.push(format!(
                "shadowed: {s} has this name, so the term never applies (an exact symbol always wins)"
            ));
        }
        if t.duplicate {
            lines.push("duplicate: several targets name one symbol".into());
        }
        let mut targets = Vec::new();
        for (text, r) in &t.targets {
            match r {
                Ok(s) => {
                    lines.push(format!(
                        "{text} -> {}  [{}] lines {}-{}",
                        display_target(&s.id),
                        s.kind,
                        s.range.start_line,
                        s.range.end_line
                    ));
                    targets.push(obj(vec![
                        ("declared", st(text.clone())),
                        ("target", st(display_target(&s.id))),
                    ]));
                }
                Err(why) => {
                    lines.push(format!("{text}: {why}"));
                    targets.push(obj(vec![
                        ("declared", st(text.clone())),
                        ("error", st(why.clone())),
                    ]));
                }
            }
        }
        sections.push(
            Section {
                title: format!("terms.{n} \"{}\"", t.term.phrase),
                priority: if status == "ok" { 0 } else { 5 },
                required: if status == "ok" { vec![] } else { vec![0] },
                lines,
                ..Section::default()
            }
            .whole(Item::new(&[], n)),
        );
        let mut fields = vec![
            ("phrase", st(t.term.phrase.clone())),
            ("key", st(t.term.key())),
            ("status", st(status)),
            ("targets", Value::Array(targets)),
        ];
        if let Some(s) = &t.shadowed_by {
            fields.push(("shadowedBy", st(s.clone())));
        }
        if let Some(note) = &t.term.note {
            fields.push(("note", st(note.clone())));
        }
        data.push(obj(fields));
    }
    if sections.is_empty() {
        sections.push(Section::new(
            "Terms (0)",
            vec![format!(
                "no terms declared: add terms: [{{phrase, targets: [<target>...], note?}}] to {}",
                crate::config::RULES_FILE
            )],
        ));
    }
    let next = statuses
        .iter()
        .flat_map(|t| t.targets.iter())
        .find_map(|(_, r)| r.as_ref().ok())
        .map(|s| vec![step("context", vec![("target", st(display_target(&s.id)))])])
        .unwrap_or_default();
    Ok((
        packet(
            format!(
                "declared terms ({}): {}",
                statuses.len(),
                if problems == 0 {
                    "no problems".to_string()
                } else {
                    format!("{problems} with problems")
                }
            ),
            sections,
            vec![EvidenceSource::new("declared-term", 1.0)],
            vec![format!(
                "terms are declared in {}: a query no symbol has as its name and whose words equal a phrase (case and diacritics aside) names the term's targets; nothing is run or fetched",
                crate::config::RULES_FILE
            )],
            next,
            Value::Array(data),
        ),
        problems > 0,
    ))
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
