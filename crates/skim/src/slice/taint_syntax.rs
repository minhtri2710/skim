//! Taint for the tree-sitter statement languages (src/slice/taint-syntax.ts): variables keyed by the scope that binds
//! them; values flow through assignments, string building and calls. A call along a resolved edge (scope or lsp,
//! confidence >= 0.75) runs the callee with the taint of its arguments and receiver; other calls pass taint through.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;

use super::fold::{self, Prim, Values, decided, join_values, same_value_zero};
use super::stmt::{Access, flat as flat_max};
use super::stmt_syntax::{Bindings, definition_node};
use super::summary::Summaries;
use super::syntax_lang::{self as sl, Assign, CallParts, named, vocab};
use super::taint_model::*;
use crate::lang::occurrences::member_of;
use crate::lang::tree::{self, Node, Tree};
use skim_core::js;
use skim_core::model::{EdgeFact, SymbolFact};
use skim_core::re;

/// Variables resolved through lexical scopes; calls followed only along resolved edges.
pub const SCOPE_TAINT_CONFIDENCE: f64 = 0.85;
/// Call edges taint follows: scope or lsp provenance at least this confident.
const FOLLOW_CONFIDENCE: f64 = 0.75;
const MAX_DEPTH: usize = 6;
/// Parsed trees kept between uses; trees of functions still running are kept regardless.
pub const TREE_CACHE: usize = 32;
/// The receiver as an access root (variable keys hold @ or ^, so it never collides with one).
const THIS: &str = "this";
const EXPLICIT_RECEIVER: &[&str] = &["python", "go", "rust"];
const IMPLICIT_THIS: &[&str] = &["java", "csharp", "kotlin", "swift", "scala", "dart", "cpp"];
const JUMPS: &[&str] = &[
    "break_statement",
    "return_statement",
    "throw_statement",
    "yield_statement",
    "continue_statement",
    "throw_expression",
];

fn is_self_name(t: &str) -> bool {
    t == "self" || t == "cls"
}
fn this_node(t: &str) -> bool {
    matches!(t, "this" | "this_expression" | "self_expression")
}
fn is_list(t: &str) -> bool {
    matches!(
        t,
        "expression_list"
            | "pattern_list"
            | "tuple_pattern"
            | "tuple"
            | "left_assignment_list"
            | "right_assignment_list"
            | "tuple_expression"
    )
}
fn is_spread(t: &str) -> bool {
    matches!(
        t,
        "splat_argument"
            | "hash_splat_argument"
            | "list_splat"
            | "spread_element"
            | "variadic_unpacking"
            | "spread_expression"
    )
}
fn is_collection(t: &str) -> bool {
    matches!(
        t,
        "ArrayList"
            | "LinkedList"
            | "Vector"
            | "Stack"
            | "ArrayDeque"
            | "HashSet"
            | "LinkedHashSet"
            | "TreeSet"
            | "HashMap"
            | "LinkedHashMap"
            | "TreeMap"
            | "Hashtable"
            | "ConcurrentHashMap"
    )
}

/// Resolved call edges of the project, by call site.
pub struct CallSites {
    by_line: HashMap<String, Vec<EdgeFact>>,
    symbols: HashMap<String, SymbolFact>,
}

impl CallSites {
    pub fn new(
        edges: impl IntoIterator<Item = EdgeFact>,
        symbols: impl IntoIterator<Item = SymbolFact>,
    ) -> Self {
        let mut by_line: HashMap<String, Vec<EdgeFact>> = HashMap::new();
        for e in edges {
            by_line
                .entry(format!("{}:{}", e.provenance.file, e.provenance.start_line))
                .or_default()
                .push(e);
        }
        CallSites {
            by_line,
            symbols: symbols.into_iter().map(|s| (s.id.clone(), s)).collect(),
        }
    }
    fn at(&self, file: &str, line: usize) -> &[EdgeFact] {
        self.by_line
            .get(&format!("{file}:{line}"))
            .map_or(&[], Vec::as_slice)
    }
    fn symbol(&self, id: &str) -> Option<&SymbolFact> {
        self.symbols.get(id)
    }
}

/// An element of a collection: its taint and constant values. spread: an unknown run of elements (Go args...).
#[derive(Clone)]
struct Item {
    taint: Taint,
    values: Option<Values>,
    spread: bool,
}

fn item(taint: Taint, values: Option<Values>) -> Item {
    Item {
        taint,
        values,
        spread: false,
    }
}

/// Known elements of a list, array or map variable (map keys compare by SameValueZero, in insertion order).
#[derive(Clone)]
enum Shape {
    Seq(Vec<Item>),
    Map(Vec<(Prim, Item)>),
}

fn map_get<'a>(entries: &'a [(Prim, Item)], key: &Prim) -> Option<&'a Item> {
    entries
        .iter()
        .find(|(k, _)| same_value_zero(k, key))
        .map(|(_, v)| v)
}
fn map_set(entries: &mut Vec<(Prim, Item)>, key: Prim, v: Item) {
    match entries.iter_mut().find(|(k, _)| same_value_zero(k, &key)) {
        Some(slot) => slot.1 = v,
        None => entries.push((key, v)),
    }
}

type Shared<T> = Rc<RefCell<T>>;

/// What a function knows at a point. A snapshot shares the maps of the state it was taken from until a restore
/// replaces them, as the reference's snapshot does.
#[derive(Clone)]
struct State {
    slf: Option<Val>,
    env: Shared<IndexMap<String, Val>>,
    consts: Shared<IndexMap<String, Values>>,
    shapes: Shared<IndexMap<String, Rc<Shape>>>,
    origins: Shared<IndexMap<String, String>>,
}

fn shared<T>(v: T) -> Shared<T> {
    Rc::new(RefCell::new(v))
}

fn copy(s: &State) -> State {
    State {
        slf: s.slf.clone(),
        env: shared(s.env.borrow().clone()),
        consts: shared(s.consts.borrow().clone()),
        shapes: shared(s.shapes.borrow().clone()),
        origins: shared(s.origins.borrow().clone()),
    }
}

struct Case<'t> {
    stmts: Vec<Node<'t>>,
    is_default: bool,
    /// Constant values of each label expression (None: unknown).
    labels: Vec<Option<Values>>,
    /// Control continues into the next case.
    falls: bool,
    /// A match arm's pattern, bound to the matched value.
    bind: Option<(Node<'t>, Val)>,
}

#[derive(Default)]
struct Loop<'t> {
    init: Vec<Node<'t>>,
    cond: Option<Node<'t>>,
    update: Vec<Node<'t>>,
    body: Option<Node<'t>>,
    do_while: bool,
    negated: bool,
    each: Option<(Vec<Option<Node<'t>>>, Option<Node<'t>>)>,
    els: Option<Node<'t>>,
    line: usize,
}

struct Ctx<'t> {
    file: String,
    lang: &'static str,
    fn_start: usize,
    scopes: Bindings<'t>,
    st: State,
    /// Join of the receiver at each return so far.
    self_out: Option<Val>,
    /// Key of the first parameter, for a receiver passed as one.
    self_key: Option<String>,
    frames: Vec<Frame>,
    ret: Val,
    confidence: f64,
}

fn snapshot(ctx: &Ctx) -> State {
    ctx.st.clone()
}

fn restore(ctx: &mut Ctx, s: &State) {
    ctx.st = copy(s);
}

fn line_of(n: Node) -> usize {
    n.start_pos().row + 1
}

fn kids<'t>(n: Node<'t>, field: &str) -> Vec<Node<'t>> {
    n.fields(field)
}

fn nm<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    named(Some(n))
}

fn same(a: Option<Node>, b: Option<Node>) -> bool {
    matches!((a, b), (Some(x), Some(y)) if x.id() == y.id())
}

fn static_lang(lang: &str) -> Option<&'static str> {
    sl::STATEMENT_LANGUAGES.iter().copied().find(|l| *l == lang)
}

/// What a call needs to know of its callee's definition to ask for a summary, without the callee's tree.
#[derive(Clone)]
struct Definition {
    /// Where the function starts; None for a definition that is none.
    start: Option<usize>,
    /// The name of its first parameter, empty without one.
    first: String,
}

pub struct SyntaxTaintAnalyzer<'c> {
    cfg: &'c CompiledTaint,
    sites: &'c CallSites,
    read: Box<dyn Fn(&str) -> Result<String, String> + 'c>,
    /// Least recently used first.
    parsed: IndexMap<String, Rc<Tree>>,
    pinned: HashMap<String, usize>,
    /// Trees parsed so far (a file evicted and needed again counts twice).
    pub parses: usize,
    /// Per language and symbol id; None for a symbol declared without a definition.
    definitions: HashMap<(&'static str, &'c str), Option<Definition>>,
    sums: Summaries<Run>,
    hits: Vec<TaintHit>,
    failure: Option<String>,
}

impl<'c> SyntaxTaintAnalyzer<'c> {
    pub fn new(
        cfg: &'c CompiledTaint,
        sites: &'c CallSites,
        read: impl Fn(&str) -> Result<String, String> + 'c,
    ) -> Self {
        SyntaxTaintAnalyzer {
            cfg,
            sites,
            read: Box::new(read),
            parsed: IndexMap::new(),
            pinned: HashMap::new(),
            parses: 0,
            definitions: HashMap::new(),
            sums: Summaries::new(MAX_DEPTH),
            hits: Vec::new(),
            failure: None,
        }
    }

    /// Frees the parsed trees.
    pub fn dispose(&mut self) {
        self.parsed.clear();
    }

    /// Trees currently held.
    pub fn cached(&self) -> usize {
        self.parsed.len()
    }

    fn fail(&mut self, e: String) {
        if self.failure.is_none() {
            self.failure = Some(e);
        }
    }

    fn tree(&mut self, file: &str, lang: &str) -> Option<Rc<Tree>> {
        let p = match self.parsed.shift_remove(file) {
            Some(p) => p,
            None => {
                let text = match (self.read)(file) {
                    Ok(t) => t,
                    Err(e) => {
                        self.fail(e);
                        return None;
                    }
                };
                let t = match tree::parse(lang, &text) {
                    Ok(t) => Rc::new(t),
                    Err(e) => {
                        self.fail(e);
                        return None;
                    }
                };
                self.parses += 1;
                let mut i = 0;
                while i < self.parsed.len() {
                    if self.parsed.len() < TREE_CACHE {
                        break;
                    }
                    let (f, _) = self.parsed.get_index(i).unwrap();
                    if self.pinned.contains_key(f) {
                        i += 1;
                        continue;
                    }
                    self.parsed.shift_remove_index(i);
                }
                t
            }
        };
        self.parsed.insert(file.to_string(), p.clone());
        Some(p)
    }

    fn pin(&mut self, file: &str) {
        *self.pinned.entry(file.to_string()).or_insert(0) += 1;
    }

    fn unpin(&mut self, file: &str) {
        let n = self.pinned.get(file).copied().unwrap_or(1) - 1;
        if n == 0 {
            self.pinned.remove(file);
        } else {
            self.pinned.insert(file.to_string(), n);
        }
    }

    /// Analyzes every outermost function of a file with untainted parameters and returns the hits in the order
    /// found. Callee runs are summarized (see summary.rs) for the files this analyzer sees next.
    pub fn analyze_file(&mut self, file: &str, lang: &str) -> Result<Vec<TaintHit>, String> {
        let lang = static_lang(lang).ok_or_else(|| format!("no statement language {lang}"))?;
        self.failure = None;
        let Some(t) = self.tree(file, lang) else {
            return Err(self.failure.take().unwrap_or_default());
        };
        self.sums.begin_file();
        self.hits = Vec::new();
        self.pin(file);
        self.visit_roots(t.root(), file, lang);
        self.unpin(file);
        let hits = std::mem::take(&mut self.hits);
        match self.failure.take() {
            Some(e) => Err(e),
            None => Ok(hits),
        }
    }

    /// The files the last analysis read: its own functions' and those of every callee it ran or looked up.
    pub fn walked(&self) -> Vec<String> {
        self.sums.walked().iter().cloned().collect()
    }

    /// Summary counters of everything this analyzer has done.
    pub fn stats(&self) -> super::summary::Stats {
        self.sums.stats
    }

    fn visit_roots(&mut self, n: Node, file: &str, lang: &'static str) {
        let v = vocab(lang);
        if sl::is_function(lang, n) || v.is_lambda(n.kind()) {
            self.run(
                n,
                file,
                lang,
                &[],
                &IndexMap::new(),
                &[],
                SCOPE_TAINT_CONFIDENCE,
                clean(),
            );
            return;
        }
        for c in nm(n) {
            self.visit_roots(c, file, lang);
        }
    }

    /// The definition of a symbol, read from its file's tree the first time; Err when the file cannot be read.
    fn definition(
        &mut self,
        symbol: &'c SymbolFact,
        lang: &'static str,
    ) -> Result<Option<Definition>, ()> {
        if let Some(d) = self.definitions.get(&(lang, symbol.id.as_str())) {
            return Ok(d.clone());
        }
        let t = self.tree(&symbol.file, lang).ok_or(())?;
        let node = definition_node(lang, t.root(), symbol).map_err(|e| self.fail(e))?;
        let d = node.map(|f| Definition {
            start: (sl::is_function(lang, f) || vocab(lang).is_lambda(f.kind())).then(|| f.start()),
            first: sl::parameter_nodes(lang, f)
                .first()
                .map(|p| p.name.text())
                .unwrap_or_default(),
        });
        self.definitions
            .insert((lang, symbol.id.as_str()), d.clone());
        Ok(d)
    }

    /// Runs a project function with its parameters' values (by position) and its receiver; None for a function
    /// declared without a body, whose call is then followed no further than an external one.
    #[allow(clippy::too_many_arguments)]
    fn analyze(
        &mut self,
        symbol: &'c SymbolFact,
        lang: &'static str,
        params: &[Val],
        keywords: &IndexMap<String, Val>,
        frames: &[Frame],
        confidence: f64,
        slf: Val,
    ) -> Option<Run> {
        let Ok(definition) = self.definition(symbol, lang) else {
            return Some(Run { ret: clean(), slf });
        };
        let Some(start) = definition?.start else {
            return Some(Run { ret: clean(), slf });
        };
        let file = &symbol.file;
        // the summary first: most calls need no tree
        let (key, ident) = match self.known(
            start, file, lang, params, keywords, frames, confidence, &slf,
        ) {
            Ok(done) => return Some(done),
            Err(k) => k,
        };
        let Some(t) = self.tree(file, lang) else {
            return Some(Run { ret: clean(), slf });
        };
        let f = match definition_node(lang, t.root(), symbol) {
            Ok(f) => f?,
            Err(e) => {
                self.fail(e);
                return Some(Run { ret: clean(), slf });
            }
        };
        Some(self.walk_run(
            f, key, ident, file, lang, params, keywords, frames, confidence, slf,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        f: Node,
        file: &str,
        lang: &'static str,
        params: &[Val],
        keywords: &IndexMap<String, Val>,
        frames: &[Frame],
        confidence: f64,
        slf: Val,
    ) -> Run {
        match self.known(
            f.start(),
            file,
            lang,
            params,
            keywords,
            frames,
            confidence,
            &slf,
        ) {
            Ok(done) => done,
            Err((key, ident)) => self.walk_run(
                f, key, ident, file, lang, params, keywords, frames, confidence, slf,
            ),
        }
    }

    /// What a run of the function that starts here gives without a walk: its summary, or nothing for a call that is not
    /// followed. Else the run's key and ident.
    #[allow(clippy::too_many_arguments)]
    fn known(
        &mut self,
        start: usize,
        file: &str,
        lang: &'static str,
        params: &[Val],
        keywords: &IndexMap<String, Val>,
        frames: &[Frame],
        confidence: f64,
        slf: &Val,
    ) -> Result<Run, (String, String)> {
        let receiver = (!EXPLICIT_RECEIVER.contains(&lang)).then_some(slf);
        let mut kw: Vec<String> = keywords
            .iter()
            .map(|(k, v)| format!("{k}={}", val_key(Some(v))))
            .collect();
        js::sort_strings(&mut kw);
        let mut kwi: Vec<String> = keywords
            .iter()
            .map(|(k, v)| format!("{k}={}", val_ident(Some(v))))
            .collect();
        js::sort_strings(&mut kwi);
        let ident = format!(
            "{file}:{}:{}:{}:{}:{}",
            start,
            params
                .iter()
                .map(|p| val_ident(Some(p)))
                .collect::<Vec<_>>()
                .join("|"),
            kwi.join("|"),
            receiver.map_or("^".to_string(), |r| val_ident(Some(r))),
            js::number_to_string(confidence)
        );
        let key = format!(
            "{file}:{}:{}:{}:{}:{}",
            start,
            params
                .iter()
                .map(|p| val_key(Some(p)))
                .collect::<Vec<_>>()
                .join("|"),
            kw.join("|"),
            receiver.map_or("^".to_string(), |r| val_key(Some(r))),
            js::number_to_string(confidence)
        );
        if let Some(done) = self.sums.lookup(&key, &ident, frames, &mut self.hits) {
            return Ok(done.run);
        }
        // a recursive or too deep call is not followed: it leaves its receiver as it was
        if self.sums.is_active(&key) || frames.len() >= MAX_DEPTH {
            self.sums.cut();
            return Ok(Run {
                ret: clean(),
                slf: receiver.or(params.first()).cloned().unwrap_or_default(),
            });
        }
        Err((key, ident))
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_run(
        &mut self,
        f: Node,
        key: String,
        ident: String,
        file: &str,
        lang: &'static str,
        params: &[Val],
        keywords: &IndexMap<String, Val>,
        frames: &[Frame],
        confidence: f64,
        slf: Val,
    ) -> Run {
        let receiver = (!EXPLICIT_RECEIVER.contains(&lang)).then_some(slf);
        self.sums.enter(&key, file);
        self.pin(file);
        let out = self.run_pinned(
            f, file, lang, params, keywords, frames, confidence, receiver,
        );
        self.unpin(file);
        self.sums.finish(
            &key,
            ident,
            out.clone(),
            frames,
            false,
            self.failure.is_some(),
        );
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pinned<'t>(
        &mut self,
        f: Node<'t>,
        file: &str,
        lang: &'static str,
        params: &[Val],
        keywords: &IndexMap<String, Val>,
        frames: &[Frame],
        confidence: f64,
        slf: Option<Val>,
    ) -> Run {
        let mut ctx = Ctx {
            file: file.to_string(),
            lang,
            fn_start: line_of(f),
            scopes: Bindings::new(lang, f),
            st: State {
                slf,
                env: shared(IndexMap::new()),
                consts: shared(IndexMap::new()),
                shapes: shared(IndexMap::new()),
                origins: shared(IndexMap::new()),
            },
            self_out: None,
            self_key: None,
            frames: frames.to_vec(),
            ret: clean(),
            confidence,
        };
        let ctx = &mut ctx;
        let sources = self.parameter_sources(f, file, lang);
        for (i, p) in sl::parameter_nodes(lang, f).into_iter().enumerate() {
            let name = p.name.text();
            let source = sources.get(&name).map(|s| val(s.clone()));
            let dv = p.value.map(|d| self.value(d, ctx));
            let v = join_opt(&[
                params.get(i),
                keywords.get(&name),
                source.as_ref(),
                dv.as_ref(),
            ]);
            let k = self.key(p.name, ctx);
            if i == 0 {
                ctx.self_key = Some(k.clone());
            }
            if !whole(&v).is_empty() {
                ctx.st.env.borrow_mut().insert(k, v.clone());
            }
            // PHP constructor promotion: __construct(private Repo $repo) sets $this->repo
            if p.node.kind() == "property_promotion_parameter"
                && let Some(s) = &ctx.st.slf
            {
                let stripped = name.strip_prefix('$').unwrap_or(&name).to_string();
                ctx.st.slf = Some(put(s, &stripped, &v));
            }
        }
        let entry = self.self_now(ctx);
        let mut live = true;
        if let Some(body) = sl::body_of(lang, f) {
            live = self.walk_body(f, body, ctx);
            // an expression body, a Rust tail expression, a Ruby method's last statement: the return value
            if let Some(tail) = sl::tail_value(lang, f, body)
                && live
            {
                let tv = self.value(tail, ctx);
                ctx.ret = join_vals(&[&ctx.ret, &tv]);
            }
        }
        let out = if live {
            let now = self.self_now(ctx);
            join_opt(&[ctx.self_out.as_ref(), Some(&now)])
        } else {
            ctx.self_out.clone().unwrap_or(entry)
        };
        Run {
            ret: ctx.ret.clone(),
            slf: out,
        }
    }

    /// The receiver now: this, or the first parameter's value where the receiver is passed as one.
    fn self_now(&self, ctx: &Ctx) -> Val {
        if let Some(s) = &ctx.st.slf {
            return s.clone();
        }
        ctx.self_key
            .as_ref()
            .and_then(|k| ctx.st.env.borrow().get(k).cloned())
            .unwrap_or_default()
    }

    fn key<'t>(&self, id: Node<'t>, ctx: &Ctx<'t>) -> String {
        ctx.scopes
            .key(id)
            .unwrap_or_else(|| format!("^{}", id.text()))
    }

    fn source(&self, rules: &[String], n: Node, file: &str, text: Option<String>) -> Taint {
        let trace = Rc::new(Trace {
            text: flat(&text.unwrap_or_else(|| n.text())),
            at: format!("{file}:{}", line_of(n)),
            steps: vec![],
        });
        Rc::new(rules.iter().map(|r| (r.clone(), trace.clone())).collect())
    }

    /// Parameters a framework fills from the request: annotations, attributes, extractor types, FastAPI routes.
    fn parameter_sources(
        &self,
        f: Node,
        file: &str,
        lang: &'static str,
    ) -> IndexMap<String, Taint> {
        let mut out: IndexMap<String, Taint> = IndexMap::new();
        for (name, t) in self.block_sources(f, file, lang) {
            out.insert(name.text(), t);
        }
        if lang != "python" {
            for (i, p) in sl::parameter_nodes(lang, f).into_iter().enumerate() {
                let marks = parameter_marks(lang, p.node, f, i);
                let m = if marks.is_empty() {
                    None
                } else {
                    self.cfg.param_sources.iter().find(|s| {
                        s.languages.contains(&lang) && marks.iter().any(|a| s.decorator.test(a))
                    })
                };
                if let Some(m) = m {
                    out.insert(p.name.text(), self.source(&m.rules, p.node, file, None));
                }
            }
        } else if let Some(parent) = f.parent().filter(|p| p.kind() == "decorated_definition") {
            let decorators: Vec<String> = nm(parent)
                .into_iter()
                .filter(|d| d.kind() == "decorator")
                .map(|d| sl::syntax_chain(&re!(r"^@").replace_first(&d.text(), "")))
                .collect();
            let m = self.cfg.param_sources.iter().find(|s| {
                s.languages.contains(&lang) && decorators.iter().any(|d| s.decorator.test(d))
            });
            if let Some(m) = m {
                for p in named(f.field("parameters")) {
                    if re!(r"Depends\s*\(").test(&p.text()) {
                        continue;
                    }
                    let id = if p.kind() == "identifier" {
                        Some(p)
                    } else {
                        p.field("name")
                            .or_else(|| nm(p).into_iter().find(|c| c.kind() == "identifier"))
                    };
                    if let Some(id) = id {
                        let t = id.text();
                        if !is_self_name(&t) && t != "request" {
                            out.insert(t, self.source(&m.rules, p, file, None));
                        }
                    }
                }
            }
        }
        out
    }

    /// Parameters of a lambda that a framework directive fills from the request: Akka HTTP parameter("q") { q => ... }.
    fn block_sources<'t>(
        &self,
        f: Node<'t>,
        file: &str,
        lang: &'static str,
    ) -> Vec<(Node<'t>, Taint)> {
        let host = if lang == "scala" && f.kind() == "lambda_expression" {
            directive_of(f)
        } else {
            None
        };
        let Some(host) = host else { return vec![] };
        let chain = if sl::is_call(lang, host) {
            sl::call_parts(lang, host).chain
        } else {
            sl::syntax_chain(&host.text())
        };
        let m = self.cfg.sources.iter().find(|s| {
            s.block && applies(&s.m, lang) && s.m.pattern.as_ref().is_some_and(|p| p.test(&chain))
        });
        match m {
            Some(m) => sl::parameter_nodes(lang, f)
                .into_iter()
                .map(|p| (p.name, self.source(&m.rules, host, file, None)))
                .collect(),
            None => vec![],
        }
    }

    fn match_source(&self, chain: &str, lang: &str) -> Option<&'c SourceMatcher> {
        let cfg: &'c CompiledTaint = self.cfg;
        cfg.sources.iter().find(|s| {
            applies(&s.m, lang)
                && s.fills.is_none()
                && !s.block
                && s.m.module.is_none()
                && s.m.member.is_none()
                && s.m.pattern.as_ref().is_some_and(|p| p.test(chain))
        })
    }

    /// The resolved edges of a call: its project target (followed when confident) and the package of an external target.
    fn resolved(&self, call: Node, member: &str, ctx: &Ctx) -> (Option<EdgeFact>, String) {
        let mut target: Option<&EdgeFact> = None;
        let mut module = "?".to_string();
        for e in self.sites.at(&ctx.file, line_of(call)) {
            if e.to_id.starts_with("ext:") {
                // ext:<module>#<name>; without a #, slice(hash + 1) is the whole id and slice(4, -1) drops its last unit
                let hash = e.to_id.find('#');
                let name = hash.map_or(e.to_id.as_str(), |h| &e.to_id[h + 1..]);
                let last = name.rfind('.').map_or(name, |i| &name[i + 1..]);
                if last == member {
                    module = match hash {
                        Some(h) => e.to_id[4..h.max(4)].to_string(),
                        None => js::slice_utf16(
                            &e.to_id,
                            4,
                            js::utf16_len(&e.to_id).saturating_sub(1).max(4),
                        ),
                    };
                }
                continue;
            }
            let Some(s) = self.sites.symbol(&e.to_id) else {
                continue;
            };
            // Ruby instantiates with Repo.new
            if s.name != member && !(s.kind == "class" && member == "new") {
                continue;
            }
            module = String::new();
            let p = &e.provenance;
            if (e.kind == "calls" || e.kind == "instantiates")
                && p.confidence >= FOLLOW_CONFIDENCE
                && (p.source == "scope" || p.source == "lsp")
            {
                let better = match target {
                    None => true,
                    Some(t) => {
                        p.confidence > t.provenance.confidence
                            || (p.confidence == t.provenance.confidence
                                && js::cmp_utf16(&e.to_id, &t.to_id).is_lt())
                    }
                };
                if better {
                    target = Some(e);
                }
            }
        }
        (target.cloned(), module)
    }

    fn call_info<'t>(&self, call: Node<'t>, ctx: &Ctx<'t>) -> (CallInfo, Option<EdgeFact>) {
        let parts = sl::call_parts(ctx.lang, call);
        let (target, module) = self.resolved(call, &parts.member, ctx);
        (
            CallInfo {
                chain: self.aliased(&parts.chain, parts.receiver, ctx),
                member: parts.member,
                module,
            },
            target,
        )
    }

    /// A chain whose root variable holds the result of another chain: r.exec for r = Runtime.getRuntime() is Runtime.getRuntime.exec.
    fn aliased<'t>(&self, chain: &str, receiver: Option<Node<'t>>, ctx: &Ctx<'t>) -> String {
        let root = receiver.and_then(|r| sl::root_name(ctx.lang, Some(r)));
        let Some(root) = root else {
            return chain.to_string();
        };
        let rt = root.text();
        if !chain.starts_with(&format!("{rt}.")) {
            return chain.to_string();
        }
        let origin = ctx.st.origins.borrow().get(&self.key(root, ctx)).cloned();
        match origin {
            None => chain.to_string(),
            Some(o) => format!("{o}{}", &chain[rt.len()..]),
        }
    }

    fn fold<'t>(&self, n: Option<Node<'t>>, ctx: &Ctx<'t>) -> Option<Values> {
        let consts = ctx.st.consts.borrow();
        fold::fold(ctx.lang, n, &|id| consts.get(&self.key(id, ctx)).cloned())
    }

    /// Everything an expression's value may hold.
    fn eval<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Taint {
        whole(&self.value(n, ctx))
    }

    /// The variable or receiver an expression names and the property path below it.
    fn access<'t>(&self, n: Option<Node<'t>>, ctx: &Ctx<'t>) -> Option<Access<String>> {
        let n = n?;
        let lang = ctx.lang;
        if n.kind() == "parenthesized_expression" {
            let k = nm(n);
            return if k.len() == 1 {
                self.access(Some(k[0]), ctx)
            } else {
                None
            };
        }
        if this_node(n.kind()) {
            return Some(Access {
                root: THIS.into(),
                path: vec![],
            });
        }
        if sl::is_id(lang, Some(n)) {
            let text = n.text();
            if n.kind() == "instance_variable" {
                return Some(Access {
                    root: THIS.into(),
                    path: vec![js::slice_utf16(&text, 1, js::utf16_len(&text))],
                });
            }
            if (lang == "php" && text == "$this") || (lang == "scala" && text == "this") {
                return Some(Access {
                    root: THIS.into(),
                    path: vec![],
                });
            }
            let key = ctx.scopes.key(n);
            if key.is_none() && IMPLICIT_THIS.contains(&lang) {
                return Some(Access {
                    root: THIS.into(),
                    path: vec![text],
                });
            }
            return Some(Access {
                root: key.unwrap_or_else(|| format!("^{text}")),
                path: vec![],
            });
        }
        if sl::object_of(lang, n).is_none() || sl::is_element(lang, n) || element_parts(n).is_some()
        {
            return None;
        }
        let m = member_of(lang, n)?;
        let base = self.access(m.of, ctx)?;
        let mut path = base.path;
        path.push(m.text);
        Some(Access {
            root: base.root,
            path,
        })
    }

    fn root_value(&self, root: &str, ctx: &Ctx) -> Val {
        if root == THIS {
            self.self_now(ctx)
        } else {
            ctx.st.env.borrow().get(root).cloned().unwrap_or_default()
        }
    }

    /// Writes v at an access, replacing what it held unless merge; a written variable's constants, elements and alias are forgotten.
    fn write(&self, a: &Access<String>, v: &Val, merge: bool, ctx: &mut Ctx) {
        let cur = self.root_value(&a.root, ctx);
        let next = a.write(&cur, v, merge);
        if a.root == THIS && ctx.st.slf.is_some() {
            ctx.st.slf = Some(next);
            return;
        }
        let key = if a.root == THIS {
            ctx.self_key.clone().unwrap_or_else(|| THIS.into())
        } else {
            a.root.clone()
        };
        ctx.st.env.borrow_mut().insert(key.clone(), next);
        ctx.st.consts.borrow_mut().shift_remove(&key);
        ctx.st.shapes.borrow_mut().shift_remove(&key);
        ctx.st.origins.borrow_mut().shift_remove(&key);
    }

    /// Adds taint to the object an element or member write goes into.
    fn taint_container<'t>(&self, n: Option<Node<'t>>, t: Taint, ctx: &mut Ctx<'t>) {
        let mut cur = n;
        while let Some(c) = cur {
            if let Some(a) = self.access(Some(c), ctx) {
                self.write(&a, &val(t), true, ctx);
                return;
            }
            match sl::object_of(ctx.lang, c) {
                None => {
                    // a builder chain: sql.append(a).append(b)
                    let root = sl::root_name(ctx.lang, Some(c));
                    let ra = root
                        .filter(|r| r.id() != c.id())
                        .and_then(|r| self.access(Some(r), ctx));
                    if let Some(ra) = ra {
                        self.write(&ra, &val(t), true, ctx);
                    }
                    return;
                }
                Some(o) => cur = o,
            }
        }
    }

    /// An expression's value with its properties kept apart: names, receivers, property reads, struct literals, calls.
    fn value<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Val {
        let lang = ctx.lang;
        if n.kind() == "parenthesized_expression" {
            let k = nm(n);
            if k.len() == 1 {
                return self.value(k[0], ctx);
            }
        }
        if sl::is_id(lang, Some(n)) || this_node(n.kind()) {
            // a name bound nowhere in the function and never written: a request global (params, $_GET)
            let a = self.access(Some(n), ctx);
            if sl::is_id(lang, Some(n)) && ctx.scopes.key(n).is_none() {
                let known = a.as_ref().is_some_and(|a| {
                    ctx.st.env.borrow().contains_key(&a.root)
                        || (a.root == THIS
                            && a.path.len() == 1
                            && self.self_now(ctx).fields.contains_key(&a.path[0]))
                });
                if !known && let Some(src) = self.match_source(&n.text(), lang) {
                    return val(self.source(&src.rules, n, &ctx.file, None));
                }
            }
            return a.map_or_else(clean, |a| self.read_access(&a, ctx));
        }
        if sl::is_call(lang, n) {
            return self.eval_call(n, ctx);
        }
        if let Some(obj) = sl::object_of(lang, n) {
            if let Some(element) = self.element(n, ctx) {
                return val(element);
            }
            let chain = sl::expr_chain(lang, &n.text());
            // a conversion read as a property cleans a source chain too: Scala id.toInt
            let member = member_of(lang, n).map(|m| m.text);
            let cfg: &'c CompiledTaint = self.cfg;
            let sanitizer = match &member {
                None => None,
                Some(member) => {
                    let info = CallInfo {
                        chain: chain.clone(),
                        member: member.clone(),
                        module: "?".into(),
                    };
                    cfg.sanitizers.iter().find(|s| {
                        s.m.member.is_some() && applies(&s.m, lang) && matches_call(&s.m, &info)
                    })
                }
            };
            if sanitizer.is_none()
                && let Some(src) = self.match_source(&chain, lang)
            {
                return val(self.source(&src.rules, n, &ctx.file, Some(n.text())));
            }
            let out = match self.access(Some(n), ctx) {
                Some(a) => self.read_access(&a, ctx),
                None => match obj {
                    Some(o) => val(self.eval(o, ctx)),
                    None => clean(),
                },
            };
            return match sanitizer {
                Some(s) => val(without(&whole(&out), &s.rules)),
                None => out,
            };
        }
        if let Some(literal) = self.struct_literal(n, ctx) {
            return literal;
        }
        val(self.plain(n, ctx))
    }

    fn read_access(&self, a: &Access<String>, ctx: &Ctx) -> Val {
        a.read(self.root_value(&a.root, ctx))
    }

    /// A Rust struct expression or a Go struct literal: its fields by name; None for other nodes.
    fn struct_literal<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Option<Val> {
        let lang = ctx.lang;
        if lang == "rust" && n.kind() == "struct_expression" {
            let inits = named(n.field("body"));
            let base = inits
                .iter()
                .find(|c| c.kind() == "base_field_initializer")
                .and_then(|b| nm(*b).first().copied());
            let mut out = match base {
                Some(b) => self.value(b, ctx),
                None => clean(),
            };
            for c in inits {
                let short = if c.kind() == "shorthand_field_initializer" {
                    nm(c).first().copied()
                } else {
                    None
                };
                if let Some(short) = short {
                    let v = self.value(short, ctx);
                    out = put(&out, &short.text(), &v);
                } else if c.kind() == "field_initializer"
                    && let (Some(name), Some(value)) = (c.field("field"), c.field("value"))
                {
                    let v = self.value(value, ctx);
                    out = put(&out, &name.text(), &v);
                }
            }
            return Some(out);
        }
        if lang != "go" {
            return None;
        }
        if n.kind() == "unary_expression"
            && let Some(op) = n
                .field("operand")
                .filter(|o| o.kind() == "composite_literal")
        {
            return self.struct_literal(op, ctx);
        }
        let ty = n.field("type").map(|t| t.kind()).unwrap_or("");
        if n.kind() != "composite_literal"
            || matches!(
                ty,
                "map_type" | "slice_type" | "array_type" | "implicit_length_array_type"
            )
        {
            return None;
        }
        let mut out = clean();
        for el in named(n.field("body")) {
            let (k, value) = if el.kind() == "keyed_element" {
                let parts = nm(el);
                (
                    literal_inner(parts.first().copied()),
                    literal_inner(parts.get(1).copied()),
                )
            } else {
                (None, literal_inner(Some(el)))
            };
            let Some(value) = value else { continue };
            if let Some(k) =
                k.filter(|k| k.kind() == "identifier" || k.kind() == "field_identifier")
            {
                let v = self.value(value, ctx);
                out = put(&out, &k.text(), &v);
            } else {
                // a positional field: any of them
                let t = self.eval(value, ctx);
                out = map_val(&out, |o| union([o, &t]));
            }
        }
        Some(out)
    }

    /// Taint of the expressions whose value has no fields of its own: operators, strings, collections.
    fn plain<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Taint {
        let lang = ctx.lang;
        let v = vocab(lang);
        if v.is_lambda(n.kind()) || sl::is_function(lang, n) || is_numeric_cast(n) {
            return empty();
        }
        if let Some((condition, branches)) = sl::conditionals(lang, n) {
            let d = if branches.len() == 2 {
                decided(self.fold(condition, ctx).as_ref(), lang)
            } else {
                None
            };
            if let Some(d) = d {
                return self.eval(branches[if d { 0 } else { 1 }], ctx);
            }
        }
        // if, match and when as expressions: the values their branches yield, not their conditions
        if let Some(values) = branch_values(lang, n) {
            let ts: Vec<Taint> = values.into_iter().map(|c| self.eval(c, ctx)).collect();
            return union(ts.iter());
        }
        let mut ts: Vec<Taint> = nm(n).into_iter().map(|c| self.eval(c, ctx)).collect();
        if lang == "kotlin" {
            ts.push(self.implicit_reads(n, ctx));
        }
        union(ts.iter())
    }

    /// The variables a string reads by name without a node: Rust format!("{name}"), Kotlin "$name".
    fn implicit_reads<'t>(&self, n: Node<'t>, ctx: &Ctx<'t>) -> Taint {
        let out: Vec<Taint> = sl::implicit_reads(ctx.lang, n)
            .into_iter()
            .map(|(name, pos)| match ctx.scopes.key_at(&name, pos, n) {
                // a name bound nowhere in the function reads a field of the receiver, as an identifier does
                None if IMPLICIT_THIS.contains(&ctx.lang) => whole(&self.read_access(
                    &Access {
                        root: THIS.into(),
                        path: vec![name],
                    },
                    ctx,
                )),
                key => whole(
                    &ctx.st
                        .env
                        .borrow()
                        .get(&key.unwrap_or_else(|| format!("^{name}")))
                        .cloned()
                        .unwrap_or_default(),
                ),
            })
            .collect();
        union(out.iter())
    }

    /// The names the positional arguments of a call read through their strings.
    fn format_names<'t>(&self, parts: &CallParts<'t>, ctx: &Ctx<'t>) -> Taint {
        if ctx.lang != "rust" {
            return empty();
        }
        let out: Vec<Taint> = parts
            .positional
            .iter()
            .map(|a| self.implicit_reads(*a, ctx))
            .collect();
        union(out.iter())
    }

    /// A call's value: a project function runs with its arguments' values (a method also with its receiver); a
    /// constructor call yields the object its constructor built; other calls pass their arguments' taint through.
    fn eval_call<'t>(&mut self, call: Node<'t>, ctx: &mut Ctx<'t>) -> Val {
        let (info, target_edge) = self.call_info(call, ctx);
        let lang = ctx.lang;
        let cfg: &'c CompiledTaint = self.cfg;
        let sanitizer = cfg
            .sanitizers
            .iter()
            .find(|s| applies(&s.m, lang) && matches_call(&s.m, &info));
        // a sanitizer on a source chain (params[:id].to_i) cleans it: the chain is no source then
        if sanitizer.is_none() {
            let src = cfg
                .sources
                .iter()
                .find(|s| {
                    applies(&s.m, lang)
                        && s.fills.is_none()
                        && !s.block
                        && (s.m.module.is_some() || s.m.member.is_some())
                        && matches_call(&s.m, &info)
                })
                .or_else(|| self.match_source(&info.chain, lang));
            if let Some(src) = src {
                return val(self.source(&src.rules, call, &ctx.file, Some(call.text())));
            }
        }
        let parts = sl::call_parts(lang, call);
        if target_edge.is_none()
            && let Some(read) = self.lookup(&parts, ctx)
        {
            return val(read);
        }
        let args: Vec<Val> = if call.kind() == "macro_invocation" {
            self.macro_args(call, ctx)
        } else {
            parts
                .positional
                .iter()
                .map(|a| self.value(*a, ctx))
                .collect()
        };
        let mut keywords: IndexMap<String, Val> = IndexMap::new();
        for (k, a) in &parts.keywords {
            let v = self.value(*a, ctx);
            keywords.insert(k.clone(), v);
        }
        let receiver = match parts.receiver {
            Some(r) => self.value(r, ctx),
            None => self.self_now(ctx),
        };
        let mut all_parts: Vec<Taint> = args.iter().map(whole).collect();
        all_parts.extend(keywords.values().map(whole));
        all_parts.push(if parts.receiver.is_some() {
            whole(&receiver)
        } else {
            empty()
        });
        all_parts.push(self.format_names(&parts, ctx));
        let all = union(all_parts.iter());
        if let Some(s) = sanitizer {
            return val(without(&all, &s.rules));
        }
        let sites: &'c CallSites = self.sites;
        let Some(edge) = target_edge else {
            return val(all);
        };
        let Some(target) = sites.symbol(&edge.to_id) else {
            return val(all);
        };
        // the target's kind and place decide whether the call is followed, so its file is read even when it is not run
        self.sums.touch(&target.file);
        let mut frames = ctx.frames.clone();
        frames.push(Frame {
            file: ctx.file.clone(),
            fn_start: ctx.fn_start,
            at: line_of(call),
        });
        let confidence = ctx.confidence.min(edge.provenance.confidence);
        if target.kind == "class" {
            return self
                .construct(
                    target, call, lang, &args, &keywords, &frames, confidence, ctx,
                )
                .unwrap_or_else(|| val(all));
        }
        if target.kind != "method" {
            return self
                .analyze(target, lang, &args, &keywords, &frames, confidence, clean())
                .map_or_else(|| val(all), |r| r.ret);
        }
        // self, cls, Rust self and Go receivers take the receiver; the arguments fill the remaining parameters
        let Ok(definition) = self.definition(target, lang) else {
            return clean();
        };
        let first = definition.map(|d| d.first).unwrap_or_default();
        let bound = (lang == "python" && is_self_name(&first))
            || lang == "go"
            || (lang == "rust" && first == "self");
        if EXPLICIT_RECEIVER.contains(&lang) && !bound {
            return self
                .analyze(target, lang, &args, &keywords, &frames, confidence, clean())
                .map_or_else(|| val(all), |r| r.ret);
        }
        let params: Vec<Val> = if bound {
            let mut p = vec![if parts.receiver.is_some() {
                receiver.clone()
            } else {
                clean()
            }];
            p.extend(args.iter().cloned());
            p
        } else {
            args.clone()
        };
        let Some(run) = self.analyze(
            target,
            lang,
            &params,
            &keywords,
            &frames,
            confidence,
            receiver.clone(),
        ) else {
            return val(all);
        };
        let a = match parts.receiver {
            Some(r) => self.access(Some(r), ctx),
            None => Some(Access {
                root: THIS.into(),
                path: vec![],
            }),
        };
        if let Some(a) = a
            && val_key(Some(&run.slf)) != val_key(Some(&receiver))
        {
            self.write(&a, &run.slf, false, ctx);
        }
        run.ret
    }

    /// The values a Rust macro's tokens read: a token tree holds p.name as separate tokens, read here as one field path.
    fn macro_args<'t>(&mut self, call: Node<'t>, ctx: &mut Ctx<'t>) -> Vec<Val> {
        let tokens = nm(call)
            .into_iter()
            .find(|c| c.kind() == "token_tree")
            .map(|t| t.children())
            .unwrap_or_default();
        let mut out = Vec::new();
        let mut i = 0;
        while i < tokens.len() {
            let t = tokens[i];
            if !t.is_named() {
                i += 1;
                continue;
            }
            if !sl::is_id(ctx.lang, Some(t)) {
                out.push(self.value(t, ctx));
                i += 1;
                continue;
            }
            let mut path: Vec<String> = Vec::new();
            while tokens.get(i + 1).is_some_and(|x| x.kind() == ".")
                && tokens.get(i + 2).is_some_and(|x| x.kind() == "identifier")
            {
                path.push(tokens[i + 2].text());
                i += 2;
            }
            match self.access(Some(t), ctx) {
                Some(mut a) => {
                    a.path.extend(path);
                    out.push(self.read_access(&a, ctx));
                }
                None => out.push(self.value(t, ctx)),
            }
            i += 1;
        }
        out
    }

    /// The object a constructor call builds; None when the class has no constructor skim can run for the arguments.
    #[allow(clippy::too_many_arguments)]
    fn construct<'t>(
        &mut self,
        cls: &SymbolFact,
        call: Node<'t>,
        lang: &'static str,
        args: &[Val],
        keywords: &IndexMap<String, Val>,
        frames: &[Frame],
        confidence: f64,
        ctx: &mut Ctx<'t>,
    ) -> Option<Val> {
        let Some(t) = self.tree(&cls.file, lang) else {
            return Some(clean());
        };
        let node = match definition_node(lang, t.root(), cls) {
            Ok(Some(n)) => n,
            Ok(None) => return None,
            Err(e) => {
                self.fail(e);
                return Some(clean());
            }
        };
        let mut slf = clean();
        let mut delegates = false;
        if lang == "kotlin" {
            let ps: Vec<Node> = node
                .descendants_of_type(&["class_parameter"])
                .into_iter()
                .filter(|p| {
                    p.parent()
                        .and_then(|l| l.parent())
                        .is_some_and(|c| c.kind() == "primary_constructor")
                })
                .collect();
            if ps.is_empty() && (!args.is_empty() || !keywords.is_empty()) {
                return None;
            }
            for (i, p) in ps.iter().enumerate() {
                let name = nm(*p)
                    .into_iter()
                    .find(|c| c.kind() == "identifier")
                    .map(|c| c.text());
                if let Some(name) = name.filter(|_| {
                    p.children()
                        .iter()
                        .any(|c| matches!(c.kind(), "val" | "var"))
                }) {
                    let v = keywords
                        .get(&name)
                        .or(args.get(i))
                        .cloned()
                        .unwrap_or_default();
                    slf = put(&slf, &name, &v);
                }
            }
            delegates = nm(node).iter().any(|c| {
                c.kind() == "delegation_specifier"
                    && nm(*c).first().is_some_and(|f| {
                        f.kind() == "constructor_invocation"
                            && nm(*f)
                                .iter()
                                .any(|x| x.kind() == "value_arguments" && !nm(*x).is_empty())
                    })
            });
        } else {
            match constructor_of(lang, node, args.len()) {
                Some(ctor) => {
                    let params: Vec<Val> = if lang == "python" {
                        std::iter::once(clean())
                            .chain(args.iter().cloned())
                            .collect()
                    } else {
                        args.to_vec()
                    };
                    slf = self
                        .run(
                            ctor,
                            &cls.file,
                            lang,
                            &params,
                            keywords,
                            frames,
                            confidence,
                            clean(),
                        )
                        .slf;
                    let body = sl::body_of(lang, ctor)
                        .map(|b| b.text())
                        .unwrap_or_default();
                    delegates = re!(r"\bsuper\b|\bthis\s*\(|:\s*base\s*\(|parent::__construct")
                        .test(&body)
                        || (lang == "csharp"
                            && nm(ctor)
                                .iter()
                                .any(|c| c.kind() == "constructor_initializer"));
                }
                None => {
                    if !args.is_empty() || !keywords.is_empty() {
                        return None;
                    }
                }
            }
        }
        if delegates {
            let mut ts: Vec<Taint> = vec![slf.taint.clone()];
            ts.extend(args.iter().map(whole));
            ts.extend(keywords.values().map(whole));
            slf = Val {
                taint: union(ts.iter()),
                fields: slf.fields.clone(),
            };
        }
        // C#: new A(x) { Name = y }
        let init = if lang == "csharp" {
            nm(call)
                .into_iter()
                .find(|c| c.kind() == "initializer_expression")
        } else {
            None
        };
        for a in named(init) {
            let left = if a.kind() == "assignment_expression" {
                a.field("left")
            } else {
                None
            };
            if let (Some(left), Some(right)) = (left, a.field("right"))
                && sl::is_id(lang, Some(left))
            {
                let v = self.value(right, ctx);
                slf = put(&slf, &left.text(), &v);
            }
        }
        Some(slf)
    }

    // ---------------------------------------------------------------- collections

    fn item<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Item {
        if let Some(it) = self.element_item(n, ctx) {
            return it;
        }
        let taint = self.eval(n, ctx);
        item(taint, self.fold(Some(n), ctx))
    }

    /// The known element a constant index or key reads: a[1], m["k"].
    fn element_item<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Option<Item> {
        let (obj, index) = element_parts(n)?;
        let obj = obj?;
        if !sl::is_id(ctx.lang, Some(obj)) {
            return None;
        }
        let shape = ctx.st.shapes.borrow().get(&self.key(obj, ctx)).cloned();
        let key = self.constant(index, ctx);
        match (shape, key) {
            (Some(shape), Some(key)) => Some(
                pick(&shape, &key, ctx.lang)
                    .cloned()
                    .unwrap_or_else(|| item(empty(), None)),
            ),
            _ => None,
        }
    }

    /// The known elements of a sequence variable or of a constant slice of one (Go s[1:], Python s[1:]).
    fn items<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Option<Vec<Item>> {
        if sl::is_id(ctx.lang, Some(n)) {
            let s = ctx.st.shapes.borrow().get(&self.key(n, ctx)).cloned();
            return match s.as_deref() {
                Some(Shape::Seq(items)) => Some(items.clone()),
                _ => None,
            };
        }
        let (obj, lo, hi);
        if n.kind() == "slice_expression" {
            obj = n.field("operand");
            lo = n.field("start");
            hi = n.field("end");
        } else if n.kind() == "subscript"
            && n.field("subscript").is_some_and(|s| s.kind() == "slice")
        {
            obj = n.field("value");
            let parts = n.field("subscript").unwrap().children();
            let colon = parts.iter().position(|c| c.kind() == ":");
            let (before, after): (&[Node], &[Node]) = match colon {
                Some(c) => (&parts[..c], &parts[c + 1..]),
                // slice(0, -1) and slice(0)
                None => (&parts[..parts.len().saturating_sub(1)], &parts[..]),
            };
            lo = before.iter().find(|c| c.is_named()).copied();
            hi = after.iter().find(|c| c.is_named()).copied();
            if parts.iter().filter(|c| c.kind() == ":").count() > 1 {
                return None;
            }
        } else {
            return None;
        }
        let all = self.items(obj?, ctx)?;
        let from = match lo {
            Some(lo) => self.constant(Some(lo), ctx),
            None => Some(Prim::Num(0.0)),
        };
        let to = match hi {
            Some(hi) => self.constant(Some(hi), ctx),
            None => Some(Prim::Num(all.len() as f64)),
        };
        let (Some(Prim::Num(from)), Some(Prim::Num(to))) = (from, to) else {
            return None;
        };
        if from.is_nan() || to.is_nan() || from < 0.0 || to > all.len() as f64 || from > to {
            return None;
        }
        // Array.prototype.slice truncates fractional bounds
        let (a, b) = (from.trunc() as usize, to.trunc() as usize);
        Some(if a < b { all[a..b].to_vec() } else { vec![] })
    }

    /// The single constant an index or key folds to.
    fn constant<'t>(&self, n: Option<Node<'t>>, ctx: &Ctx<'t>) -> Option<Prim> {
        let v = self.fold(Some(n?), ctx)?;
        if v.len() == 1 {
            v.into_iter().next()
        } else {
            None
        }
    }

    fn seq<'t>(&mut self, els: &[Node<'t>], ctx: &mut Ctx<'t>) -> Shape {
        Shape::Seq(els.iter().map(|e| self.item(*e, ctx)).collect())
    }

    fn map_shape<'t>(
        &mut self,
        pairs: &[(Option<Node<'t>>, Option<Node<'t>>)],
        ctx: &mut Ctx<'t>,
    ) -> Option<Shape> {
        let mut entries: Vec<(Prim, Item)> = Vec::new();
        for (k, v) in pairs {
            let key = self.constant(*k, ctx);
            let (Some(key), Some(v)) = (key, v) else {
                return None;
            };
            let it = self.item(*v, ctx);
            map_set(&mut entries, key, it);
        }
        Some(Shape::Map(entries))
    }

    /// The elements of a list, array or map value built in place, or None when they are not all known.
    fn shape_of<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Option<Shape> {
        let lang = ctx.lang;
        match n.kind() {
            "parenthesized_expression" => {
                let inner = nm(n);
                if inner.len() == 1 {
                    self.shape_of(inner[0], ctx)
                } else {
                    None
                }
            }
            "cast_expression" | "array_creation_expression" => {
                if lang == "csharp" {
                    let init = nm(n)
                        .into_iter()
                        .find(|c| c.kind() == "initializer_expression")?;
                    return Some(self.seq(&nm(init), ctx));
                }
                if lang == "php" {
                    let els = nm(n);
                    if !els.iter().all(|e| {
                        e.kind() == "array_element_initializer"
                            && !is_spread(nm(*e).first().map_or("", |x| x.kind()))
                    }) {
                        return None;
                    }
                    if els.iter().all(|e| nm(*e).len() == 1) {
                        let firsts: Vec<Node> = els.iter().map(|e| nm(*e)[0]).collect();
                        return Some(self.seq(&firsts, ctx));
                    }
                    if els.iter().all(|e| nm(*e).len() == 2) {
                        let pairs: Vec<_> = els
                            .iter()
                            .map(|e| (Some(nm(*e)[0]), Some(nm(*e)[1])))
                            .collect();
                        return self.map_shape(&pairs, ctx);
                    }
                    return None;
                }
                let value = n.field("value")?;
                self.shape_of(value, ctx)
            }
            "implicit_array_creation_expression" => {
                let init = nm(n)
                    .into_iter()
                    .find(|c| c.kind() == "initializer_expression")?;
                Some(self.seq(&nm(init), ctx))
            }
            "array" => {
                if lang == "ruby" && !nm(n).iter().any(|c| is_spread(c.kind())) {
                    Some(self.seq(&nm(n), ctx))
                } else {
                    None
                }
            }
            "hash" => {
                if lang != "ruby" {
                    return None;
                }
                let els = nm(n);
                if els.iter().all(|e| {
                    e.kind() == "pair"
                        && e.field("key").is_none_or(|k| k.kind() != "hash_key_symbol")
                }) {
                    let pairs: Vec<_> = els
                        .iter()
                        .map(|e| (e.field("key"), e.field("value")))
                        .collect();
                    self.map_shape(&pairs, ctx)
                } else {
                    None
                }
            }
            "macro_invocation" => {
                let p = sl::call_parts(lang, n);
                if p.chain == "vec" {
                    Some(self.seq(&p.positional, ctx))
                } else {
                    None
                }
            }
            "array_initializer" => Some(self.seq(&nm(n), ctx)),
            "list_literal" => {
                // Dart ['-c', cmd]
                if lang == "dart"
                    && nm(n)
                        .iter()
                        .all(|e| !re!("spread|if_element|for_element").test(e.kind()))
                {
                    let els: Vec<Node> = nm(n)
                        .into_iter()
                        .filter(|e| !e.kind().contains("type_arguments"))
                        .collect();
                    Some(self.seq(&els, ctx))
                } else {
                    None
                }
            }
            "array_literal" => {
                if lang == "swift" {
                    Some(self.seq(&nm(n), ctx))
                } else {
                    None
                }
            }
            "initializer_list" => {
                // char *args[] = {"sh", "-c", cmd, NULL}
                if lang == "c" || lang == "cpp" {
                    let els: Vec<Node> = nm(n).into_iter().filter(|e| e.kind() != "null").collect();
                    Some(self.seq(&els, ctx))
                } else {
                    None
                }
            }
            "list" | "tuple" => {
                if nm(n).iter().any(|c| c.kind() == "list_splat") {
                    None
                } else {
                    Some(self.seq(&nm(n), ctx))
                }
            }
            "dictionary" => {
                let els = nm(n);
                if els.iter().all(|e| e.kind() == "pair") {
                    let pairs: Vec<_> = els
                        .iter()
                        .map(|e| (e.field("key"), e.field("value")))
                        .collect();
                    self.map_shape(&pairs, ctx)
                } else {
                    None
                }
            }
            "composite_literal" => {
                let els = named(n.field("body"));
                if els.iter().all(|e| e.kind() == "literal_element") {
                    let xs: Vec<Node> =
                        els.iter().filter_map(|e| literal_inner(Some(*e))).collect();
                    return Some(self.seq(&xs, ctx));
                }
                if els.iter().all(|e| e.kind() == "keyed_element") {
                    let pairs: Vec<_> = els
                        .iter()
                        .map(|e| {
                            (
                                literal_inner(nm(*e).first().copied()),
                                literal_inner(nm(*e).get(1).copied()),
                            )
                        })
                        .collect();
                    return self.map_shape(&pairs, ctx);
                }
                None
            }
            "object_creation_expression" => {
                let p = sl::call_parts(lang, n);
                if !p.positional.is_empty() || !is_collection(&p.chain) {
                    return None;
                }
                Some(if p.chain.ends_with("Map") || p.chain == "Hashtable" {
                    Shape::Map(vec![])
                } else {
                    Shape::Seq(vec![])
                })
            }
            "method_invocation" => {
                let p = sl::call_parts(lang, n);
                if matches!(p.chain.as_str(), "Arrays.asList" | "List.of" | "Set.of") {
                    return Some(self.seq(&p.positional, ctx));
                }
                if p.chain == "Map.of" && p.positional.len().is_multiple_of(2) {
                    let pairs: Vec<_> = p
                        .positional
                        .chunks(2)
                        .map(|c| (Some(c[0]), Some(c[1])))
                        .collect();
                    return self.map_shape(&pairs, ctx);
                }
                None
            }
            "call_expression" => {
                let p = sl::call_parts(lang, n);
                if lang == "scala" {
                    return if matches!(p.chain.as_str(), "Seq" | "List" | "Array" | "Vector") {
                        Some(self.seq(&p.positional, ctx))
                    } else {
                        None
                    };
                }
                if lang == "kotlin" {
                    let ok = matches!(
                        p.chain.as_str(),
                        "listOf" | "mutableListOf" | "arrayListOf" | "arrayOf"
                    ) && !p.positional.iter().any(|a| is_spread(a.kind()));
                    return if ok {
                        Some(self.seq(&p.positional, ctx))
                    } else {
                        None
                    };
                }
                if lang != "go" {
                    return None;
                }
                // Go: append(s, a, b) extends the known elements of s
                let base = match p.positional.first().copied() {
                    Some(f) if p.chain == "append" && sl::is_id(lang, Some(f)) => {
                        ctx.st.shapes.borrow().get(&self.key(f, ctx)).cloned()
                    }
                    _ => None,
                };
                let base = base?;
                let Shape::Seq(items) = &*base else {
                    return None;
                };
                if p.positional.iter().any(|a| a.kind() == "variadic_argument") {
                    return None;
                }
                let mut out = items.clone();
                for a in &p.positional[1..] {
                    out.push(self.item(*a, ctx));
                }
                Some(Shape::Seq(out))
            }
            _ => None,
        }
    }

    /// An element read by a constant index or key from a variable whose elements are known: a[1], m["k"].
    fn element<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Option<Taint> {
        if (n.kind() == "slice_expression" || n.kind() == "subscript")
            && let Some(part) = self.items(n, ctx)
        {
            return Some(union(part.iter().map(|it| &it.taint)));
        }
        self.element_item(n, ctx).map(|it| it.taint)
    }

    /// get(i), get(k), getOrDefault(k, d) and pop() on a variable whose elements are known.
    fn lookup<'t>(&mut self, parts: &CallParts<'t>, ctx: &mut Ctx<'t>) -> Option<Taint> {
        let recv = parts.receiver.filter(|r| sl::is_id(ctx.lang, Some(*r)))?;
        let shape = ctx.st.shapes.borrow().get(&self.key(recv, ctx)).cloned()?;
        let a = parts.positional.first().copied();
        let b = parts.positional.get(1).copied();
        if parts.member == "pop"
            && a.is_none()
            && let Shape::Seq(items) = &*shape
        {
            return Some(items.last().map_or_else(empty, |it| it.taint.clone()));
        }
        if !matches!(
            parts.member.as_str(),
            "get" | "getOrDefault" | "pop" | "elementAt"
        ) {
            return None;
        }
        let key = self.constant(Some(a?), ctx)?;
        if let Some(hit) = pick(&shape, &key, ctx.lang) {
            return Some(hit.taint.clone());
        }
        Some(match b {
            Some(b) => self.eval(b, ctx),
            None => empty(),
        })
    }

    /// Applies a method call to the known elements of its receiver; false when the receiver has none (any more).
    fn mutate<'t>(&mut self, parts: &CallParts<'t>, ctx: &mut Ctx<'t>) -> bool {
        let Some(recv) = parts.receiver.filter(|r| sl::is_id(ctx.lang, Some(*r))) else {
            return false;
        };
        let key = self.key(recv, ctx);
        let Some(shape) = ctx.st.shapes.borrow().get(&key).cloned() else {
            return false;
        };
        match self.applied(&shape, parts, ctx) {
            Applied::Same => true,
            Applied::Unknown => {
                ctx.st.shapes.borrow_mut().shift_remove(&key);
                false
            }
            Applied::Next(next) => {
                let t = shape_taint(&next);
                ctx.st
                    .shapes
                    .borrow_mut()
                    .insert(key.clone(), Rc::new(next));
                ctx.st.env.borrow_mut().insert(key, val(t));
                true
            }
        }
    }

    fn index<'t>(
        &self,
        n: Option<Node<'t>>,
        len: usize,
        insert: bool,
        ctx: &Ctx<'t>,
    ) -> Option<usize> {
        let i = match self.constant(n, ctx)? {
            Prim::Num(f) if f.is_finite() && f.fract() == 0.0 => f,
            _ => return None,
        };
        let at = if i < 0.0 && ctx.lang == "python" {
            len as f64 + i
        } else {
            i
        };
        let ok = at >= 0.0
            && if insert {
                at <= len as f64
            } else {
                at < len as f64
            };
        ok.then_some(at as usize)
    }

    fn applied<'t>(&mut self, shape: &Shape, parts: &CallParts<'t>, ctx: &mut Ctx<'t>) -> Applied {
        let args = &parts.positional;
        let member = parts.member.as_str();
        match shape {
            Shape::Seq(items) => {
                let mut items = items.clone();
                match member {
                    "add" | "append" | "insert" => {
                        if args.len() == 1 && member != "insert" {
                            let it = self.item(args[0], ctx);
                            items.push(it);
                            return Applied::Next(Shape::Seq(items));
                        }
                        let at = if args.len() == 2 {
                            self.index(Some(args[0]), items.len(), true, ctx)
                        } else {
                            None
                        };
                        let Some(at) = at else {
                            return Applied::Unknown;
                        };
                        let it = self.item(args[1], ctx);
                        items.insert(at, it);
                        return Applied::Next(Shape::Seq(items));
                    }
                    "set" => {
                        let at = if args.len() == 2 {
                            self.index(Some(args[0]), items.len(), false, ctx)
                        } else {
                            None
                        };
                        let Some(at) = at else {
                            return Applied::Unknown;
                        };
                        items[at] = self.item(args[1], ctx);
                        return Applied::Next(Shape::Seq(items));
                    }
                    "pop" | "remove" => {
                        if args.is_empty() && member == "pop" && !items.is_empty() {
                            items.pop();
                            return Applied::Next(Shape::Seq(items));
                        }
                        let v = self.constant(args.first().copied(), ctx);
                        // remove(int) and pop(i) take an index; remove(value) the first equal element, when every element is known
                        let mut at = match &v {
                            Some(Prim::Num(_)) if !(ctx.lang == "python" && member == "remove") => {
                                self.index(args.first().copied(), items.len(), false, ctx)
                            }
                            _ => None,
                        };
                        if let Some(Prim::Str(s)) = &v
                            && items
                                .iter()
                                .all(|it| it.values.as_ref().is_some_and(|vs| vs.len() == 1))
                        {
                            match items.iter().position(|it| matches!(&it.values.as_ref().unwrap()[0], Prim::Str(x) if x == s)) {
                                    None => return Applied::Same,
                                    Some(found) => at = Some(found),
                                }
                        }
                        let Some(at) = at.filter(|_| args.len() == 1) else {
                            return Applied::Unknown;
                        };
                        items.remove(at);
                        return Applied::Next(Shape::Seq(items));
                    }
                    "clear" => return Applied::Next(Shape::Seq(vec![])),
                    _ => {}
                }
            }
            Shape::Map(entries) => {
                let mut entries = entries.clone();
                let key = self.constant(args.first().copied(), ctx);
                match member {
                    "put" | "putIfAbsent" | "setdefault" => {
                        let Some(key) = key.filter(|_| args.len() == 2) else {
                            return Applied::Unknown;
                        };
                        if member != "put" && map_get(&entries, &key).is_some() {
                            return Applied::Same;
                        }
                        let it = self.item(args[1], ctx);
                        map_set(&mut entries, key, it);
                        return Applied::Next(Shape::Map(entries));
                    }
                    "remove" | "pop" => {
                        let Some(key) = key else {
                            return Applied::Unknown;
                        };
                        entries.retain(|(k, _)| !same_value_zero(k, &key));
                        return Applied::Next(Shape::Map(entries));
                    }
                    "clear" => return Applied::Next(Shape::Map(vec![])),
                    _ => {}
                }
            }
        }
        if vocab(ctx.lang).mutating.test(member)
            || matches!(
                member,
                "addAll" | "putAll" | "extend" | "update" | "insert" | "sort"
            )
        {
            Applied::Unknown
        } else {
            Applied::Same
        }
    }

    // ---------------------------------------------------------------- statements

    fn targets<'t>(&self, n: Option<Node<'t>>, ctx: &Ctx<'t>) -> Vec<Node<'t>> {
        let Some(n) = n else { return vec![] };
        if sl::is_id(ctx.lang, Some(n)) {
            return if ctx.lang == "rust" && starts_upper(&n.text()) {
                vec![]
            } else {
                vec![n]
            };
        }
        if sl::object_of(ctx.lang, n).is_some() {
            // a write into obj.x or obj[i] taints obj
            return sl::root_name(ctx.lang, Some(n)).into_iter().collect();
        }
        // the type of a Rust tuple struct pattern (Some(x)) or of a declaration is no target
        let ty = n.field("type");
        nm(n)
            .into_iter()
            .filter(|c| !same(Some(*c), ty))
            .flat_map(|c| self.targets(Some(c), ctx))
            .collect()
    }

    /// A value written into left: a variable or a property path takes it (replacing what it held unless augmented), an
    /// element write adds its taint to the container, a Rust struct pattern binds each field, other patterns bind every
    /// name to all of it.
    fn assign<'t>(
        &mut self,
        left: Option<Node<'t>>,
        v: &Val,
        augmented: bool,
        line: usize,
        ctx: &mut Ctx<'t>,
    ) {
        let Some(left) = left else { return };
        let lang = ctx.lang;
        if lang == "rust" && sl::is_id(lang, Some(left)) && starts_upper(&left.text()) {
            return;
        }
        let s = format!("{} = ... ({}:{line})", flat_max(&left.text(), 60), ctx.file);
        let step = map_val(v, |t| through(t, &s));
        if let Some(a) = self.access(Some(left), ctx) {
            self.write(&a, &step, augmented, ctx);
            return;
        }
        if sl::object_of(lang, left).is_some() {
            self.taint_container(Some(left), whole(&step), ctx);
            return;
        }
        if lang == "rust" && left.kind() == "struct_pattern" {
            for fp in nm(left).into_iter().filter(|c| c.kind() == "field_pattern") {
                let Some(name) = fp.field("name") else {
                    continue;
                };
                match fp.field("pattern") {
                    Some(p) => self.assign(Some(p), &at(v, &name.text()), augmented, line, ctx),
                    None => {
                        let k = self.key(name, ctx);
                        let s2 = format!("{} = ... ({}:{line})", name.text(), ctx.file);
                        let w = map_val(&at(v, &name.text()), |t| through(t, &s2));
                        self.write(
                            &Access {
                                root: k,
                                path: vec![],
                            },
                            &w,
                            augmented,
                            ctx,
                        );
                    }
                }
            }
            return;
        }
        let ty = left.field("type");
        let all = val(whole(v));
        for c in nm(left) {
            if !same(Some(c), ty) {
                self.assign(Some(c), &all, augmented, line, ctx);
            }
        }
    }

    /// One target of an assignment with its own value.
    fn bind<'t>(
        &mut self,
        left: Node<'t>,
        right: Option<Node<'t>>,
        augmented: bool,
        line: usize,
        ctx: &mut Ctx<'t>,
    ) {
        let t = match right {
            Some(r) => self.value(r, ctx),
            None => clean(),
        };
        if sl::is_id(ctx.lang, Some(left)) && !augmented {
            let key = self.key(left, ctx);
            let values = right.and_then(|r| self.fold(Some(r), ctx));
            // a collection assigned to a second name is shared: neither name keeps its known elements
            if let Some(r) = right.filter(|r| sl::is_id(ctx.lang, Some(*r))) {
                let k = self.key(r, ctx);
                ctx.st.shapes.borrow_mut().shift_remove(&k);
            }
            let shape = match right {
                Some(r) => self.shape_of(r, ctx),
                None => None,
            };
            let origin = right.and_then(|r| self.origin_of(r, ctx));
            self.assign(Some(left), &t, false, line, ctx);
            if let Some(v) = values {
                ctx.st.consts.borrow_mut().insert(key.clone(), v);
            }
            if let Some(s) = shape {
                ctx.st.shapes.borrow_mut().insert(key.clone(), Rc::new(s));
            }
            if let Some(o) = origin {
                ctx.st.origins.borrow_mut().insert(key, o);
            }
            return;
        }
        if let Some((Some(obj), index)) = element_parts(left)
            && sl::is_id(ctx.lang, Some(obj))
            && !augmented
        {
            // a[i] = x, m[k] = v on known elements
            let key = self.key(obj, ctx);
            let shape = ctx.st.shapes.borrow().get(&key).cloned();
            let at_key = self.constant(index, ctx);
            if let (Some(shape), Some(at_key), Some(r)) = (shape, at_key, right) {
                let it = self.item(r, ctx);
                let next = match &*shape {
                    Shape::Map(entries) => {
                        let mut e = entries.clone();
                        map_set(&mut e, at_key, it);
                        Some(Shape::Map(e))
                    }
                    Shape::Seq(items) => match at_key {
                        Prim::Num(f) if f >= 0.0 && f < items.len() as f64 => Some(Shape::Seq(
                            items
                                .iter()
                                .enumerate()
                                .map(|(i, x)| if i as f64 == f { it.clone() } else { x.clone() })
                                .collect(),
                        )),
                        _ => None,
                    },
                };
                if let Some(next) = next {
                    let t = shape_taint(&next);
                    ctx.st
                        .shapes
                        .borrow_mut()
                        .insert(key.clone(), Rc::new(next));
                    ctx.st.env.borrow_mut().insert(key, val(t));
                    return;
                }
            }
        }
        self.assign(Some(left), &t, augmented, line, ctx);
    }

    /// The access chain a variable now stands for: Runtime.getRuntime for r = Runtime.getRuntime().
    fn origin_of<'t>(&self, n: Node<'t>, ctx: &Ctx<'t>) -> Option<String> {
        if n.kind() == "parenthesized_expression" && nm(n).len() == 1 {
            return self.origin_of(nm(n)[0], ctx);
        }
        if n.kind() == "cast_expression" {
            return n.field("value").and_then(|v| self.origin_of(v, ctx));
        }
        if sl::is_id(ctx.lang, Some(n)) {
            return ctx.st.origins.borrow().get(&self.key(n, ctx)).cloned();
        }
        let chain = if sl::is_call(ctx.lang, n) {
            let p = sl::call_parts(ctx.lang, n);
            Some(self.aliased(&p.chain, p.receiver, ctx))
        } else if sl::object_of(ctx.lang, n).is_some()
            && !sl::is_element(ctx.lang, n)
            && element_parts(n).is_none()
        {
            Some(sl::expr_chain(ctx.lang, &n.text()))
        } else {
            None
        };
        chain.filter(|c| re!(r"^[\w$]+(\.[\w$]+)*$").test(c))
    }

    fn assignment<'t>(&mut self, n: Node<'t>, a: Assign<'t>, ctx: &mut Ctx<'t>) {
        let right = a.right;
        if let Some(r) = right {
            self.walk(r, ctx);
        }
        let line = line_of(n);
        for left in a.left {
            // a, b = x, y and Go's a, b := x, y pair each target with its value
            let ls = if is_list(left.kind()) {
                nm(left)
            } else {
                vec![left]
            };
            let rs = match right {
                Some(r) if is_list(r.kind()) => nm(r),
                Some(r) => vec![r],
                None => vec![],
            };
            if ls.len() == rs.len() {
                for (i, l) in ls.iter().enumerate() {
                    self.bind(*l, Some(rs[i]), a.augmented, line, ctx);
                }
            } else {
                let v = match right {
                    Some(r) => self.value(r, ctx),
                    None => clean(),
                };
                self.assign(Some(left), &v, a.augmented, line, ctx);
            }
        }
    }

    /// Walks a statement or expression; false when control does not continue after it (return, throw, exit calls).
    fn walk<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> bool {
        let lang = ctx.lang;
        let v = vocab(lang);
        if sl::is_class(lang, n) {
            return true;
        }
        if sl::is_function(lang, n) || v.is_lambda(n.kind()) {
            // closures run with the enclosing environment; their returns are not the enclosing function's
            let ret = ctx.ret.clone();
            let self_out = ctx.self_out.clone();
            if let Some(body) = sl::body_of(lang, n) {
                let saved = snapshot(ctx);
                let file = ctx.file.clone();
                for (name, t) in self.block_sources(n, &file, lang) {
                    let k = self.key(name, ctx);
                    ctx.st.env.borrow_mut().insert(k, val(t));
                }
                self.walk_body(n, body, ctx);
                let joined = join(&[saved, snapshot(ctx)]);
                restore(ctx, &joined);
            }
            ctx.ret = ret;
            ctx.self_out = self_out;
            return true;
        }
        // C# object initializer: its assignments name the new object's members (see construct), not this
        if n.kind() == "initializer_expression" {
            for c in nm(n) {
                let x = if c.kind() == "assignment_expression" {
                    c.field("right").unwrap_or(c)
                } else {
                    c
                };
                self.walk(x, ctx);
            }
            return true;
        }
        if let Some(flow) = self.control(n, ctx) {
            return flow;
        }
        if let Some(assign) = sl::assigns(lang, n) {
            self.assignment(n, assign, ctx);
            return true;
        }
        if let Some(updated) = sl::updates(lang, n) {
            for id in self.targets(Some(updated), ctx) {
                let k = self.key(id, ctx);
                ctx.st.consts.borrow_mut().shift_remove(&k);
            }
            return true;
        }
        let exit = sl::exit_kind(n);
        if exit == Some("return") || n.kind() == "yield_statement" {
            for c in nm(n) {
                self.walk(c, ctx);
            }
            for c in nm(n) {
                let cv = self.value(c, ctx);
                ctx.ret = join_vals(&[&ctx.ret, &cv]);
            }
            if n.kind() != "yield_statement" {
                let now = self.self_now(ctx);
                ctx.self_out = Some(join_opt(&[ctx.self_out.as_ref(), Some(&now)]));
            }
            return n.kind() == "yield_statement";
        }
        if n.kind() == "for_in_clause" {
            let iterated = n.field("right");
            if let Some(i) = iterated {
                self.walk(i, ctx);
            }
            let t = match iterated {
                Some(i) => self.eval(i, ctx),
                None => empty(),
            };
            self.assign(n.field("left"), &val(t), false, line_of(n), ctx);
            return true;
        }
        if let Some((condition, branches)) = sl::conditionals(lang, n) {
            if let Some(c) = condition {
                self.walk(c, ctx);
            }
            let d = if branches.len() == 2 {
                decided(self.fold(condition, ctx).as_ref(), lang)
            } else {
                None
            };
            for (i, b) in branches.iter().enumerate() {
                if d.is_none() || d == Some(i == 0) {
                    self.walk(*b, ctx);
                }
            }
            return true;
        }
        for c in nm(n) {
            if !self.walk(c, ctx) {
                return false;
            }
        }
        if sl::is_call(lang, n) {
            let parts = sl::call_parts(lang, n);
            let t = self.eval_call(n, ctx);
            let file = ctx.file.clone();
            let line = line_of(n);
            let step =
                |target: Node| format!("{} = ... ({file}:{line})", flat_max(&target.text(), 60));
            // a builder or collection method taints its receiver
            if !self.mutate(&parts, ctx)
                && let Some(recv) = parts.receiver.filter(|_| v.mutating.test(&parts.member))
            {
                self.taint_container(Some(recv), through(&whole(&t), &step(recv)), ctx);
            }
            // strcpy(dst, src), sprintf(buf, fmt, x): the first argument takes the others
            let dst = if v.out_first.is_some_and(|r| r.test(&parts.chain)) {
                parts.positional.first().copied()
            } else {
                None
            };
            if let Some(dst) = dst {
                let ts: Vec<Taint> = parts.positional[1..]
                    .iter()
                    .map(|a| self.eval(*a, ctx))
                    .collect();
                self.taint_container(Some(dst), through(&union(ts.iter()), &step(dst)), ctx);
            }
            // fgets(buf, n, stdin), recv(fd, buf, n, 0): the source fills its buffer arguments
            if let Some((rules, args)) = self.filled_by(&parts, ctx) {
                for b in args {
                    let src = self.source(&rules, n, &file, None);
                    self.taint_container(Some(b), through(&src, &step(b)), ctx);
                }
            }
            self.call_sinks(n, ctx);
            // a project function may change a collection it is passed
            if self.call_info(n, ctx).1.is_some() {
                for a in &parts.positional {
                    if sl::is_id(lang, Some(*a)) {
                        let k = self.key(*a, ctx);
                        ctx.st.shapes.borrow_mut().shift_remove(&k);
                    }
                }
            }
        }
        // std::cin >> a >> b reads into a and b
        if (lang == "cpp" || lang == "c")
            && n.kind() == "binary_expression"
            && is_op(n, ">>")
            && n.parent().is_none_or(|p| p.kind() != "binary_expression")
        {
            let mut targets: Vec<Option<Node>> = Vec::new();
            let mut stream = Some(n);
            while let Some(s) =
                stream.filter(|s| s.kind() == "binary_expression" && is_op(*s, ">>"))
            {
                targets.insert(0, s.field("right"));
                stream = s.field("left");
            }
            let src = stream
                .filter(|s| re!(r"^(std\.)?cin$").test(&sl::syntax_chain(&s.text())))
                .and_then(|s| self.match_source(&sl::syntax_chain(&s.text()), lang));
            if let (Some(src), Some(stream)) = (src, stream) {
                for t in targets {
                    let s = self.source(&src.rules, stream, &ctx.file, None);
                    self.assign(t, &val(s), false, line_of(n), ctx);
                }
            }
        }
        // Ruby: s << x appends to s
        if lang == "ruby" && n.kind() == "binary" && is_op(n, "<<") {
            let right = n.field("right");
            if let Some(left) = n.field("left").filter(|l| sl::is_id(lang, Some(*l))) {
                let t = match right {
                    Some(r) => self.eval(r, ctx),
                    None => empty(),
                };
                self.assign(Some(left), &val(t), true, line_of(n), ctx);
            }
        }
        if exit == Some("throw") {
            return false;
        }
        !self.exits_here(n, ctx)
    }

    /// A statement that calls something that never returns: sys.exit(1), panic!(..), die(..), a bare Ruby raise.
    fn exits_here(&self, n: Node, ctx: &Ctx) -> bool {
        let v = vocab(ctx.lang);
        let statement = n.parent().is_some_and(|p| sl::is_block(ctx.lang, p));
        let inner = nm(n);
        let call = if n.kind() == "expression_statement" {
            inner.first().copied()
        } else if statement {
            Some(n)
        } else {
            None
        };
        if let Some(call) = call.filter(|c| sl::is_call(ctx.lang, *c)) {
            return v.exits.test(&sl::call_parts(ctx.lang, call).chain);
        }
        ctx.lang == "ruby" && statement && n.kind() == "identifier" && v.exits.test(&n.text())
    }

    /// Walks the body of a function or lambda; a Kotlin lambda is its own body, its statements its children.
    fn walk_body<'t>(&mut self, f: Node<'t>, body: Node<'t>, ctx: &mut Ctx<'t>) -> bool {
        if body.id() != f.id() {
            return self.walk(body, ctx);
        }
        let stmts: Vec<Node<'t>> = nm(body)
            .into_iter()
            .filter(|c| c.kind() != "lambda_parameters")
            .collect();
        self.walk_all(&stmts, ctx)
    }

    fn walk_all<'t>(&mut self, stmts: &[Node<'t>], ctx: &mut Ctx<'t>) -> bool {
        for s in stmts {
            if !self.walk(*s, ctx) {
                return false;
            }
        }
        true
    }

    /// if let x = y, guard let x = y, while let x = y: each bound name takes the value after it.
    fn swift_binds<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) {
        for b in kids(n, "bound_identifier") {
            let value = b.next_named_sibling();
            if let Some(v) = value {
                self.walk(v, ctx);
            }
            let t = match value {
                Some(v) => self.value(v, ctx),
                None => clean(),
            };
            self.assign(Some(b), &t, false, line_of(b), ctx);
        }
    }

    /// A source that fills buffer arguments instead of returning the input: fgets(buf, ...), recv(fd, buf, ...).
    fn filled_by<'t>(
        &self,
        parts: &CallParts<'t>,
        ctx: &Ctx<'t>,
    ) -> Option<(Vec<String>, Vec<Node<'t>>)> {
        let m = self.cfg.sources.iter().find(|s| {
            s.fills.is_some()
                && applies(&s.m, ctx.lang)
                && s.m.pattern.as_ref().is_some_and(|p| p.test(&parts.chain))
        })?;
        Some((
            m.rules.clone(),
            m.fills
                .as_ref()
                .unwrap()
                .iter()
                .filter_map(|i| parts.positional.get(*i).copied())
                .collect(),
        ))
    }

    /// Runs body from a copy of state; the state after it, or None when control leaves through return or throw.
    fn branch<'t>(
        &mut self,
        state: &State,
        ctx: &mut Ctx<'t>,
        body: impl FnOnce(&mut Self, &mut Ctx<'t>) -> bool,
    ) -> Option<State> {
        restore(ctx, state);
        if body(self, ctx) {
            Some(snapshot(ctx))
        } else {
            None
        }
    }

    /// Continues with the join of the branches that fall through; false when none does.
    fn merge(&self, outs: &[Option<State>], fallback: &State, ctx: &mut Ctx) -> bool {
        let live: Vec<State> = outs.iter().flatten().cloned().collect();
        let s = if live.is_empty() {
            fallback.clone()
        } else {
            join(&live)
        };
        restore(ctx, &s);
        !live.is_empty()
    }

    fn walk_opt<'t>(&mut self, n: Option<Node<'t>>, ctx: &mut Ctx<'t>) {
        if let Some(n) = n {
            self.walk(n, ctx);
        }
    }

    fn fold_opt<'t>(&self, n: Option<Node<'t>>, ctx: &Ctx<'t>) -> Option<Values> {
        n.and_then(|n| self.fold(Some(n), ctx))
    }

    /// Control flow statements: branches run on copies of the state and join where they meet; None for other nodes.
    fn control<'t>(&mut self, n: Node<'t>, ctx: &mut Ctx<'t>) -> Option<bool> {
        let f = |name: &str| n.field(name);
        let lang = ctx.lang;
        let line = line_of(n);
        match n.kind() {
            "if_statement" => {
                if lang == "swift" {
                    let parts = sl::swift_if_parts(n);
                    self.swift_binds(n, ctx);
                    let cond = if parts.conds.len() == 1 && kids(n, "bound_identifier").is_empty() {
                        Some(parts.conds[0])
                    } else {
                        None
                    };
                    return Some(self.choose(&[(cond, parts.consequence)], parts.alternative, ctx));
                }
                if lang == "dart" {
                    return Some(self.choose(
                        &[(f("condition"), f("consequence"))],
                        f("alternative"),
                        ctx,
                    ));
                }
                if lang == "c" || lang == "cpp" {
                    let clause = f("condition");
                    let parts = named(clause);
                    for c in parts.iter().take(parts.len().saturating_sub(1)) {
                        self.walk(*c, ctx);
                    }
                    let cond = parts.last().copied().or(clause);
                    return Some(self.choose(
                        &[(cond, f("consequence"))],
                        named(f("alternative")).first().copied(),
                        ctx,
                    ));
                }
                if lang == "go" {
                    self.walk_opt(f("initializer"), ctx);
                }
                let mut clauses = vec![(
                    f("condition"),
                    if lang == "php" {
                        f("body")
                    } else {
                        f("consequence")
                    },
                )];
                let mut els = None;
                if lang == "python" || lang == "php" {
                    for alt in kids(n, "alternative") {
                        if alt.kind() == "elif_clause" || alt.kind() == "else_if_clause" {
                            clauses.push((
                                alt.field("condition"),
                                alt.field(if lang == "php" { "body" } else { "consequence" }),
                            ));
                        } else {
                            els = alt.field("body");
                        }
                    }
                } else {
                    els = f("alternative");
                }
                Some(self.choose(&clauses, els, ctx))
            }
            "guard_statement" => {
                // guard let x = y else { leave }: the code after it runs where the conditions hold
                self.swift_binds(n, ctx);
                for c in nm(n)
                    .into_iter()
                    .filter(|x| x.kind() != "statements" && x.kind() != "value_binding_pattern")
                {
                    self.walk(c, ctx);
                }
                let body = nm(n).into_iter().find(|c| c.kind() == "statements");
                Some(self.choose(&[(None, body)], None, ctx))
            }
            "if_expression" => {
                if lang == "scala" {
                    let mut clauses = Vec::new();
                    let mut els = None;
                    let mut cur = Some(n);
                    while let Some(c) = cur {
                        clauses.push((c.field("condition"), c.field("consequence")));
                        let alt = c.field("alternative");
                        if alt.is_some_and(|a| a.kind() == "if_expression") {
                            cur = alt;
                        } else {
                            els = alt;
                            cur = None;
                        }
                    }
                    return Some(self.choose(&clauses, els, ctx));
                }
                if lang == "kotlin" {
                    let cond = f("condition");
                    let bodies: Vec<Node> = nm(n)
                        .into_iter()
                        .filter(|c| !same(Some(*c), cond))
                        .collect();
                    return Some(self.choose(
                        &[(cond, bodies.first().copied())],
                        bodies.get(1).copied(),
                        ctx,
                    ));
                }
                // Rust: else if chains nest in else clauses
                let mut clauses = Vec::new();
                let mut els = None;
                let mut cur = Some(n);
                while let Some(c) = cur {
                    clauses.push((c.field("condition"), c.field("consequence")));
                    let alt = named(c.field("alternative")).first().copied();
                    if alt.is_some_and(|a| a.kind() == "if_expression") {
                        cur = alt;
                    } else {
                        els = alt;
                        cur = None;
                    }
                }
                Some(self.choose(&clauses, els, ctx))
            }
            "if" | "unless" => {
                // Ruby: an unless clause runs when its condition fails, so it is never decided
                let mut clauses = Vec::new();
                let mut els = None;
                let mut cur = Some(n);
                while let Some(c) = cur {
                    let cond = c.field("condition");
                    if c.kind() == "unless" {
                        self.walk_opt(cond, ctx);
                    }
                    clauses.push((
                        if c.kind() == "unless" { None } else { cond },
                        c.field("consequence"),
                    ));
                    let alt = c.field("alternative");
                    if alt.is_some_and(|a| a.kind() == "elsif") {
                        cur = alt;
                    } else {
                        els = alt;
                        cur = None;
                    }
                }
                Some(self.choose(&clauses, els, ctx))
            }
            "if_modifier" | "unless_modifier" => {
                let cond = f("condition");
                if n.kind() == "unless_modifier" {
                    self.walk_opt(cond, ctx);
                }
                Some(self.choose(
                    &[(
                        if n.kind() == "if_modifier" {
                            cond
                        } else {
                            None
                        },
                        f("body"),
                    )],
                    None,
                    ctx,
                ))
            }
            "switch_expression" | "switch_statement" => {
                if lang == "csharp" {
                    if n.kind() == "switch_expression" {
                        return None;
                    }
                    let value = f("value");
                    self.walk_opt(value, ctx);
                    let mut cases = Vec::new();
                    for s in named(f("body"))
                        .into_iter()
                        .filter(|s| s.kind() == "switch_section")
                    {
                        let all = nm(s);
                        let stmts: Vec<Node> = all
                            .iter()
                            .copied()
                            .filter(|c| re!(r"_statement$|^block$").test(c.kind()))
                            .collect();
                        let labels: Vec<Node> = all
                            .iter()
                            .copied()
                            .filter(|c| {
                                !stmts.iter().any(|x| x.id() == c.id()) && c.kind() != "when_clause"
                            })
                            .collect();
                        let labels = labels
                            .iter()
                            .map(|l| {
                                if l.kind() == "constant_pattern" {
                                    self.fold_opt(nm(*l).first().copied(), ctx)
                                } else {
                                    None
                                }
                            })
                            .collect();
                        cases.push(Case {
                            falls: stmts.is_empty(),
                            stmts,
                            is_default: s.children().first().is_some_and(|c| c.kind() == "default"),
                            labels,
                            bind: None,
                        });
                    }
                    let subject = self.fold_opt(value, ctx);
                    return Some(self.cases(cases, subject, true, ctx));
                }
                if lang == "php" {
                    let cond = f("condition");
                    self.walk_opt(cond, ctx);
                    let mut cases = Vec::new();
                    for c in named(f("body"))
                        .into_iter()
                        .filter(|c| c.kind() == "case_statement" || c.kind() == "default_statement")
                    {
                        let value = c.field("value");
                        let stmts: Vec<Node> = nm(c)
                            .into_iter()
                            .filter(|x| !same(Some(*x), value))
                            .collect();
                        let labels = match value {
                            Some(v) => vec![self.fold(Some(v), ctx)],
                            None => vec![],
                        };
                        cases.push(Case {
                            falls: !ends_in(lang, &stmts, JUMPS),
                            stmts,
                            is_default: c.kind() == "default_statement",
                            labels,
                            bind: None,
                        });
                    }
                    let subject = self.fold_opt(cond, ctx);
                    return Some(self.cases(cases, subject, true, ctx));
                }
                if lang == "swift" {
                    let value = f("expr");
                    self.walk_opt(value, ctx);
                    let mut cases = Vec::new();
                    for e in nm(n).into_iter().filter(|e| e.kind() == "switch_entry") {
                        let is_default = nm(e).iter().any(|c| c.kind() == "default_keyword");
                        let labels: Vec<Option<Values>> = nm(e)
                            .into_iter()
                            .filter(|c| c.kind() == "switch_pattern")
                            .map(|l| {
                                let inner = named(nm(l).first().copied());
                                if inner.len() == 1 {
                                    self.fold(Some(inner[0]), ctx)
                                } else {
                                    None
                                }
                            })
                            .collect();
                        cases.push(Case {
                            stmts: nm(e)
                                .into_iter()
                                .filter(|c| c.kind() == "statements")
                                .collect(),
                            is_default,
                            labels,
                            falls: false,
                            bind: None,
                        });
                    }
                    let subject = self.fold_opt(value, ctx);
                    return Some(self.cases(cases, subject, true, ctx));
                }
                if lang == "dart" || lang == "c" || lang == "cpp" {
                    let cond = f("condition");
                    self.walk_opt(cond, ctx);
                    let subject = match cond {
                        Some(c)
                            if c.kind() == "condition_clause"
                                || c.kind() == "parenthesized_expression" =>
                        {
                            nm(c).last().copied()
                        }
                        other => other,
                    };
                    let groups: Vec<Node> = named(f("body"))
                        .into_iter()
                        .filter(|c| {
                            matches!(
                                c.kind(),
                                "case_statement"
                                    | "switch_statement_case"
                                    | "switch_statement_default"
                            )
                        })
                        .collect();
                    let mut cases = Vec::new();
                    for c in groups {
                        if lang == "dart" {
                            let all: Vec<Node> = nm(c)
                                .into_iter()
                                .filter(|x| x.kind() != "case_builtin")
                                .collect();
                            let stmts: Vec<Node> = all
                                .iter()
                                .copied()
                                .filter(|x| sl::dart_statement(x.kind()))
                                .collect();
                            let labels = all
                                .iter()
                                .copied()
                                .filter(|x| !sl::dart_statement(x.kind()))
                                .map(|l| {
                                    if l.kind() == "constant_pattern" {
                                        self.fold_opt(nm(l).first().copied(), ctx)
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            cases.push(Case {
                                falls: stmts.is_empty(),
                                stmts,
                                is_default: c.kind() == "switch_statement_default",
                                labels,
                                bind: None,
                            });
                            continue;
                        }
                        let value = c.field("value");
                        let stmts: Vec<Node> = nm(c)
                            .into_iter()
                            .filter(|x| !same(Some(*x), value))
                            .collect();
                        let labels = match value {
                            Some(v) => vec![self.fold(Some(v), ctx)],
                            None => vec![],
                        };
                        cases.push(Case {
                            falls: !ends_in(lang, &stmts, JUMPS),
                            stmts,
                            is_default: value.is_none(),
                            labels,
                            bind: None,
                        });
                    }
                    let subject = self.fold_opt(subject, ctx);
                    return Some(self.cases(cases, subject, true, ctx));
                }
                if lang != "java" {
                    return None;
                }
                let cond = f("condition");
                self.walk_opt(cond, ctx);
                let mut cases = Vec::new();
                for g in named(f("body")).into_iter().filter(|g| {
                    g.kind() == "switch_block_statement_group" || g.kind() == "switch_rule"
                }) {
                    let labels: Vec<Node> = nm(g)
                        .into_iter()
                        .filter(|x| x.kind() == "switch_label")
                        .collect();
                    let stmts: Vec<Node> = nm(g)
                        .into_iter()
                        .filter(|x| x.kind() != "switch_label")
                        .collect();
                    let is_default = labels.iter().any(|l| re!(r"^default\b").test(&l.text()));
                    let folded = labels
                        .iter()
                        .flat_map(|l| nm(*l))
                        .map(|e| self.fold(Some(e), ctx))
                        .collect();
                    cases.push(Case {
                        falls: g.kind() == "switch_block_statement_group"
                            && !ends_in(lang, &stmts, JUMPS),
                        stmts,
                        is_default,
                        labels: folded,
                        bind: None,
                    });
                }
                let subject = self.fold_opt(cond, ctx);
                Some(self.cases(cases, subject, true, ctx))
            }
            "expression_switch_statement" | "type_switch_statement" | "select_statement" => {
                let is_case = |t: &str| t.ends_with("_case");
                let cs: Vec<Node> = nm(n).into_iter().filter(|c| is_case(c.kind())).collect();
                for h in nm(n) {
                    if !is_case(h.kind()) {
                        self.walk(h, ctx);
                    }
                }
                let expr_switch = n.kind() == "expression_switch_statement";
                let value = if expr_switch { f("value") } else { None };
                let mut cases = Vec::new();
                for c in cs {
                    let mut label_nodes = kids(c, "value");
                    label_nodes.extend(kids(c, "type"));
                    label_nodes.extend(kids(c, "communication"));
                    let stmts: Vec<Node> = nm(c)
                        .into_iter()
                        .filter(|x| !label_nodes.iter().any(|l| l.id() == x.id()))
                        .collect();
                    let exprs: Vec<Node> = label_nodes
                        .iter()
                        .flat_map(|l| {
                            if l.kind() == "expression_list" {
                                nm(*l)
                            } else {
                                vec![*l]
                            }
                        })
                        .collect();
                    let labels = if expr_switch {
                        exprs.iter().map(|e| self.fold(Some(*e), ctx)).collect()
                    } else {
                        exprs.iter().map(|_| None).collect()
                    };
                    cases.push(Case {
                        falls: ends_in(lang, &stmts, &["fallthrough_statement"]),
                        stmts,
                        is_default: c.kind() == "default_case",
                        labels,
                        bind: None,
                    });
                }
                let subject = self.fold_opt(value, ctx);
                Some(self.cases(cases, subject, value.is_some() || !expr_switch, ctx))
            }
            "match_statement" => {
                let subject = f("subject");
                self.walk_opt(subject, ctx);
                let cases = named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "case_clause")
                    .map(|c| Case {
                        stmts: c.field("consequence").into_iter().collect(),
                        is_default: re!(r"^case\s+_\s*:").test(&c.text()),
                        labels: vec![None],
                        falls: false,
                        bind: None,
                    })
                    .collect();
                Some(self.cases(cases, None, true, ctx))
            }
            "match_expression" => {
                let value = f("value");
                if lang == "scala" {
                    self.walk_opt(value, ctx);
                    let t = match value {
                        Some(v) => self.value(v, ctx),
                        None => clean(),
                    };
                    let mut cases = Vec::new();
                    for c in named(f("body"))
                        .into_iter()
                        .filter(|c| c.kind() == "case_clause")
                    {
                        let pattern = c.field("pattern");
                        let lit = match pattern {
                            Some(p) if !re!(r"pattern$|^identifier$|^wildcard$").test(p.kind()) => {
                                self.fold(Some(p), ctx)
                            }
                            _ => None,
                        };
                        let is_default = pattern.is_some_and(|p| {
                            p.kind() == "wildcard"
                                || (p.kind() == "identifier" && c.field("guard").is_none())
                        });
                        cases.push(Case {
                            stmts: kids(c, "body"),
                            is_default,
                            labels: vec![lit],
                            falls: false,
                            bind: pattern.map(|p| (p, t.clone())),
                        });
                    }
                    let subject = self.fold_opt(value, ctx);
                    return Some(self.cases(cases, subject, true, ctx));
                }
                // Rust: an arm's pattern binds parts of the matched value
                self.walk_opt(value, ctx);
                let t = match value {
                    Some(v) => self.value(v, ctx),
                    None => clean(),
                };
                let mut cases = Vec::new();
                for arm in named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "match_arm")
                {
                    let pattern = arm.field("pattern");
                    let body = arm.field("value");
                    let lit = named(pattern).first().copied();
                    let plain =
                        pattern.is_some_and(|p| nm(p).len() == 1 && p.field("condition").is_none());
                    let label = match lit {
                        Some(l) if plain => self.fold(Some(l), ctx),
                        _ => None,
                    };
                    cases.push(Case {
                        stmts: body.into_iter().collect(),
                        is_default: pattern.is_some_and(|p| p.text() == "_"),
                        labels: vec![label],
                        falls: false,
                        bind: pattern.map(|p| (p, t.clone())),
                    });
                }
                let subject = self.fold_opt(value, ctx);
                Some(self.cases(cases, subject, true, ctx))
            }
            "when_expression" => {
                let subject = nm(n).into_iter().find(|c| c.kind() == "when_subject");
                self.walk_opt(subject, ctx);
                let value = subject.and_then(|s| nm(s).last().copied());
                let mut cases = Vec::new();
                for e in nm(n).into_iter().filter(|c| c.kind() == "when_entry") {
                    let conds = e.fields("condition");
                    let labels = conds.iter().map(|c| self.fold(Some(*c), ctx)).collect();
                    cases.push(Case {
                        stmts: nm(e)
                            .into_iter()
                            .rfind(|c| !conds.contains(c))
                            .into_iter()
                            .collect(),
                        is_default: e.children().iter().any(|c| c.kind() == "else"),
                        labels,
                        falls: false,
                        bind: None,
                    });
                }
                let folded = self.fold_opt(value, ctx);
                Some(self.cases(cases, folded, subject.is_some(), ctx))
            }
            "case" => {
                let value = f("value");
                self.walk_opt(value, ctx);
                let mut cases = Vec::new();
                for c in nm(n)
                    .into_iter()
                    .filter(|c| c.kind() == "when" || c.kind() == "else")
                {
                    if c.kind() == "else" {
                        cases.push(Case {
                            stmts: nm(c),
                            is_default: true,
                            labels: vec![],
                            falls: false,
                            bind: None,
                        });
                        continue;
                    }
                    let labels = kids(c, "pattern")
                        .into_iter()
                        .map(|p| {
                            let inner = nm(p);
                            if inner.len() == 1 {
                                self.fold(Some(inner[0]), ctx)
                            } else {
                                None
                            }
                        })
                        .collect();
                    cases.push(Case {
                        stmts: c.field("body").into_iter().collect(),
                        is_default: false,
                        labels,
                        falls: false,
                        bind: None,
                    });
                }
                let subject = self.fold_opt(value, ctx);
                Some(self.cases(cases, subject, value.is_some(), ctx))
            }
            "for_statement" => {
                let body = f("body");
                if lang == "swift" {
                    let sbody = nm(n).into_iter().find(|c| c.kind() == "statements");
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            body: sbody,
                            each: Some((vec![f("item")], f("collection"))),
                            line,
                            ..Default::default()
                        },
                    ));
                }
                if lang == "dart" {
                    if let Some(name) = f("name") {
                        let iterated = kids(n, "value").last().copied();
                        return Some(self.run_loop(
                            ctx,
                            Loop {
                                body,
                                each: Some((vec![Some(name)], iterated)),
                                line,
                                ..Default::default()
                            },
                        ));
                    }
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            init: kids(n, "init"),
                            cond: f("condition"),
                            update: kids(n, "update"),
                            body,
                            ..Default::default()
                        },
                    ));
                }
                if lang == "c" || lang == "cpp" {
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            init: kids(n, "initializer"),
                            cond: f("condition"),
                            update: kids(n, "update"),
                            body,
                            ..Default::default()
                        },
                    ));
                }
                if lang == "java" || lang == "csharp" || lang == "php" {
                    let mut init = kids(n, "init");
                    init.extend(kids(n, "initializer"));
                    init.extend(kids(n, "initialize"));
                    let mut update = kids(n, "update");
                    update.extend(kids(n, "increment"));
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            init,
                            cond: f("condition"),
                            update,
                            body,
                            ..Default::default()
                        },
                    ));
                }
                if lang == "go" {
                    let head = nm(n).into_iter().find(|c| !same(Some(*c), body));
                    if let Some(h) = head.filter(|h| h.kind() == "for_clause") {
                        let init: Vec<Node> = ["initializer", "condition"]
                            .iter()
                            .filter_map(|x| h.field(x))
                            .collect();
                        let update: Vec<Node> = h.field("update").into_iter().collect();
                        return Some(self.run_loop(
                            ctx,
                            Loop {
                                init,
                                update,
                                body,
                                ..Default::default()
                            },
                        ));
                    }
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            init: head.into_iter().collect(),
                            body,
                            ..Default::default()
                        },
                    ));
                }
                if lang == "kotlin" {
                    let all = nm(n);
                    let kbody = f("body").or_else(|| all.last().copied());
                    let target = all.iter().copied().find(|c| {
                        c.kind() == "variable_declaration"
                            || c.kind() == "multi_variable_declaration"
                    });
                    let iterated = all.iter().copied().find(|c| {
                        !same(Some(*c), target)
                            && !same(Some(*c), kbody)
                            && c.kind() != "annotation"
                    });
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            body: kbody,
                            each: Some((vec![target], iterated)),
                            line,
                            ..Default::default()
                        },
                    ));
                }
                // Python
                Some(self.run_loop(
                    ctx,
                    Loop {
                        body,
                        each: Some((vec![f("left")], f("right"))),
                        els: f("alternative"),
                        line,
                        ..Default::default()
                    },
                ))
            }
            "enhanced_for_statement" => Some(self.run_loop(
                ctx,
                Loop {
                    body: f("body"),
                    each: Some((vec![f("name")], f("value"))),
                    line,
                    ..Default::default()
                },
            )),
            "foreach_statement" => {
                let body = f("body");
                if lang == "csharp" {
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            body,
                            each: Some((vec![f("left")], f("right"))),
                            line,
                            ..Default::default()
                        },
                    ));
                }
                let rest: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| !same(Some(*c), body))
                    .collect();
                let iterated = rest.first().copied();
                let targets = rest.iter().skip(1).map(|t| Some(*t)).collect();
                Some(self.run_loop(
                    ctx,
                    Loop {
                        body,
                        each: Some((targets, iterated)),
                        line,
                        ..Default::default()
                    },
                ))
            }
            "for_expression" => {
                if lang == "scala" {
                    // for (x <- xs; y = f(x) if g(y)): each generator binds, each guard is read
                    for e in named(f("enumerators"))
                        .into_iter()
                        .filter(|x| x.kind() == "enumerator")
                    {
                        let parts = nm(e);
                        match (parts.first().copied(), parts.get(1).copied()) {
                            (Some(target), Some(value)) if sl::is_generator(e) => {
                                self.walk(value, ctx);
                                let t = self.eval(value, ctx);
                                self.assign(Some(target), &val(t), false, line, ctx);
                            }
                            _ => {
                                for c in parts {
                                    self.walk(c, ctx);
                                }
                            }
                        }
                    }
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            body: f("body"),
                            ..Default::default()
                        },
                    ));
                }
                Some(self.run_loop(
                    ctx,
                    Loop {
                        body: f("body"),
                        each: Some((vec![f("pattern")], f("value"))),
                        line,
                        ..Default::default()
                    },
                ))
            }
            "for_range_loop" => {
                let targets = sl::c_names(f("declarator")).into_iter().map(Some).collect();
                Some(self.run_loop(
                    ctx,
                    Loop {
                        body: f("body"),
                        each: Some((targets, f("right"))),
                        line,
                        ..Default::default()
                    },
                ))
            }
            "for" => Some(self.run_loop(
                ctx,
                Loop {
                    body: f("body"),
                    each: Some((vec![f("pattern")], f("value"))),
                    line,
                    ..Default::default()
                },
            )),
            "while_statement" | "while_expression" | "while" | "while_modifier" => {
                if lang == "swift" {
                    let sbody = nm(n).into_iter().find(|c| c.kind() == "statements");
                    let conds: Vec<Node> = nm(n)
                        .into_iter()
                        .filter(|c| {
                            !same(Some(*c), sbody)
                                && c.kind() != "value_binding_pattern"
                                && c.kind() != "simple_identifier"
                        })
                        .collect();
                    self.swift_binds(n, ctx);
                    let cond = if conds.len() == 1 && kids(n, "bound_identifier").is_empty() {
                        Some(conds[0])
                    } else {
                        None
                    };
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            cond,
                            body: sbody,
                            ..Default::default()
                        },
                    ));
                }
                if lang == "kotlin" {
                    let cond = f("condition");
                    let kbody = nm(n).into_iter().rfind(|c| !same(Some(*c), cond));
                    return Some(self.run_loop(
                        ctx,
                        Loop {
                            cond,
                            body: kbody,
                            ..Default::default()
                        },
                    ));
                }
                Some(self.run_loop(
                    ctx,
                    Loop {
                        cond: f("condition"),
                        body: f("body"),
                        els: if lang == "python" {
                            f("alternative")
                        } else {
                            None
                        },
                        ..Default::default()
                    },
                ))
            }
            "until" | "until_modifier" => Some(self.run_loop(
                ctx,
                Loop {
                    cond: f("condition"),
                    negated: true,
                    body: f("body"),
                    ..Default::default()
                },
            )),
            "loop_expression" => Some(self.run_loop(
                ctx,
                Loop {
                    body: f("body"),
                    ..Default::default()
                },
            )),
            "do_statement" => {
                if lang == "swift" {
                    let handlers = nm(n)
                        .into_iter()
                        .filter(|c| c.kind() == "catch_block")
                        .map(|c| {
                            nm(c)
                                .into_iter()
                                .filter(|x| x.kind() == "statements")
                                .collect()
                        })
                        .collect();
                    let body: Vec<Node> = nm(n)
                        .into_iter()
                        .filter(|c| c.kind() == "statements")
                        .collect();
                    return Some(self.attempt(ctx, &body, handlers, None, None));
                }
                Some(self.run_loop(
                    ctx,
                    Loop {
                        cond: f("condition"),
                        do_while: true,
                        body: f("body"),
                        ..Default::default()
                    },
                ))
            }
            "repeat_while_statement" => Some(self.run_loop(
                ctx,
                Loop {
                    cond: f("condition"),
                    do_while: true,
                    body: nm(n).into_iter().find(|c| c.kind() == "statements"),
                    ..Default::default()
                },
            )),
            "do_while_expression" => Some(self.run_loop(
                ctx,
                Loop {
                    cond: f("condition"),
                    do_while: true,
                    body: f("body"),
                    ..Default::default()
                },
            )),
            "do_while_statement" => {
                let cond = f("condition");
                let kbody = nm(n).into_iter().find(|c| !same(Some(*c), cond));
                Some(self.run_loop(
                    ctx,
                    Loop {
                        cond,
                        do_while: true,
                        body: kbody,
                        ..Default::default()
                    },
                ))
            }
            "try_statement" | "try_with_resources_statement" => {
                self.walk_opt(f("resources"), ctx);
                let mut handlers: Vec<Vec<Node>> = Vec::new();
                let mut or_else: Option<Vec<Node>> = None;
                let mut fin: Option<Vec<Node>> = None;
                let body = f("body");
                for c in nm(n) {
                    // a Dart handler is the block after its on and catch clauses
                    if lang == "dart" {
                        if c.kind() == "block" && !same(Some(c), body) {
                            handlers.push(vec![c]);
                        }
                    } else if matches!(
                        c.kind(),
                        "catch_clause" | "except_clause" | "except_group_clause"
                    ) {
                        let block = c
                            .field("body")
                            .or_else(|| nm(c).into_iter().find(|x| x.kind() == "block"));
                        handlers.push(block.into_iter().collect());
                    }
                    if c.kind() == "else_clause" {
                        or_else = Some(kids(c, "body"));
                    } else if c.kind() == "finally_clause" {
                        fin = Some(
                            c.field("body")
                                .or_else(|| nm(c).into_iter().find(|x| x.kind() == "block"))
                                .into_iter()
                                .collect(),
                        );
                    }
                }
                let body_nodes = kids(n, "body");
                Some(self.attempt(ctx, &body_nodes, handlers, or_else, fin))
            }
            "try_expression" => {
                if lang == "scala" {
                    let catches = nm(n).into_iter().find(|c| c.kind() == "catch_clause");
                    let handlers = named(catches.and_then(|c| nm(c).first().copied()))
                        .into_iter()
                        .filter(|c| c.kind() == "case_clause")
                        .map(|c| kids(c, "body"))
                        .collect();
                    let fin = nm(n)
                        .into_iter()
                        .find(|c| c.kind() == "finally_clause")
                        .map(nm);
                    let body = kids(n, "body");
                    return Some(self.attempt(ctx, &body, handlers, None, fin));
                }
                if lang != "kotlin" {
                    return None;
                }
                let mut handlers: Vec<Vec<Node>> = Vec::new();
                let mut fin: Option<Vec<Node>> = None;
                for c in nm(n) {
                    if c.kind() == "catch_block" {
                        handlers.push(nm(c).into_iter().filter(|x| x.kind() == "block").collect());
                    } else if c.kind() == "finally_block" {
                        fin = Some(nm(c).into_iter().filter(|x| x.kind() == "block").collect());
                    }
                }
                let body: Vec<Node> = nm(n).into_iter().filter(|c| c.kind() == "block").collect();
                Some(self.attempt(ctx, &body, handlers, None, fin))
            }
            "begin" | "body_statement" => {
                if lang != "ruby" {
                    return None;
                }
                let all = nm(n);
                if !all
                    .iter()
                    .any(|c| c.kind() == "rescue" || c.kind() == "ensure")
                {
                    return None;
                }
                let handlers = all
                    .iter()
                    .filter(|c| c.kind() == "rescue")
                    .map(|c| kids(*c, "body"))
                    .collect();
                let or_else = all.iter().find(|c| c.kind() == "else").map(|c| nm(*c));
                let fin = all.iter().find(|c| c.kind() == "ensure").map(|c| nm(*c));
                let body: Vec<Node> = all
                    .iter()
                    .copied()
                    .filter(|c| !matches!(c.kind(), "rescue" | "else" | "ensure"))
                    .collect();
                Some(self.attempt(ctx, &body, handlers, or_else, fin))
            }
            _ => None,
        }
    }

    /// A loop: the header once, then the body (and the update and condition) twice from the state before it; the loop
    /// may also run no iteration. each: a for-each loop whose targets take the taint of the iterated value.
    fn run_loop<'t>(&mut self, ctx: &mut Ctx<'t>, l: Loop<'t>) -> bool {
        for h in &l.init {
            self.walk(*h, ctx);
        }
        if let Some((targets, iterated)) = &l.each {
            self.walk_opt(*iterated, ctx);
            let t = match iterated {
                Some(i) => self.eval(*i, ctx),
                None => empty(),
            };
            let v = val(t);
            for target in targets {
                self.assign(*target, &v, false, l.line, ctx);
            }
        }
        let cond = l.cond;
        if let Some(c) = cond.filter(|_| !l.do_while) {
            self.walk(c, ctx);
        }
        let pre = snapshot(ctx);
        let mut outs: Vec<Option<State>> = vec![Some(pre.clone())];
        let skip = cond.is_some()
            && !l.do_while
            && !l.negated
            && decided(self.fold(cond, ctx).as_ref(), ctx.lang) == Some(false);
        if !skip {
            let mut cur = pre.clone();
            for _ in 0..2 {
                let body = l.body;
                let update = l.update.clone();
                let out = self.branch(&cur, ctx, |me, ctx| {
                    (body.is_none_or(|b| me.walk(b, ctx)))
                        && me.walk_all(&update, ctx)
                        && cond.is_none_or(|c| me.walk(c, ctx))
                });
                let Some(out) = out else { break };
                outs.push(Some(out.clone()));
                cur = out;
            }
        }
        self.merge(&outs, &pre, ctx);
        match l.els {
            Some(e) => self.walk(e, ctx),
            None => true,
        }
    }

    /// try/catch/else/finally: a handler may start anywhere in the body; else runs after a body that completes.
    fn attempt<'t>(
        &mut self,
        ctx: &mut Ctx<'t>,
        body: &[Node<'t>],
        handlers: Vec<Vec<Node<'t>>>,
        or_else: Option<Vec<Node<'t>>>,
        fin: Option<Vec<Node<'t>>>,
    ) -> bool {
        let pre = snapshot(ctx);
        let ok = self.walk_all(body, ctx);
        let after = snapshot(ctx);
        let handler_start = join(&[pre, after.clone()]);
        let mut outs: Vec<Option<State>> = Vec::new();
        for h in &handlers {
            outs.push(self.branch(&handler_start, ctx, |me, ctx| me.walk_all(h, ctx)));
        }
        let mut done: Option<State> = if ok { Some(after) } else { None };
        if let (Some(e), Some(d)) = (&or_else, done.clone()) {
            done = self.branch(&d, ctx, |me, ctx| me.walk_all(e, ctx));
        }
        let mut all = vec![done];
        all.extend(outs);
        let live = self.merge(&all, &handler_start, ctx);
        let fin_ok = match &fin {
            Some(f) => self.walk_all(f, ctx),
            None => true,
        };
        live && fin_ok
    }

    /// if / else if / else: each clause whose condition may hold runs on a copy of the state before it.
    fn choose<'t>(
        &mut self,
        clauses: &[(Option<Node<'t>>, Option<Node<'t>>)],
        els: Option<Node<'t>>,
        ctx: &mut Ctx<'t>,
    ) -> bool {
        let mut outs: Vec<Option<State>> = Vec::new();
        let mut taken = false;
        for (cond, body) in clauses {
            self.walk_opt(*cond, ctx);
            let d = decided(self.fold_opt(*cond, ctx).as_ref(), ctx.lang);
            if d == Some(false) {
                continue;
            }
            let before = snapshot(ctx);
            let body = *body;
            outs.push(self.branch(&before, ctx, |me, ctx| body.is_none_or(|b| me.walk(b, ctx))));
            restore(ctx, &before);
            if d == Some(true) {
                taken = true;
                break;
            }
        }
        let pre = snapshot(ctx);
        if !taken {
            match els {
                Some(e) => {
                    let out = self.branch(&pre, ctx, |me, ctx| me.walk(e, ctx));
                    outs.push(out);
                }
                None => outs.push(Some(pre.clone())),
            }
        }
        self.merge(&outs, &pre, ctx)
    }

    /// switch and match: the cases the subject's constant values may select (all when it is unknown), each from the
    /// state before the switch and through the cases it falls into; the default, or no case, when a value matches none.
    fn cases<'t>(
        &mut self,
        cases: Vec<Case<'t>>,
        subject: Option<Values>,
        has_subject: bool,
        ctx: &mut Ctx<'t>,
    ) -> bool {
        let lang = ctx.lang;
        let pre = snapshot(ctx);
        let includes = |vs: &Values, x: &Prim| vs.iter().any(|v| same_value_zero(v, x));
        let mut possible: Vec<bool> = Vec::new();
        let mut decided_true = false;
        for c in &cases {
            if c.is_default {
                possible.push(false);
                continue;
            }
            if !has_subject {
                // a Go switch without a value: the first case whose condition holds
                let ds: Vec<Option<bool>> =
                    c.labels.iter().map(|l| decided(l.as_ref(), lang)).collect();
                possible.push(!decided_true && ds.iter().any(|d| *d != Some(false)));
                if ds.contains(&Some(true)) {
                    decided_true = true;
                }
            } else {
                possible.push(
                    subject.is_none()
                        || c.labels.iter().any(|l| {
                            l.as_ref().is_none_or(|l| {
                                l.iter().any(|x| includes(subject.as_ref().unwrap(), x))
                            })
                        }),
                );
            }
        }
        let mut unmatched = true;
        if !has_subject {
            unmatched = !decided_true;
        } else if let Some(s) = &subject
            && cases
                .iter()
                .all(|c| c.is_default || c.labels.iter().all(|l| l.is_some()))
        {
            unmatched = s.iter().any(|x| {
                !cases.iter().any(|c| {
                    !c.is_default && c.labels.iter().any(|l| includes(l.as_ref().unwrap(), x))
                })
            });
        }
        let d = cases.iter().position(|c| c.is_default);
        if let Some(d) = d {
            possible[d] = unmatched;
        }
        let mut outs: Vec<Option<State>> = if d.is_none() && unmatched {
            vec![Some(pre.clone())]
        } else {
            vec![]
        };
        for i in 0..cases.len() {
            if !possible[i] {
                continue;
            }
            let cases_ref = &cases;
            let out = self.branch(&pre, ctx, |me, ctx| {
                if let Some((pattern, taint)) = &cases_ref[i].bind {
                    me.assign(Some(*pattern), taint, false, line_of(*pattern), ctx);
                }
                for c in &cases_ref[i..] {
                    if !me.walk_all(&c.stmts, ctx) {
                        return false;
                    }
                    if !c.falls {
                        break;
                    }
                }
                true
            });
            outs.push(out);
        }
        self.merge(&outs, &pre, ctx)
    }

    // ---------------------------------------------------------------- sinks

    /// The argument vector of a process call: the elements of one array or list argument, or the arguments from
    /// argv.from on when they spread; None when the call takes a command string.
    fn vector<'t>(
        &mut self,
        args: &[Node<'t>],
        argv: Argv,
        ctx: &mut Ctx<'t>,
    ) -> Option<Vec<Item>> {
        let rest: &[Node<'t>] = args.get(argv.from..).unwrap_or(&[]);
        if rest.len() == 1 {
            let a = rest[0];
            if let Some(known) = self.items(a, ctx) {
                return Some(known);
            }
            if let Some(Shape::Seq(items)) = self.shape_of(a, ctx) {
                return Some(items);
            }
            if !argv.spread {
                return None;
            }
        }
        let mut out = Vec::new();
        for (i, a) in rest.iter().enumerate() {
            // Dart Process.run('sh', ['-c', cmd]): a list after the program continues the vector
            if i > 0 && a.kind() != "variadic_argument" {
                let known = self.items(*a, ctx);
                let els = match known {
                    Some(k) => Some(k),
                    None => match self.shape_of(*a, ctx) {
                        Some(Shape::Seq(items)) => Some(items),
                        _ => None,
                    },
                };
                if let Some(els) = els {
                    out.extend(els);
                    continue;
                }
            }
            if a.kind() != "variadic_argument" {
                out.push(self.item(*a, ctx));
                continue;
            }
            let inner = nm(*a).first().copied();
            let known = match inner {
                Some(x) => self.items(x, ctx),
                None => None,
            };
            match known {
                Some(k) => out.extend(k),
                None => {
                    let taint = match inner {
                        Some(x) => self.eval(x, ctx),
                        None => empty(),
                    };
                    out.push(Item {
                        taint,
                        values: None,
                        spread: true,
                    });
                }
            }
        }
        Some(out)
    }

    fn call_sinks<'t>(&mut self, call: Node<'t>, ctx: &mut Ctx<'t>) {
        let (info, _) = self.call_info(call, ctx);
        let positional = sl::call_parts(ctx.lang, call).positional;
        let text = call.text();
        let cfg: &'c CompiledTaint = self.cfg;
        for s in &cfg.sinks {
            if s.property.is_some()
                || s.jsx_attribute.is_some()
                || !applies(&s.m, ctx.lang)
                || !matches_call(&s.m, &info)
            {
                continue;
            }
            if s.when.as_ref().is_some_and(|w| !w.test(&text))
                || s.unless.as_ref().is_some_and(|u| u.test(&text))
            {
                continue;
            }
            let mut picked: Vec<usize> = match &s.args {
                None => (0..positional.len()).collect(),
                Some(a) => a.clone(),
            };
            if let Some(argv) = s.argv {
                match self.vector(&positional, argv, ctx) {
                    None => picked.push(argv.from),
                    Some(vec) => {
                        if let Some(it) = injected(&vec, &s.rule) {
                            let trace = it.taint.get(&s.rule).unwrap().clone();
                            self.hit(&s.rule, trace, call, ctx);
                        }
                    }
                }
            }
            for i in picked {
                let Some(arg) = positional.get(i).copied() else {
                    continue;
                };
                if s.fixed_origin_safe && fixed_origin().test(&static_prefix(arg)) {
                    continue;
                }
                if let Some(trace) = self.eval(arg, ctx).get(&s.rule).cloned() {
                    self.hit(&s.rule, trace, call, ctx);
                }
            }
        }
    }

    fn hit(&mut self, rule: &str, trace: Rc<Trace>, call: Node, ctx: &Ctx) {
        let start_line = line_of(call);
        let mut frames = ctx.frames.clone();
        frames.push(Frame {
            file: ctx.file.clone(),
            fn_start: ctx.fn_start,
            at: start_line,
        });
        let hit = TaintHit {
            rule: rule.to_string(),
            trace: (*trace).clone(),
            sink: Sink {
                text: flat(&call.text()),
                file: ctx.file.clone(),
                start_line,
                end_line: call.end_pos().row + 1,
            },
            frames,
            source: "scope",
            confidence: ctx.confidence,
        };
        self.sums.record(&hit);
        self.hits.push(hit);
    }
}

enum Applied {
    Same,
    Unknown,
    Next(Shape),
}

/// The tainted element that makes an argument vector injectable: the program itself, or the command of a shell -c.
fn injected<'a>(vec: &'a [Item], rule: &str) -> Option<&'a Item> {
    let program = vec.first()?;
    if program.taint.contains_key(rule) || program.spread {
        return program.taint.contains_key(rule).then_some(program);
    }
    let shell = |v: &Prim, r: &JsRegexRef| matches!(v, Prim::Str(s) if r.test(s));
    let sh = re!(
        r"^(.*[\/\\])?(sh|bash|zsh|dash|ksh|csh|tcsh|fish|cmd|cmd\.exe|powershell|powershell\.exe|pwsh|pwsh\.exe)$",
        "i"
    );
    let flag_re = re!(r"^(-c|\/c|\/k|-command)$", "i");
    if !program
        .values
        .as_ref()
        .is_some_and(|vs| vs.iter().all(|v| shell(v, sh)))
    {
        return None;
    }
    let flag = vec.get(1)?;
    if flag.spread {
        return flag.taint.contains_key(rule).then_some(flag);
    }
    if !flag
        .values
        .as_ref()
        .is_some_and(|vs| vs.iter().all(|v| shell(v, flag_re)))
    {
        return None;
    }
    vec[2..].iter().find(|it| it.taint.contains_key(rule))
}

type JsRegexRef = skim_core::jsre::JsRegex;

/// Casts to a number: (int) $x, x as i64 leave nothing to inject.
fn is_numeric_cast(n: Node) -> bool {
    (n.kind() == "cast_expression" || n.kind() == "type_cast_expression")
        && re!(r"^(int|integer|float|double|bool|boolean|long|short|byte|decimal|[iu](8|16|32|64|128|size)|f32|f64)$", "i").test(js::trim(&n.field("type").map(|t| t.text()).unwrap_or_default()))
}

fn literal_inner(e: Option<Node>) -> Option<Node> {
    match e {
        Some(x) if x.kind() == "literal_element" => nm(x).first().copied(),
        other => other,
    }
}

fn starts_upper(t: &str) -> bool {
    t.starts_with(|c: char| c.is_ascii_uppercase())
}

fn is_op(n: Node, op: &str) -> bool {
    n.field("operator").is_some_and(|o| o.text() == op)
}

/// The object and the index of an element read: a[i], d[k], $a[0], arr[0] (None for slices).
fn element_parts(n: Node) -> Option<(Option<Node>, Option<Node>)> {
    // Swift a[i] (a call with brackets), Dart a[i] (an index selector after a)
    if n.kind() == "call_expression" && n.children().len() == 2 {
        let args = named(nm(n).get(1).copied())
            .into_iter()
            .find(|c| c.kind() == "value_arguments");
        if let Some(args) = args.filter(|a| a.children().first().is_some_and(|c| c.kind() == "[")) {
            let vs = nm(args);
            return if vs.len() == 1 {
                Some((
                    nm(n).first().copied(),
                    vs[0].field("value").or_else(|| nm(vs[0]).last().copied()),
                ))
            } else {
                None
            };
        }
    }
    if matches!(n.kind(), "index_expression" | "assignable_expression")
        && n.field("index").is_some()
        && n.field("object").is_some()
    {
        return Some((n.field("object"), n.field("index")));
    }
    match n.kind() {
        "array_access" => Some((n.field("array"), n.field("index"))),
        "subscript" => {
            let sub = n.field("subscript");
            if sub.is_some_and(|s| s.kind() == "slice") {
                None
            } else {
                Some((n.field("value"), sub))
            }
        }
        "index_expression" => {
            // Go: operand and index fields; Rust: unnamed
            if let Some(obj) = n.field("operand") {
                return Some((Some(obj), n.field("index")));
            }
            let k = nm(n);
            Some((k.first().copied(), k.get(1).copied()))
        }
        "element_reference" => {
            let obj = n.field("object");
            let idx: Vec<Node> = nm(n).into_iter().filter(|c| !same(Some(*c), obj)).collect();
            if idx.len() == 1 {
                Some((obj, Some(idx[0])))
            } else {
                None
            }
        }
        "subscript_expression" => {
            let k = nm(n);
            Some((k.first().copied(), k.get(1).copied()))
        }
        "element_access_expression" => {
            let args = named(n.field("subscript"));
            if args.len() == 1 {
                Some((n.field("expression"), nm(args[0]).first().copied()))
            } else {
                None
            }
        }
        "indexing_expression" => {
            let k = nm(n);
            let idx = named(k.get(1).copied());
            if idx.len() == 1 {
                Some((k.first().copied(), Some(idx[0])))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The values an if, match or when expression yields: the tail expression of each branch.
fn branch_values<'t>(lang: &str, n: Node<'t>) -> Option<Vec<Node<'t>>> {
    fn tail<'t>(lang: &str, b: Option<Node<'t>>) -> Vec<Node<'t>> {
        let Some(b) = b else { return vec![] };
        if b.kind() == "else_clause" {
            return tail(lang, nm(b).first().copied());
        }
        if matches!(
            b.kind(),
            "if_expression" | "match_expression" | "when_expression"
        ) {
            return branch_values(lang, b).unwrap_or_default();
        }
        if !sl::is_block(lang, b) && b.kind() != "block" {
            return vec![b];
        }
        let Some(last) = nm(b).last().copied() else {
            return vec![];
        };
        if lang == "rust" && last.kind() == "expression_statement" {
            return if js::trim(&last.text()).ends_with(';') {
                vec![]
            } else {
                tail(lang, nm(last).first().copied())
            };
        }
        tail(lang, Some(last))
    }
    match n.kind() {
        "if_expression" => Some(if lang == "kotlin" {
            let cond = n.field("condition");
            nm(n)
                .into_iter()
                .filter(|c| !same(Some(*c), cond))
                .flat_map(|c| tail(lang, Some(c)))
                .collect()
        } else {
            [n.field("consequence"), n.field("alternative")]
                .into_iter()
                .flat_map(|c| tail(lang, c))
                .collect()
        }),
        "match_expression" => Some(
            named(n.field("body"))
                .into_iter()
                .filter(|a| a.kind() == "match_arm")
                .flat_map(|a| tail(lang, a.field("value")))
                .collect(),
        ),
        "when_expression" => Some(
            nm(n)
                .into_iter()
                .filter(|e| e.kind() == "when_entry")
                .flat_map(|e| {
                    let conds = e.fields("condition");
                    nm(e)
                        .into_iter()
                        .rfind(|c| !conds.contains(c))
                        .into_iter()
                        .flat_map(|c| tail(lang, Some(c)))
                        .collect::<Vec<_>>()
                })
                .collect(),
        ),
        "switch_expression" => (lang == "csharp").then(|| {
            nm(n)
                .into_iter()
                .filter(|a| a.kind() == "switch_expression_arm")
                .filter_map(|a| nm(a).last().copied())
                .collect()
        }),
        _ => None,
    }
}

/// Names of the annotations, attributes and extractor types on a parameter that a framework fills from the request.
fn parameter_marks(lang: &str, p: Node, f: Node, index: usize) -> Vec<String> {
    let last = |t: &str| -> String {
        let t = re!(r"<[\s\S]*$").replace_first(t, "");
        let t = re!(r"\(.*$", "s").replace_first(&t, "");
        let parts = re!(r"::|\.|\\").split(&t);
        js::trim(&parts.last().cloned().flatten().unwrap_or_default()).to_string()
    };
    match lang {
        "java" => named(nm(p).into_iter().find(|c| c.kind() == "modifiers"))
            .into_iter()
            .map(|a| last(&a.field("name").map(|x| x.text()).unwrap_or_default()))
            .collect(),
        "scala" => nm(p)
            .into_iter()
            .filter(|c| c.kind() == "annotation")
            .map(|a| last(&a.field("name").map(|x| x.text()).unwrap_or_default()))
            .collect(),
        "c" | "cpp" => {
            // the command line: main's argv
            let name = sl::c_name(f.field("declarator"));
            if name.is_some_and(|n| n.text() == "main") && index == 1 {
                vec!["main.argv".into()]
            } else {
                vec![]
            }
        }
        "kotlin" => {
            // the annotations precede the parameter as a parameter_modifiers sibling
            let prev = p.prev_named_sibling();
            let mods = match prev {
                Some(x) if x.kind() == "parameter_modifiers" => nm(x),
                _ => named(
                    nm(p)
                        .into_iter()
                        .find(|c| c.kind() == "parameter_modifiers"),
                ),
            };
            mods.into_iter()
                .filter(|a| a.kind() == "annotation")
                .map(|a| last(&re!(r"^@").replace_first(&a.text(), "")))
                .collect()
        }
        "csharp" | "php" => nm(p)
            .into_iter()
            .filter(|c| c.kind() == "attribute_list")
            .flat_map(|l| l.descendants_of_type(&["attribute"]))
            .map(|a| {
                last(
                    &a.field("name")
                        .map(|x| x.text())
                        .or_else(|| nm(a).first().map(|x| x.text()))
                        .unwrap_or_default(),
                )
            })
            .collect(),
        "rust" => {
            let Some(t) = p.field("type") else {
                return vec![];
            };
            // web::Query<T>, axum::extract::Path<T>, Json<T>: the generic's base name
            let base = if t.kind() == "generic_type" {
                t.field("type")
            } else {
                None
            };
            base.map(|b| vec![last(&b.text())]).unwrap_or_default()
        }
        _ => vec![],
    }
}

fn shape_taint(s: &Shape) -> Taint {
    match s {
        Shape::Seq(items) => union(items.iter().map(|it| &it.taint)),
        Shape::Map(entries) => union(entries.iter().map(|(_, it)| &it.taint)),
    }
}

fn pick<'a>(shape: &'a Shape, key: &Prim, lang: &str) -> Option<&'a Item> {
    match shape {
        Shape::Map(entries) => map_get(entries, key),
        Shape::Seq(items) => {
            let Prim::Num(k) = key else { return None };
            if !k.is_finite() || k.fract() != 0.0 {
                return None;
            }
            let i = if *k < 0.0 && lang == "python" {
                items.len() as f64 + k
            } else {
                *k
            };
            if i < 0.0 { None } else { items.get(i as usize) }
        }
    }
}

/// The last statement of a run, through nested blocks, is one of types.
fn ends_in(lang: &str, stmts: &[Node], types: &[&str]) -> bool {
    let mut last = stmts.last().copied();
    while let Some(l) = last.filter(|l| {
        sl::is_block(lang, *l)
            || matches!(
                l.kind(),
                "block" | "statement_list" | "expression_statement"
            )
    }) {
        last = nm(l).last().copied();
    }
    last.is_some_and(|l| types.contains(&l.kind()))
}

fn join_item(a: &Item, b: &Item) -> Item {
    Item {
        taint: union([&a.taint, &b.taint]),
        values: join_values(a.values.as_ref(), b.values.as_ref()),
        spread: a.spread || b.spread,
    }
}

fn join_shape(a: Option<&Shape>, b: Option<&Shape>) -> Option<Shape> {
    match (a?, b?) {
        (Shape::Seq(x), Shape::Seq(y)) => (x.len() == y.len())
            .then(|| Shape::Seq(x.iter().zip(y).map(|(p, q)| join_item(p, q)).collect())),
        (Shape::Map(x), Shape::Map(y)) => {
            let mut entries: Vec<(Prim, Item)> = Vec::new();
            for (k, it) in x {
                let next = match map_get(y, k) {
                    Some(other) => join_item(it, other),
                    None => item(it.taint.clone(), None),
                };
                map_set(&mut entries, k.clone(), next);
            }
            for (k, it) in y {
                if map_get(x, k).is_none() {
                    map_set(&mut entries, k.clone(), item(it.taint.clone(), None));
                }
            }
            Some(Shape::Map(entries))
        }
        _ => None,
    }
}

/// The state where paths meet: any path's taint; constants, elements and aliases all paths agree on.
fn join(states: &[State]) -> State {
    if states.len() == 1 {
        return states[0].clone();
    }
    let first = &states[0];
    let rest = &states[1..];
    let branches: Vec<_> = states.iter().map(|s| s.env.borrow()).collect();
    let env = join_bindings(branches.iter().map(|b| b.iter()));
    let mut consts: IndexMap<String, Values> = IndexMap::new();
    for (k, v) in first.consts.borrow().iter() {
        let mut acc = Some(v.clone());
        for s in rest {
            acc = join_values(acc.as_ref(), s.consts.borrow().get(k));
        }
        if let Some(a) = acc {
            consts.insert(k.clone(), a);
        }
    }
    let mut shapes: IndexMap<String, Rc<Shape>> = IndexMap::new();
    for (k, v) in first.shapes.borrow().iter() {
        let mut acc: Option<Shape> = Some((**v).clone());
        for s in rest {
            acc = join_shape(acc.as_ref(), s.shapes.borrow().get(k).map(|x| &**x));
        }
        if let Some(a) = acc {
            shapes.insert(k.clone(), Rc::new(a));
        }
    }
    let mut origins: IndexMap<String, String> = IndexMap::new();
    for (k, v) in first.origins.borrow().iter() {
        if rest.iter().all(|s| s.origins.borrow().get(k) == Some(v)) {
            origins.insert(k.clone(), v.clone());
        }
    }
    let slf = first
        .slf
        .as_ref()
        .map(|_| join_opt(&states.iter().map(|s| s.slf.as_ref()).collect::<Vec<_>>()));
    State {
        slf,
        env: shared(env),
        consts: shared(consts),
        shapes: shared(shapes),
        origins: shared(origins),
    }
}

/// The constructor a class runs for a number of arguments: Java and C# by arity, Python __init__, PHP __construct, Ruby initialize.
fn constructor_of<'t>(lang: &str, cls: Node<'t>, arity: usize) -> Option<Node<'t>> {
    let members: Vec<Node> = named(cls.field("body"))
        .into_iter()
        .map(|m| {
            if m.kind() == "decorated_definition" {
                m.field("definition").unwrap_or(m)
            } else {
                m
            }
        })
        .collect();
    let name = |m: &Node| m.field("name").map(|x| x.text());
    let ctors: Vec<Node> = match lang {
        "java" | "csharp" => members
            .into_iter()
            .filter(|m| m.kind() == "constructor_declaration")
            .collect(),
        "python" => members
            .into_iter()
            .filter(|m| m.kind() == "function_definition" && name(m).as_deref() == Some("__init__"))
            .collect(),
        "php" => members
            .into_iter()
            .filter(|m| {
                m.kind() == "method_declaration" && name(m).as_deref() == Some("__construct")
            })
            .collect(),
        "ruby" => members
            .into_iter()
            .filter(|m| m.kind() == "method" && name(m).as_deref() == Some("initialize"))
            .collect(),
        _ => return None,
    };
    if ctors.len() <= 1 {
        return ctors.first().copied();
    }
    ctors
        .into_iter()
        .find(|c| sl::parameter_nodes(lang, *c).len() == arity)
}

/// The Akka HTTP directive call a lambda is the block argument of: parameter("q") { q => ... }.
fn directive_of(lambda: Node) -> Option<Node> {
    let block = lambda.parent().filter(|b| b.kind() == "block")?;
    let call = block.parent().filter(|c| c.kind() == "call_expression")?;
    if call
        .field("arguments")
        .is_some_and(|a| a.id() == block.id())
    {
        call.field("function")
    } else {
        None
    }
}

/// Leading static text of a string argument (quotes and f/r prefixes removed), "" when it starts dynamically.
fn static_prefix(n: Node) -> String {
    match re!(r#"^[a-zA-Z]{0,2}(["'`])(.*)$"#, "s").exec(&n.text()) {
        Some(m) => {
            let rest = m.get(2).unwrap_or_default();
            rest.split(['{', '"', '\'', '`'])
                .next()
                .unwrap_or_default()
                .to_string()
        }
        None => String::new(),
    }
}
