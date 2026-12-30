//! Source-to-sink taint findings (src/rules/taint.ts): TS/JS through the compiler, Python, Go, Java, Rust, C#,
//! Kotlin, Ruby, PHP, Swift, Scala, Dart, C and C++ through tree-sitter scopes, both inter-procedural over resolved
//! project calls. One finding per rule, sink call and source; the evidence holds the source, the assignments it went
//! through, and the call path from the analyzed function to the sink.
//!
//! Each file's functions are analyzed apart: the findings of a file do not depend on which files were analyzed
//! before it (function summaries, see slice/summary.rs, replay under the frames of the call that reuses them). They
//! are cached under the file's facts key (its content with the interfaces it imports) together with the facts key of
//! every file the analysis read: the callees it ran and, for TS/JS, the files its calls reach, which the source
//! prefilter looked through. An edit to a file that none of those reads leaves the cached findings alone. A file
//! whose results are cached loads neither its compiler program nor a grammar.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use tsrs_ast::SourceFileParseOptions;
use tsrs_core::tspath;

use super::cache::{CheckCache, PhaseFindings};
use super::taint_catalog::{compile_taint, taint_enabled};
use crate::config::RulesConfig;
use crate::extract::util::{end, line_of, start};
use crate::index::{GRAMMAR_VERSION, TS_VERSION};
use crate::lang::language_of;
use crate::slice::source::SourceView;
use crate::slice::syntax_lang::is_statement_language;
use crate::slice::taint_model::{CompiledTaint, TaintHit};
use crate::slice::taint_syntax::{CallSites, SyntaxTaintAnalyzer};
use crate::slice::taint_ts::{TsTaintAnalyzer, roots, source_lines, summaries};
use crate::slice::target::display_target;
use crate::store::{Store, StoreError};
use crate::workspace::Workspace;
use skim_core::js::{Object, Value};
use skim_core::model::{
    EdgeFact, FileFact, FindingFact, Location, SymbolFact, finding_id, from_js, sha256,
};

const SCOPE_TAINT_CAVEAT: &str = "tree-sitter flow: variables by lexical scope, calls followed along resolved edges (scope or lsp, confidence >= 0.75); other calls pass their arguments' taint through";

fn se(e: StoreError) -> String {
    e.to_string()
}

const CALL_KINDS: [&str; 2] = ["calls", "instantiates"];

fn call_edges(store: &Store) -> Result<Vec<EdgeFact>, String> {
    let mut edges = Vec::new();
    for kind in CALL_KINDS {
        edges.extend(store.list_edges(Some(kind)).map_err(se)?);
    }
    Ok(edges)
}

/// The text of an indexed file, which must be the text its facts and cached findings are of.
fn read_text(
    ws: &Workspace,
    hashes: &HashMap<String, String>,
    file: &str,
) -> Result<String, String> {
    let p = ws.abs_path(file)?;
    let text = std::fs::read(&p)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .map_err(|e| format!("{p}: {e}"))?;
    if hashes.get(file) != Some(&sha256(&text)) {
        return Err(crate::cite::stale(file, "changed since it was indexed").to_string());
    }
    Ok(text)
}

fn content_hashes(store: &Store) -> Result<HashMap<String, String>, String> {
    Ok(store
        .files()
        .map_err(se)?
        .iter()
        .map(|f| (f.path.clone(), f.content_hash.clone()))
        .collect())
}

/// Root spans (when wanted) and source lines of a TS/JS file, from a parse of its own freed afterwards.
fn file_lines(
    abs: &str,
    path: &str,
    text: &str,
    cfg: &CompiledTaint,
    want_spans: bool,
) -> (Vec<(i64, i64)>, Vec<i64>) {
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let _scratch = region.enter_scratch();
    let opts = SourceFileParseOptions {
        file_name: abs.to_string(),
        path: tspath::Path::new(abs),
        ..Default::default()
    };
    let sf = tsrs_parser::parse_source_file(
        opts,
        text,
        tsrs_core::ensure_script_kind_from_file_name(abs),
    );
    let spans = if want_spans {
        roots(sf)
            .into_iter()
            .map(|f| (line_of(sf, start(f)), line_of(sf, end(f))))
            .collect()
    } else {
        vec![]
    };
    (spans, source_lines(sf, path, cfg))
}

/// The call graph between the TS/JS files of a project: an edge from a file to each other file its calls reach.
struct FileGraph<'a> {
    files: &'a [&'a FileFact],
    index: HashMap<&'a str, usize>,
    adj: Vec<Vec<usize>>,
}

impl<'a> FileGraph<'a> {
    fn new(files: &'a [&'a FileFact], links: &[(String, String)]) -> Self {
        let index: HashMap<&str, usize> = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.as_str(), i))
            .collect();
        let mut adj: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
        for (caller, callee) in links {
            let (Some(&from), Some(&to)) = (index.get(caller.as_str()), index.get(callee.as_str()))
            else {
                continue;
            };
            if from != to {
                adj[from].push(to);
            }
        }
        for list in &mut adj {
            list.sort_unstable();
            list.dedup();
        }
        FileGraph { files, index, adj }
    }

    /// Strongly connected components, a component after every component it calls into (Tarjan, iterative).
    fn components(&self) -> Vec<Vec<usize>> {
        let n = self.adj.len();
        let mut order = vec![usize::MAX; n];
        let mut low = vec![0usize; n];
        let mut on_stack = vec![false; n];
        let mut stack: Vec<usize> = Vec::new();
        let mut out: Vec<Vec<usize>> = Vec::new();
        let mut next = 0;
        for root in 0..n {
            if order[root] != usize::MAX {
                continue;
            }
            order[root] = next;
            low[root] = next;
            next += 1;
            stack.push(root);
            on_stack[root] = true;
            let mut work: Vec<(usize, usize)> = vec![(root, 0)];
            while let Some(&(v, i)) = work.last() {
                if let Some(&w) = self.adj[v].get(i) {
                    work.last_mut().expect("a frame").1 += 1;
                    if order[w] == usize::MAX {
                        order[w] = next;
                        low[w] = next;
                        next += 1;
                        stack.push(w);
                        on_stack[w] = true;
                        work.push((w, 0));
                    } else if on_stack[w] {
                        low[v] = low[v].min(order[w]);
                    }
                    continue;
                }
                work.pop();
                if low[v] == order[v] {
                    let mut members = Vec::new();
                    loop {
                        let w = stack.pop().expect("a member");
                        on_stack[w] = false;
                        members.push(w);
                        if w == v {
                            break;
                        }
                    }
                    out.push(members);
                }
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[v]);
                }
            }
        }
        out
    }

    /// Per file, one digest of everything its calls can reach: the facts keys of the files of its component and the
    /// digests of the components it calls into. A change to a reachable file, call edge or removal changes it. The
    /// work is linear in files and edges and the storage one digest per file, whatever the depth of the chains or
    /// the size of the cycles.
    fn scope_digests(&self, keys: &HashMap<String, String>) -> Result<Vec<String>, String> {
        let comps = self.components();
        let mut comp_of = vec![usize::MAX; self.files.len()];
        for (c, members) in comps.iter().enumerate() {
            for &m in members {
                comp_of[m] = c;
            }
        }
        let mut done: Vec<String> = Vec::with_capacity(comps.len());
        for (c, members) in comps.iter().enumerate() {
            let mut names: Vec<usize> = members.clone();
            names.sort_by(|a, b| self.files[*a].path.cmp(&self.files[*b].path));
            let mut text = String::new();
            for &m in &names {
                let path = &self.files[m].path;
                let key = keys
                    .get(path)
                    .ok_or_else(|| format!("{path} has no facts key: the index is not current"))?;
                text.push_str(&format!("m\0{path}\0{key}\n"));
            }
            let mut below: Vec<&str> = members
                .iter()
                .flat_map(|&m| &self.adj[m])
                .filter(|&&w| comp_of[w] != c)
                .map(|&w| done[comp_of[w]].as_str())
                .collect();
            below.sort_unstable();
            below.dedup();
            for d in below {
                text.push_str(&format!("s\0{d}\n"));
            }
            done.push(sha256(&text));
        }
        Ok((0..self.files.len())
            .map(|f| done[comp_of[f]].clone())
            .collect())
    }

    /// The files the given ones reach, themselves included, as one set.
    fn reachable_from_all(&self, from: &[String]) -> HashSet<String> {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut pending: Vec<usize> = from
            .iter()
            .filter_map(|p| self.index.get(p.as_str()).copied())
            .collect();
        while let Some(f) = pending.pop() {
            if seen.insert(f) {
                pending.extend(self.adj[f].iter().copied());
            }
        }
        seen.into_iter()
            .map(|i| self.files[i].path.clone())
            .collect()
    }
}

/// The top-level functions of TS/JS files that may run a taint source, by index in roots(). Source lines come from
/// each file's syntax (source_lines); a symbol holding one may run a source, and so (to a fixpoint) does a symbol
/// holding a call or construction the index resolved to such a symbol. A function runs a source when one of those
/// lines lies in it; a function that runs none yields no finding. Only the files the wanted ones reach through calls
/// are parsed, and no compiler program is loaded.
fn source_roots(
    ws: &Workspace,
    store: &Store,
    graph: &FileGraph,
    wanted: &[String],
    cfg: &CompiledTaint,
) -> Result<HashMap<String, Vec<usize>>, String> {
    let files = graph.files;
    let scope = graph.reachable_from_all(wanted);
    let mut symbols: HashMap<String, Vec<SymbolFact>> = HashMap::new();
    for s in store.list_symbols(None).map_err(se)? {
        symbols.entry(s.file.clone()).or_default().push(s);
    }
    let wanted_set: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    let hashes = content_hashes(store)?;
    let mut spans: Vec<(String, Vec<(i64, i64)>)> = Vec::new();
    let mut lines: HashMap<String, Vec<i64>> = HashMap::new();
    let mut reached: HashSet<String> = HashSet::new();
    let mut queue: Vec<String> = Vec::new();
    let mark = |file: &str,
                line: i64,
                lines: &mut HashMap<String, Vec<i64>>,
                reached: &mut HashSet<String>,
                queue: &mut Vec<String>| {
        lines.entry(file.to_string()).or_default().push(line);
        for s in symbols.get(file).into_iter().flatten() {
            if s.range.start_line > line || line > s.range.end_line {
                continue;
            }
            if reached.insert(s.id.clone()) {
                queue.push(s.id.clone());
            }
        }
    };
    for f in files {
        if !scope.contains(&f.path) {
            continue;
        }
        let text = read_text(ws, &hashes, &f.path)?;
        let want = wanted_set.contains(f.path.as_str());
        let (s, ls) = file_lines(&ws.abs_path(&f.path)?, &f.path, &text, cfg, want);
        if want {
            spans.push((f.path.clone(), s));
        }
        for l in ls {
            mark(&f.path, l, &mut lines, &mut reached, &mut queue);
        }
    }
    let edges = call_edges(store)?;
    let mut callers: HashMap<&str, Vec<&EdgeFact>> = HashMap::new();
    for e in &edges {
        if scope.contains(&e.provenance.file) {
            callers.entry(e.to_id.as_str()).or_default().push(e);
        }
    }
    while let Some(id) = queue.pop() {
        for e in callers.get(id.as_str()).into_iter().flatten() {
            mark(
                &e.provenance.file,
                e.provenance.start_line,
                &mut lines,
                &mut reached,
                &mut queue,
            );
        }
    }
    let mut out = HashMap::new();
    for (file, list) in spans {
        let marked = lines.get(&file).map(Vec::as_slice).unwrap_or(&[]);
        out.insert(
            file,
            list.iter()
                .enumerate()
                .filter(|(_, (s, e))| marked.iter().any(|l| s <= l && l <= e))
                .map(|(i, _)| i)
                .collect(),
        );
    }
    Ok(out)
}

/// The innermost symbol whose range holds a line; the module when none does.
pub fn symbol_at(symbols: &[SymbolFact], line: i64) -> Option<&SymbolFact> {
    let mut best: Option<&SymbolFact> = None;
    for s in symbols {
        if s.range.start_line > line || s.range.end_line < line {
            continue;
        }
        if best.is_none_or(|b| {
            s.range.end_line - s.range.start_line <= b.range.end_line - b.range.start_line
        }) {
            best = Some(s);
        }
    }
    best
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<Object>(),
    )
}

fn s(v: &str) -> Value {
    Value::str(v)
}

/// Findings of hits in order; a finding id seen before keeps its first trace.
fn to_findings(
    hits: &[TaintHit],
    cfg: &CompiledTaint,
    symbols: &mut dyn FnMut(&str) -> Result<Vec<SymbolFact>, String>,
) -> Result<Vec<FindingFact>, String> {
    let mut by_id: IndexMap<String, FindingFact> = IndexMap::new();
    for h in hits {
        let rule = cfg
            .rules
            .get(&h.rule)
            .ok_or_else(|| format!("unknown taint rule {}", h.rule))?;
        let rule_id = format!("taint:{}", h.rule);
        let location = Location {
            file: h.sink.file.clone(),
            start_line: h.sink.start_line as i64,
            end_line: h.sink.end_line as i64,
        };
        let id = finding_id(&rule_id, &location, &[format!("source:{}", h.trace.at)]);
        if by_id.contains_key(&id) {
            continue;
        }
        let mut path = Vec::new();
        for f in &h.frames {
            let syms = symbols(&f.file)?;
            let target = match symbol_at(&syms, f.fn_start as i64) {
                Some(s) => display_target(&s.id),
                None => format!("{}:{}", f.file, f.fn_start),
            };
            path.push(obj(vec![
                ("target", Value::str(target)),
                ("at", Value::str(format!("{}:{}", f.file, f.at))),
            ]));
        }
        let mut provenance = vec![
            ("source", s(h.source)),
            ("confidence", Value::Number(h.confidence)),
        ];
        if h.source == "scope" {
            provenance.push(("detail", s(SCOPE_TAINT_CAVEAT)));
        }
        let mut evidence = vec![
            ("rule", s(&h.rule)),
            (
                "source",
                obj(vec![("text", s(&h.trace.text)), ("at", s(&h.trace.at))]),
            ),
            (
                "steps",
                Value::Array(h.trace.steps.iter().map(|x| s(x)).collect()),
            ),
            (
                "sink",
                obj(vec![
                    ("text", s(&h.sink.text)),
                    (
                        "at",
                        Value::str(format!("{}:{}", h.sink.file, h.sink.start_line)),
                    ),
                ]),
            ),
            ("path", Value::Array(path)),
            ("provenance", obj(provenance)),
        ];
        if let Some(l) = language_of(&h.sink.file) {
            evidence.push(("language", s(l)));
        }
        by_id.insert(
            id.clone(),
            FindingFact {
                id,
                rule_id,
                severity: rule.severity.clone(),
                message: format!(
                    "{}: {} ({}) reaches {}",
                    rule.title, h.trace.text, h.trace.at, h.sink.text
                ),
                location,
                evidence: obj(evidence),
            },
        );
    }
    Ok(by_id.into_values().collect())
}

fn from_cache(rows: Vec<Value>) -> Vec<FindingFact> {
    rows.iter().map(from_js::finding).collect()
}

fn to_cache(found: &[FindingFact]) -> Vec<Value> {
    found.iter().map(FindingFact::to_js).collect()
}

/// Per file a digest of all the analysis of a statement language reads of it: its text, its symbols and the calls the
/// index resolved in it, with what decides whether each is followed. A callee's own file is one the analysis read.
/// Each record is hashed into its file's digest as it is read: the text of all of them is large.
fn analysis_inputs(store: &Store) -> Result<HashMap<String, String>, StoreError> {
    let mut digests: HashMap<String, String> = store
        .files()?
        .iter()
        .map(|f| (f.path.clone(), format!("{} {}", f.language, f.content_hash)))
        .collect();
    let mut add = |file: &str, record: std::fmt::Arguments| {
        if let Some(d) = digests.get_mut(file) {
            *d = sha256(&format!("{d}\n{record}"));
        }
    };
    let symbols = store.list_symbols(None)?;
    for s in &symbols {
        add(&s.file, format_args!("{s:?}"));
    }
    let by_id: HashMap<&str, &SymbolFact> = symbols.iter().map(|s| (s.id.as_str(), s)).collect();
    for kind in CALL_KINDS {
        store.each_edge(kind, |e| {
            let to = by_id
                .get(e.to_id.as_str())
                .map(|s| (&s.kind, &s.name, &s.file));
            add(&e.provenance.file, format_args!("{e:?} {to:?}"));
        })?;
    }
    Ok(digests)
}

/// The files of a statement language another index of the project found nothing in, where all the analysis read is the
/// same in both, each with the files it read.
fn clean_in(
    cache: &CheckCache,
    store: &Store,
    other: &Store,
) -> Result<HashMap<String, BTreeSet<String>>, StoreError> {
    let (mut clean, theirs) = other.transaction(|| -> Result<_, StoreError> {
        let clean = cache.empty_in(other)?;
        let theirs = if clean.is_empty() {
            HashMap::new()
        } else {
            analysis_inputs(other)?
        };
        Ok((clean, theirs))
    })?;
    if clean.is_empty() {
        return Ok(clean);
    }
    let ours = analysis_inputs(store)?;
    let same = |f: &String| ours.get(f).is_some_and(|d| theirs.get(f) == Some(d));
    clean.retain(|f, read| same(f) && read.iter().all(same));
    Ok(clean)
}

/// The taint hits of each file and the files its analysis read (or the first error of its analysis), in the order
/// of `files`.
type Analyzed = Result<(Vec<TaintHit>, Vec<String>), String>;

fn analyze_syntax_files(
    ws: &Workspace,
    hashes: &HashMap<String, String>,
    cfg: &CompiledTaint,
    sites: &CallSites,
    files: &[&FileFact],
) -> Vec<Analyzed> {
    let slots: Vec<std::sync::Mutex<Option<Analyzed>>> =
        files.iter().map(|_| Default::default()).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(files.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut analyzer =
                    SyntaxTaintAnalyzer::new(cfg, sites, |file| read_text(ws, hashes, file));
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(f) = files.get(i) else { break };
                    let out = analyzer
                        .analyze_file(&f.path, &f.language)
                        .map(|hits| (hits, analyzer.walked()));
                    *slots[i].lock().unwrap() = Some(out);
                }
                analyzer.dispose();
            });
        }
    });
    slots
        .into_iter()
        .map(|s| s.into_inner().unwrap().expect("every file analyzed"))
        .collect()
}

/// Taint findings of the workspace, and the files analyzed because their results were not cached. beside: another index
/// of the project, of another revision; what it found clean and is the same here is not analyzed again.
pub fn taint_findings(
    ws: &Workspace,
    store: &Store,
    source: &SourceView,
    config: &RulesConfig,
    beside: Option<&Store>,
) -> Result<PhaseFindings<FindingFact>, String> {
    if !taint_enabled(config) {
        return Ok(PhaseFindings {
            findings: vec![],
            analyzed: vec![],
        });
    }
    let cfg = compile_taint(config)?;
    let settings = Value::Array(vec![
        config.get("taint").clone(),
        s(TS_VERSION),
        s(GRAMMAR_VERSION),
    ]);
    let mut cache = CheckCache::new(ws, store, "taint", &settings)?;
    let mut per_file: Vec<Vec<FindingFact>> = Vec::new();
    let files = store.files().map_err(se)?;
    let keys = store.facts_keys().map_err(se)?;
    let key_of = |f: &str| -> Result<&String, String> {
        keys.get(f)
            .ok_or_else(|| format!("{f} has no facts key: the index is not current"))
    };
    let sites: OnceCell<CallSites> = OnceCell::new();
    let clean: OnceCell<HashMap<String, BTreeSet<String>>> = OnceCell::new();
    let mut symbols_of: HashMap<String, Vec<SymbolFact>> = HashMap::new();
    let mut symbols = |file: &str| -> Result<Vec<SymbolFact>, String> {
        if let Some(l) = symbols_of.get(file) {
            return Ok(l.clone());
        }
        let l = store.list_symbols(Some(file)).map_err(se)?;
        symbols_of.insert(file.to_string(), l.clone());
        Ok(l)
    };
    for wp in &ws.projects {
        let own: Vec<&FileFact> = files
            .iter()
            .filter(|f| ws.project_of(&f.path).is_some_and(|p| p.name == wp.name))
            .collect();
        let ts_files: Vec<&FileFact> = own
            .iter()
            .copied()
            .filter(|f| f.language == "typescript" || f.language == "javascript")
            .collect();
        // one result list per file, TS/JS first, filled in any order: the merged findings keep this order
        let mut slots: HashMap<String, usize> = HashMap::new();
        for f in ts_files.iter().chain(
            own.iter()
                .filter(|o| is_statement_language(Some(&o.language))),
        ) {
            slots.insert(f.path.clone(), per_file.len());
            per_file.push(Vec::new());
        }
        // TS/JS one tsconfig program at a time, each released when its files are done
        let links = if ts_files.is_empty() {
            Vec::new()
        } else {
            store.call_file_links().map_err(se)?
        };
        let graph = FileGraph::new(&ts_files, &links);
        let scopes = graph.scope_digests(&keys)?;
        let scope_of = |f: &str| &scopes[graph.index[f]];
        let mut pending: Vec<&FileFact> = Vec::new();
        for f in &ts_files {
            match cache.get_reading(&f.path, scope_of(&f.path), &keys) {
                Some(rows) => per_file[slots[&f.path]].extend(from_cache(rows)),
                None => pending.push(f),
            }
        }
        // a function that cannot run a source yields no finding; a file without any other needs no compiler program
        let candidates = if pending.is_empty() {
            HashMap::new()
        } else {
            let wanted: Vec<String> = pending.iter().map(|f| f.path.clone()).collect();
            source_roots(ws, store, &graph, &wanted, &cfg)?
        };
        let mut analyzing: Vec<&FileFact> = Vec::new();
        for f in &pending {
            if candidates.get(&f.path).is_some_and(|c| !c.is_empty()) {
                analyzing.push(f);
            } else {
                cache.set_reading(&f.path, scope_of(&f.path), &BTreeSet::new(), &keys, vec![]);
            }
        }
        if let Some(first) = analyzing.first() {
            let project = source.loaded(&first.path)?;
            let mut groups: BTreeMap<usize, Vec<&FileFact>> = BTreeMap::new();
            for f in &analyzing {
                groups
                    .entry(project.program_index(&f.path)?)
                    .or_default()
                    .push(f);
            }
            for group in groups.values() {
                // summaries are of one compiler program: a file seen by two programs has two sets of types
                let mut sums = summaries();
                for f in group {
                    let (hits, walked) = {
                        let sf = project.source_file(&f.path)?;
                        let mut handle = project.checker(&f.path)?;
                        let mut analyzer =
                            TsTaintAnalyzer::new(&cfg, &project, &mut handle, &mut sums);
                        let all = roots(sf);
                        for i in &candidates[&f.path] {
                            analyzer.analyze_root(all[*i], &f.path);
                        }
                        (std::mem::take(&mut analyzer.hits), analyzer.walked())
                    };
                    let found = to_findings(&hits, &cfg, &mut symbols)?;
                    // the scope digest covers the files its calls reach; the files the walk read are named too
                    let read: BTreeSet<String> = walked.into_iter().collect();
                    cache.set_reading(&f.path, scope_of(&f.path), &read, &keys, to_cache(&found));
                    per_file[slots[&f.path]].extend(found);
                }
                project.release_program(&group[0].path);
            }
        }
        let mut uncached: Vec<&FileFact> = Vec::new();
        for f in &own {
            if !is_statement_language(Some(&f.language)) {
                continue;
            }
            match cache.get_reading(&f.path, key_of(&f.path)?, &keys) {
                Some(rows) => per_file[slots[&f.path]].extend(from_cache(rows)),
                None => uncached.push(f),
            }
        }
        if let Some(other) = beside.filter(|_| !uncached.is_empty()) {
            // an index that cannot be read saves no work
            let clean = clean.get_or_init(|| clean_in(&cache, store, other).unwrap_or_default());
            let mut left = Vec::new();
            for f in uncached {
                match clean.get(&f.path) {
                    Some(read) => cache.set_empty(&f.path, key_of(&f.path)?, read, &keys),
                    None => left.push(f),
                }
            }
            uncached = left;
        }
        if uncached.is_empty() {
            continue;
        }
        if sites.get().is_none() {
            let _ = sites.set(CallSites::new(
                call_edges(store)?,
                store.list_symbols(None).map_err(se)?,
            ));
        }
        // a file's hits do not depend on which files were analyzed before it (summaries replay under the reusing
        // call's frames), so files are analyzed on several threads, one analyzer each; results are merged in file
        // order, so the findings are deterministic
        let hashes = content_hashes(store)?;
        let results = analyze_syntax_files(
            ws,
            &hashes,
            &cfg,
            sites.get().expect("call sites"),
            &uncached,
        );
        for (f, out) in uncached.iter().zip(results) {
            let (hits, walked) = out?;
            let found = to_findings(&hits, &cfg, &mut symbols)?;
            let read: BTreeSet<String> = walked.iter().cloned().collect();
            cache.set_reading(&f.path, key_of(&f.path)?, &read, &keys, to_cache(&found));
            per_file[slots[&f.path]].extend(found);
        }
    }
    cache.save()?;
    // a sink reached from several files is reported once, with the first file's trace
    let mut by_id: IndexMap<String, FindingFact> = IndexMap::new();
    for list in per_file {
        for f in list {
            by_id.entry(f.id.clone()).or_insert(f);
        }
    }
    Ok(PhaseFindings {
        findings: by_id.into_values().collect(),
        analyzed: cache.analyzed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{frontend::Native, index_workspace};
    use crate::store::open_database;
    use crate::tmpdir::TmpDir;

    /// Every column of the files, symbols and calls is in the digest or is named here as one the analysis does not
    /// read, a new one too.
    #[test]
    fn every_column_an_analysis_reads_is_in_the_digest() {
        let root = TmpDir::new("taint-digest");
        for (name, text) in [
            (
                "run.py",
                "class Box:\n    pass\n\ndef run(q):\n    return q\n",
            ),
            (
                "app.py",
                "from run import run, Box\n\ndef view(q):\n    Box()\n    run(q)\n",
            ),
        ] {
            std::fs::write(root.join(name), text).unwrap();
        }
        let ws = crate::workspace::load_workspace(root.str()).unwrap();
        let store = open_database(":memory:").unwrap();
        index_workspace(&ws, &store, &Native).unwrap();
        // without the constraints that refuse some of the changes
        store.db.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        for t in ["files", "symbols", "edges"] {
            store
                .db
                .execute_batch(&format!(
                    "CREATE TABLE loose AS SELECT * FROM {t}; DROP TABLE {t}; ALTER TABLE loose RENAME TO {t};"
                ))
                .unwrap();
        }
        let before = analysis_inputs(&store).unwrap();
        assert_eq!(before.len(), 2);
        let mut unread = Vec::new();
        let mut callee = 0;
        for (t, rows) in [
            ("files", "path = 'app.py'"),
            ("symbols", "name = 'run' AND kind = 'function'"),
            ("edges", "kind = 'calls'"),
            ("edges", "kind = 'instantiates'"),
        ] {
            let columns: Vec<String> = store
                .db
                .prepare(&format!("SELECT name FROM pragma_table_info('{t}')"))
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            for c in columns {
                store.db.execute_batch("SAVEPOINT one").unwrap();
                let n = store
                    .db
                    .execute(
                        &format!(
                            "UPDATE {t} SET {c} = CASE typeof({c}) WHEN 'integer' THEN 1 - {c} WHEN 'real' THEN {c} / 2
                             WHEN 'null' THEN 'z' ELSE {c} || 'z' END WHERE {rows}"
                        ),
                        [],
                    )
                    .unwrap();
                assert!(n > 0, "{t} {rows}");
                let now = analysis_inputs(&store).unwrap();
                if now == before {
                    unread.push(format!("{t}.{c}"));
                }
                // what decides whether a call is followed is in the digest of the caller's file too
                if t == "symbols" && ["kind", "name", "file"].contains(&c.as_str()) {
                    assert_ne!(now["app.py"], before["app.py"], "{c} of a callee");
                    callee += 1;
                }
                store
                    .db
                    .execute_batch("ROLLBACK TO one; RELEASE one")
                    .unwrap();
            }
        }
        assert_eq!(
            unread,
            [
                "files.project",
                "files.merkle_hash",
                "files.secrets",
                "files.concealed",
                // of imports only
                "edges.dependency_types",
                "edges.dependency_types",
            ]
        );
        assert_eq!(callee, 3);
        assert_eq!(analysis_inputs(&store).unwrap(), before);
    }
}
