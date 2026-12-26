//! Blast radius of a change: symbols, entry points, service links and tests a diff affects (src/blast/blast.ts).

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use indexmap::IndexMap;

use super::exports::{EQUALS, Exports};
use super::git::{FileDiff, LineRange};
use super::heads::Same;
use super::loss::{
    ChangedReexport, Lost, LostEffect, LostEntry, LostReexport, LostSymbol, MovedSymbol, Unclear,
    go_build,
};
use super::names::{Act, Child, Imports, Listed, Module, Names, Reach, Reexport, Step};
use super::pairs::{Pairs, Twin, changed_symbols, file_of, indexed, moves};
use crate::error::Result;
use crate::lang::{is_typescript_family, language_of};
use crate::link::services::service_of;
use crate::nav::surface::dynamic_target;
use crate::npath;
use crate::slice::graph::{CallGraph, Direction};
use crate::slice::target::{display_target, line_target};
use crate::store::Store;
use skim_core::js::{self, Value};
use skim_core::model::{
    EdgeFact, EffectFact, EntryPointFact, MODULE_NAME, RouteFact, SymbolFact, route_key,
};
use skim_core::output::packet::obj;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    Safe,
    Watch,
    Breaking,
}

impl Classification {
    pub fn name(self) -> &'static str {
        match self {
            Classification::Safe => "SAFE",
            Classification::Watch => "WATCH",
            Classification::Breaking => "BREAKING",
        }
    }

    fn rank(self) -> i32 {
        self as i32
    }

    pub fn exit_code(self) -> i32 {
        self.rank()
    }
}

fn worse(a: Classification, b: Classification) -> Classification {
    if a.rank() >= b.rank() { a } else { b }
}

const REACH_DEPTH: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct EffectSummary {
    pub kind: String,
    pub operation: String,
    pub target: String,
    pub idempotent: bool,
}

impl EffectSummary {
    fn to_js(&self) -> Value {
        obj(vec![
            ("kind", Value::str(self.kind.clone())),
            ("operation", Value::str(self.operation.clone())),
            ("target", Value::str(self.target.clone())),
            ("idempotent", Value::Bool(self.idempotent)),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct ReachingEntry {
    pub target: String,
    pub detail: String,
    pub retryable: bool,
    pub path: Vec<String>,
    pub confidence: f64,
}

#[derive(Clone, Debug)]
pub struct ReachingTest {
    pub file: String,
    pub target: String,
    pub depth: usize,
    pub confidence: f64,
    pub path: Vec<String>,
}

pub struct SymbolChange {
    pub classification: Classification,
    pub change: &'static str,
    pub target: String,
    pub kind: String,
    pub exported: bool,
    /// Changed lines in head (or base for removed symbols), as a pasteable target.
    pub lines: String,
    pub reasons: Vec<String>,
    /// Signature in base and head; None where the symbol does not exist.
    pub signature: (Option<String>, Option<String>),
    /// Callers and readers in other files (base graph for removed symbols).
    pub external_dependents: Vec<String>,
    /// Entry points that reach this symbol, nearest first, then most confident, then by target.
    pub entry_points: Vec<ReachingEntry>,
    /// Test files whose code reaches this symbol: the nearest test symbol of each file.
    pub tests: Vec<ReachingTest>,
    pub effects_added: Vec<EffectSummary>,
    pub effects_removed: Vec<EffectSummary>,
    pub effects_transitive: Vec<EffectSummary>,
}

/// A test file the change affects: changed, added or deleted itself (depth 0), or reaching a changed symbol.
#[derive(Clone, Debug)]
pub struct AffectedTest {
    pub file: String,
    pub change: &'static str,
    /// The changed symbol it reaches, or None for a test file that changed itself.
    pub via: Option<String>,
    pub depth: usize,
    pub confidence: f64,
    /// From the test symbol to the changed symbol.
    pub path: Vec<String>,
}

pub struct EntryPointChange {
    pub classification: Classification,
    pub change: &'static str,
    pub kind: String,
    pub detail: String,
    pub target: String,
}

#[derive(Clone)]
pub struct Consumer {
    pub service: String,
    pub target: String,
    pub at: String,
}

/// A contract another service depends on, changed in a way that breaks it.
pub struct LinkChange {
    pub classification: Classification,
    pub change: &'static str,
    /// "payments POST /payments" or "topic orders.created".
    pub subject: String,
    pub reason: String,
    pub consumers: Vec<Consumer>,
}

pub struct BlastReport {
    pub base: String,
    pub head: String,
    pub classification: Classification,
    pub changed_files: Vec<String>,
    pub symbols: Vec<SymbolChange>,
    pub entry_points: Vec<EntryPointChange>,
    pub links: Vec<LinkChange>,
    /// Ranked: nearest first, then most confident, then by file.
    pub tests: Vec<AffectedTest>,
    pub lost: Lost,
}

fn strs(v: &[String]) -> Value {
    Value::Array(v.iter().cloned().map(Value::String).collect())
}

fn opt(s: &Option<String>) -> Value {
    s.clone().map_or(Value::Null, Value::String)
}

impl BlastReport {
    pub fn to_js(&self) -> Value {
        let effects =
            |v: &[EffectSummary]| Value::Array(v.iter().map(EffectSummary::to_js).collect());
        obj(vec![
            ("base", Value::str(self.base.clone())),
            ("head", Value::str(self.head.clone())),
            ("classification", Value::str(self.classification.name())),
            ("changedFiles", strs(&self.changed_files)),
            ("lost", self.lost.to_js()),
            (
                "symbols",
                Value::Array(
                    self.symbols
                        .iter()
                        .map(|s| {
                            obj(vec![
                                ("classification", Value::str(s.classification.name())),
                                ("change", Value::str(s.change)),
                                ("target", Value::str(s.target.clone())),
                                ("kind", Value::str(s.kind.clone())),
                                ("exported", Value::Bool(s.exported)),
                                ("lines", Value::str(s.lines.clone())),
                                ("reasons", strs(&s.reasons)),
                                (
                                    "signature",
                                    obj(vec![
                                        ("before", opt(&s.signature.0)),
                                        ("after", opt(&s.signature.1)),
                                    ]),
                                ),
                                ("externalDependents", strs(&s.external_dependents)),
                                (
                                    "entryPoints",
                                    Value::Array(
                                        s.entry_points
                                            .iter()
                                            .map(|e| {
                                                obj(vec![
                                                    ("target", Value::str(e.target.clone())),
                                                    ("detail", Value::str(e.detail.clone())),
                                                    ("retryable", Value::Bool(e.retryable)),
                                                    ("path", strs(&e.path)),
                                                    ("confidence", Value::Number(e.confidence)),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
                                (
                                    "tests",
                                    Value::Array(
                                        s.tests
                                            .iter()
                                            .map(|t| {
                                                obj(vec![
                                                    ("file", Value::str(t.file.clone())),
                                                    ("target", Value::str(t.target.clone())),
                                                    ("depth", Value::Number(t.depth as f64)),
                                                    ("confidence", Value::Number(t.confidence)),
                                                    ("path", strs(&t.path)),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
                                (
                                    "effects",
                                    obj(vec![
                                        ("added", effects(&s.effects_added)),
                                        ("removed", effects(&s.effects_removed)),
                                        ("transitive", effects(&s.effects_transitive)),
                                    ]),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "entryPoints",
                Value::Array(
                    self.entry_points
                        .iter()
                        .map(|e| {
                            obj(vec![
                                ("classification", Value::str(e.classification.name())),
                                ("change", Value::str(e.change)),
                                ("kind", Value::str(e.kind.clone())),
                                ("detail", Value::str(e.detail.clone())),
                                ("target", Value::str(e.target.clone())),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "links",
                Value::Array(
                    self.links
                        .iter()
                        .map(|l| {
                            obj(vec![
                                ("classification", Value::str(l.classification.name())),
                                ("change", Value::str(l.change)),
                                ("subject", Value::str(l.subject.clone())),
                                ("reason", Value::str(l.reason.clone())),
                                (
                                    "consumers",
                                    Value::Array(
                                        l.consumers
                                            .iter()
                                            .map(|c| {
                                                obj(vec![
                                                    ("service", Value::str(c.service.clone())),
                                                    ("target", Value::str(c.target.clone())),
                                                    ("at", Value::str(c.at.clone())),
                                                ])
                                            })
                                            .collect(),
                                    ),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "tests",
                Value::Array(
                    self.tests
                        .iter()
                        .map(|t| {
                            obj(vec![
                                ("file", Value::str(t.file.clone())),
                                ("change", Value::str(t.change)),
                                ("via", opt(&t.via)),
                                ("depth", Value::Number(t.depth as f64)),
                                ("confidence", Value::Number(t.confidence)),
                                ("path", strs(&t.path)),
                            ])
                        })
                        .collect(),
                ),
            ),
        ])
    }
}

fn summary(e: &EffectFact) -> EffectSummary {
    EffectSummary {
        kind: e.kind.clone(),
        operation: e.operation.clone(),
        target: e.target.clone(),
        idempotent: e.idempotent,
    }
}

fn effect_key(e: &EffectSummary) -> String {
    format!("{}|{}|{}|{}", e.kind, e.operation, e.target, e.idempotent)
}

fn unique_effects(list: Vec<EffectSummary>) -> Vec<EffectSummary> {
    let by_key: IndexMap<String, EffectSummary> =
        list.into_iter().map(|e| (effect_key(&e), e)).collect();
    let mut keys: Vec<&String> = by_key.keys().collect();
    keys.sort_by(|a, b| js::cmp_utf16(a, b));
    keys.into_iter().map(|k| by_key[k].clone()).collect()
}

fn overlaps(s: &SymbolFact, r: &LineRange) -> Option<LineRange> {
    if r.end < s.range.start_line || r.start > s.range.end_line {
        return None;
    }
    Some(LineRange {
        start: r.start.max(s.range.start_line),
        end: r.end.min(s.range.end_line),
    })
}

fn entry_key(e: &EntryPointFact) -> String {
    format!("{}|{}", e.kind, e.detail)
}

struct Side<'a> {
    store: &'a Store,
    graph: CallGraph<'a>,
    symbols: HashMap<String, SymbolFact>,
}

fn side(store: &Store) -> Result<Side<'_>> {
    Ok(Side {
        store,
        graph: CallGraph::new(store),
        symbols: store
            .list_symbols(None)?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect(),
    })
}

/// Ranking of impact paths: nearest first, then most confident, then by the given key.
fn rank_impact(a: (usize, f64, &str), b: (usize, f64, &str)) -> Ordering {
    a.0.cmp(&b.0)
        .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal))
        .then_with(|| js::cmp_utf16(a.2, b.2))
}

fn id_prefix(id: &str) -> &str {
    match id.find('#') {
        Some(i) => &id[..i],
        None => &id[..id.len().saturating_sub(1)],
    }
}

/// What became of a symbol of the base, or where one of the head comes from.
enum Fate {
    Added,
    Removed,
    Modified,
    /// Whether its old place still gives it to its users (None: not known), and how that is known.
    Moved(Option<bool>, String),
    /// Which symbol it is cannot be told. gone: the contract it had is certainly not there any more.
    Unmatched {
        gone: bool,
        why: String,
    },
}

impl Fate {
    fn name(&self) -> &'static str {
        match self {
            Fate::Added => "added",
            Fate::Removed => "removed",
            Fate::Modified => "modified",
            Fate::Moved(..) => "moved",
            Fate::Unmatched { .. } => "unmatched",
        }
    }
}

/// Whether a Rust item is visible inside its crate only.
fn crate_only(s: &SymbolFact) -> bool {
    language_of(&s.file) == Some("rust") && indexed(s).starts_with("pub(")
}

/// The first line of a symbol.
fn at(s: &SymbolFact) -> String {
    line_target(&s.file, s.range.start_line, s.range.start_line)
}

fn effect_text(e: &EffectFact) -> String {
    format!("{} {} {}", e.kind, e.operation, e.target)
}

/// What a report on a change is made from.
pub struct BlastInputs<'a> {
    pub base: &'a Store,
    pub head: &'a Store,
    pub diffs: &'a [FileDiff],
    pub pairs: &'a Pairs,
    /// Files git takes for renamed.
    pub renamed: usize,
    pub base_label: &'a str,
    pub head_label: &'a str,
    /// Tells test files, by logical path, apart: they are the tests a change affects.
    pub is_test: &'a dyn Fn(&str) -> bool,
    /// The lines of a file in the base (true) or the head; each file is asked for once.
    pub read: &'a dyn Fn(bool, &str) -> Option<Rc<Vec<String>>>,
    /// Says which files of the base are read next, so that they come at once.
    pub fetch: &'a dyn Fn(bool, &[&str]),
}

struct BlastAnalyzer<'a> {
    i: &'a BlastInputs<'a>,
    base: Side<'a>,
    head: Side<'a>,
    is_test: &'a dyn Fn(&str) -> bool,
    /// Where the symbols of changed files went that are not in their file any more.
    moves: HashMap<String, Twin>,
    /// Files only one index has though both revisions do: excluded, unreadable or too large.
    one_sided: HashSet<String>,
    /// By revision (true: base) and file: the names it gives, its symbols, and how Go builds it.
    names: RefCell<HashMap<(bool, String), Option<Rc<Names>>>>,
    tables: RefCell<HashMap<(bool, String), Rc<Table>>>,
    builds: RefCell<HashMap<(bool, String), Option<GoBuild>>>,
    /// By revision and Cargo.toml: the files it names as roots of crates; None when it is not there.
    roots: RefCell<HashMap<(bool, String), Option<HashSet<String>>>>,
    /// What names of files of the head stand for, once found.
    /// With each, whether the search below it met no circle of files.
    found: RefCell<HashMap<(String, String, (bool, bool)), (Found, bool)>>,
    /// The lowest place on the stack of files at which a circle cut off the present search.
    cut: Cell<usize>,
    /// The files the present question has asked.
    steps: Cell<usize>,
    /// Exported symbols that are where they were, under other names: those they lost; None when that is not known.
    renamed: HashMap<String, Option<Vec<String>>>,
    /// Exported symbols the index calls exported no more, that module.exports still names.
    listed: HashSet<String>,
    /// Exported symbols that are exported no more, and that module.exports or "export =" gives now: what they lost, and
    /// what gives them.
    given_whole: HashMap<String, (String, &'static str)>,
}

/// What a file of the head gives under a name.
#[derive(Clone, Debug, PartialEq)]
enum Given {
    /// The symbol asked for, always.
    This,
    /// Something else, named.
    Other(String),
    Nothing,
    Unclear,
}

/// Files through which use is not known, the first three by name.
fn through(files: &[String]) -> String {
    let more = files.len().saturating_sub(3);
    format!(
        "use through {}{} is not known",
        files[..files.len().min(3)].join(", "),
        if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        }
    )
}

/// How many files one question may ask in Python, where the order of statements counts and a circle has more ways than
/// can be gone. A number of steps, not a time: the answer is the same on every machine.
const STEPS: usize = 10_000;

/// A place on the way of a name through files.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Stop {
    file: String,
    name: String,
    /// Whether every step to it always holds.
    sure: bool,
    /// What the index says the first named re-export on the way stands for.
    tie: Option<String>,
    /// Rust: the module or enum inside the file that "*" opens.
    item: Option<String>,
}

/// What a name of a file stands for: symbols, or the texts of re-exports without one.
#[derive(Clone, Debug, PartialEq)]
enum Found {
    Is(Vec<String>),
    /// The one symbol of the name the index knows there; whether another of that name is given, too, no text shows.
    Tied(String),
    Nothing,
    Unclear,
}

/// The symbols that stand directly in a file, and what it passes on.
#[derive(Default)]
struct Table {
    by_name: HashMap<String, Vec<SymbolFact>>,
    /// By the name a TypeScript or JavaScript file exports them under.
    by_export: HashMap<String, Vec<String>>,
    /// Names of symbols the index calls exported and the text shows no export of.
    unshown: HashSet<String>,
    /// By name: places in the re-exports of the file.
    passed: HashMap<String, Vec<usize>>,
}

/// Directory and package of a Go file, and the conditions of its build.
type GoBuild = ((String, String), String);

/// Rows of what a file no longer gives, by file.
type ByFile = HashMap<String, Vec<(Classification, String)>>;

/// Whether the names a file of a language gives are read from its text.
fn gives_names(lang: Option<&str>) -> bool {
    is_typescript_family(lang) || matches!(lang, Some("python" | "rust"))
}

/// Line and column where a symbol starts.
fn place(s: &SymbolFact) -> (i64, i64) {
    (s.range.start_line, s.range.start_col)
}

/// Whether a Rust file is the root of a program, a test, an example or a build script: nothing imports it.
fn binary_root(file: &str) -> bool {
    let (dir, rest) = match file.rfind("src/") {
        Some(i) if i == 0 || file[..i].ends_with('/') => (true, &file[i + 4..]),
        _ => (false, file),
    };
    if dir {
        return skim_core::re!(r"^(main|bin/([^/]+|[^/]+/main))\.rs$").test(rest);
    }
    skim_core::re!(r"(^|/)(build|(tests|examples|benches)/([^/]+|[^/]+/main))\.rs$").test(rest)
}

fn top_level(s: &SymbolFact) -> bool {
    s.name != MODULE_NAME && s.id.split_once('#').is_some_and(|(_, q)| !q.contains('.'))
}

fn is_type(s: &SymbolFact) -> bool {
    matches!(s.kind.as_str(), "type" | "interface")
}

impl<'a> BlastAnalyzer<'a> {
    /// What a symbol of the base is in the head.
    fn now(&self, id: &str) -> Twin {
        if self.one_sided.contains(file_of(id)) {
            return Twin::Unknown;
        }
        match self.moves.get(id).or_else(|| self.i.pairs.head_of.get(id)) {
            Some(t) => t.clone(),
            None => Twin::Is(id.to_string()),
        }
    }

    /// What the change does to the contract of an exported symbol, with the level of each part.
    fn contract(
        &self,
        fate: &Fate,
        before: &SymbolFact,
        after: Option<&SymbolFact>,
        users: usize,
    ) -> Vec<(Classification, String)> {
        if !before.exported {
            return match fate {
                Fate::Moved(..) => {
                    vec![(Classification::Safe, format!("moved from {}", at(before)))]
                }
                Fate::Unmatched { why, .. } => vec![(Classification::Safe, why.clone())],
                _ => vec![],
            };
        }
        let (inner, test) = (crate_only(before), (self.is_test)(&before.file));
        let unused = if inner || test {
            Classification::Safe
        } else {
            Classification::Watch
        };
        let level = if users > 0 {
            Classification::Breaking
        } else {
            unused
        };
        let seen = if users > 0 {
            format!("used by {users} symbol(s) in other files at base")
        } else if self.base_module(before).is_ok_and(|m| !m.0.is_empty()) {
            "it stood in a module inside its file, users of which are not counted: whether it is used is not known"
                .into()
        } else if inner {
            "it was visible only inside its crate, and no user was found in other files".into()
        } else if test {
            "it was in a test, and no user was found in other files".into()
        } else if language_of(&before.file) == Some("rust") && !before.signature.contains("pub") {
            "no user found in this repository, and whether it is visible outside its crate is not known"
                .into()
        } else {
            "no user found in this repository, use outside it is not known".to_string()
        };
        match fate {
            Fate::Added => vec![],
            Fate::Removed => vec![(level, format!("exported symbol removed; {seen}"))],
            Fate::Moved(Some(true), how) => {
                vec![(
                    Classification::Safe,
                    format!("moved from {}; {how}", at(before)),
                )]
            }
            Fate::Moved(_, how) => {
                vec![(level, format!("moved from {}; {how}; {seen}", at(before)))]
            }
            Fate::Unmatched { gone: true, why } => vec![(level, format!("{why}; {seen}"))],
            Fate::Unmatched { gone: false, why } => vec![(unused, why.clone())],
            Fate::Modified => {
                let Some(after) = after else { return vec![] };
                let mut out = Vec::new();
                if let Some(names) = self.renamed.get(&before.id) {
                    out.push(match names {
                        Some(names) => (
                            level,
                            format!("no longer exported as {}; {seen}", names.join(", ")),
                        ),
                        None => (
                            unused,
                            "the way it is exported changed, and under which names it is exported is not known".into(),
                        ),
                    });
                }
                if !after.exported && self.listed.contains(&before.id) {
                    out.push((
                        Classification::Safe,
                        "exported through module.exports now".into(),
                    ));
                } else if !after.exported {
                    let what = match self.given_whole.get(&before.id) {
                        Some((lost, now)) => format!("{lost}; {now}"),
                        None => "no longer exported".into(),
                    };
                    out.push((level, format!("{what}; {seen}")));
                } else if crate_only(after) && !inner {
                    out.push((level, format!("now visible only inside its crate; {seen}")));
                } else if self.i.pairs.heads.same(before, after) == Same::Unknown {
                    out.push((
                        unused,
                        "whether its signature changed is not known: what the index holds of it is the same, the rest could not be compared".into(),
                    ));
                } else if self.i.pairs.heads.same(before, after) == Same::No {
                    // the index keeps the value of a constant where it knows no type
                    let value = matches!(before.kind.as_str(), "variable" | "field");
                    let heads = &self.i.pairs.heads;
                    let bare = match (heads.bare(true, before), heads.bare(false, after)) {
                        (Some(b), Some(a)) => b != a,
                        _ => true,
                    };
                    let now = if value || !bare {
                        Classification::Safe
                    } else {
                        unused
                    };
                    let what = if value {
                        "value or type changed, which of them is not known"
                    } else if bare {
                        "exported signature changed"
                    } else {
                        "the annotations before the declaration changed"
                    };
                    out.push(if users > 0 {
                        (level, format!("{what}; {seen}"))
                    } else if now == Classification::Safe {
                        (now, what.to_string())
                    } else {
                        (now, format!("{what}; {seen}"))
                    });
                }
                out
            }
        }
    }

    /// Symbols in other files that call, read, name as a type or import or re-export the symbol.
    fn external_dependents(&self, s: &Side, sym: &SymbolFact) -> Result<Vec<String>> {
        let mut ids: IndexMap<String, ()> = s
            .graph
            .neighbors(&sym.id, Direction::Dependents, false)?
            .into_iter()
            .map(|n| (n.id, ()))
            .collect();
        for r in s.store.refs_to(&sym.id)? {
            ids.insert(r.from_id, ());
        }
        let mut users: Vec<SymbolFact> = Vec::new();
        for id in ids.keys() {
            if let Some(d) = s.graph.symbol(id)?
                && d.file != sym.file
            {
                users.push(d);
            }
        }
        // an import or re-export stands for its file only when nothing else in that file uses the symbol
        let files: HashSet<&str> = users
            .iter()
            .filter(|d| d.kind != "module")
            .map(|d| d.file.as_str())
            .collect();
        let mut out: Vec<String> = users
            .iter()
            .filter(|d| d.kind != "module" || !files.contains(d.file.as_str()))
            .map(|d| display_target(&d.id))
            .collect();
        js::sort_strings(&mut out);
        Ok(out)
    }

    fn reaching_entry_points(&self, s: &Side, id: &str) -> Result<Vec<ReachingEntry>> {
        let is_entry = |x: &str| -> Result<bool> { Ok(!s.graph.entry_points_of(x)?.is_empty()) };
        let mut rows: Vec<(ReachingEntry, usize)> = Vec::new();
        for r in s.graph.traverse(
            id,
            Direction::Dependents,
            REACH_DEPTH,
            Some(&is_entry),
            true,
        )? {
            for e in s.graph.entry_points_of(&r.id)? {
                rows.push((
                    ReachingEntry {
                        target: display_target(&r.id),
                        detail: format!("{} {}", e.kind, e.detail),
                        retryable: e.retryable,
                        path: r.path.iter().rev().map(|p| display_target(p)).collect(),
                        confidence: r.confidence,
                    },
                    r.depth,
                ));
            }
        }
        rows.sort_by(|a, b| {
            rank_impact(
                (
                    a.1,
                    a.0.confidence,
                    &format!("{}\0{}", a.0.target, a.0.detail),
                ),
                (
                    b.1,
                    b.0.confidence,
                    &format!("{}\0{}", b.0.target, b.0.detail),
                ),
            )
        });
        Ok(rows.into_iter().map(|r| r.0).collect())
    }

    /// The nearest symbol of each test file that reaches the symbol, across service links.
    fn reaching_tests(&self, s: &Side, id: &str) -> Result<Vec<ReachingTest>> {
        let mut nearest: IndexMap<String, ReachingTest> = IndexMap::new();
        for r in s
            .graph
            .traverse(id, Direction::Dependents, REACH_DEPTH, None, true)?
        {
            let Some(sym) = s.graph.symbol(&r.id)? else {
                continue;
            };
            if r.id == id || !(self.is_test)(&sym.file) {
                continue;
            }
            let hit = ReachingTest {
                file: sym.file.clone(),
                target: display_target(&r.id),
                depth: r.depth,
                confidence: r.confidence,
                path: r.path.iter().rev().map(|p| display_target(p)).collect(),
            };
            let better = match nearest.get(&sym.file) {
                None => true,
                Some(best) => {
                    rank_impact(
                        (hit.depth, hit.confidence, &hit.target),
                        (best.depth, best.confidence, &best.target),
                    ) == Ordering::Less
                }
            };
            if better {
                nearest.insert(sym.file.clone(), hit);
            }
        }
        let mut out: Vec<ReachingTest> = nearest.into_values().collect();
        out.sort_by(|a, b| {
            rank_impact(
                (a.depth, a.confidence, &a.file),
                (b.depth, b.confidence, &b.file),
            )
        });
        Ok(out)
    }

    fn transitive(&self, s: &Side, id: &str) -> Result<Vec<EffectSummary>> {
        Ok(unique_effects(
            s.graph
                .transitive_effects(id, REACH_DEPTH)?
                .iter()
                .map(|t| summary(&t.effect))
                .collect(),
        ))
    }

    fn symbol_change(
        &self,
        fate: &Fate,
        before: Option<&SymbolFact>,
        after: Option<&SymbolFact>,
        lines: String,
        extra: &[(Classification, String)],
    ) -> Result<SymbolChange> {
        let sym = after.or(before).expect("a symbol");
        let s = if after.is_some() {
            &self.head
        } else {
            &self.base
        };
        let mut reasons: Vec<String> = Vec::new();
        let mut classification = Classification::Safe;
        let mut involved = false;
        let own = |x: &Side, f: Option<&SymbolFact>| -> Result<Vec<EffectSummary>> {
            Ok(unique_effects(match f {
                Some(f) => x.graph.effects_of(&f.id)?.iter().map(summary).collect(),
                None => vec![],
            }))
        };
        let before_fx = own(&self.base, before)?;
        let after_fx = own(&self.head, after)?;
        let before_keys: HashSet<String> = before_fx.iter().map(effect_key).collect();
        let after_keys: HashSet<String> = after_fx.iter().map(effect_key).collect();
        let added: Vec<EffectSummary> = after_fx
            .iter()
            .filter(|e| !before_keys.contains(&effect_key(e)))
            .cloned()
            .collect();
        let removed: Vec<EffectSummary> = before_fx
            .iter()
            .filter(|e| !after_keys.contains(&effect_key(e)))
            .cloned()
            .collect();
        let external = match before {
            Some(b) => self.external_dependents(&self.base, b)?,
            None => vec![],
        };
        let contract = match before {
            Some(b) => self.contract(fate, b, after, external.len()),
            None => vec![],
        };
        for (level, reason) in contract.iter().chain(extra) {
            classification = worse(classification, *level);
            reasons.push(reason.clone());
        }
        let entry_points = self.reaching_entry_points(s, &sym.id)?;
        let tests = self.reaching_tests(s, &sym.id)?;
        let transitive = self.transitive(s, &sym.id)?;
        if !entry_points.is_empty() {
            involved = true;
            classification = worse(classification, Classification::Watch);
            reasons.push(format!(
                "reachable from {} entry point(s)",
                entry_points.len()
            ));
        }
        if !transitive.is_empty() {
            involved = true;
            classification = worse(classification, Classification::Watch);
            reasons.push(format!(
                "performs {} side effect(s) directly or through callees",
                transitive.len()
            ));
        }
        if !added.is_empty() || !removed.is_empty() {
            involved = true;
            classification = worse(classification, Classification::Watch);
            reasons.push(format!(
                "own effects changed (+{} -{})",
                added.len(),
                removed.len()
            ));
        }
        if !involved && classification == Classification::Safe {
            let exported = match (before, after) {
                (Some(b), _) => b.exported || self.in_commonjs(true, b)?,
                (None, Some(a)) => a.exported || self.in_commonjs(false, a)?,
                _ => false,
            };
            reasons.push(match fate {
                _ if !exported && reasons.is_empty() => {
                    "no exported contract, entry point or side effect involved".into()
                }
                Fate::Modified if reasons.is_empty() => {
                    "exported, signature unchanged; no entry point or side effect involved".into()
                }
                Fate::Added if reasons.is_empty() => {
                    "new exported symbol; no entry point or side effect involved".into()
                }
                _ => "no entry point or side effect involved".to_string(),
            });
        }
        Ok(SymbolChange {
            classification,
            change: fate.name(),
            target: display_target(&sym.id),
            kind: sym.kind.clone(),
            exported: sym.exported,
            lines,
            reasons,
            signature: self.i.pairs.heads.shown_both(before, after),
            external_dependents: external,
            entry_points,
            tests,
            effects_added: added,
            effects_removed: removed,
            effects_transitive: transitive,
        })
    }

    /// Innermost symbols of a file overlapping changed lines; a parent is kept only for lines its children do not cover.
    fn touched(&self, symbols: &[SymbolFact], ranges: &[LineRange]) -> IndexMap<String, String> {
        let mut out: IndexMap<String, String> = IndexMap::new();
        for r in ranges {
            let mut line = r.start;
            while line <= r.end.min(1_000_000) {
                let mut best: Option<&SymbolFact> = None;
                for s in symbols {
                    if s.range.start_line > line || s.range.end_line < line {
                        continue;
                    }
                    if best.is_none_or(|b| {
                        s.range.end_line - s.range.start_line
                            <= b.range.end_line - b.range.start_line
                    }) {
                        best = Some(s);
                    }
                }
                let Some(best) = best else { break };
                let hit = overlaps(best, r).expect("the line is inside the symbol");
                if !out.contains_key(&best.id) {
                    out.insert(best.id.clone(), line_target(&best.file, hit.start, hit.end));
                }
                line += 1;
            }
        }
        out
    }

    /// The signatures, at base and at head, of a handler that is not matched, and whether they are equal, when the
    /// head's route names exactly one handler of its name; None when that is not known.
    fn handler_named(&self, id: &str, routes: &[RouteFact]) -> Option<(bool, String, String)> {
        let before = self.base.symbols.get(id)?;
        let mut found: Vec<&SymbolFact> = Vec::new();
        for r in routes.iter().filter(|r| !r.handler_id.is_empty()) {
            let h = self.head.symbols.get(&r.handler_id)?;
            if h.name == before.name && found.iter().all(|x| x.id != h.id) {
                found.push(h);
            }
        }
        let [after] = found[..] else { return None };
        if self.one_sided.contains(&before.file) || self.one_sided.contains(&after.file) {
            return None;
        }
        // one that may be cut proves nothing
        let heads = &self.i.pairs.heads;
        heads.bare(true, before).and(heads.bare(false, after))?;
        let same = heads.same(before, after) == Same::Yes;
        Some((same, heads.shown(true, before), heads.shown(false, after)))
    }

    /// Cross-service contracts: a route other services call that is gone, whose declared contract or handler
    /// signature changed, and topic links from a publisher to a consumer in another service that no longer hold.
    fn link_changes(&self, unknown: &mut Vec<Unclear>) -> Result<Vec<LinkChange>> {
        let services = self.base.store.list_services()?;
        if services.len() < 2 {
            return Ok(vec![]);
        }
        let svc = |symbol_id: &str| -> Result<String> {
            Ok(service_of(&services, id_prefix(symbol_id))?.name.clone())
        };
        let consumer = |e: &EdgeFact| -> Result<Consumer> {
            Ok(Consumer {
                service: svc(&e.from_id)?,
                target: display_target(&e.from_id),
                at: line_target(
                    &e.provenance.file,
                    e.provenance.start_line,
                    e.provenance.start_line,
                ),
            })
        };
        let group = |routes: Vec<RouteFact>| {
            let mut out: IndexMap<String, Vec<RouteFact>> = IndexMap::new();
            for r in routes {
                out.entry(route_key(&r.service, &r.method, &r.path))
                    .or_default()
                    .push(r);
            }
            out
        };
        let base_routes = group(self.base.store.list_routes()?);
        let head_routes = group(self.head.store.list_routes()?);
        let mut callers: IndexMap<String, Vec<EdgeFact>> = IndexMap::new();
        for e in self.base.store.list_edges(Some("calls-route"))? {
            callers.entry(e.to_id.clone()).or_default().push(e);
        }
        let mut out: Vec<LinkChange> = Vec::new();
        let none: Vec<RouteFact> = Vec::new();
        for (key, edges) in &callers {
            let before = base_routes.get(key).unwrap_or(&none);
            let service = before.first().map(|r| r.service.clone());
            let mut external: Vec<Consumer> = Vec::new();
            for e in edges {
                if Some(svc(&e.from_id)?) != service {
                    external.push(consumer(e)?);
                }
            }
            let Some(service) = service else { continue };
            if external.is_empty() {
                continue;
            }
            let subject = key["route:".len()..].to_string();
            let after = head_routes.get(key).unwrap_or(&none);
            let mut push = |change: &'static str, reason: String| {
                out.push(LinkChange {
                    classification: Classification::Breaking,
                    change,
                    subject: subject.clone(),
                    reason,
                    consumers: external.clone(),
                })
            };
            if after.is_empty() {
                push(
                    "route-removed",
                    format!(
                        "route no longer served or declared by {service} while {} call site(s) in other services use it",
                        external.len()
                    ),
                );
                continue;
            }
            if before.iter().any(|r| !r.handler_id.is_empty())
                && after.iter().all(|r| r.handler_id.is_empty())
            {
                let declared = after
                    .iter()
                    .map(|r| {
                        format!(
                            "declared in {}:{}",
                            r.provenance.file, r.provenance.start_line
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                push(
                    "route-removed",
                    format!(
                        "no handler serves the route any more ({declared}) while {} call site(s) in other services use it",
                        external.len()
                    ),
                );
                continue;
            }
            let hashes = |rs: &[RouteFact]| {
                let mut v: Vec<String> = rs
                    .iter()
                    .filter(|r| !r.schema_hash.is_empty())
                    .map(|r| format!("{}|{}", r.provenance.file, r.schema_hash))
                    .collect();
                js::sort_strings(&mut v);
                v.join(",")
            };
            if hashes(before) != hashes(after) {
                push("contract-changed", "declared request or response contract changed (OpenAPI parameters, request body or responses)".into());
            }
            for r in before {
                if r.handler_id.is_empty() {
                    continue;
                }
                let now = match self.now(&r.handler_id) {
                    Twin::Is(h) => h,
                    Twin::Absent => continue,
                    Twin::Unknown => {
                        // the route itself names its handler at head: one of the same name answers the question
                        match self.handler_named(&r.handler_id, after) {
                            Some((true, ..)) => continue,
                            Some((false, before, after)) => {
                                push(
                                    "handler-changed",
                                    format!(
                                        "handler {} signature changed: {before} -> {after}",
                                        display_target(&r.handler_id)
                                    ),
                                );
                                continue;
                            }
                            None => {}
                        }
                        unknown.push(Unclear {
                            target: display_target(&r.handler_id),
                            at: line_target(
                                &r.provenance.file,
                                r.provenance.start_line,
                                r.provenance.start_line,
                            ),
                            why: format!("whether the handler of {subject} changed cannot be told"),
                        });
                        continue;
                    }
                };
                if let (Some(a), Some(b)) = (
                    self.base.symbols.get(&r.handler_id),
                    self.head.symbols.get(&now),
                ) {
                    let heads = &self.i.pairs.heads;
                    match heads.same(a, b) {
                        Same::Yes => continue,
                        Same::No => {}
                        Same::Unknown => {
                            unknown.push(Unclear {
                                target: display_target(&r.handler_id),
                                at: line_target(
                                    &r.provenance.file,
                                    r.provenance.start_line,
                                    r.provenance.start_line,
                                ),
                                why: format!(
                                    "whether the handler of {subject} changed cannot be told"
                                ),
                            });
                            continue;
                        }
                    }
                    push(
                        "handler-changed",
                        format!(
                            "handler {} signature changed: {} -> {}",
                            display_target(&r.handler_id),
                            heads.shown(true, a),
                            heads.shown(false, b)
                        ),
                    );
                }
            }
        }
        let head_edges = self.head.store.list_edges(Some("publishes-to"))?;
        let head_links: HashSet<String> = head_edges
            .iter()
            .map(|e| format!("{}|{}|{}", e.from_id, e.to_id, e.provenance.detail))
            .collect();
        // topics on which two services still meet
        let head_services = self.head.store.list_services()?;
        let owner = |id: &str| {
            let service = service_of(&head_services, id_prefix(id)).ok();
            service.map(|s| s.name.clone())
        };
        let met: HashSet<&str> = head_edges
            .iter()
            .filter(|e| {
                let from = owner(&e.from_id);
                from.is_none() || from != owner(&e.to_id)
            })
            .map(|e| e.provenance.detail.as_str())
            .collect();
        let mut by_topic: IndexMap<String, Vec<EdgeFact>> = IndexMap::new();
        for e in self.base.store.list_edges(Some("publishes-to"))? {
            if svc(&e.from_id)? == svc(&e.to_id)? {
                continue;
            }
            match (self.now(&e.from_id), self.now(&e.to_id)) {
                (Twin::Is(from), Twin::Is(to)) => {
                    if head_links.contains(&format!("{from}|{to}|{}", e.provenance.detail)) {
                        continue;
                    }
                }
                // where nobody meets any more it does not matter which of them went, if both files were read
                (Twin::Unknown, _) | (_, Twin::Unknown)
                    if met.contains(e.provenance.detail.as_str())
                        || self.one_sided.contains(file_of(&e.from_id))
                        || self.one_sided.contains(file_of(&e.to_id)) =>
                {
                    unknown.push(Unclear {
                        target: display_target(&e.to_id),
                        at: line_target(
                            &e.provenance.file,
                            e.provenance.start_line,
                            e.provenance.start_line,
                        ),
                        why: format!(
                            "whether {} still publishes {} to it cannot be told",
                            display_target(&e.from_id),
                            e.provenance.detail
                        ),
                    });
                    continue;
                }
                _ => {}
            }
            by_topic
                .entry(e.provenance.detail.clone())
                .or_default()
                .push(e);
        }
        for (topic, edges) in &by_topic {
            let mut consumers: IndexMap<String, Consumer> = IndexMap::new();
            for e in edges {
                consumers.insert(e.from_id.clone(), consumer(e)?);
            }
            let lost: IndexMap<String, ()> = edges
                .iter()
                .map(|e| (display_target(&e.to_id), ()))
                .collect();
            out.push(LinkChange {
                classification: Classification::Breaking,
                change: "topic-unlinked",
                subject: format!("topic {topic}"),
                reason: format!(
                    "publisher and consumer no longer meet on {topic} (consumer {})",
                    lost.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
                consumers: consumers.into_values().collect(),
            });
        }
        out.sort_by(|a, b| {
            js::cmp_utf16(&a.subject, &b.subject).then_with(|| js::cmp_utf16(a.change, b.change))
        });
        Ok(out)
    }

    /// The names a file gives in one revision, none when it is not there; None when its text cannot be read.
    fn names(&self, in_base: bool, file: &str) -> Result<Option<Rc<Names>>> {
        let key = (in_base, file.to_string());
        if let Some(known) = self.names.borrow().get(&key) {
            return Ok(known.clone());
        }
        let store = if in_base { self.i.base } else { self.i.head };
        let out = if store.get_file(file)?.is_none() {
            Some(Rc::default())
        } else {
            let known = self.imports(store, file)?;
            (self.i.read)(in_base, file)
                .map(|lines| Rc::new(Names::new(file, &lines, language_of(file), &known)))
        };
        self.names.borrow_mut().insert(key, out.clone());
        Ok(out)
    }

    fn table(&self, in_base: bool, file: &str) -> Result<Rc<Table>> {
        let key = (in_base, file.to_string());
        if let Some(known) = self.tables.borrow().get(&key) {
            return Ok(known.clone());
        }
        let store = if in_base { self.i.base } else { self.i.head };
        let names = self.names(in_base, file)?;
        let mut out = Table::default();
        for s in store
            .list_symbols(Some(file))?
            .into_iter()
            .filter(top_level)
        {
            if let Some(e) = names.as_ref().and_then(|n| n.script()) {
                match e.names_of(&s) {
                    Some(names) => {
                        for n in names {
                            out.by_export.entry(n).or_default().push(s.id.clone());
                        }
                    }
                    None => {
                        out.unshown.insert(s.name.clone());
                    }
                }
            }
            out.by_name.entry(s.name.clone()).or_default().push(s);
        }
        for (i, r) in names.iter().flat_map(|n| n.reexports()).enumerate() {
            out.passed.entry(r.name.clone()).or_default().push(i);
        }
        let out = Rc::new(out);
        self.tables.borrow_mut().insert(key, out.clone());
        Ok(out)
    }

    fn imports(&self, store: &Store, file: &str) -> Result<Imports> {
        let id = format!("{file}#{MODULE_NAME}");
        let mut out = Imports::default();
        for r in store
            .refs_from(&id)?
            .into_iter()
            .filter(|r| r.kind == "import")
        {
            out.symbols
                .insert((r.range.start_line, r.range.start_col), r.to_id);
        }
        for e in store.edges_from(&id, Some(&["imports"]))? {
            // of a file of the project the detail is the specifier; of a package it says what was found, too
            let detail = e.provenance.detail.as_str();
            let spec = if e.to_id.starts_with("ext:") {
                detail
                    .strip_suffix(" (unresolved)")
                    .or(detail.split_once(" -> ").map(|(s, _)| s))
                    .unwrap_or(detail)
            } else {
                detail
            };
            out.specs
                .insert((e.provenance.start_line, spec.to_string()), e.to_id.clone());
            out.modules
                .entry(e.provenance.start_line)
                .or_default()
                .push(e.to_id);
        }
        Ok(out)
    }

    /// What a file of the head gives its users under a name. want: the symbol, or the text of a re-export without one.
    /// typed: a type will do; inner: a name for the crate only will do.
    fn given(&self, file: &str, name: &str, want: &str, allowed: (bool, bool)) -> Result<Given> {
        // a type passes where only types do
        let typed = allowed.0 || self.head.symbols.get(want).is_some_and(is_type);
        Ok(
            match self.resolve(file, name, (typed, allowed.1), &mut Vec::new())? {
                Found::Is(ids) if ids.iter().any(|i| i == want) => Given::This,
                Found::Is(ids) => Given::Other(display_target(&ids[0])),
                Found::Tied(id) if id == want => Given::This,
                Found::Tied(id) => {
                    let of = |id: &str| self.head.symbols.get(id).map(|s| (&s.file, &s.name));
                    if of(&id).is_some() && of(&id) == of(want) {
                        Given::Unclear
                    } else {
                        Given::Other(display_target(&id))
                    }
                }
                Found::Unclear => Given::Unclear,
                // an error may have hidden the name
                Found::Nothing if self.faulty(file)? => Given::Unclear,
                Found::Nothing => Given::Nothing,
            },
        )
    }

    fn faulty(&self, file: &str) -> Result<bool> {
        let (old, new) = (self.names(true, file)?, self.names(false, file)?);
        let old = old.as_ref().and_then(|n| n.script());
        let new = new.as_ref().and_then(|n| n.script());
        Ok(old.zip(new).is_some_and(|(old, new)| new.faulty(old)))
    }

    /// Whether the last question asked more files than one may.
    fn gave_up(&self) -> bool {
        self.steps.get() > STEPS
    }

    /// stack: the files that led here, in Python.
    fn resolve(
        &self,
        file: &str,
        name: &str,
        allowed: (bool, bool),
        stack: &mut Vec<String>,
    ) -> Result<Found> {
        if stack.is_empty() {
            self.steps.set(0);
        }
        self.steps.set(self.steps.get() + 1);
        if self.gave_up() {
            return Ok(Found::Unclear);
        }
        if let Some(i) = stack.iter().position(|f| f == file) {
            self.cut.set(self.cut.get().min(i));
            return Ok(Found::Nothing);
        }
        let key = (file.to_string(), name.to_string(), allowed);
        // an answer from a circle holds only for a search that begins there
        if let Some((known, free)) = self.found.borrow().get(&key)
            && (*free || stack.is_empty())
        {
            return Ok(known.clone());
        }
        let Some(n) = self
            .names(false, file)?
            .filter(|n| !matches!(**n, Names::Nothing))
        else {
            return Ok(Found::Unclear);
        };
        if !matches!(*n, Names::Python(_)) {
            let out = self.resolve_static(file, name, allowed)?;
            self.found.borrow_mut().insert(key, (out.clone(), true));
            return Ok(out);
        }
        let depth = stack.len();
        let before = self.cut.replace(usize::MAX);
        stack.push(file.to_string());
        let out = self.resolve_python(&n, file, name, allowed, stack)?;
        stack.pop();
        let cut = self.cut.get();
        self.cut.set(before);
        // what was found on the way out is no answer for another question
        if self.gave_up() {
            return Ok(out);
        }
        if cut >= depth {
            let free = cut == usize::MAX;
            self.found.borrow_mut().insert(key, (out.clone(), free));
        } else {
            // a file further up was left out: this is no answer for another search
            self.cut.set(before.min(cut));
        }
        Ok(out)
    }

    /// TypeScript, JavaScript and Rust: what a file names itself hides what "*" brings. One walk over the files that "*"
    /// and named re-exports lead to: each is asked once for a name, and once more when a way there may not hold.
    fn resolve_static(&self, file: &str, name: &str, allowed: (bool, bool)) -> Result<Found> {
        let first = Stop {
            file: file.into(),
            name: name.into(),
            sure: true,
            tie: None,
            item: None,
        };
        let mut out = Found::Nothing;
        let mut tied = false;
        // a "*" on the way opens what is not read
        let mut open = false;
        let mut seen: HashSet<Stop> = HashSet::from([first.clone()]);
        let mut next = vec![first];
        while !next.is_empty() {
            let mut steps: Vec<Stop> = Vec::new();
            for at in next {
                let hit = self.stop(&at, allowed, &mut steps, &mut open)?;
                if hit == Found::Nothing {
                    continue;
                }
                // a way that may not hold, or two files that give the name
                if !at.sure || hit == Found::Unclear || out != Found::Nothing && out != hit {
                    return Ok(Found::Unclear);
                }
                out = hit;
            }
            steps.retain(|s| seen.insert(s.clone()));
            let mut unread: Vec<&str> = Vec::new();
            for s in &steps {
                let known = self.names.borrow().contains_key(&(false, s.file.clone()));
                if !known && self.i.head.get_file(&s.file)?.is_some() {
                    unread.push(&s.file);
                }
                tied |= s.tie.as_ref().is_some_and(|t| self.is_symbol(t));
            }
            (self.i.fetch)(false, &unread);
            next = steps;
        }
        if open && out == Found::Nothing {
            return Ok(Found::Unclear);
        }
        // the index knows a symbol there and the way has none: only types pass, or the way is not understood
        if tied && out == Found::Nothing {
            let as_type = !allowed.0
                && matches!(
                    self.resolve_static(file, name, (true, allowed.1))?,
                    Found::Is(_) | Found::Tied(_)
                );
            if !as_type {
                return Ok(Found::Unclear);
            }
        }
        Ok(out)
    }

    /// Whether an id is a symbol of the head, and not a module as a whole.
    fn is_symbol(&self, id: &str) -> bool {
        let s = self.head.symbols.get(id);
        s.is_some_and(|s| s.name != MODULE_NAME)
    }

    /// What a module inside a Rust file gives under a name; None when that is not read.
    fn inside(&self, file: &str, item: &str, name: &str, inner: bool) -> Result<Option<Found>> {
        let names = self.names(false, file)?;
        let Some(Names::Rust(r)) = names.as_deref() else {
            return Ok(None);
        };
        // an enum, or a module that passes the name on itself
        if !r.holds(item) || r.passes_in(item, name) {
            return Ok(None);
        }
        let table = self.table(false, file)?;
        let own = table.by_name.get(name).into_iter().flatten();
        let ids: Vec<String> = own
            .filter(|s| s.exported && (inner || !crate_only(s)))
            .filter(|s| r.module_of(place(s)).0 == item)
            .map(|s| s.id.clone())
            .collect();
        Ok(Some(if ids.is_empty() {
            Found::Nothing
        } else {
            Found::Is(ids)
        }))
    }

    /// What one file says on the way of a name; steps: where the way goes on; open: it opens what is not read.
    fn stop(
        &self,
        at: &Stop,
        allowed: (bool, bool),
        steps: &mut Vec<Stop>,
        open: &mut bool,
    ) -> Result<Found> {
        if let Some(item) = &at.item {
            let given = self.inside(&at.file, item, &at.name, allowed.1)?;
            *open |= given.is_none();
            return Ok(given.unwrap_or(Found::Nothing));
        }
        if at.tie.is_none() {
            let key = (at.file.clone(), at.name.clone(), allowed);
            if let Some((known, _)) = self.found.borrow().get(&key) {
                return Ok(known.clone());
            }
        }
        let names = self.names(false, &at.file)?;
        let n = match names.as_deref() {
            None | Some(Names::Nothing | Names::Python(_)) => return Ok(Found::Unclear),
            Some(n) => n,
        };
        let table = self.table(false, &at.file)?;
        let passed = |name: &str| {
            let places = table.passed.get(name).into_iter().flatten();
            let all = places.map(|i| &n.reexports()[*i]);
            all.filter(|r| (!r.type_only || allowed.0) && (!r.inner || allowed.1))
                .collect::<Vec<_>>()
        };
        if n.script().is_some() && !table.by_export.contains_key(&at.name) {
            let named = passed(&at.name);
            if named.iter().any(|r| r.via.is_some()) {
                for r in named {
                    let Some((file, name)) = &r.via else {
                        return Ok(Found::Unclear);
                    };
                    steps.push(Stop {
                        file: file.clone(),
                        name: name.clone(),
                        sure: at.sure,
                        tie: at.tie.clone().or(Some(r.of.clone())),
                        item: None,
                    });
                }
                return Ok(Found::Nothing);
            }
            // a symbol of the project behind a file that is not known
            if named.iter().any(|r| self.is_symbol(&r.of)) {
                return Ok(Found::Unclear);
            }
        }
        let Some(own) = self.own_name(n, &at.file, &at.name, allowed)? else {
            for r in passed("*") {
                if let Some(item) = &r.item
                    && !self.may_name(&at.file, file_of(&r.of), item)?
                {
                    *open = true;
                    continue;
                }
                steps.push(Stop {
                    file: file_of(&r.of).into(),
                    name: at.name.clone(),
                    sure: at.sure && r.sure,
                    tie: at.tie.clone(),
                    item: r.item.clone(),
                });
            }
            return Ok(Found::Nothing);
        };
        let Some(tie) = &at.tie else {
            return Ok(own);
        };
        Ok(match own {
            // the text shows the name and no symbol of it: the index knows what it is
            Found::Unclear => Found::Tied(tie.clone()),
            Found::Is(mut ids) if !self.is_symbol(tie) => {
                ids.insert(0, tie.clone());
                Found::Is(ids)
            }
            own => own,
        })
    }

    /// What a file says of a name itself; None when only "*" may bring it.
    fn own_name(
        &self,
        n: &Names,
        file: &str,
        name: &str,
        (typed, inner): (bool, bool),
    ) -> Result<Option<Found>> {
        let table = self.table(false, file)?;
        let counts = |r: &&Reexport| (!r.type_only || typed) && (!r.inner || inner);
        let passed = |name: &str| {
            let places = table.passed.get(name).into_iter().flatten();
            places.map(|i| &n.reexports()[*i]).collect::<Vec<_>>()
        };
        let mut ids: Vec<String> = Vec::new();
        let named = passed(name);
        for r in named.iter().copied().filter(counts) {
            if !r.sure {
                return Ok(Some(Found::Unclear));
            }
            // a name out of a module that stands inside a file
            if let Some(item) = &r.item {
                match self.named_inside(file, r, item, inner)? {
                    Some(Found::Is(own)) => ids.extend(own),
                    None if r.of.ends_with(&format!(" of {file}#{MODULE_NAME}")) => {
                        return Ok(Some(Found::Unclear));
                    }
                    // of another file only the text is known then
                    _ => {}
                }
            }
            ids.push(r.of.clone());
        }
        match n {
            Names::Rust(r) => {
                // what stands in a module of the file is no name of the file
                let own = table.by_name.get(name).into_iter().flatten();
                let own: Vec<&SymbolFact> =
                    own.filter(|s| r.module_of(place(s)).0.is_empty()).collect();
                if named.is_empty() && !own.is_empty() {
                    // a private item hides what a glob brings, too
                    let seen = own
                        .iter()
                        .filter(|s| s.exported && (inner || !crate_only(s)));
                    ids.extend(seen.map(|s| s.id.clone()));
                    if ids.is_empty() {
                        return Ok(Some(Found::Nothing));
                    }
                }
                if ids.is_empty()
                    && named.is_empty()
                    && table.passed.contains_key("*")
                    && r.uses(name)
                {
                    return Ok(Some(Found::Unclear));
                }
            }
            Names::Script(e) => {
                ids.extend(table.by_export.get(name).into_iter().flatten().cloned());
                if ids.is_empty() && named.is_empty() && !typed && e.typed.contains(name) {
                    return Ok(Some(Found::Nothing));
                }
                if ids.is_empty()
                    && named.is_empty()
                    && (table.unshown.contains(name)
                        || e.names.contains_key(name)
                        || self.commonjs_may_give(file, name)?)
                {
                    return Ok(Some(Found::Unclear));
                }
            }
            _ => {}
        }
        if !ids.is_empty() {
            return Ok(Some(Found::Is(ids)));
        }
        if !named.is_empty() {
            return Ok(Some(Found::Nothing));
        }
        // "*" never brings the default export
        Ok((name == "default").then_some(Found::Nothing))
    }

    /// Whether module.exports of a file of the head names it, or has a part that is not read, may give it and is not
    /// the same at base. Assignments that show another name say nothing about this one.
    fn commonjs_may_give(&self, file: &str, name: &str) -> Result<bool> {
        let new = self.names(false, file)?;
        let Some(new) = new.as_ref().and_then(|n| n.script()) else {
            return Ok(false);
        };
        let named = new.cjs.names.contains_key(name) || new.cjs.perhaps.contains_key(name);
        if named || !new.cjs.may_give(name) {
            return Ok(named);
        }
        let old = self.names(true, file)?;
        let old = old.as_ref().and_then(|n| n.script());
        Ok(old.is_none_or(|o| o.cjs.unread != new.cjs.unread))
    }

    /// Python: the last statement that binds a name decides, and one under a condition may or may not.
    fn resolve_python(
        &self,
        n: &Names,
        file: &str,
        name: &str,
        allowed: (bool, bool),
        stack: &mut Vec<String>,
    ) -> Result<Found> {
        let Names::Python(p) = n else {
            return Ok(Found::Unclear);
        };
        if p.may_change(name) {
            return Ok(Found::Unclear);
        }
        let table = self.table(false, file)?;
        let mut out = Found::Nothing;
        for (step, sure) in p.steps(name) {
            let now = match step {
                Step::Act(Act::Own(line)) => table
                    .by_name
                    .get(name)
                    .into_iter()
                    .flatten()
                    .find(|s| (s.range.start_line..=s.range.end_line).contains(line))
                    .map_or(Found::Unclear, |s| Found::Is(vec![s.id.clone()])),
                Step::Act(Act::Import(Some(id))) => Found::Is(vec![id.clone()]),
                Step::Act(_) | Step::Star(None) => Found::Unclear,
                Step::Star(Some(of)) => match self.starred(file_of(of), name)? {
                    Given::This => self.resolve(file_of(of), name, allowed, stack)?,
                    Given::Nothing => Found::Nothing,
                    _ => Found::Unclear,
                },
            };
            if now != Found::Nothing {
                out = if sure { now } else { Found::Unclear };
            }
        }
        Ok(if out == Found::Nothing && p.lazy() {
            Found::Unclear
        } else {
            out
        })
    }

    /// Whether "from file import *" brings a name the file has.
    fn starred(&self, file: &str, name: &str) -> Result<Given> {
        let n = self.names(false, file)?;
        let Some(Names::Python(p)) = n.as_deref() else {
            return Ok(Given::Unclear);
        };
        let all = &p.all;
        Ok(if !all.others.is_empty() {
            Given::Unclear
        } else if all.any && !all.names.contains_key(name) || !all.any && name.starts_with('_') {
            Given::Nothing
        } else {
            Given::This
        })
    }

    /// Whether a Rust file is the root of a crate: its name says so, or the manifest above it.
    fn crate_root(&self, in_base: bool, file: &str) -> bool {
        let known = skim_core::re!(
            r"(^|/)(lib|main|build)\.rs$|(^|/)(bin|tests|examples|benches)/([^/]+|[^/]+/main)\.rs$"
        );
        if known.test(file) {
            return true;
        }
        let mut dir = file;
        while !dir.is_empty() {
            dir = dir.rsplit_once('/').map_or("", |(d, _)| d);
            let at = |f: &str| {
                if dir.is_empty() {
                    f.to_string()
                } else {
                    format!("{dir}/{f}")
                }
            };
            let manifest = at("Cargo.toml");
            let roots = self
                .roots
                .borrow_mut()
                .entry((in_base, manifest.clone()))
                .or_insert_with(|| {
                    let path =
                        skim_core::re!(r#"^(?:[^#]*[\s{,])?path\s*=\s*["']([^"']+\.rs)["']"#);
                    let lines = (self.i.read)(in_base, &manifest)?;
                    let named = lines.iter().filter_map(|l| path.exec(l)?.get(1));
                    Some(named.map(|p| at(p.trim_start_matches("./"))).collect())
                })
                .clone();
            if let Some(roots) = roots {
                return roots.contains(file);
            }
        }
        false
    }

    /// The "mod" lines that lead to a Rust file: the file each stands in, its line, and the name it gives.
    fn declared_in(&self, in_base: bool, file: &str) -> Result<Vec<(String, i64, String)>> {
        let store = if in_base { self.i.base } else { self.i.head };
        let mut edges = store.edges_to(&format!("{file}#{MODULE_NAME}"), Some(&["imports"]))?;
        edges.retain(|e| e.provenance.detail.starts_with("mod "));
        // the index finds no module of a root that is not called lib, main or mod: it stands beside that root
        let stem = file.strip_suffix("/mod.rs").or(file.strip_suffix(".rs"));
        let split = stem.map(|s| s.rsplit_once('/').unwrap_or(("", s)));
        let (dir, name) = split.unwrap_or_default();
        let beside = store.edges_to(&format!("unresolved:mod {name}"), Some(&["imports"]))?;
        edges.extend(beside.into_iter().filter(|e| {
            let from = file_of(&e.from_id);
            from != file
                && from.rsplit_once('/').map_or("", |(d, _)| d) == dir
                && self.crate_root(in_base, from)
        }));
        let ways = edges.iter().filter_map(|e| {
            let detail = e.provenance.detail.as_str();
            let detail = detail.strip_prefix("unresolved ").unwrap_or(detail);
            let name = detail.strip_prefix("mod ")?;
            let parent = file_of(&e.from_id).to_string();
            Some((parent, e.provenance.start_line, name.to_string()))
        });
        Ok(ways.collect())
    }

    /// The conditions under which a place of a Rust file is there, on the whole way from the crate root; None when the
    /// way is not known. at: line and column; None for the file itself.
    fn conditions(
        &self,
        in_base: bool,
        file: &str,
        at: Option<(i64, i64)>,
    ) -> Result<Option<BTreeSet<String>>> {
        let n = self.names(in_base, file)?;
        let Some(Names::Rust(r)) = n.as_deref() else {
            return Ok(None);
        };
        let mut out = at.map_or_else(|| r.whole(), |at| r.conditions(at));
        let mut file = file.to_string();
        let mut seen: HashSet<String> = HashSet::new();
        while seen.insert(file.clone()) {
            let mut ways: Vec<(String, BTreeSet<String>)> = Vec::new();
            for (parent, line, name) in self.declared_in(in_base, &file)? {
                let n = self.names(in_base, &parent)?;
                let Some(Names::Rust(r)) = n.as_deref() else {
                    return Ok(None);
                };
                let Some(own) = r.module(line, &name) else {
                    return Ok(None);
                };
                ways.push((parent, own));
            }
            // a library and a program may both hold the module: only equal conditions are known
            let Some((parent, own)) = ways.first().cloned() else {
                return Ok(self.crate_root(in_base, &file).then_some(out));
            };
            if ways.iter().any(|w| w.1 != own) {
                return Ok(None);
            }
            out.extend(own);
            file = parent;
        }
        Ok(None)
    }

    /// What a name taken out of a module inside a Rust file stands for; None when that is not read, or when the module is
    /// private in another file.
    fn named_inside(
        &self,
        file: &str,
        r: &Reexport,
        item: &str,
        inner: bool,
    ) -> Result<Option<Found>> {
        let (path, module) = r.of.split_once(" of ").unwrap_or((&r.of, ""));
        let (taken, at) = (path.rsplit("::").next().unwrap_or(path), file_of(module));
        if self.may_name(file, at, item)? {
            self.inside(at, item, taken, inner)
        } else {
            Ok(None)
        }
    }

    /// Whether a Rust file of the head may name a module that another one holds itself: it is visible outside, or the
    /// file is known to lie below the module that holds the private one.
    fn may_name(&self, file: &str, holder: &str, item: &str) -> Result<bool> {
        if file == holder {
            return Ok(true);
        }
        let names = self.names(false, holder)?;
        let Some(Names::Rust(r)) = names.as_deref() else {
            return Ok(false);
        };
        for (within, reach) in r.limits(item) {
            // whatever it says, what lies below the module that holds it may name it
            let open = self.lies_below(file, holder, &within)?
                || reach == Reach::Parent && self.below_parent(file, holder, &within)?;
            if !open {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a Rust file is known to lie below the parent of a module of another one (within, empty for the file).
    fn below_parent(&self, file: &str, holder: &str, within: &str) -> Result<bool> {
        if !within.is_empty() {
            let up = within.rsplit_once("::").map_or("", |(up, _)| up);
            return self.lies_below(file, holder, up);
        }
        let ways = self.declared_in(false, holder)?;
        let [(parent, line, name)] = &ways[..] else {
            return Ok(false);
        };
        let names = self.names(false, parent)?;
        let Some(Names::Rust(r)) = names.as_deref() else {
            return Ok(false);
        };
        match r.mod_in(*line, name) {
            Some(module) if parent == file => Ok(module.is_empty()),
            Some(module) => self.lies_below(file, parent, &module),
            None => Ok(false),
        }
    }

    /// Whether every "mod" from a module of a Rust file (within, empty for the file) down to another file is known. One
    /// a macro writes, one whose #[path] leads elsewhere than the plain line, and a file two "mod" lines lead to are not.
    fn lies_below(&self, file: &str, top: &str, within: &str) -> Result<bool> {
        let dir = top.rsplit_once('/').map_or("", |(d, _)| d);
        let beside = top.rsplit('/').next() == Some("mod.rs") || self.crate_root(false, top);
        let mut path = match top.strip_suffix(".rs") {
            Some(stem) if !beside => format!("{stem}/"),
            _ if dir.is_empty() => String::new(),
            _ => format!("{dir}/"),
        };
        let rest = file.strip_prefix(path.as_str());
        let Some(rest) = rest.and_then(|r| r.strip_suffix("/mod.rs").or(r.strip_suffix(".rs")))
        else {
            return Ok(false);
        };
        let steps: Vec<&str> = rest.split('/').collect();
        let holder: Vec<&str> = within.split("::").filter(|s| !s.is_empty()).collect();
        if !steps.starts_with(&holder) {
            return Ok(false);
        }
        let (mut at, mut module) = (top.to_string(), Vec::new());
        for step in steps {
            let names = self.names(false, &at)?;
            let Some(Names::Rust(r)) = names.as_deref() else {
                return Ok(false);
            };
            let own_file = r.child(&module.join("::"), step);
            path.push_str(step);
            match own_file {
                None => return Ok(false),
                Some(Child::Inside) => module.push(step),
                Some(Child::File(named)) => {
                    let mut there: Vec<String> = Vec::new();
                    for f in [format!("{path}.rs"), format!("{path}/mod.rs")] {
                        if self.i.head.get_file(&f)?.is_some() {
                            there.push(f);
                        }
                    }
                    let [next] = &there[..] else {
                        return Ok(false);
                    };
                    // a #[path] starts in the directory of the file it stands in
                    let from = at.rsplit_once('/').map_or("", |(d, _)| d);
                    if named.is_some_and(|p| p.starts_with('/') || npath::join(&[from, p]) != *next)
                    {
                        return Ok(false);
                    }
                    let id = format!("{next}#{MODULE_NAME}");
                    let mut lines = self.i.head.edges_to(&id, Some(&["imports"]))?;
                    lines.retain(|e| e.provenance.detail.starts_with("mod "));
                    if lines.len() > 1 {
                        return Ok(false);
                    }
                    at = next.clone();
                    module.clear();
                }
            }
            path.push('/');
        }
        Ok(at == file && module.is_empty())
    }

    /// Whether a Rust file of the head takes a name from another one that passes it on itself, or out of a module that
    /// is not read: that is not followed.
    fn passed_further(&self, file: &str, name: &str, allowed: (bool, bool)) -> Result<bool> {
        let (n, table) = (self.names(false, file)?, self.table(false, file)?);
        let Some(n) = n else {
            return Ok(false);
        };
        for i in table.passed.get(name).into_iter().flatten() {
            let r = &n.reexports()[*i];
            if let Some(item) = &r.item {
                if self.named_inside(file, r, item, allowed.1)?.is_none() {
                    return Ok(true);
                }
            } else if let Some((taken, module)) = r.of.split_once(" of ")
                && self.resolve(file_of(module), taken, allowed, &mut Vec::new())? != Found::Nothing
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Whether the old file of a moved symbol still gives it to its users, and how that is known: only when it passes on
    /// the same symbol under every name it had, whatever happens in the file.
    fn kept(&self, b: &SymbolFact, h: &SymbolFact) -> Result<(Option<bool>, String)> {
        let lang = language_of(&b.file);
        if lang == Some("go") {
            return Ok(match (self.go_place(true, b), self.go_place(false, h)) {
                (Some(x), Some(y)) if x.0 == y.0 => (
                    Some(true),
                    "its package is the same, so no import path changes".into(),
                ),
                (Some(_), Some(_)) => (Some(false), "its package is another one".into()),
                _ => (None, "whether its package is the same is not known".into()),
            });
        }
        let ts = is_typescript_family(lang);
        if !ts && !matches!(lang, Some("python" | "rust")) {
            return Ok((
                None,
                "whether users of the old place still find it is not known".into(),
            ));
        }
        if self.i.head.get_file(&b.file)?.is_none() {
            let stem = |f: &str| {
                f.rsplit_once('.')
                    .map_or(f.to_string(), |(s, _)| s.to_string())
            };
            let index = |f: &str| {
                let s = stem(f);
                ["/index", "/mod", "/__init__"]
                    .iter()
                    .find_map(|i| s.strip_suffix(i).map(str::to_string))
            };
            let still = "whether the import path still works is not known";
            return Ok(if index(&h.file) == Some(stem(&b.file)) {
                (
                    None,
                    format!(
                        "{} became the index file of a directory of its name; {still}",
                        b.file
                    ),
                )
            } else if index(&b.file) == Some(stem(&h.file)) {
                (
                    None,
                    format!(
                        "{} was the index file of a directory and is now a file of its name; {still}",
                        b.file
                    ),
                )
            } else {
                (Some(false), format!("{} is gone", b.file))
            });
        }
        let unclear = (
            None,
            format!("whether {} re-exports it is not known", b.file),
        );
        // a member goes with what holds it
        let path = self.i.pairs.base_paths[&b.id].as_str();
        let name = path.split('.').next().unwrap_or(path);
        let holder = |in_base: bool, s: &SymbolFact| -> Result<Option<SymbolFact>> {
            // a type and a value may share the name: a symbol of the file is asked for itself
            if path == name {
                return Ok(Some(s.clone()));
            }
            let paths = if in_base {
                &self.i.pairs.base_paths
            } else {
                &self.i.pairs.head_paths
            };
            let table = self.table(in_base, &s.file)?;
            let mut all: Vec<&SymbolFact> = table.by_name.values().flatten().collect();
            all.retain(|x| paths.get(&x.id).is_some_and(|p| p == name));
            let place = |x: &SymbolFact| (x.range.start_line, x.range.start_col);
            let around = all
                .iter()
                .filter(|x| place(x) <= place(s) && s.range.start_line <= x.range.end_line)
                .max_by_key(|x| place(x));
            // methods of a Rust type stand beside it
            Ok(around
                .or(all.first().filter(|_| !ts || all.len() == 1))
                .map(|x| (*x).clone()))
        };
        let (Some(old), Some(new)) = (holder(true, b)?, holder(false, h)?) else {
            return Ok(unclear);
        };
        let names: Vec<String> = if ts {
            let n = self.names(true, &b.file)?;
            match n
                .as_ref()
                .and_then(|n| n.script())
                .and_then(|e| e.names_of(&old))
            {
                Some(names) if !names.is_empty() => names.into_iter().collect(),
                _ => return Ok(unclear),
            }
        } else {
            vec![name.to_string()]
        };
        let allowed = (is_type(&old), crate_only(b));
        // the path it had, the module of its file included
        let (module, open) = self.base_module(&old)?;
        for name in &names {
            let given = if module.is_empty() || !open {
                self.given(&b.file, name, &new.id, allowed)?
            } else {
                self.given_in(&b.file, &module, name, &new.id, allowed.1)?
            };
            match given {
                // the files below named it in the private module, not at the top
                Given::This if !open && !self.passed_out(&b.file, &module, name)? => {
                    return Ok(unclear);
                }
                Given::This => {}
                Given::Unclear => return Ok(unclear),
                Given::Other(_)
                    if lang == Some("rust") && self.passed_further(&b.file, name, allowed)? =>
                {
                    return Ok(unclear);
                }
                _ => return Ok((Some(false), format!("{} does not re-export it", b.file))),
            }
        }
        if lang == Some("rust") {
            let place = |s: &SymbolFact| Some((s.range.start_line, s.range.start_col));
            let was = self.conditions(true, &old.file, place(&old))?;
            // the old path needs the file that passes it on, too
            let is = self
                .conditions(false, &new.file, place(&new))?
                .zip(self.conditions(false, &b.file, None)?)
                .map(|(item, way)| &item | &way);
            if was.is_none() || was != is {
                return Ok((
                    None,
                    format!(
                        "{} re-exports it, and whether it is there under the same #[cfg] conditions is not known",
                        b.file
                    ),
                ));
            }
        }
        Ok((Some(true), format!("{} re-exports it", b.file)))
    }

    /// Whether module.exports of a file names a symbol the index does not call exported.
    fn in_commonjs(&self, in_base: bool, s: &SymbolFact) -> Result<bool> {
        if !is_typescript_family(language_of(&s.file)) || !top_level(s) {
            return Ok(false);
        }
        let n = self.names(in_base, &s.file)?;
        let e = n.as_ref().and_then(|n| n.script());
        Ok(e.is_some_and(|e| e.cjs.names.contains_key(&s.name)))
    }

    fn go_place(&self, in_base: bool, s: &SymbolFact) -> Option<GoBuild> {
        let mut builds = self.builds.borrow_mut();
        let key = (in_base, s.file.clone());
        let read = || go_build(&s.file, &(self.i.read)(in_base, &s.file)?);
        builds.entry(key).or_insert_with(read).clone()
    }

    /// The module of its own Rust file a symbol of the base stood in, when other files can name it, and whether all of
    /// them can or only those below; empty at the top level.
    fn base_module(&self, b: &SymbolFact) -> Result<(String, bool)> {
        let names = self.names(true, &b.file)?;
        Ok(match names.as_deref() {
            Some(Names::Rust(r)) if r.seen_below(place(b)) => r.module_of(place(b)),
            _ => (String::new(), true),
        })
    }

    /// Whether a Rust file of the base passed a name on out of a module it held itself.
    fn passed_out(&self, file: &str, module: &str, name: &str) -> Result<bool> {
        let n = self.names(true, file)?;
        let of = format!("{module}::{name} of ");
        Ok(n.iter()
            .flat_map(|n| n.reexports())
            .any(|r| r.item.as_deref() == Some(module) && (r.name == "*" || r.of.starts_with(&of))))
    }

    /// What a Rust file of the head gives under a path through a module the file held itself: module::name.
    fn given_in(
        &self,
        file: &str,
        module: &str,
        name: &str,
        want: &str,
        inner: bool,
    ) -> Result<Given> {
        match self.inside(file, module, name, inner)? {
            Some(Found::Is(ids)) if ids.iter().any(|i| i == want) => return Ok(Given::This),
            Some(_) => return Ok(Given::Nothing),
            None => {}
        }
        // a module of that name may come in another way
        let first = module.split("::").next().unwrap_or_default();
        let mut files = self.behind_stars(file, false)?;
        files.insert(file.to_string());
        for f in files {
            let n = self.names(false, &f)?;
            let Some(Names::Rust(r)) = n.as_deref() else {
                return Ok(Given::Unclear);
            };
            if r.may_hold(first) || self.table(false, &f)?.passed.contains_key(first) {
                return Ok(Given::Unclear);
            }
        }
        Ok(Given::Nothing)
    }

    /// The path an exported Rust symbol lost when it went into or out of a module of its own file: the index keeps no
    /// module in its ids. None when it keeps its path; no names when that is not known.
    fn lost_path(&self, b: &SymbolFact, h: &SymbolFact) -> Result<Option<Option<Vec<String>>>> {
        let (old, new) = (self.names(true, &b.file)?, self.names(false, &h.file)?);
        let (Some(Names::Rust(old)), Some(Names::Rust(new))) = (old.as_deref(), new.as_deref())
        else {
            return Ok(None);
        };
        let ((from, open), (to, _)) = (old.module_of(place(b)), new.module_of(place(h)));
        if from == to || !old.seen_below(place(b)) {
            return Ok(None);
        }
        let given = if from.is_empty() {
            self.given(&b.file, &b.name, &h.id, (is_type(b), crate_only(b)))?
        } else {
            self.given_in(&h.file, &from, &b.name, &h.id, crate_only(b))?
        };
        let same = old.conditions(place(b)) == new.conditions(place(h));
        Ok(match given {
            Given::This if same => None,
            // whether a file below named it in a private module is not known
            _ if !open => Some(None),
            Given::This | Given::Unclear => Some(None),
            _ if from.is_empty() => Some(Some(vec![b.name.clone()])),
            _ => Some(Some(vec![format!("{from}::{}", b.name)])),
        })
    }

    /// Finds exported symbols that stay in their file under other names.
    fn find_renamed(&mut self, before: &[SymbolFact]) -> Result<()> {
        let mut python: HashSet<(&str, &str)> = HashSet::new();
        for b in before.iter().filter(|b| b.exported && top_level(b)) {
            if language_of(&b.file) == Some("python")
                && !(self.is_test)(&b.file)
                && let Twin::Is(id) = self.now(&b.id)
                && let Some(h) = self.head.symbols.get(&id)
                && h.file == b.file
                && h.exported
                && python.insert((&b.file, &b.name))
                && let (Some(old), Some(new)) =
                    (self.names(true, &b.file)?, self.names(false, &b.file)?)
                && let (Names::Python(old), Names::Python(new)) = (&*old, &*new)
                && let Some(proven) = old.loses(new, &b.name)
            {
                let names = proven.then(|| vec![b.name.clone()]);
                self.renamed.insert(b.id.clone(), names);
                continue;
            }
            if language_of(&b.file) == Some("rust")
                && !(self.is_test)(&b.file)
                && let Twin::Is(id) = self.now(&b.id)
                && let Some(h) = self.head.symbols.get(&id)
                && h.file == b.file
                && h.exported
                && let Some(gone) = self.lost_path(b, h)?
            {
                self.renamed.insert(b.id.clone(), gone);
                continue;
            }
            if !is_typescript_family(language_of(&b.file)) || (self.is_test)(&b.file) {
                continue;
            }
            let Twin::Is(id) = self.now(&b.id) else {
                continue;
            };
            let h = &self.head.symbols[&id];
            if h.file != b.file {
                continue;
            }
            let (old, new) = (self.names(true, &b.file)?, self.names(false, &b.file)?);
            let old = old.as_ref().and_then(|n| n.script());
            let new = new.as_ref().and_then(|n| n.script());
            let Some((old, new)) = old.zip(new) else {
                continue;
            };
            let names = old.names_of(b);
            if !h.exported {
                let named = new.cjs.names.contains_key(&h.name);
                if let Some(names) = &names {
                    // whether an import still finds it depends on the loader
                    let now = if named {
                        Some((
                            "no longer exported".to_string(),
                            "module.exports names it now",
                        ))
                    } else if new.exported_as(&h.name).contains(&EQUALS) {
                        let was: Vec<&str> = names.iter().map(String::as_str).collect();
                        let lost = if was == ["default"] {
                            "no longer the default export".to_string()
                        } else {
                            format!("no longer exported as {}", was.join(", "))
                        };
                        Some((lost, "\"export =\" gives it now"))
                    } else {
                        None
                    };
                    if let Some(now) = now {
                        self.given_whole.insert(b.id.clone(), now);
                    }
                } else {
                    // on a condition at base or now: whether it is lost is told with the list
                    let (was, is) = (&old.cjs, &new.cjs);
                    let on_condition =
                        was.perhaps.contains_key(&h.name) || is.perhaps.contains_key(&h.name);
                    let gone = was.names.contains_key(&h.name) && !on_condition;
                    if named
                        || on_condition
                        || was.unread != is.unread
                        || !gone && was.perhaps != is.perhaps
                    {
                        self.listed.insert(b.id.clone());
                    }
                }
                continue;
            }
            // the index calls it exported for an assignment that a later "= void 0" takes back, or for another name
            if names.is_none()
                && old.cjs.names.contains_key(&h.name)
                && new.cjs.blank.contains(&h.name)
                && !new.cjs.perhaps.contains_key(&h.name)
                && new.cjs.unread == old.cjs.unread
            {
                self.renamed
                    .insert(b.id.clone(), Some(vec![h.name.clone()]));
                continue;
            }
            let mut gone = Some(Vec::new());
            for name in names.unwrap_or_default() {
                match self.given(&b.file, &name, &h.id, (is_type(b), false))? {
                    Given::This => {}
                    Given::Unclear => gone = None,
                    _ => {
                        if let Some(g) = &mut gone {
                            g.push(name);
                        }
                    }
                }
            }
            if gone.as_ref().is_none_or(|g| !g.is_empty()) {
                self.renamed.insert(b.id.clone(), gone);
            }
        }
        Ok(())
    }

    /// Other files that import a file at base.
    fn importers(&self, file: &str) -> Result<Vec<String>> {
        let module = format!("{file}#{MODULE_NAME}");
        let edges = self.i.base.edges_to(&module, Some(&["imports"]))?;
        let mut files: Vec<String> = edges.iter().map(|e| file_of(&e.from_id).into()).collect();
        js::sort_strings(&mut files);
        files.dedup();
        files.retain(|f| f != file);
        Ok(files)
    }

    /// Files that take the default export of a file at base, and those of which that is not known.
    fn users_of_default(&self, file: &str) -> Result<(usize, Vec<String>)> {
        let module = format!("{file}#{MODULE_NAME}");
        let files = self.importers(file)?;
        let new: Vec<&str> = files
            .iter()
            .filter(|f| !self.names.borrow().contains_key(&(true, f.to_string())))
            .map(String::as_str)
            .collect();
        (self.i.fetch)(true, &new);
        let (mut users, mut open) = (0, Vec::new());
        for f in files {
            let n = self.names(true, &f)?;
            let takes = match n.as_ref().and_then(|n| n.script()) {
                Some(e) => e.takes_default(&self.imports(self.i.base, &f)?, &module),
                None => None,
            };
            match takes {
                Some(true) => users += 1,
                Some(false) => {}
                None => open.push(f),
            }
        }
        Ok((users, open))
    }

    /// "export =" gives the module as a whole: tells that it is gone. What its importers use of it is not read.
    fn lost_assignment(
        &self,
        path: &str,
        line: i64,
        lost: &mut Lost,
    ) -> Result<(Classification, String)> {
        let files = self.importers(path)?;
        let seen = if files.is_empty() {
            "no user found in this repository, use outside it is not known".to_string()
        } else {
            through(&files)
        };
        let what = format!("\"{EQUALS}\" removed; {seen}");
        lost.symbols.push(LostSymbol {
            target: format!("{path}:{EQUALS}"),
            kind: "name".into(),
            at: line_target(path, line, line),
            what: what.clone(),
            users: files.is_empty().then_some(0),
        });
        Ok((Classification::Watch, what))
    }

    /// A default export that is a value has no symbol: tells that it is gone, with its users.
    fn lost_default(
        &self,
        path: &str,
        line: i64,
        text: Option<&str>,
        gone: bool,
        lost: &mut Lost,
    ) -> Result<(Classification, String)> {
        let (users, open) = self.users_of_default(path)?;
        let through = if open.is_empty() {
            String::new()
        } else {
            format!("; {}", through(&open))
        };
        let level = if users > 0 {
            Classification::Breaking
        } else {
            Classification::Watch
        };
        let seen = match users {
            0 if open.is_empty() => {
                "no user found in this repository, use outside it is not known".to_string()
            }
            0 => "no certain user found in this repository".to_string(),
            n => format!("used by {n} file(s) at base"),
        };
        // new files that have a default export of the same text
        let mut same: Vec<&str> = Vec::new();
        for d in self.i.diffs.iter().filter(|d| gone && d.old_path.is_none()) {
            let Some(f) = &d.new_path else { continue };
            let n = self.names(false, f)?;
            let value = n.as_ref().and_then(|n| n.script()?.default.as_ref());
            if value.is_some_and(|v| text == Some(v.text.as_str())) {
                same.push(f);
            }
        }
        let (target, at) = (format!("{path}:default"), line_target(path, line, line));
        if let [f] = same[..] {
            let why = format!(
                "{path} no longer gives its default export; {f} is new and has one of the same text, whether it is the same is not known; {seen}{through}"
            );
            lost.unknown.push(Unclear {
                target,
                at,
                why: why.clone(),
            });
            return Ok((level, why));
        }
        lost.symbols.push(LostSymbol {
            target,
            kind: "name".into(),
            at,
            what: format!("default export removed{through}"),
            users: (users > 0 || open.is_empty()).then_some(users),
        });
        Ok((level, format!("default export removed; {seen}{through}")))
    }

    /// Whether "import x = require()" of a file gives a value: what that file assigns by "export =" says so. None when it
    /// is not settled there. Of a package only the form of the statement is known.
    fn required_value(&self, in_base: bool, file: Option<&str>) -> Result<Option<bool>> {
        let Some(file) = file else {
            return Ok(Some(true));
        };
        let n = self.names(in_base, file)?;
        Ok(match n.as_ref().and_then(|n| n.script()) {
            Some(e) if e.names.contains_key(EQUALS) => e.assigns,
            Some(_) => Some(true),
            None => None,
        })
    }

    /// Whether a file of the head still gives a name as a value: a type of the name does not.
    fn gives_value(&self, file: &str, name: &str, now: &Exports) -> Result<bool> {
        if now.values.contains(name) {
            return Ok(true);
        }
        if let Some(file) = now.required.get(name) {
            return Ok(self.required_value(false, file.as_deref())? == Some(true));
        }
        let is_a_type = |id: &String| self.head.symbols.get(id).is_some_and(is_type);
        Ok(
            match self.resolve(file, name, (false, false), &mut Vec::new())? {
                Found::Is(ids) => !ids.iter().all(is_a_type),
                Found::Tied(id) => !is_a_type(&id),
                Found::Nothing | Found::Unclear => false,
            },
        )
    }

    /// The file "mod name;" of a Rust file leads to, on a line of it at base.
    fn module_file(&self, path: &str, line: i64, name: &str) -> Result<Option<String>> {
        let id = format!("{path}#{MODULE_NAME}");
        let edges = self.i.base.edges_from(&id, Some(&["imports"]))?;
        let ends = format!("mod {name}");
        let edge = edges.iter().find(|e| {
            let detail = e.provenance.detail.as_str();
            e.provenance.start_line == line
                && detail.strip_prefix("unresolved ").unwrap_or(detail) == ends
        });
        if let Some(e) = edge
            && !e.to_id.starts_with("unresolved:")
        {
            return Ok(Some(file_of(&e.to_id).into()));
        }
        // the index finds no module of a root that is not called lib, main or mod: it stands beside that root
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        for f in [format!("{name}.rs"), format!("{name}/mod.rs")] {
            let f = npath::join(&[dir, &f]);
            if self.i.base.get_file(&f)?.is_some() {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }

    /// Modules of a Rust file that are open to fewer places now, or whose "mod" line is gone while their file stays:
    /// the line at base, and what is told. The index counts no users of such a path.
    fn closed_modules(&self, path: &str, old: &Names, new: &Names) -> Result<Vec<(i64, String)>> {
        let (Names::Rust(was), Names::Rust(is)) = (old, new) else {
            return Ok(vec![]);
        };
        let now = is.modules();
        let mut there: HashMap<&str, Vec<&Module>> = HashMap::new();
        for m in &now {
            there.entry(&m.path).or_default().push(m);
        }
        let (mut out, mut told) = (Vec::new(), HashSet::new());
        for m in was.modules() {
            let same = there.get(m.path.as_str()).map_or(&[][..], |v| &v[..]);
            if same.iter().any(|n| !n.narrower(&m)) {
                continue;
            }
            // the items of a module of the file have rows of their own when it goes; what it passed on may still be
            // given by the file under another path
            let items_only = m.inside && !was.passes_on(&m.path);
            // only the program itself names what its root holds
            let reached = binary_root(path)
                && (!m.path.contains("::") || same.iter().any(|n| n.crate_wide()));
            if same.is_empty() && items_only || !same.is_empty() && reached {
                continue;
            }
            let name = m.path.rsplit("::").next().unwrap_or(&m.path);
            let file = if m.inside {
                None
            } else {
                self.module_file(path, m.line, name)?
            };
            let gives = |r: &&Reexport| r.sure && (!r.inner || !m.is_public());
            // the symbols of a file that is gone have rows
            if same.is_empty()
                && let Some(f) = &file
                && self.i.head.get_file(f)?.is_none()
            {
                continue;
            }
            if !told.insert(m.path.clone()) {
                continue;
            }
            let up = new.reexports().iter().filter(gives).any(|r| {
                r.name == "*"
                    && match &file {
                        Some(f) => r.item.is_none() && file_of(&r.of) == f,
                        None => {
                            m.inside
                                && r.item.as_deref() == Some(m.path.as_str())
                                && file_of(&r.of) == path
                        }
                    }
            });
            let what = if same.is_empty() && m.inside {
                "it is gone with the names it passed on".to_string()
            } else if same.is_empty() {
                format!("\"mod {name};\" is gone while the file of the module stays")
            } else {
                "it is open to fewer places now".to_string()
            };
            let up = if up {
                "; \"pub use\" with a star still gives its names one level up"
            } else {
                ""
            };
            out.push((
                m.line,
                format!(
                    "the path through module {}: {what}; whether a user goes that way is not known{up}",
                    m.path
                ),
            ));
        }
        Ok(out)
    }

    /// Names that left a list of public names (__all__, module.exports) of a changed file. Returns the names told.
    fn lost_lists(&self, lost: &mut Lost, out: &mut ByFile) -> Result<HashSet<(String, String)>> {
        fn unclear(lost: &mut Lost, out: &mut ByFile, path: &str, at: String, why: String) {
            lost.unknown.push(Unclear {
                target: path.into(),
                at,
                why: why.clone(),
            });
            let rows = out.entry(path.into()).or_default();
            rows.push((Classification::Watch, why));
        }
        let mut told = HashSet::new();
        for d in self.i.diffs {
            let Some(path) = &d.old_path else { continue };
            let lang = language_of(path);
            let python = lang == Some("python");
            if (self.is_test)(path) || self.one_sided.contains(path) {
                continue;
            }
            if self.i.base.get_file(path)?.is_none() || !gives_names(lang) {
                continue;
            }
            let (Some(old), Some(new)) = (self.names(true, path)?, self.names(false, path)?) else {
                lost.unread += 1;
                unclear(lost, out, path,
                    path.clone(),
                    "its text could not be read, and whether it still gives the same names is not known".into(),
                );
                continue;
            };
            let deleted = d.new_path.is_none();
            let nothing = Exports::default();
            let mut gone: Vec<(String, i64, String)> = Vec::new();
            let (script, now) = (old.script(), new.script().unwrap_or(&nothing));
            if let Some(was) = script {
                let (table, after) = (self.table(true, path)?, self.table(false, path)?);
                let given =
                    |name: &str| now.names.contains_key(name) || after.passed.contains_key(name);
                let mut parts: Vec<&str> = Vec::new();
                for name in &was.destructured {
                    if !given(name) || !self.gives_value(path, name, now)? {
                        parts.push(name);
                    }
                }
                if !parts.is_empty() {
                    let more = if parts.len() > 5 { ", ..." } else { "" };
                    parts.truncate(5);
                    unclear(
                        lost,
                        out,
                        path,
                        path.clone(),
                        format!(
                            "names it exports out of a value changed, and which are gone is not known (no longer given as a value: {}{more})",
                            parts.join(", ")
                        ),
                    );
                }
                let faulty = !deleted && now.faulty(was);
                for form in ["default", EQUALS] {
                    let Some(line) = was.names.get(form) else {
                        continue;
                    };
                    let place = line_target(path, *line, *line);
                    let equals = form == EQUALS;
                    let symbol = table.by_export.contains_key(form);
                    let of = |e: &Exports| -> (String, Listed, bool) {
                        let v = if equals { &e.assigned } else { &e.default };
                        let (text, keys) = v
                            .as_ref()
                            .map(|v| (v.text.clone(), v.keys.clone()))
                            .unwrap_or_default();
                        let literal = keys.any;
                        (
                            text,
                            e.elsewhere.get(form).cloned().unwrap_or(keys),
                            literal,
                        )
                    };
                    if given(form) {
                        let ((old, a, literal), (new, b, _)) = (of(was), of(now));
                        let object = if equals {
                            "the object \"export =\" gives"
                        } else {
                            "the object it exports by default"
                        };
                        // where several "return" give it no key is gone for certain: one row for all
                        for (k, line) in a.names.iter().filter(|_| b.returns.is_empty()) {
                            if b.any && !b.names.contains_key(k) {
                                unclear(
                                    lost,
                                    out,
                                    path,
                                    line_target(path, *line, *line),
                                    format!(
                                        "{object} has no key {k} any more; whether that is missed is not known"
                                    ),
                                );
                            }
                        }
                        if a.any && (!b.any || a.others != b.others) {
                            unclear(
                                lost,
                                out,
                                path,
                                place,
                                format!(
                                    "{object} changed in a way that cannot be read as a list of keys: which are gone is not known"
                                ),
                            );
                        } else if equals && !literal && old != new && !symbol {
                            unclear(lost, out, path,
                                place,
                                "\"export =\" gives something else now: whether its users find what they need is not known".into(),
                            );
                        }
                        continue;
                    }
                    let other = if equals { "default" } else { EQUALS };
                    if given(other) {
                        let said = |f: &str| {
                            if f == EQUALS {
                                "\"export =\""
                            } else {
                                "\"export default\""
                            }
                        };
                        unclear(
                            lost,
                            out,
                            path,
                            place.clone(),
                            format!(
                                "it was exported through {} and is through {} now: which importers still work is not known",
                                said(form),
                                said(other)
                            ),
                        );
                        if equals {
                            continue;
                        }
                    }
                    // the symbol has a row of its own
                    if symbol {
                        continue;
                    }
                    if faulty {
                        let what = if equals {
                            "\"export =\""
                        } else {
                            "default export"
                        };
                        unclear(
                            lost,
                            out,
                            path,
                            place,
                            format!(
                                "a syntax error may hide its {what}: whether it is gone is not known"
                            ),
                        );
                        continue;
                    }
                    let row = if equals {
                        self.lost_assignment(path, *line, lost)?
                    } else {
                        let text = was.default.as_ref().map(|v| v.text.as_str());
                        self.lost_default(path, *line, text, deleted, lost)?
                    };
                    told.insert((path.clone(), form.into()));
                    out.entry(path.clone()).or_default().push(row);
                }
                let mut valued: HashSet<&str> = was.values.iter().map(String::as_str).collect();
                for (name, file) in &was.required {
                    if self.required_value(true, file.as_deref())? != Some(false) {
                        valued.insert(name);
                    }
                }
                // the statement stays: what its file gives by now is not compared
                let stays = |name: &String| {
                    now.names.contains_key(name)
                        && was
                            .required
                            .get(name)
                            .is_some_and(|f| now.required.get(name) == Some(f))
                };
                // an exported name the index has no symbol of: export import x = require("x")
                let mut left: Vec<(&String, &i64)> = was
                    .names
                    .iter()
                    .filter(|(n, _)| *n != "default" && *n != EQUALS)
                    .filter(|(n, _)| !was.destructured.contains(*n))
                    // a value is not given by a type of its name
                    .filter(|(n, _)| {
                        !given(n)
                            || valued.contains(n.as_str()) && !now.values.contains(*n) && !stays(n)
                    })
                    .filter(|(n, _)| !now.cjs.names.contains_key(*n))
                    .collect();
                if !left.is_empty() {
                    let symbols = table.by_name.values().flatten().filter(|s| s.exported);
                    let known: HashSet<&str> =
                        symbols.flat_map(|s| was.exported_as(&s.name)).collect();
                    left.retain(|(n, _)| !known.contains(n.as_str()));
                }
                if left.iter().any(|(n, _)| was.stands_for.contains_key(*n)) {
                    // the symbols of the file that have a row of their own
                    let mut told: Vec<SymbolFact> = Vec::new();
                    for s in self
                        .i
                        .base
                        .list_symbols(Some(path))?
                        .into_iter()
                        .filter(top_level)
                    {
                        let stays = matches!(self.now(&s.id), Twin::Is(h)
                            if file_of(&h) == path
                                && self.head.symbols.get(&h).is_some_and(|h| h.exported));
                        if s.exported && (!stays || self.renamed.contains_key(&s.id)) {
                            told.push(s);
                        }
                    }
                    left.retain(|(n, _)| {
                        let mut of = was.stands_for.get(*n).into_iter().flatten();
                        !of.any(|(name, from, to)| {
                            told.iter().any(|s| {
                                let at = (s.range.start_line, s.range.start_col);
                                s.name == *name && *from <= at && at <= *to
                            })
                        })
                    });
                }
                for (name, line) in left {
                    let still = if deleted {
                        false
                    } else if valued.contains(name.as_str()) {
                        self.gives_value(path, name, now)?
                    } else {
                        let found = self.resolve(path, name, (true, false), &mut Vec::new())?;
                        matches!(found, Found::Is(_) | Found::Tied(_))
                    };
                    if still {
                        continue;
                    }
                    let as_what = if given(name) { " as a value" } else { "" };
                    unclear(
                        lost,
                        out,
                        path,
                        line_target(path, *line, *line),
                        format!(
                            "it no longer exports {name}{as_what}, which the index does not follow: who uses it is not known"
                        ),
                    );
                }
                let said = self
                    .renamed
                    .iter()
                    .any(|(id, g)| g.is_none() && file_of(id) == path);
                if faulty && !said && !now.broken.is_subset(&was.broken) {
                    let why = "an export statement holds a syntax error: which names it gives is not known".to_string();
                    unclear(lost, out, path, path.clone(), why);
                }
            }
            if !deleted {
                for (line, why) in self.closed_modules(path, &old, &new)? {
                    unclear(lost, out, path, line_target(path, line, line), why);
                }
            }
            let none = Listed::default();
            let (list, a, b): (&str, &Listed, &Listed) = match (&*old, &*new) {
                (Names::Python(a), Names::Python(b)) => ("__all__", &a.all, &b.all),
                (Names::Python(a), _) => ("__all__", &a.all, &none),
                (Names::Script(a), _) => ("module.exports", &a.cjs, &now.cjs),
                _ => continue,
            };
            let bound = |name: &str| matches!(&*new, Names::Python(p) if p.binds(name));
            let first = |l: &Listed| {
                let line = l.names.values().min().copied().unwrap_or(1);
                line_target(path, line, line)
            };
            let doubtful = a.doubtful(b);
            let missing: Vec<(&String, &i64)> = a
                .names
                .iter()
                .filter(|(x, _)| !b.names.contains_key(*x) && !b.perhaps.contains_key(*x))
                .collect();
            let modules = script.is_some_and(|s| s.module != now.module) && !deleted;
            if !a.any && b.any {
                let hidden: Vec<&String> = match &*old {
                    Names::Python(p) => p
                        .public(path.rsplit('/').next() == Some("__init__.py"))
                        .into_iter()
                        .filter(|x| !b.names.contains_key(*x) && bound(x))
                        .collect(),
                    _ => vec![],
                };
                if python && (!hidden.is_empty() || !b.others.is_empty()) {
                    unclear(
                        lost,
                        out,
                        path,
                        first(b),
                        format!(
                            "__all__ is new and leaves out public names{}: whether they are missed by \"import *\" is not known",
                            if hidden.is_empty() {
                                String::new()
                            } else {
                                {
                                    let shown: Vec<&str> =
                                        hidden.iter().take(5).map(|x| x.as_str()).collect();
                                    format!(" ({})", shown.join(", "))
                                }
                            }
                        ),
                    );
                } else if modules {
                    unclear(lost, out, path,
                        first(b),
                        "it exports through module.exports now and was an ES module: which importers still work is not known".into(),
                    );
                }
            } else if a.any && modules && now.module {
                unclear(lost, out, path,
                    first(a),
                    "it was exported through module.exports and is an ES module now: which importers still work is not known".into(),
                );
            } else if a.any && python && !b.any && !deleted {
                unclear(lost, out, path,
                    first(a),
                    "__all__ is gone: which names \"import *\" gives now, and whether one is missed, is not known".into(),
                );
            } else if a.any && a.others != b.others {
                let set = if doubtful.is_empty() {
                    String::new()
                } else {
                    format!(
                        " (no longer set there for certain: {})",
                        doubtful.join(", ")
                    )
                };
                unclear(
                    lost,
                    out,
                    path,
                    first(a),
                    format!(
                        "{list} changed in a way that cannot be read as a list of names: which names are gone is not known{set}"
                    ),
                );
            } else {
                if !doubtful.is_empty() {
                    unclear(
                        lost,
                        out,
                        path,
                        first(a),
                        format!(
                            "{list} sets {} in fewer places now, only on a condition, or takes it back on one: whether it is still given is not known",
                            doubtful.join(", ")
                        ),
                    );
                }
                for (name, line) in missing {
                    let what = if deleted {
                        "removed with its file".to_string()
                    } else if python {
                        format!(
                            "no longer in __all__, {} defined in the file",
                            if bound(name) { "still" } else { "no longer" }
                        )
                    } else {
                        "no longer in module.exports".to_string()
                    };
                    gone.push((name.clone(), *line, what));
                }
            }
            for (name, line, what) in gone {
                let place = line_target(path, line, line);
                let symbol = self
                    .table(true, path)?
                    .by_name
                    .get(&name)
                    .and_then(|v| v.first())
                    .cloned();
                told.insert((path.clone(), name.clone()));
                if let Some(s) = &symbol {
                    let now = self.now(&s.id);
                    let stays = matches!(&now, Twin::Is(h) if file_of(h) == path);
                    let hidden = matches!(&now, Twin::Is(h) if !self.head.symbols[h].exported)
                        && !self.listed.contains(&s.id);
                    // the symbol has a row of its own
                    if s.exported && (!stays || hidden || self.renamed.contains_key(&s.id)) {
                        continue;
                    }
                    if let (Twin::Is(h), false) = (&now, stays) {
                        let why = format!(
                            "{name} is {what} and now stands at {}; whether its users find it there is not known",
                            at(&self.head.symbols[h])
                        );
                        lost.unknown.push(Unclear {
                            target: format!("{path}:{name}"),
                            at: place,
                            why: why.clone(),
                        });
                        out.entry(path.clone())
                            .or_default()
                            .push((Classification::Watch, why));
                        continue;
                    }
                }
                out.entry(path.clone()).or_default().push((
                    Classification::Watch,
                    format!("{name}: {what}; use outside this repository is not known"),
                ));
                lost.symbols.push(LostSymbol {
                    target: format!("{path}:{name}"),
                    kind: symbol.map_or("name".into(), |s| s.kind),
                    at: place,
                    what,
                    users: None,
                });
            }
        }
        Ok(told)
    }

    /// The files "*" of a Rust file of the head leads to; sure: only by ways that always hold.
    fn behind_stars(&self, file: &str, sure: bool) -> Result<HashSet<String>> {
        let mut out: HashSet<String> = HashSet::new();
        let mut next = vec![file.to_string()];
        while let Some(f) = next.pop() {
            let n = self.names(false, &f)?;
            for r in n.iter().flat_map(|n| n.reexports()) {
                let leads = r.name == "*" && r.item.is_none() && (!sure || r.sure && !r.inner);
                let of = file_of(&r.of).to_string();
                if leads && of != file && out.insert(of.clone()) {
                    next.push(of);
                }
            }
        }
        Ok(out)
    }

    /// Whether a file of the head gives every name another file gave at base.
    fn gives_all(&self, file: &str, of: &str) -> Result<bool> {
        let (n, table) = (self.names(true, of)?, self.table(true, of)?);
        let Some(n) = n.filter(|n| !matches!(**n, Names::Nothing)) else {
            return Ok(false);
        };
        if n.script().is_some_and(|e| e.cjs.any) || table.passed.contains_key("*") {
            return Ok(false);
        }
        let mut wanted: Vec<(String, String, bool)> = Vec::new();
        for s in table.by_name.values().flatten().filter(|s| s.exported) {
            if let Names::Rust(r) = &*n {
                let (module, open) = r.module_of(place(s));
                if !module.is_empty() {
                    if open && !self.behind_stars(file, true)?.contains(of) {
                        return Ok(false);
                    }
                    continue;
                }
            }
            let names = match n.script() {
                Some(e) => e.names_of(s),
                None => Some([s.name.clone()].into()),
            };
            let (Some(names), Twin::Is(now)) = (names, self.now(&s.id)) else {
                return Ok(false);
            };
            wanted.extend(names.into_iter().map(|x| (x, now.clone(), is_type(s))));
        }
        for r in n.reexports().iter().filter(|r| !r.inner) {
            let Twin::Is(now) = self.now(&r.of) else {
                return Ok(false);
            };
            wanted.push((r.name.clone(), now, r.type_only));
        }
        // values of a Python file have no symbol
        if let Names::Python(p) = &*n {
            let head = self.names(false, file)?;
            let binds = |x: &str| matches!(head.as_deref(), Some(Names::Python(h)) if h.binds(x));
            let listed = |x: &str| !p.all.any || p.all.names.contains_key(x);
            if p.public(true).into_iter().any(|x| listed(x) && !binds(x)) {
                return Ok(false);
            }
        }
        for (name, want, typed) in wanted.iter().filter(|w| w.0 != "default") {
            if self.given(file, name, want, (*typed, false))? != Given::This {
                return Ok(false);
            }
        }
        Ok(!wanted.is_empty())
    }

    /// Re-exports of changed files that are gone or stand for something else.
    fn lost_reexports(
        &self,
        lost: &mut Lost,
        out: &mut ByFile,
        told: &HashSet<(String, String)>,
    ) -> Result<()> {
        let mut new: Vec<(String, Reexport)> = Vec::new();
        for d in self.i.diffs {
            let Some(path) = &d.new_path else { continue };
            if (self.is_test)(path) || self.one_sided.contains(path) {
                continue;
            }
            let lang = language_of(path);
            if !is_typescript_family(lang) && lang != Some("rust") {
                continue;
            }
            let (Some(_), Some(b)) = (self.names(true, path)?, self.names(false, path)?) else {
                continue;
            };
            let had = self.table(true, path)?;
            new.extend(
                b.reexports()
                    .iter()
                    .filter(|r| r.sure && !had.passed.contains_key(&r.name))
                    .map(|r| (path.clone(), r.clone())),
            );
        }
        for d in self.i.diffs {
            let Some(file) = &d.old_path else { continue };
            let lang = language_of(file);
            let python = lang == Some("python");
            if (self.is_test)(file)
                || self.one_sided.contains(file)
                || !(python && file.rsplit('/').next() == Some("__init__.py")
                    || is_typescript_family(lang)
                    || lang == Some("rust"))
            {
                continue;
            }
            let (Some(before), Some(after)) = (self.names(true, file)?, self.names(false, file)?)
            else {
                continue;
            };
            let table = self.table(false, file)?;
            for r in before.reexports() {
                let same_name: Vec<&Reexport> = table
                    .passed
                    .get(&r.name)
                    .into_iter()
                    .flatten()
                    .map(|i| &after.reexports()[*i])
                    .collect();
                // under the same conditions or fewer
                let holds = |x: &&Reexport| x.conditions.is_subset(&r.conditions);
                // a name of the file's own symbol is an export of that symbol
                if r.inner
                    || file_of(&r.of) == file && r.item.is_none()
                    || python && r.name.starts_with('_')
                    || told.contains(&(file.clone(), r.name.clone()))
                {
                    continue;
                }
                if same_name.iter().any(|x| {
                    x.of == r.of
                        && x.via == r.via
                        && x.item == r.item
                        && x.sure == r.sure
                        && holds(x)
                        && x.type_only == r.type_only
                        && !x.inner
                }) && !python
                {
                    continue;
                }
                let at = line_target(file, r.line, r.line);
                let of = display_target(&r.of);
                let mut unclear = |target: String, why: String| {
                    lost.unknown.push(Unclear {
                        target,
                        at: at.clone(),
                        why: why.clone(),
                    });
                    out.entry(file.clone())
                        .or_default()
                        .push((Classification::Watch, why));
                };
                if r.name == "*" {
                    let same = same_name
                        .iter()
                        .any(|x| x.of == r.of && x.item == r.item && x.sure == r.sure && holds(x));
                    if !same && (r.item.is_some() || !self.gives_all(file, file_of(&r.of))?) {
                        unclear(
                            file.clone(),
                            format!(
                                "every name of {}{} was passed on here, and which of them are missed is not known",
                                r.item
                                    .as_ref()
                                    .map_or(String::new(), |i| format!("{i} in ")),
                                file_of(&r.of)
                            ),
                        );
                    }
                    continue;
                }
                let want = match self.now(&r.of) {
                    Twin::Is(id) => id,
                    // what stands behind the name has a row of its own
                    _ if same_name
                        .iter()
                        .any(|x| file_of(&x.of).ends_with(file_of(&r.of)))
                        || same_name.iter().any(|x| {
                            x.of.ends_with(&format!(" of {}#{MODULE_NAME}", file_of(&r.of)))
                        }) =>
                    {
                        continue;
                    }
                    _ => r.of.clone(),
                };
                let given = if d.new_path.is_none() {
                    Given::Nothing
                } else {
                    self.given(file, &r.name, &want, (r.type_only, false))?
                };
                let target = format!("{file}:{}", r.name);
                match given {
                    Given::This => {}
                    Given::Other(now) => {
                        let why = format!(
                            "the re-export of {} stood for {of} and stands for {now} now; users through it are not known",
                            r.name
                        );
                        lost.changed_reexports.push(ChangedReexport {
                            name: r.name.clone(),
                            at,
                            before: of,
                            after: now,
                        });
                        out.entry(file.clone())
                            .or_default()
                            .push((Classification::Watch, why));
                    }
                    Given::Unclear => {
                        // in Python the name may be bound in another way: then it is not gone
                        let again = same_name.iter().any(|x| !x.sure);
                        // what stood under a #[cfg] was not certain before, and stands under another one now
                        let other = !same_name.is_empty() && !same_name.iter().any(holds);
                        if self.gave_up() || r.sure && (!python || again) || other {
                            unclear(
                                target,
                                format!("whether it still passes on {of} is not known"),
                            );
                        }
                    }
                    Given::Nothing if python => unclear(
                        target,
                        format!(
                            "the import of {of} is gone from a package file; whether it was a re-export is not known"
                        ),
                    ),
                    Given::Nothing => {
                        let to = new
                            .iter()
                            .find(|(f, n)| {
                                f != file
                                    && n.name == r.name
                                    && (n.of == want || n.of == r.of)
                                    && (!n.type_only || r.type_only)
                            })
                            .map(|(f, n)| line_target(f, n.line, n.line));
                        let reason = match &to {
                            Some(to) => format!(
                                "the re-export of {} moved to {to}; users through the old path are not known",
                                r.name
                            ),
                            None => format!(
                                "the re-export of {} ({of}) is gone; users through it are not known",
                                r.name
                            ),
                        };
                        let row = LostReexport {
                            name: r.name.clone(),
                            at,
                            of,
                            to,
                        };
                        if row.to.is_some() {
                            lost.moved_reexports.push(row);
                        } else {
                            lost.reexports.push(row);
                        }
                        out.entry(file.clone())
                            .or_default()
                            .push((Classification::Watch, reason));
                    }
                }
            }
        }
        Ok(())
    }

    /// Entry points of the base that are not where they were.
    fn lost_entries(&self, lost: &mut Lost) -> Result<()> {
        type Places<'e> = (Vec<&'e EntryPointFact>, Vec<&'e EntryPointFact>);
        let (base, head) = (
            self.i.base.list_entry_points()?,
            self.i.head.list_entry_points()?,
        );
        let mut by: std::collections::BTreeMap<String, Places> = Default::default();
        // a test that registers it does not serve it
        let production = |e: &&EntryPointFact| !(self.is_test)(&e.provenance.file);
        for e in base.iter().filter(production) {
            by.entry(entry_key(e)).or_default().0.push(e);
        }
        for e in head.iter().filter(production) {
            by.entry(entry_key(e)).or_default().1.push(e);
        }
        let place = |e: &EntryPointFact| {
            line_target(
                &e.provenance.file,
                e.provenance.start_line,
                e.provenance.start_line,
            )
        };
        for (before, after) in by.into_values() {
            // in one file an entry point is what it was, whatever its line and its handler
            let left =
                |own: &[&EntryPointFact], other: &[&EntryPointFact]| -> Vec<EntryPointFact> {
                    let mut seen: HashMap<String, usize> = HashMap::new();
                    for e in other {
                        *seen.entry(e.provenance.file.clone()).or_default() += 1;
                    }
                    own.iter()
                        .filter(|e| match seen.get_mut(&e.provenance.file) {
                            Some(n) if *n > 0 => {
                                *n -= 1;
                                false
                            }
                            _ => true,
                        })
                        .map(|e| (*e).clone())
                        .collect()
                };
            let mut new = left(&after, &before).into_iter();
            for e in left(&before, &after) {
                let at = place(&e);
                if self.one_sided.contains(&e.provenance.file) {
                    lost.unknown.push(Unclear {
                        target: format!("{} {}", e.kind, e.detail),
                        at,
                        why: "its file is not in the index of the head".into(),
                    });
                    continue;
                }
                let next = new.next();
                let moved = next.is_some();
                let to = next.as_ref().or(after.first().copied()).map(place);
                let row = LostEntry {
                    kind: e.kind.clone(),
                    detail: e.detail.clone(),
                    target: display_target(&e.symbol_id),
                    at,
                    to,
                };
                if moved {
                    lost.moved_entries.push(row);
                } else if row.to.is_some() {
                    lost.still.push(row);
                } else {
                    lost.entries.push(row);
                }
            }
        }
        Ok(())
    }

    /// Effects a function of the base had and is without in the head, and the ids of both sides where they differ.
    fn lost_effects(
        &self,
        base: &[SymbolFact],
        head: &[SymbolFact],
        from: &HashMap<String, String>,
        lost: &mut Lost,
    ) -> Result<HashSet<String>> {
        let pairs = self.i.pairs;
        let key = |e: &EffectFact| format!("{}|{}|{}", e.kind, e.operation, e.target);
        let of = |side: &Side, ids: &[&str]| -> Result<IndexMap<String, EffectFact>> {
            let mut out = IndexMap::new();
            for id in ids {
                for e in side.graph.effects_of(id)? {
                    out.entry(key(&e)).or_insert(e);
                }
            }
            Ok(out)
        };
        // what a symbol that cannot be told apart may be: every one of its name
        let named =
            |all: &'_ [SymbolFact], paths: &HashMap<String, String>, path: Option<&String>| {
                all.iter()
                    .filter(|s| path.is_some() && paths.get(&s.id) == path)
                    .map(|s| s.id.clone())
                    .collect::<Vec<String>>()
            };
        let mut out = HashSet::new();
        let mut gone: IndexMap<String, Vec<EffectFact>> = IndexMap::new();
        let mut new: HashMap<String, Vec<EffectFact>> = HashMap::new();
        for b in base.iter().filter(|b| !(self.is_test)(&b.file)) {
            let own = of(&self.base, &[&b.id])?;
            if own.is_empty() {
                continue;
            }
            let now = match self.now(&b.id) {
                Twin::Is(h) => vec![h],
                Twin::Absent => vec![],
                Twin::Unknown => named(head, &pairs.head_paths, pairs.base_paths.get(&b.id)),
            };
            let now = of(
                &self.head,
                &now.iter().map(String::as_str).collect::<Vec<_>>(),
            )?;
            for (k, e) in own {
                if !now.contains_key(&k) {
                    out.insert(b.id.clone());
                    gone.entry(k).or_default().push(e);
                }
            }
        }
        for h in head.iter().filter(|h| !(self.is_test)(&h.file)) {
            let own = of(&self.head, &[&h.id])?;
            if own.is_empty() {
                continue;
            }
            let old = match from.get(&h.id) {
                Some(b) => vec![b.clone()],
                None if h.name == MODULE_NAME => vec![h.id.clone()],
                None => named(base, &pairs.base_paths, pairs.head_paths.get(&h.id))
                    .into_iter()
                    .filter(|b| self.now(b) == Twin::Unknown)
                    .collect(),
            };
            let old = of(
                &self.base,
                &old.iter().map(String::as_str).collect::<Vec<_>>(),
            )?;
            for (k, e) in own {
                if !old.contains_key(&k) {
                    out.insert(h.id.clone());
                    new.entry(k).or_default().push(e);
                }
            }
        }
        let every = if gone.is_empty() {
            vec![]
        } else {
            self.i.head.list_effects()?
        };
        for (k, before) in gone {
            let after = new.get(&k).map(Vec::as_slice).unwrap_or_default();
            let places = |v: &[EffectFact]| {
                let mut all: Vec<String> = v.iter().map(|e| display_target(&e.symbol_id)).collect();
                js::sort_strings(&mut all);
                all.dedup();
                (!all.is_empty()).then(|| all.join(", "))
            };
            for e in &before {
                let at = line_target(
                    &e.provenance.file,
                    e.call_site.start_line,
                    e.call_site.start_line,
                );
                let target = display_target(&e.symbol_id);
                if !after.is_empty() && (after.len() != before.len() || dynamic_target(e)) {
                    lost.unknown.push(Unclear {
                        target,
                        at,
                        why: format!(
                            "its effect {} is gone, and whether it is the one that is new in {} cannot be told",
                            effect_text(e),
                            places(after).unwrap_or_default()
                        ),
                    });
                    continue;
                }
                let still: Vec<EffectFact> = every
                    .iter()
                    .filter(|o| key(o) == k && !(self.is_test)(file_of(&o.symbol_id)))
                    .cloned()
                    .collect();
                let row = LostEffect {
                    effect: effect_text(e),
                    target,
                    at,
                    now: places(if after.is_empty() { &still } else { after }),
                };
                if after.is_empty() {
                    lost.effects.push(row);
                } else {
                    lost.moved_effects.push(row);
                }
            }
        }
        Ok(out)
    }

    /// Lists exported symbols that are lost, moved or unclear; one whose holder went the same way is counted with it.
    fn tell(&self, rows: Vec<(&SymbolFact, Fate, Option<SymbolFact>, usize)>, lost: &mut Lost) {
        let paths = &self.i.pairs.base_paths;
        let hidden = |b: &SymbolFact, h: &Option<SymbolFact>| {
            h.as_ref().is_some_and(|h| {
                !h.exported
                    && !self.listed.contains(&b.id)
                    && (h.file == b.file || !self.in_commonjs(false, h).unwrap_or(false))
                    || crate_only(h) && !crate_only(b)
            })
        };
        let way = |b: &SymbolFact, fate: &Fate, h: &Option<SymbolFact>| match fate {
            Fate::Removed => 1,
            Fate::Modified | Fate::Moved(..) if hidden(b, h) => 2,
            Fate::Modified if self.renamed.contains_key(&b.id) => 5,
            Fate::Moved(..) => 3,
            Fate::Unmatched { .. } => 4,
            _ => 0,
        };
        let known: HashMap<(&str, &str), i32> = rows
            .iter()
            .map(|(b, f, h, _)| ((b.file.as_str(), paths[&b.id].as_str()), way(b, f, h)))
            .collect();
        let mut members: HashMap<(&str, &str), usize> = HashMap::new();
        let mut told = Vec::new();
        for row in &rows {
            let (b, fate, h, _) = row;
            let (path, w) = (paths[&b.id].as_str(), way(b, fate, h));
            if w == 0 {
                continue;
            }
            // the outermost holder
            let holder = path
                .match_indices('.')
                .map(|(i, _)| (b.file.as_str(), &path[..i]))
                .find(|k| known.get(k) == Some(&w));
            match holder {
                Some(k) => *members.entry(k).or_default() += 1,
                None => told.push(row),
            }
        }
        for (b, fate, h, users) in told {
            let with = match members.get(&(b.file.as_str(), paths[&b.id].as_str())) {
                Some(n) => format!(", with {n} exported member(s)"),
                None => String::new(),
            };
            let name = display_target(&b.id);
            match (fate, h) {
                (Fate::Unmatched { why, .. }, _) => lost.unknown.push(Unclear {
                    target: name,
                    at: at(b),
                    why: format!("{why}{with}"),
                }),
                (Fate::Modified, Some(h))
                    if self.renamed.get(&b.id) == Some(&None) && !hidden(b, &Some(h.clone())) =>
                {
                    lost.unknown.push(Unclear {
                        target: name,
                        at: at(b),
                        why: "the way it is exported changed, and under which names it is exported is not known".into(),
                    })
                }
                (Fate::Moved(kept, how), Some(h)) if !hidden(b, &Some(h.clone())) => {
                    lost.moved_symbols.push(MovedSymbol {
                        name: paths[&b.id].clone(),
                        kind: b.kind.clone(),
                        from: at(b),
                        to: at(h),
                        kept: *kept,
                        how: format!("{how}{with}"),
                    })
                }
                (fate, h) => lost.symbols.push(LostSymbol {
                    target: name,
                    kind: b.kind.clone(),
                    at: at(b),
                    what: match (fate, h) {
                        (Fate::Moved(..), Some(h)) => {
                            format!("moved to {} and is not exported there{with}", at(h))
                        }
                        (Fate::Modified, Some(h)) if h.exported && !crate_only(h) => {
                            let names = self.renamed.get(&b.id).cloned().flatten().unwrap_or_default();
                            format!("no longer exported as {}{with}", names.join(", "))
                        }
                        (Fate::Modified, Some(h)) if h.exported => {
                            format!("now visible only inside its crate{with}")
                        }
                        (Fate::Modified, _) => match self.given_whole.get(&b.id) {
                            Some((lost, now)) => format!("{lost}, {now}{with}"),
                            None => format!("no longer exported{with}"),
                        },
                        _ => format!("removed{with}"),
                    },
                    users: (*users > 0 || self.base_module(b).is_ok_and(|m| m.0.is_empty()))
                        .then_some(*users),
                }),
            }
        }
    }

    /// What became of a symbol of the base that is not where it was or cannot be told from others of its name.
    fn fate(
        &self,
        b: &SymbolFact,
        head: &[SymbolFact],
        why: &HashMap<String, String>,
    ) -> Result<(Fate, Option<SymbolFact>)> {
        let pairs = self.i.pairs;
        let path = &pairs.base_paths[&b.id];
        match self.now(&b.id) {
            Twin::Absent => Ok((Fate::Removed, None)),
            Twin::Is(id) => {
                let h = self.head.symbols[&id].clone();
                if h.file == b.file {
                    return Ok((Fate::Modified, Some(h)));
                }
                let (kept, how) = self.kept(b, &h)?;
                Ok(
                    if b.exported && !h.exported && !self.in_commonjs(false, &h)? {
                        (
                            Fate::Moved(Some(false), "it is not exported there".into()),
                            Some(h),
                        )
                    } else {
                        (Fate::Moved(kept, how), Some(h))
                    },
                )
            }
            Twin::Unknown if pairs.head_of.get(&b.id) == Some(&Twin::Unknown) => {
                // the contract is gone when no symbol of the name has the signature
                let held = head.iter().any(|h| {
                    h.file == b.file
                        && pairs.head_paths.get(&h.id) == Some(path)
                        && (pairs.heads.bare(false, h).is_none()
                            || pairs.heads.bare(false, h) == pairs.heads.bare(true, b))
                });
                let gone = pairs.heads.bare(true, b).is_some() && !held;
                let why = if gone {
                    "removed or its signature changed, which of them is not known"
                } else {
                    "others share its name and changed too: which of them it is now is not known"
                };
                Ok((
                    Fate::Unmatched {
                        gone,
                        why: why.into(),
                    },
                    None,
                ))
            }
            Twin::Unknown => {
                let mut near: Vec<String> = head
                    .iter()
                    .filter(|h| h.file != b.file && pairs.head_paths.get(&h.id) == Some(path))
                    .map(at)
                    .collect();
                near.dedup();
                let more = near.len().saturating_sub(3);
                near.truncate(3);
                let mut places = near.join(", ");
                if more > 0 {
                    places.push_str(&format!(" and {more} more"));
                }
                let reason = match why.get(&b.id) {
                    Some(w) => format!("; {w}"),
                    None => String::new(),
                };
                Ok((
                    Fate::Unmatched {
                        gone: true,
                        why: format!(
                            "it is not in {} any more, and whether it is the one at {places} is not known{reason}",
                            b.file
                        ),
                    },
                    None,
                ))
            }
        }
    }

    fn analyze(mut self) -> Result<BlastReport> {
        let diffs = self.i.diffs;
        let (base_label, head_label) = (self.i.base_label, self.i.head_label);
        let mut lost = Lost {
            renamed: self.i.renamed,
            ..Lost::default()
        };
        let mut floor = Classification::Safe;
        let deleted: HashSet<&str> = diffs
            .iter()
            .filter(|d| d.new_path.is_none())
            .filter_map(|d| d.old_path.as_deref())
            .collect();
        let created: HashSet<&str> = diffs
            .iter()
            .filter(|d| d.old_path.is_none())
            .filter_map(|d| d.new_path.as_deref())
            .collect();
        let paths = |s: &Store| -> Result<HashSet<String>> {
            Ok(s.files()?.iter().map(|f| f.path.clone()).collect())
        };
        let (in_base, in_head) = (paths(self.i.base)?, paths(self.i.head)?);
        for (one, other, known, place) in [
            (&in_base, &in_head, &deleted, "head"),
            (&in_head, &in_base, &created, "base"),
        ] {
            for f in one
                .iter()
                .filter(|f| !other.contains(*f) && !known.contains(f.as_str()))
            {
                self.one_sided.insert(f.clone());
                lost.unread += 1;
                let mut held = self.base.symbols.values().filter(|s| s.file == *f);
                if place == "head" && !(self.is_test)(f) && held.any(|s| s.exported) {
                    floor = Classification::Watch;
                }
                lost.unknown.push(Unclear {
                    target: f.clone(),
                    at: f.clone(),
                    why: format!(
                        "the index of the {place} does not have this file, though the revision does: what changed in it is not known"
                    ),
                });
            }
        }
        for d in diffs {
            let path = d.new_path.as_ref().or(d.old_path.as_ref()).expect("a path");
            let size = if (self.is_test)(path) {
                &mut lost.tests
            } else if in_base.contains(path) || in_head.contains(path) {
                &mut lost.production
            } else {
                &mut lost.other
            };
            if !in_base.contains(path) && !in_head.contains(path) {
                lost.outside.push(path.clone());
                // a new file had no names to lose
                lost.unread += usize::from(d.old_path.is_some() && gives_names(language_of(path)));
            }
            size.added += d.lines_added;
            size.removed += d.lines_removed;
        }

        js::sort_strings(&mut lost.outside);

        let both = |s: &SymbolFact| !self.one_sided.contains(&s.file);
        let mut before = changed_symbols(self.i.base, diffs, true)?;
        let mut after = changed_symbols(self.i.head, diffs, false)?;
        before.retain(both);
        after.retain(both);
        self.moves = moves(self.i.pairs, &before, &after, self.is_test);
        // Go builds a file under conditions: under others it is not known to be the same
        let mut why: HashMap<String, String> = HashMap::new();
        for b in before.iter().filter(|b| language_of(&b.file) == Some("go")) {
            let Some(Twin::Is(h)) = self.moves.get(&b.id) else {
                continue;
            };
            let h = &self.head.symbols[h];
            let same = match (self.go_place(true, b), self.go_place(false, h)) {
                (Some(x), Some(y)) => x.1 == y.1,
                _ => false,
            };
            if !same {
                self.moves.insert(b.id.clone(), Twin::Unknown);
                why.insert(
                    b.id.clone(),
                    "the two files are not known to be built under the same conditions".into(),
                );
            }
        }
        let mut from: HashMap<String, String> = HashMap::new();
        // paths of what may have gone to another file
        let mut maybe: HashSet<&str> = HashSet::new();
        for b in before.iter().filter(|b| b.name != MODULE_NAME) {
            match self.now(&b.id) {
                Twin::Is(h) => {
                    from.insert(h, b.id.clone());
                }
                Twin::Unknown if self.i.pairs.head_of.get(&b.id) != Some(&Twin::Unknown) => {
                    maybe.insert(&self.i.pairs.base_paths[&b.id]);
                }
                _ => {}
            }
        }

        self.find_renamed(&before)?;
        let mut passed = ByFile::new();
        let told = self.lost_lists(&mut lost, &mut passed)?;
        self.lost_reexports(&mut lost, &mut passed, &told)?;
        self.lost_entries(&mut lost)?;
        let effects = self.lost_effects(&before, &after, &from, &mut lost)?;
        let mut changes: Vec<SymbolChange> = Vec::new();
        let mut changed_files: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        let (mut old_lines, mut new_lines) = (HashMap::new(), HashMap::new());
        let group = |all: &[SymbolFact]| {
            let mut out: HashMap<String, Vec<SymbolFact>> = HashMap::new();
            for s in all {
                out.entry(s.file.clone()).or_default().push(s.clone());
            }
            out
        };
        let (old_files, new_files) = (group(&before), group(&after));
        for d in diffs {
            let old = d.old_path.as_ref().and_then(|p| old_files.get(p));
            let new = d.new_path.as_ref().and_then(|p| new_files.get(p));
            let path = d.new_path.as_ref().or(d.old_path.as_ref()).expect("a path");
            if old.is_none() && new.is_none() && !self.one_sided.contains(path) {
                continue;
            }
            changed_files.insert(path.clone());
            old_lines.extend(self.touched(old.map_or(&[], Vec::as_slice), &d.old_ranges));
            new_lines.extend(self.touched(new.map_or(&[], Vec::as_slice), &d.new_ranges));
        }
        let place = |lines: &HashMap<String, String>, s: &SymbolFact| {
            lines
                .get(&s.id)
                .cloned()
                .unwrap_or_else(|| line_target(&s.file, s.range.start_line, s.range.end_line))
        };
        // exported symbols that went the same way as what holds them are told with it
        let mut rows: Vec<(&SymbolFact, Fate, Option<SymbolFact>, usize)> = Vec::new();
        for b in &before {
            if b.name == MODULE_NAME {
                let after = self.head.symbols.get(&b.id);
                let extra = passed.remove(&b.file).unwrap_or_default();
                let fate = match after {
                    None => Fate::Removed,
                    Some(a)
                        if a.body_hash != b.body_hash
                            || !extra.is_empty()
                            || effects.contains(&b.id) =>
                    {
                        Fate::Modified
                    }
                    Some(_) => continue,
                };
                let lines = match after {
                    Some(a) => place(&new_lines, a),
                    None => place(&old_lines, b),
                };
                changes.push(self.symbol_change(&fate, Some(b), after, lines, &extra)?);
                continue;
            }
            let (fate, h) = self.fate(b, &after, &why)?;
            if let (Fate::Modified, Some(a)) = (&fate, &h)
                && b.body_hash == a.body_hash
                && b.signature == a.signature
                && b.exported == a.exported
                && !effects.contains(&b.id)
                && !effects.contains(&a.id)
                && !self.renamed.contains_key(&b.id)
            {
                continue;
            }
            let lines = match &h {
                Some(a) => place(&new_lines, a),
                None => place(&old_lines, b),
            };
            let change = self.symbol_change(&fate, Some(b), h.as_ref(), lines, &[])?;
            if matches!(fate, Fate::Removed) && (self.is_test)(&b.file) {
                lost.in_tests += 1;
            } else if matches!(fate, Fate::Removed) && !b.exported {
                lost.not_exported += 1;
            } else if b.exported && !(self.is_test)(&b.file) {
                rows.push((b, fate, h, change.external_dependents.len()));
            }
            changes.push(change);
        }
        for a in &after {
            if from.contains_key(&a.id)
                || a.name == MODULE_NAME && self.base.symbols.contains_key(&a.id)
            {
                continue;
            }
            let unclear = self.i.pairs.base_of.get(&a.id) == Some(&Twin::Unknown)
                || self
                    .i
                    .pairs
                    .head_paths
                    .get(&a.id)
                    .is_some_and(|p| maybe.contains(p.as_str()));
            let (fate, extra) = if unclear {
                let why = "which symbol of its name it was at base is not known".to_string();
                (
                    Fate::Unmatched {
                        gone: false,
                        why: why.clone(),
                    },
                    vec![(Classification::Safe, why)],
                )
            } else {
                (Fate::Added, vec![])
            };
            changes.push(self.symbol_change(&fate, None, Some(a), place(&new_lines, a), &extra)?);
        }
        self.tell(rows, &mut lost);

        let mut entry_changes: Vec<EntryPointChange> = Vec::new();
        let base_entries: IndexMap<String, EntryPointFact> = self
            .base
            .store
            .list_entry_points()?
            .into_iter()
            .map(|e| (entry_key(&e), e))
            .collect();
        let head_entries: IndexMap<String, EntryPointFact> = self
            .head
            .store
            .list_entry_points()?
            .into_iter()
            .map(|e| (entry_key(&e), e))
            .collect();
        let production = |s: &Store| -> Result<HashMap<String, EntryPointFact>> {
            Ok(s.list_entry_points()?
                .into_iter()
                .filter(|e| !(self.is_test)(&e.provenance.file))
                .map(|e| (entry_key(&e), e))
                .collect())
        };
        let (was, is) = (production(self.i.base)?, production(self.i.head)?);
        for (key, e) in &base_entries {
            // one of production is compared with production only
            let (e, there) = match was.get(key) {
                Some(p) => (p, is.contains_key(key)),
                None => (e, head_entries.contains_key(key)),
            };
            if !there && !self.one_sided.contains(&e.provenance.file) {
                entry_changes.push(EntryPointChange {
                    classification: Classification::Breaking,
                    change: "removed",
                    kind: e.kind.clone(),
                    detail: e.detail.clone(),
                    target: display_target(&e.symbol_id),
                });
            }
        }
        for (key, e) in &head_entries {
            if !base_entries.contains_key(key) {
                entry_changes.push(EntryPointChange {
                    classification: Classification::Watch,
                    change: "added",
                    kind: e.kind.clone(),
                    detail: e.detail.clone(),
                    target: display_target(&e.symbol_id),
                });
            }
        }
        let order = |a: (Classification, &str), b: (Classification, &str)| {
            b.0.rank()
                .cmp(&a.0.rank())
                .then_with(|| js::cmp_utf16(a.1, b.1))
        };
        changes.sort_by(|a, b| order((a.classification, &a.target), (b.classification, &b.target)));
        entry_changes.sort_by(|a, b| {
            order((a.classification, &a.target), (b.classification, &b.target))
                .then_with(|| js::cmp_utf16(&a.detail, &b.detail))
        });
        let links = self.link_changes(&mut lost.unknown)?;
        lost.sort();
        let classification = changes
            .iter()
            .map(|c| c.classification)
            .chain(entry_changes.iter().map(|c| c.classification))
            .chain(links.iter().map(|c| c.classification))
            .fold(floor, worse);
        let mut changed: Vec<String> = changed_files.into_iter().collect();
        js::sort_strings(&mut changed);
        let tests = self.affected_tests(diffs, &changes)?;
        Ok(BlastReport {
            base: base_label.into(),
            head: head_label.into(),
            classification,
            changed_files: changed,
            symbols: changes,
            entry_points: entry_changes,
            links,
            tests,
            lost,
        })
    }

    /// Test files changed by the diff, then those reaching a changed symbol, one row per file (its nearest reach).
    fn affected_tests(
        &self,
        diffs: &[FileDiff],
        changes: &[SymbolChange],
    ) -> Result<Vec<AffectedTest>> {
        let mut out: IndexMap<String, AffectedTest> = IndexMap::new();
        for d in diffs {
            let file = d
                .new_path
                .clone()
                .or_else(|| d.old_path.clone())
                .expect("a path");
            let indexed = match &d.old_path {
                Some(p) if self.base.store.get_file(p)?.is_some() => true,
                _ => match &d.new_path {
                    Some(p) => self.head.store.get_file(p)?.is_some(),
                    None => false,
                },
            };
            if !(self.is_test)(&file) || !indexed {
                continue;
            }
            let change = if d.new_path.is_none() {
                "deleted"
            } else if d.old_path.is_none() {
                "added"
            } else {
                "modified"
            };
            out.insert(
                file.clone(),
                AffectedTest {
                    file,
                    change,
                    via: None,
                    depth: 0,
                    confidence: 1.0,
                    path: vec![],
                },
            );
        }
        let key = |t: &AffectedTest| {
            format!(
                "{}\0{}",
                t.file,
                t.via.clone().unwrap_or_else(|| "null".into())
            )
        };
        for c in changes {
            for t in &c.tests {
                let hit = AffectedTest {
                    file: t.file.clone(),
                    change: "reaches",
                    via: Some(c.target.clone()),
                    depth: t.depth,
                    confidence: t.confidence,
                    path: t.path.clone(),
                };
                let better = match out.get(&t.file) {
                    None => true,
                    Some(best) => {
                        rank_impact(
                            (hit.depth, hit.confidence, &key(&hit)),
                            (best.depth, best.confidence, &key(best)),
                        ) == Ordering::Less
                    }
                };
                if better {
                    out.insert(t.file.clone(), hit);
                }
            }
        }
        let mut v: Vec<AffectedTest> = out.into_values().collect();
        v.sort_by(|a, b| {
            rank_impact(
                (a.depth, a.confidence, &a.file),
                (b.depth, b.confidence, &b.file),
            )
        });
        Ok(v)
    }
}

pub fn blast_radius(i: &BlastInputs) -> Result<BlastReport> {
    BlastAnalyzer {
        i,
        base: side(i.base)?,
        head: side(i.head)?,
        is_test: i.is_test,
        moves: HashMap::new(),
        one_sided: HashSet::new(),
        names: RefCell::default(),
        tables: RefCell::default(),
        builds: RefCell::default(),
        roots: RefCell::default(),
        found: RefCell::default(),
        renamed: HashMap::new(),
        listed: HashSet::new(),
        cut: Cell::new(usize::MAX),
        steps: Cell::new(0),
        given_whole: HashMap::new(),
    }
    .analyze()
}
