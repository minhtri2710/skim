//! Source-to-sink taint findings (src/rules/taint.ts): TS/JS through the compiler, Python, Go, Java, Rust, C#,
//! Kotlin, Ruby, PHP, Swift, Scala, Dart, C and C++ through tree-sitter scopes, both inter-procedural over resolved
//! project calls. One finding per rule, sink call and source; the evidence holds the source, the assignments it went
//! through, and the call path from the analyzed function to the sink.
//!
//! Each file's functions are analyzed apart (a fresh analyzer, so no file's results depend on another's), and the
//! findings of a file are cached under its Merkle hash: they depend on the callees it imports. A file whose results
//! are cached loads neither its compiler program nor a grammar.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use indexmap::IndexMap;
use tsrs_ast::SourceFileParseOptions;
use tsrs_core::tspath;

use super::cache::{CheckCache, PhaseFindings};
use super::taint_catalog::{compile_taint, taint_enabled};
use crate::config::RulesConfig;
use crate::extract::util::{end, line_of, start};
use crate::index::{GRAMMAR_VERSION, TS_VERSION};
use crate::js::{Object, Value};
use crate::lang::language_of;
use crate::model::{EdgeFact, FileFact, FindingFact, Location, SymbolFact, finding_id, from_js};
use crate::slice::source::SourceView;
use crate::slice::syntax_lang::is_statement_language;
use crate::slice::taint_model::{CompiledTaint, TaintHit};
use crate::slice::taint_syntax::{CallSites, SyntaxTaintAnalyzer};
use crate::slice::taint_ts::{TsTaintAnalyzer, roots, source_lines};
use crate::slice::target::display_target;
use crate::store::Store;
use crate::workspace::Workspace;

const SCOPE_TAINT_CAVEAT: &str = "tree-sitter flow: variables by lexical scope, calls followed along resolved edges (scope or lsp, confidence >= 0.75); other calls pass their arguments' taint through";

fn se(e: crate::store::StoreError) -> String {
    e.to_string()
}

fn call_edges(store: &Store) -> Result<Vec<EdgeFact>, String> {
    let mut edges = store.list_edges(Some("calls")).map_err(se)?;
    edges.extend(store.list_edges(Some("instantiates")).map_err(se)?);
    Ok(edges)
}

/// The file part of a symbol id (JS toId.slice(0, toId.indexOf("#")): without a "#", all but the last character).
fn id_file(id: &str) -> &str {
    match id.find('#') {
        Some(i) => &id[..i],
        None => id.char_indices().last().map_or("", |(i, _)| &id[..i]),
    }
}

fn read_text(ws: &Workspace, file: &str) -> Result<String, String> {
    let p = ws.abs_path(file)?;
    std::fs::read(&p)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .map_err(|e| format!("{p}: {e}"))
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

/// The top-level functions of TS/JS files that may run a taint source, by index in roots(). Source lines come from
/// each file's syntax (source_lines); a symbol holding one may run a source, and so (to a fixpoint) does a symbol
/// holding a call or construction the index resolved to such a symbol. A function runs a source when one of those
/// lines lies in it; a function that runs none yields no finding. Only the files the wanted ones reach through calls
/// are parsed, and no compiler program is loaded.
fn source_roots(
    ws: &Workspace,
    store: &Store,
    files: &[&FileFact],
    wanted: &[String],
    cfg: &CompiledTaint,
) -> Result<HashMap<String, Vec<usize>>, String> {
    let edges = call_edges(store)?;
    let known: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
    let mut callee_files: HashMap<&str, Vec<&str>> = HashMap::new();
    for e in &edges {
        let to = id_file(&e.to_id);
        if !known.contains(to) || to == e.provenance.file {
            continue;
        }
        let set = callee_files.entry(e.provenance.file.as_str()).or_default();
        if !set.contains(&to) {
            set.push(to);
        }
    }
    let mut scope: HashSet<String> = wanted.iter().cloned().collect();
    let mut pending: Vec<String> = wanted.to_vec();
    while let Some(f) = pending.pop() {
        for to in callee_files.get(f.as_str()).into_iter().flatten() {
            if scope.insert(to.to_string()) {
                pending.push(to.to_string());
            }
        }
    }
    let mut symbols: HashMap<String, Vec<SymbolFact>> = HashMap::new();
    for s in store.list_symbols(None).map_err(se)? {
        symbols.entry(s.file.clone()).or_default().push(s);
    }
    let wanted_set: HashSet<&str> = wanted.iter().map(String::as_str).collect();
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
        let text = read_text(ws, &f.path)?;
        let want = wanted_set.contains(f.path.as_str());
        let (s, ls) = file_lines(&ws.abs_path(&f.path)?, &f.path, &text, cfg, want);
        if want {
            spans.push((f.path.clone(), s));
        }
        for l in ls {
            mark(&f.path, l, &mut lines, &mut reached, &mut queue);
        }
    }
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
        if let Some(l) = language_of(&h.sink.file).and_then(|l| l.name()) {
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

/// The taint hits of each file (or the first error of its analysis), in the order of `files`.
fn analyze_syntax_files(
    ws: &Workspace,
    cfg: &CompiledTaint,
    sites: &CallSites,
    files: &[&FileFact],
) -> Vec<Result<Vec<TaintHit>, String>> {
    let slots: Vec<std::sync::Mutex<Option<Result<Vec<TaintHit>, String>>>> =
        files.iter().map(|_| Default::default()).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(files.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                let mut analyzer = SyntaxTaintAnalyzer::new(cfg, sites, |file| read_text(ws, file));
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(f) = files.get(i) else { break };
                    let out = analyzer.analyze_file(&f.path, &f.language);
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

/// Taint findings of the workspace, and the files analyzed because their results were not cached.
pub fn taint_findings(
    ws: &Workspace,
    store: &Store,
    source: &SourceView,
    config: &RulesConfig,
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
    let mut cache = CheckCache::new(store, "taint", &settings)?;
    let mut per_file: Vec<Vec<FindingFact>> = Vec::new();
    let files = store.list_files().map_err(se)?;
    let sites: OnceCell<CallSites> = OnceCell::new();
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
        let mut pending: Vec<&FileFact> = Vec::new();
        for f in &ts_files {
            match cache.get(&f.path, &f.merkle_hash) {
                Some(rows) => per_file[slots[&f.path]].extend(from_cache(rows)),
                None => pending.push(f),
            }
        }
        // a function that cannot run a source yields no finding; a file without any other needs no compiler program
        let candidates = if pending.is_empty() {
            HashMap::new()
        } else {
            let wanted: Vec<String> = pending.iter().map(|f| f.path.clone()).collect();
            source_roots(ws, store, &ts_files, &wanted, &cfg)?
        };
        let mut analyzing: Vec<&FileFact> = Vec::new();
        for f in &pending {
            if candidates.get(&f.path).is_some_and(|c| !c.is_empty()) {
                analyzing.push(f);
            } else {
                cache.set(&f.path, &f.merkle_hash, vec![]);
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
                for f in group {
                    let hits = {
                        let sf = project.source_file(&f.path)?;
                        let mut handle = project.checker(&f.path)?;
                        let mut analyzer = TsTaintAnalyzer::new(&cfg, &project, &mut handle);
                        let all = roots(sf);
                        for i in &candidates[&f.path] {
                            analyzer.analyze_root(all[*i], &f.path);
                        }
                        std::mem::take(&mut analyzer.hits)
                    };
                    let found = to_findings(&hits, &cfg, &mut symbols)?;
                    cache.set(&f.path, &f.merkle_hash, to_cache(&found));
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
            match cache.get(&f.path, &f.merkle_hash) {
                Some(rows) => per_file[slots[&f.path]].extend(from_cache(rows)),
                None => uncached.push(f),
            }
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
        // a file's hits do not depend on another's (each run starts from an empty memo), so files are analyzed on
        // several threads, one analyzer each; results are merged in file order, so the findings are deterministic
        let results = analyze_syntax_files(ws, &cfg, sites.get().expect("call sites"), &uncached);
        for (f, hits) in uncached.iter().zip(results) {
            let found = to_findings(&hits?, &cfg, &mut symbols)?;
            cache.set(&f.path, &f.merkle_hash, to_cache(&found));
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
