//! Taint analysis of TS/JS functions on the compiler's AST and checker (src/slice/taint-ts.ts): values flow through
//! declarations, assignments, templates, concatenation and calls; project callees are analyzed with the taint of
//! their arguments bound to their parameters (memoized per callee and argument taint), so a source in a handler
//! reaches a sink in a helper. Unknown external calls propagate the taint of their arguments and receiver.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tsrs_ast::{self as ast, Kind, Node, SourceFile, Symbol, SymbolFlags};
use tsrs_compiler::Checker;
use tsrs_core::P;

use super::stmt::flat as flat_max;
use super::taint_model::*;
use crate::extract::modules::{imported_package, package_of_declaration};
use crate::extract::program::Project;
use crate::extract::util::{
    children, decorators, end, expression, initializer, line_of, parent, skip_cast, start, text_of,
};

type N = P<Node>;

/// Call depth below a root function; deeper callees are treated as opaque propagators.
const MAX_DEPTH: usize = 6;
/// Provenance of TS/JS hits: the compiler's checker.
pub const TYPE_TAINT_CONFIDENCE: f64 = 0.9;

/// What a branch can change and a join merges: the variables, the receiver and the pinned chains.
#[derive(Clone)]
struct State {
    env: HashMap<P<Symbol>, Val>,
    slf: Val,
    pinned: HashSet<String>,
}

struct Ctx {
    func: N,
    file: String,
    fn_start: usize,
    env: HashMap<P<Symbol>, Val>,
    /// The receiver: what its properties hold, written through this.x.
    slf: Val,
    frames: Vec<Frame>,
    ret: Val,
    /// Access chains an equality check holds to a constant here (ctx.headers.host === "a.com"): clean to read.
    pinned: HashSet<String>,
    /// States at the break statements of the innermost loop or switch, joined after it.
    breaks: Option<Vec<State>>,
    /// States at the continue statements of the innermost loop, joined after it.
    continues: Option<Vec<State>>,
    /// Callback method calls evaluated here, by receiver value: walking a call and then taking its value runs its callbacks once.
    callback_runs: HashMap<N, (String, Val)>,
}

/// What a run of a function yields: its return value, and its receiver afterwards (a constructor's new object).
#[derive(Clone)]
struct Run {
    ret: Val,
    slf: Val,
}

/// A memoized run, and whether the depth limit cut it (or a run it reused) short when it ran at depth.
struct Memo {
    run: Run,
    depth: usize,
    truncated: bool,
}

#[derive(Clone, Copy)]
enum Root {
    Id(N),
    This,
}

/// A property path from a variable or this: o.a.b, this.x, o["k"]; None for computed keys and call results.
struct Access {
    root: Root,
    path: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Cb {
    Ret,
    Recv,
    Item,
    None,
    Reduce,
    Then,
    Catch,
}

/// Array and promise methods that call their function arguments: map, flatMap and then yield what the callback
/// returns, reduce its accumulator, filter its receiver, find an element, catch the receiver or what its callback
/// returns, forEach, some and every nothing tainted.
fn callback_method(name: &str) -> Option<Cb> {
    Some(match name {
        "map" | "flatMap" => Cb::Ret,
        "forEach" | "some" | "every" => Cb::None,
        "filter" => Cb::Recv,
        "find" => Cb::Item,
        "reduce" | "reduceRight" => Cb::Reduce,
        "then" => Cb::Then,
        "catch" => Cb::Catch,
        _ => return None,
    })
}

/// The setup of the arm of an if where its check holds.
enum Setup {
    Pin(N),
    Guards(Vec<(P<Symbol>, Vec<String>)>),
}

pub fn has_body(n: N) -> bool {
    ast::is_function_like(n) && n.body().is_some()
}

fn is_wrapper(k: Kind) -> bool {
    matches!(
        k,
        Kind::ParenthesizedExpression
            | Kind::NonNullExpression
            | Kind::AsExpression
            | Kind::SatisfiesExpression
            | Kind::TypeAssertionExpression
            | Kind::AwaitExpression
    )
}

fn inner(e: N) -> N {
    skip_cast(e.expression().expect("wrapped expression"))
}

fn unwrap(e: N) -> N {
    let mut x = skip_cast(e);
    while is_wrapper(x.kind()) {
        x = inner(x);
    }
    x
}

fn string_like(n: N) -> bool {
    matches!(
        n.kind(),
        Kind::StringLiteral | Kind::NoSubstitutionTemplateLiteral
    )
}

fn call_args(call: N) -> Vec<N> {
    call.arguments().iter().map(|a| skip_cast(*a)).collect()
}

/// "req.query.id" for req?.query["id"], "c.req.query" for c.req.query("x"), None for other expressions.
fn chain_of(e: N) -> Option<String> {
    let x = unwrap(e);
    match x.kind() {
        Kind::Identifier => Some(x.text().to_string()),
        Kind::ThisKeyword => Some("this".into()),
        Kind::PropertyAccessExpression => {
            let p = x.as_property_access_expression();
            chain_of(p.expression).map(|b| format!("{b}.{}", p.name.text()))
        }
        Kind::ElementAccessExpression => {
            let a = x.as_element_access_expression();
            let base = chain_of(a.expression)?;
            let arg = skip_cast(a.argument_expression);
            Some(if string_like(arg) {
                format!("{base}.{}", arg.text())
            } else {
                base
            })
        }
        // a method call keeps its chain (c.req.query("x")); the result of calling a plain function (request(port)) is a new value
        Kind::CallExpression => {
            let callee = skip_cast(x.expression().expect("callee"));
            if unwrap(callee).kind() == Kind::Identifier {
                None
            } else {
                chain_of(callee)
            }
        }
        _ => None,
    }
}

fn access_of(e: N) -> Option<Access> {
    let x = unwrap(e);
    match x.kind() {
        Kind::Identifier => {
            return Some(Access {
                root: Root::Id(x),
                path: vec![],
            });
        }
        Kind::ThisKeyword => {
            return Some(Access {
                root: Root::This,
                path: vec![],
            });
        }
        _ => {}
    }
    let name = match x.kind() {
        Kind::PropertyAccessExpression => x.as_property_access_expression().name.text().to_string(),
        Kind::ElementAccessExpression
            if string_like(skip_cast(
                x.as_element_access_expression().argument_expression,
            )) =>
        {
            skip_cast(x.as_element_access_expression().argument_expression)
                .text()
                .to_string()
        }
        _ => return None,
    };
    let mut base = access_of(skip_cast(x.expression().expect("object")))?;
    base.path.push(name);
    Some(base)
}

fn root_identifier(e: N) -> Option<N> {
    let x = unwrap(e);
    match x.kind() {
        Kind::Identifier => Some(x),
        Kind::PropertyAccessExpression | Kind::ElementAccessExpression | Kind::CallExpression => {
            root_identifier(skip_cast(x.expression().expect("object")))
        }
        _ => None,
    }
}

/// Whether a statement always leaves the code after it: return, throw, break or continue (a break's state is kept by its loop or switch).
fn exits(s: N) -> bool {
    match s.kind() {
        Kind::ReturnStatement
        | Kind::ThrowStatement
        | Kind::BreakStatement
        | Kind::ContinueStatement => true,
        Kind::Block => s.statements().last().is_some_and(|l| exits(*l)),
        _ => false,
    }
}

/// The pattern-only source an access chain is (req.query.id); call sources are matched on the call.
fn chain_source<'c>(cfg: &'c CompiledTaint, chain: &str, lang: &str) -> Option<&'c SourceMatcher> {
    cfg.sources.iter().find(|s| {
        s.m.module.is_none()
            && s.m.member.is_none()
            && applies(&s.m, lang)
            && s.m.pattern.as_ref().is_some_and(|p| p.test(chain))
    })
}

/// The source a call is: a module or member matcher first, then a pattern over its chain.
fn call_source<'c>(
    cfg: &'c CompiledTaint,
    info: &CallInfo,
    lang: &str,
) -> Option<&'c SourceMatcher> {
    cfg.sources
        .iter()
        .find(|s| {
            applies(&s.m, lang)
                && (s.m.module.is_some() || s.m.member.is_some())
                && matches_call(&s.m, info)
        })
        .or_else(|| {
            cfg.sources.iter().find(|s| {
                applies(&s.m, lang) && s.m.pattern.as_ref().is_some_and(|p| p.test(&info.chain))
            })
        })
}

/// The decorator source of a parameter (NestJS @Body()).
fn param_source<'c>(cfg: &'c CompiledTaint, p: N, lang: &str) -> Option<&'c [String]> {
    for d in decorators(p) {
        let e = skip_cast(d.expression().expect("decorator expression"));
        let callee = if e.kind() == Kind::CallExpression {
            skip_cast(e.expression().expect("callee"))
        } else {
            e
        };
        let name = match callee.kind() {
            Kind::Identifier => callee.text(),
            Kind::PropertyAccessExpression => callee.as_property_access_expression().name.text(),
            _ => "",
        };
        if let Some(m) = cfg
            .param_sources
            .iter()
            .find(|s| s.languages.contains(&lang) && s.decorator.test(name))
        {
            return Some(&m.rules);
        }
    }
    None
}

fn language_of_file(file: &str) -> &'static str {
    if crate::re!(r"\.[cm]?jsx?$").test(file) {
        "javascript"
    } else {
        "typescript"
    }
}

fn call_chain(call: N) -> (String, String) {
    let chain = chain_of(skip_cast(call.expression().expect("callee"))).unwrap_or_default();
    let member = match chain.rfind('.') {
        Some(i) => chain[i + 1..].to_string(),
        None => chain.clone(),
    };
    (chain, member)
}

fn sf_of(n: N) -> P<SourceFile> {
    ast::get_source_file_of_node(n).expect("node in a file")
}

fn line(n: N) -> usize {
    line_of(sf_of(n), start(n)) as usize
}

fn text(n: N) -> String {
    text_of(sf_of(n), n)
}

/// Lines of a file where the analyzer may take a source, from syntax alone: source access chains, calls a source
/// matcher may match (its module, which needs the checker, assumed to match) and parameters with a source
/// decorator. A function whose own lines and callees hold none of them yields no finding.
pub fn source_lines(sf: P<SourceFile>, file: &str, cfg: &CompiledTaint) -> Vec<i64> {
    let lang = language_of_file(file);
    let mut lines = std::collections::BTreeSet::new();
    fn visit(
        n: N,
        sf: P<SourceFile>,
        cfg: &CompiledTaint,
        lang: &str,
        lines: &mut std::collections::BTreeSet<i64>,
    ) {
        let add = |lines: &mut std::collections::BTreeSet<i64>| {
            lines.insert(line_of(sf, start(n)));
        };
        match n.kind() {
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression => {
                if chain_of(n).is_some_and(|c| chain_source(cfg, &c, lang).is_some()) {
                    add(lines);
                }
            }
            Kind::CallExpression | Kind::NewExpression => {
                let (chain, member) = call_chain(n);
                if cfg.sources.iter().any(|s| {
                    applies(&s.m, lang)
                        && s.m.pattern.as_ref().is_none_or(|p| p.test(&chain))
                        && s.m.member.as_ref().is_none_or(|p| p.test(&member))
                }) {
                    add(lines);
                }
            }
            Kind::Parameter if param_source(cfg, n, lang).is_some() => add(lines),
            _ => {}
        }
        for c in children(n) {
            visit(c, sf, cfg, lang, lines);
        }
    }
    visit(sf.as_node(), sf, cfg, lang, &mut lines);
    lines.into_iter().collect()
}

/// Function-likes with a body that are not nested in another function: each is analyzed once with its closures.
pub fn roots(sf: P<SourceFile>) -> Vec<N> {
    fn visit(n: N, out: &mut Vec<N>) {
        if has_body(n) {
            out.push(n);
            return;
        }
        for c in children(n) {
            visit(c, out);
        }
    }
    let mut out = Vec::new();
    visit(sf.as_node(), &mut out);
    out
}

/// Leading static text of a string expression: literal, template head, or the left end of a + chain.
fn static_prefix(e: N) -> String {
    let x = unwrap(e);
    if string_like(x) {
        return x.text().to_string();
    }
    match x.kind() {
        Kind::TemplateExpression => x.as_template_expression().head.text().to_string(),
        Kind::BinaryExpression
            if x.as_binary_expression().operator_token.kind() == Kind::PlusToken =>
        {
            static_prefix(skip_cast(x.as_binary_expression().left))
        }
        _ => String::new(),
    }
}

fn same(a: &Val, b: &Val) -> bool {
    Rc::ptr_eq(&a.taint, &b.taint) && Rc::ptr_eq(&a.fields, &b.fields)
}

/// The state after code that may have reached it in any of states: each variable may hold any of its values; a chain stays pinned only if pinned in all.
fn join_states(states: Vec<State>, fallback: &State) -> State {
    match states.len() {
        0 => return fallback.clone(),
        1 => return states.into_iter().next().unwrap(),
        _ => {}
    }
    let mut keys: Vec<P<Symbol>> = Vec::new();
    let mut seen = HashSet::new();
    for st in &states {
        for k in st.env.keys() {
            if seen.insert(*k) {
                keys.push(*k);
            }
        }
    }
    let mut env = HashMap::new();
    for s in keys {
        let vs: Vec<Option<&Val>> = states.iter().map(|st| st.env.get(&s)).collect();
        let first = vs[0];
        let v = match first {
            Some(f) if vs.iter().all(|v| v.is_some_and(|v| same(v, f))) => f.clone(),
            _ => join_opt(&vs),
        };
        env.insert(s, v);
    }
    let selfs: Vec<&Val> = states.iter().map(|st| &st.slf).collect();
    let slf = if selfs.iter().all(|v| same(v, selfs[0])) {
        selfs[0].clone()
    } else {
        join_vals(&selfs)
    };
    let pinned = states[0]
        .pinned
        .iter()
        .filter(|c| states.iter().all(|st| st.pinned.contains(*c)))
        .cloned()
        .collect();
    State { env, slf, pinned }
}

pub struct TsTaintAnalyzer<'a> {
    cfg: &'a CompiledTaint,
    project: &'a Project,
    checker: &'a mut Checker,
    pub hits: Vec<TaintHit>,
    memo: HashMap<String, Memo>,
    active: HashSet<String>,
    /// Runs cut short by the depth limit so far: a run that saw one may miss hits a shallower call would find.
    truncations: usize,
}

fn node_pos(n: N) -> u32 {
    n.pos().expect_source("parsed node")
}

impl<'a> TsTaintAnalyzer<'a> {
    pub fn new(cfg: &'a CompiledTaint, project: &'a Project, checker: &'a mut Checker) -> Self {
        TsTaintAnalyzer {
            cfg,
            project,
            checker,
            hits: Vec::new(),
            memo: HashMap::new(),
            active: HashSet::new(),
            truncations: 0,
        }
    }

    fn source_taint(&self, rules: &[String], n: N, file: &str) -> Taint {
        let trace = Rc::new(Trace {
            text: flat(&text(n)),
            at: format!("{file}:{}", line(n)),
            steps: vec![],
        });
        Rc::new(rules.iter().map(|r| (r.clone(), trace.clone())).collect())
    }

    /// Analyzes a root function with no parameter values; its hits are in self.hits.
    pub fn analyze_root(&mut self, func: N, file: &str) {
        self.analyze(func, file, &[], &[], clean());
    }

    /// Analyzes a function with the given parameter values and receiver; returns its return value and its receiver
    /// afterwards. A constructor parameter property (constructor(private name: string)) writes this.name. A memoized
    /// run's hits are already in this file's hits; a run the depth limit cut short is redone from a shallower call.
    fn analyze(&mut self, func: N, file: &str, params: &[Val], frames: &[Frame], slf: Val) -> Run {
        let key = format!(
            "{file}:{}:{}:{}",
            node_pos(func),
            params
                .iter()
                .map(|p| val_key(Some(p)))
                .collect::<Vec<_>>()
                .join("|"),
            val_key(Some(&slf))
        );
        if let Some(done) = self.memo.get(&key)
            && (!done.truncated || frames.len() >= done.depth)
        {
            let run = done.run.clone();
            if done.truncated {
                self.truncations += 1;
            }
            return run;
        }
        // a recursive or too deep call is not followed: it leaves its receiver as it was
        if self.active.contains(&key) {
            return Run { ret: clean(), slf };
        }
        if frames.len() >= MAX_DEPTH {
            self.truncations += 1;
            return Run { ret: clean(), slf };
        }
        self.active.insert(key.clone());
        let cuts = self.truncations;
        let mut ctx = Ctx {
            func,
            file: file.to_string(),
            fn_start: line(func),
            env: HashMap::new(),
            slf,
            frames: frames.to_vec(),
            ret: clean(),
            pinned: HashSet::new(),
            breaks: None,
            continues: None,
            callback_runs: HashMap::new(),
        };
        let lang = language_of_file(file);
        for (i, p) in func.parameters().iter().enumerate() {
            let source = match param_source(self.cfg, *p, lang) {
                Some(rules) => self.source_taint(rules, *p, file),
                None => empty(),
            };
            let v = if !source.is_empty() {
                join_opt(&[params.get(i), Some(&val(source))])
            } else {
                params.get(i).cloned().unwrap_or_default()
            };
            let name = p.name().expect("parameter name");
            self.bind(name, &v, &mut ctx);
            if func.kind() == Kind::Constructor
                && ast::is_parameter_property_declaration(*p, func)
                && name.kind() == Kind::Identifier
            {
                ctx.slf = put(&ctx.slf, name.text(), &v);
            }
        }
        let body = func.body().expect("function body");
        self.walk(body, &mut ctx);
        if body.kind() != Kind::Block {
            let v = self.value(skip_cast(body), &mut ctx);
            ctx.ret = join_vals(&[&ctx.ret, &v]);
        }
        self.active.remove(&key);
        let run = Run {
            ret: ctx.ret,
            slf: ctx.slf,
        };
        self.memo.insert(
            key,
            Memo {
                run: run.clone(),
                depth: frames.len(),
                truncated: self.truncations > cuts,
            },
        );
        run
    }

    fn symbol_of(&mut self, id: N) -> Option<P<Symbol>> {
        match parent(id) {
            Some(p) if p.kind() == Kind::ShorthandPropertyAssignment && p.name() == Some(id) => {
                self.checker.get_shorthand_assignment_value_symbol(Some(p))
            }
            _ => self.checker.get_symbol_at_location_exported(id),
        }
    }

    /// Binds a declared name or pattern: { a, b: { c } } takes each property of the value, [x, y] and ...rest the whole value.
    fn bind(&mut self, name: N, v: &Val, ctx: &mut Ctx) {
        if name.kind() == Kind::Identifier {
            if let Some(s) = self.checker.get_symbol_at_location_exported(name) {
                ctx.env.insert(s, v.clone());
            }
            return;
        }
        let object = name.kind() == Kind::ObjectBindingPattern;
        for el in name.elements() {
            let el = *el;
            // an array hole: TypeScript 5 parses it as an OmittedExpression, tsrs as a BindingElement without a name
            let Some(el_name) = el.name() else { continue };
            if el.kind() == Kind::OmittedExpression {
                continue;
            }
            let prop = el
                .property_name()
                .or_else(|| (el_name.kind() == Kind::Identifier).then_some(el_name));
            let key = prop
                .filter(|p| p.kind() == Kind::Identifier || string_like(*p))
                .map(|p| p.text().to_string());
            let part = match key {
                Some(k) if object && el.as_binding_element().dot_dot_dot_token().is_none() => {
                    at(v, &k)
                }
                _ => val(whole(v)),
            };
            let bound = match initializer(el) {
                Some(init) => {
                    let iv = self.value(init, ctx);
                    join_vals(&[&part, &iv])
                }
                None => part,
            };
            self.bind(el_name, &bound, ctx);
        }
    }

    fn root_value(&mut self, root: Root, ctx: &Ctx) -> Val {
        match root {
            Root::This => ctx.slf.clone(),
            Root::Id(id) => self
                .symbol_of(id)
                .and_then(|s| ctx.env.get(&s).cloned())
                .unwrap_or_default(),
        }
    }

    fn set_root(&mut self, root: Root, v: Val, ctx: &mut Ctx) {
        match root {
            Root::This => ctx.slf = v,
            Root::Id(id) => {
                if let Some(s) = self.symbol_of(id) {
                    ctx.env.insert(s, v);
                }
            }
        }
    }

    /// Writes a value into a variable or a property path (replacing what the path held unless merge); a computed key may write any property.
    fn assign(&mut self, target: N, v: &Val, merge: bool, ctx: &mut Ctx) {
        let note = format!(
            "{} = ... ({}:{})",
            flat_max(&text(target), 60),
            ctx.file,
            line(target)
        );
        let step = map_val(v, |t| through(t, &note));
        if let Some(a) = access_of(target) {
            let cur = self.root_value(a.root, ctx);
            let path = a.path.join(".");
            let next = if a.path.is_empty() {
                if merge {
                    join_vals(&[&cur, &step])
                } else {
                    step
                }
            } else {
                let w = if merge {
                    join_vals(&[&at(&cur, &path), &step])
                } else {
                    step
                };
                put(&cur, &path, &w)
            };
            self.set_root(a.root, next, ctx);
            return;
        }
        let x = unwrap(target);
        let root = if x.kind() == Kind::ThisKeyword {
            Some(Root::This)
        } else {
            root_identifier(target).map(Root::Id)
        };
        let Some(root) = root else { return };
        let t = whole(&step);
        let cur = self.root_value(root, ctx);
        let next = map_val(&cur, |o| union([o, &t]));
        self.set_root(root, next, ctx);
    }

    // ---------------------------------------------------------------- expressions

    /// Everything an expression's value may hold.
    fn eval(&mut self, e: N, ctx: &mut Ctx) -> Taint {
        whole(&self.value(e, ctx))
    }

    /// An expression's value with its properties kept apart: variables, this, property reads, object literals, calls.
    fn value(&mut self, e: N, ctx: &mut Ctx) -> Val {
        let e = skip_cast(e);
        if is_wrapper(e.kind()) {
            return self.value(inner(e), ctx);
        }
        match e.kind() {
            Kind::Identifier => {
                return self
                    .symbol_of(e)
                    .and_then(|s| ctx.env.get(&s).cloned())
                    .unwrap_or_default();
            }
            Kind::ThisKeyword => return ctx.slf.clone(),
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression => {
                if !ctx.pinned.is_empty() && ctx.pinned.contains(&chain_of(e).unwrap_or_default()) {
                    return clean();
                }
                if let Some(src) = self.chain_source(e, &ctx.file) {
                    return val(src);
                }
                if let Some(a) = access_of(e) {
                    let rv = self.root_value(a.root, ctx);
                    return at(&rv, &a.path.join("."));
                }
                return val(self.eval(skip_cast(e.expression().expect("object")), ctx));
            }
            Kind::CallExpression | Kind::NewExpression => return self.eval_call(e, ctx),
            Kind::ConditionalExpression => {
                let c = e.as_conditional_expression();
                let a = self.value(c.when_true, ctx);
                let b = self.value(c.when_false, ctx);
                return join_vals(&[&a, &b]);
            }
            Kind::BinaryExpression => {
                let b = e.as_binary_expression();
                match b.operator_token.kind() {
                    Kind::BarBarToken
                    | Kind::QuestionQuestionToken
                    | Kind::AmpersandAmpersandToken => {
                        let l = self.value(b.left, ctx);
                        let r = self.value(b.right(), ctx);
                        return join_vals(&[&l, &r]);
                    }
                    Kind::EqualsToken => return self.value(b.right(), ctx),
                    _ => {}
                }
            }
            Kind::ObjectLiteralExpression => {
                // later properties replace earlier ones; a spread may hold any property
                let mut v = clean();
                for p in e.properties() {
                    let p = *p;
                    match p.kind() {
                        Kind::SpreadAssignment => {
                            let s = self.value(p.expression().expect("spread"), ctx);
                            v = join_vals(&[&v, &s]);
                        }
                        Kind::PropertyAssignment | Kind::ShorthandPropertyAssignment => {
                            let name = p.name().expect("property name");
                            let value = if p.kind() == Kind::PropertyAssignment {
                                self.value(initializer(p).expect("initializer"), ctx)
                            } else {
                                self.value(name, ctx)
                            };
                            let key =
                                (matches!(name.kind(), Kind::Identifier | Kind::NumericLiteral)
                                    || string_like(name))
                                .then(|| name.text().to_string());
                            v = match key {
                                None => {
                                    let w = whole(&value);
                                    map_val(&v, |t| union([t, &w]))
                                }
                                Some(k) => put(&v, &k, &value),
                            };
                        }
                        _ => {}
                    }
                }
                return v;
            }
            _ => {}
        }
        val(self.plain(e, ctx))
    }

    /// Taint of the expressions whose value has no properties of its own: templates, operators, arrays.
    fn plain(&mut self, e: N, ctx: &mut Ctx) -> Taint {
        match e.kind() {
            Kind::TemplateExpression => {
                let spans: Vec<N> = e.as_template_expression().template_spans.nodes().to_vec();
                let ts: Vec<Taint> = spans
                    .iter()
                    .map(|s| self.eval(skip_cast(s.expression().expect("span")), ctx))
                    .collect();
                union(ts.iter())
            }
            Kind::TaggedTemplateExpression => {
                let t = e.as_tagged_template_expression().template;
                if t.kind() == Kind::TemplateExpression {
                    self.eval(t, ctx)
                } else {
                    empty()
                }
            }
            Kind::BinaryExpression => {
                let b = e.as_binary_expression();
                let k = b.operator_token.kind();
                if matches!(
                    k,
                    Kind::PlusToken
                        | Kind::BarBarToken
                        | Kind::QuestionQuestionToken
                        | Kind::AmpersandAmpersandToken
                        | Kind::CommaToken
                ) {
                    let l = self.eval(b.left, ctx);
                    let r = self.eval(b.right(), ctx);
                    return union([&l, &r]);
                }
                if ast::is_assignment_operator(k) {
                    return self.eval(b.right(), ctx);
                }
                empty()
            }
            Kind::ConditionalExpression => {
                let c = e.as_conditional_expression();
                let a = self.eval(c.when_true, ctx);
                let b = self.eval(c.when_false, ctx);
                union([&a, &b])
            }
            k if is_wrapper(k) || k == Kind::SpreadElement => {
                self.eval(skip_cast(e.expression().expect("expression")), ctx)
            }
            Kind::ArrayLiteralExpression => {
                let ts: Vec<Taint> = e.elements().iter().map(|x| self.eval(*x, ctx)).collect();
                union(ts.iter())
            }
            _ => empty(),
        }
    }

    fn chain_source(&self, e: N, file: &str) -> Option<Taint> {
        let chain = chain_of(e)?;
        let m = chain_source(self.cfg, &chain, language_of_file(file))?;
        Some(self.source_taint(&m.rules, e, file))
    }

    fn call_info(&mut self, call: N) -> CallInfo {
        let (chain, member) = call_chain(call);
        let module = self.module_of(skip_cast(call.expression().expect("callee")));
        CallInfo {
            chain,
            member,
            module,
        }
    }

    fn declaration_of(&mut self, x: N) -> Option<P<Symbol>> {
        let name = match x.kind() {
            Kind::PropertyAccessExpression => x.as_property_access_expression().name,
            Kind::Identifier => x,
            _ => return None,
        };
        let s = self.checker.get_symbol_at_location_exported(name)?;
        Some(if s.flags().intersects(SymbolFlags::Alias) {
            self.checker.get_aliased_symbol(s)
        } else {
            s
        })
    }

    /// Package of the callee: the import its root name comes from, else the package of the member's declaration; "" for project code, "?" when unknown.
    fn module_of(&mut self, callee: N) -> String {
        if let Some(p) = imported_package(unwrap(callee), self.checker) {
            return p;
        }
        let x = unwrap(callee);
        let sym = self.declaration_of(x);
        let Some(d) = sym.and_then(|s| {
            s.value_declaration()
                .or_else(|| s.declarations().first().copied())
        }) else {
            return "?".into();
        };
        let file_name = sf_of(d).file_name().to_string();
        if self
            .project
            .rel_path(&file_name)
            .is_some_and(|r| self.project.is_project_file(&r))
        {
            return String::new();
        }
        package_of_declaration(&self.project.display_path(&file_name), Some(d))
    }

    /// The project function a call runs (a new expression: the class's constructor), when the checker resolves it to one with a body.
    fn callee(&mut self, call: N) -> Option<(N, String)> {
        self.function_at(
            skip_cast(call.expression().expect("callee")),
            call.kind() == Kind::NewExpression,
        )
    }

    /// The project function an expression names (constructed: the class's constructor), when it has a body.
    fn function_at(&mut self, e: N, constructed: bool) -> Option<(N, String)> {
        let x = unwrap(e);
        let sym = self.declaration_of(x);
        let mut d = sym.and_then(|s| s.value_declaration());
        if let Some(v) = d
            && matches!(
                v.kind(),
                Kind::VariableDeclaration | Kind::PropertyAssignment | Kind::PropertyDeclaration
            )
            && let Some(init) = initializer(v)
        {
            d = Some(init);
        }
        if let Some(c) = d
            && constructed
            && matches!(c.kind(), Kind::ClassDeclaration | Kind::ClassExpression)
        {
            d = c
                .members()
                .iter()
                .copied()
                .find(|m| m.kind() == Kind::Constructor && m.body().is_some());
        }
        let d = d.filter(|d| has_body(*d))?;
        let file = self.project.rel_path(sf_of(d).file_name())?;
        self.project.is_project_file(&file).then_some((d, file))
    }

    fn push_frame(ctx: &Ctx, at: usize) -> Vec<Frame> {
        let mut frames = ctx.frames.clone();
        frames.push(Frame {
            file: ctx.file.clone(),
            fn_start: ctx.fn_start,
            at,
        });
        frames
    }

    /// A call's value. A project function runs with its arguments' values and, for a method, its receiver's; the
    /// receiver variable then holds what the method left in it, and a new expression yields the object its
    /// constructor built. super(...) may store its arguments anywhere in the object. Other calls pass through the
    /// taint of their arguments and receiver.
    fn eval_call(&mut self, call: N, ctx: &mut Ctx) -> Val {
        if let Some(fns) = self.callbacks(call, ctx) {
            return self.eval_callbacks(call, &fns, ctx);
        }
        let info = self.call_info(call);
        let lang = language_of_file(&ctx.file);
        let values: Vec<Val> = call_args(call)
            .into_iter()
            .map(|a| self.value(a, ctx))
            .collect();
        let args: Vec<Taint> = values.iter().map(whole).collect();
        if let Some(source) = call_source(self.cfg, &info, lang) {
            return val(self.source_taint(&source.rules, call, &ctx.file));
        }
        let x = unwrap(call.expression().expect("callee"));
        if x.kind() == Kind::SuperKeyword {
            let taint = union(std::iter::once(&ctx.slf.taint).chain(args.iter()));
            ctx.slf = Val {
                taint,
                fields: ctx.slf.fields.clone(),
            };
            return clean();
        }
        let recv = matches!(
            x.kind(),
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression
        )
        .then(|| skip_cast(x.expression().expect("object")));
        let receiver = match recv {
            Some(r) => self.value(r, ctx),
            None => clean(),
        };
        if let Some(s) = self
            .cfg
            .sanitizers
            .iter()
            .find(|s| applies(&s.m, lang) && matches_call(&s.m, &info))
        {
            let w = whole(&receiver);
            return val(without(
                &union(args.iter().chain(std::iter::once(&w))),
                &s.rules,
            ));
        }
        if let Some((func, file)) = self.callee(call) {
            let frames = Self::push_frame(ctx, line(call));
            if call.kind() == Kind::NewExpression {
                return self.analyze(func, &file, &values, &frames, clean()).slf;
            }
            let run = self.analyze(func, &file, &values, &frames, receiver);
            if let Some(a) = recv.and_then(access_of)
                && a.path.is_empty()
            {
                self.set_root(a.root, run.slf, ctx);
            }
            return run.ret;
        }
        let w = whole(&receiver);
        val(union(args.iter().chain(std::iter::once(&w))))
    }

    /// The function arguments an array or promise method calls (CALLBACK_METHODS), when they all are functions: a
    /// function literal, a value of a callable type, or a sanitizer. None for other calls and for a project method
    /// of the same name, which runs as itself.
    fn callbacks(&mut self, call: N, ctx: &Ctx) -> Option<Vec<N>> {
        if call.kind() != Kind::CallExpression {
            return None;
        }
        let x = unwrap(call.expression().expect("callee"));
        if x.kind() != Kind::PropertyAccessExpression {
            return None;
        }
        let name = x.as_property_access_expression().name.text();
        callback_method(name)?;
        let args = call_args(call);
        let fns: Vec<N> = args
            .into_iter()
            .take(if name == "then" { 2 } else { 1 })
            .collect();
        if fns.is_empty() {
            return None;
        }
        for f in &fns {
            if !self.is_function(*f, ctx) {
                return None;
            }
        }
        if self.callee(call).is_some() {
            return None;
        }
        Some(fns)
    }

    fn is_function(&mut self, e: N, ctx: &Ctx) -> bool {
        let x = unwrap(e);
        if matches!(x.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
            return true;
        }
        if !matches!(x.kind(), Kind::Identifier | Kind::PropertyAccessExpression) {
            return false;
        }
        let t = self.checker.get_type_at_location(x);
        !self.checker.get_call_signatures(t).is_empty() || self.sanitizer_of(x, ctx).is_some()
    }

    fn sanitizer_of(&mut self, func: N, ctx: &Ctx) -> Option<&'a SanitizerMatcher> {
        let chain = chain_of(func).unwrap_or_default();
        let member = match chain.rfind('.') {
            Some(i) => chain[i + 1..].to_string(),
            None => chain.clone(),
        };
        let info = CallInfo {
            chain,
            member,
            module: self.module_of(func),
        };
        let lang = language_of_file(&ctx.file);
        let cfg: &'a CompiledTaint = self.cfg;
        cfg.sanitizers
            .iter()
            .find(|s| applies(&s.m, lang) && matches_call(&s.m, &info))
    }

    /// A CALLBACK_METHODS call: its callbacks run with the receiver's elements (a promise: its value) bound to their parameters.
    fn eval_callbacks(&mut self, call: N, fns: &[N], ctx: &mut Ctx) -> Val {
        let x = unwrap(call.expression().expect("callee"));
        let receiver = self.value(skip_cast(x.expression().expect("object")), ctx);
        let key = val_key(Some(&receiver));
        if let Some((k, out)) = ctx.callback_runs.get(&call)
            && *k == key
        {
            return out.clone();
        }
        let method = x.as_property_access_expression().name.text();
        let out = self.run_callbacks(call, method, fns, &receiver, ctx);
        ctx.callback_runs.insert(call, (key, out.clone()));
        out
    }

    fn run_callbacks(
        &mut self,
        call: N,
        method: &str,
        fns: &[N],
        receiver: &Val,
        ctx: &mut Ctx,
    ) -> Val {
        let item = val(whole(receiver));
        let frames = Self::push_frame(ctx, line(call));
        match callback_method(method).expect("callback method") {
            Cb::Ret => self.run_callback(fns[0], &[item, clean(), receiver.clone()], &frames, ctx),
            Cb::Recv => {
                self.run_callback(fns[0], &[item, clean(), receiver.clone()], &frames, ctx);
                receiver.clone()
            }
            Cb::Item => {
                self.run_callback(
                    fns[0],
                    &[item.clone(), clean(), receiver.clone()],
                    &frames,
                    ctx,
                );
                item
            }
            Cb::None => {
                self.run_callback(fns[0], &[item, clean(), receiver.clone()], &frames, ctx);
                clean()
            }
            Cb::Reduce => {
                // the accumulator starts as the initial value (else the first element), then holds what the callback returned
                let init = match call_args(call).get(1) {
                    Some(a) => self.value(*a, ctx),
                    None => item.clone(),
                };
                let first = self.run_callback(
                    fns[0],
                    &[init.clone(), item.clone(), clean(), receiver.clone()],
                    &frames,
                    ctx,
                );
                let acc = join_vals(&[&init, &first]);
                if val_key(Some(&acc)) == val_key(Some(&init)) {
                    acc
                } else {
                    let again = self.run_callback(
                        fns[0],
                        &[acc.clone(), item, clean(), receiver.clone()],
                        &frames,
                        ctx,
                    );
                    join_vals(&[&acc, &again])
                }
            }
            Cb::Then => {
                // a rejection reason is not the promise's value
                let a = self.run_callback(fns[0], std::slice::from_ref(receiver), &frames, ctx);
                let b = match fns.get(1) {
                    Some(f) => self.run_callback(*f, &[clean()], &frames, ctx),
                    None => clean(),
                };
                join_vals(&[&a, &b])
            }
            Cb::Catch => {
                let b = self.run_callback(fns[0], &[clean()], &frames, ctx);
                join_vals(&[receiver, &b])
            }
        }
    }

    /// Runs a callback with the given parameter values and returns what it returns. A function literal runs in the
    /// enclosing environment, as a closure; a sanitizer cleans its first argument; a project function runs as a call;
    /// any other function passes its arguments through.
    fn run_callback(&mut self, func: N, params: &[Val], frames: &[Frame], ctx: &mut Ctx) -> Val {
        let x = unwrap(func);
        if matches!(x.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
            let saved = std::mem::take(&mut ctx.ret);
            for (i, p) in x.parameters().iter().enumerate() {
                let v = params.get(i).cloned().unwrap_or_default();
                self.bind(p.name().expect("parameter name"), &v, ctx);
            }
            let body = x.body().expect("function body");
            self.walk(body, ctx);
            if body.kind() != Kind::Block {
                let v = self.value(skip_cast(body), ctx);
                ctx.ret = join_vals(&[&ctx.ret, &v]);
            }
            return std::mem::replace(&mut ctx.ret, saved);
        }
        if let Some(s) = self.sanitizer_of(x, ctx) {
            return val(without(
                &whole(&params.first().cloned().unwrap_or_default()),
                &s.rules,
            ));
        }
        if let Some((f, file)) = self.function_at(x, false) {
            return self.analyze(f, &file, params, frames, clean()).ret;
        }
        let ts: Vec<Taint> = params.iter().map(whole).collect();
        val(union(ts.iter()))
    }

    // ---------------------------------------------------------------- statements

    fn walk(&mut self, n: N, ctx: &mut Ctx) {
        if n != ctx.func && ast::is_function_like(n) {
            // closures run with the enclosing environment; their returns are not the enclosing function's
            let ret = ctx.ret.clone();
            if let Some(body) = n.body() {
                self.walk(body, ctx);
            }
            ctx.ret = ret;
            return;
        }
        match n.kind() {
            Kind::VariableDeclaration => {
                if let Some(init) = initializer(n) {
                    self.walk(init, ctx);
                    let v = self.value(init, ctx);
                    let name = n.name().expect("declaration name");
                    let note = format!(
                        "{} = ... ({}:{})",
                        flat_max(&text(name), 60),
                        ctx.file,
                        line(n)
                    );
                    let bound = map_val(&v, |t| through(t, &note));
                    self.bind(name, &bound, ctx);
                }
                return;
            }
            Kind::BinaryExpression
                if ast::is_assignment_operator(n.as_binary_expression().operator_token.kind()) =>
            {
                let b = n.as_binary_expression();
                let right = skip_cast(b.right());
                let left = skip_cast(b.left);
                self.walk(right, ctx);
                let v = self.value(right, ctx);
                self.property_sink(left, &whole(&v), ctx);
                self.assign(left, &v, b.operator_token.kind() != Kind::EqualsToken, ctx);
                return;
            }
            Kind::IfStatement => return self.walk_if(n, ctx),
            Kind::SwitchStatement => return self.walk_switch(n, ctx),
            Kind::ForStatement
            | Kind::ForInStatement
            | Kind::ForOfStatement
            | Kind::DoStatement
            | Kind::WhileStatement => return self.walk_loop(n, ctx),
            Kind::BreakStatement | Kind::ContinueStatement => {
                let snap = Self::snapshot(ctx);
                let list = if n.kind() == Kind::BreakStatement {
                    &mut ctx.breaks
                } else {
                    &mut ctx.continues
                };
                if let Some(l) = list {
                    l.push(snap);
                }
                return;
            }
            Kind::ReturnStatement => {
                if let Some(e) = expression(n) {
                    self.walk(e, ctx);
                    let v = self.value(e, ctx);
                    ctx.ret = join_vals(&[&ctx.ret, &v]);
                }
                return;
            }
            Kind::JsxAttribute => {
                for c in children(n) {
                    self.walk(c, ctx);
                }
                let expr = initializer(n)
                    .filter(|i| i.kind() == Kind::JsxExpression)
                    .and_then(expression);
                if let Some(expr) = expr {
                    let name = text(n.as_jsx_attribute().name);
                    let t = self.eval(expr, ctx);
                    let lang = language_of_file(&ctx.file);
                    let cfg = self.cfg;
                    for s in &cfg.sinks {
                        if s.jsx_attribute.as_ref().is_some_and(|r| r.test(&name))
                            && applies(&s.m, lang)
                        {
                            self.report(&s.rule, &t, n, ctx);
                        }
                    }
                }
                return;
            }
            Kind::CallExpression | Kind::NewExpression => {
                // callbacks of array and promise methods run when the call is evaluated, with their parameters bound
                let callbacks = self.callbacks(n, ctx);
                for c in children(n) {
                    if !callbacks.as_ref().is_some_and(|cb| cb.contains(&c)) {
                        self.walk(c, ctx);
                    }
                }
                self.eval_call(n, ctx);
                self.call_sinks(n, ctx);
                return;
            }
            _ => {}
        }
        for c in children(n) {
            self.walk(c, ctx);
        }
    }

    fn snapshot(ctx: &Ctx) -> State {
        State {
            env: ctx.env.clone(),
            slf: ctx.slf.clone(),
            pinned: ctx.pinned.clone(),
        }
    }

    fn restore(ctx: &mut Ctx, s: &State) {
        ctx.env = s.env.clone();
        ctx.slf = s.slf.clone();
        ctx.pinned = s.pinned.clone();
    }

    /// Runs each arm from the same state (its setup first, e.g. a guard); afterwards the state joins the arms that do not exit.
    fn branches(&mut self, ctx: &mut Ctx, arms: [(Option<&Setup>, Option<N>); 2]) {
        let before = Self::snapshot(ctx);
        let mut out = Vec::new();
        for (setup, body) in arms {
            Self::restore(ctx, &before);
            if let Some(s) = setup {
                self.apply(s, ctx);
            }
            if let Some(b) = body {
                self.walk(b, ctx);
            }
            if !body.is_some_and(exits) {
                out.push(Self::snapshot(ctx));
            }
        }
        let joined = join_states(out, &before);
        Self::restore(ctx, &joined);
    }

    fn apply(&mut self, s: &Setup, ctx: &mut Ctx) {
        match s {
            Setup::Pin(subject) => self.pin(*subject, ctx),
            Setup::Guards(guards) => {
                for (sym, rules) in guards {
                    if let Some(v) = ctx.env.get(sym) {
                        let next = map_val(v, |t| without(t, rules));
                        ctx.env.insert(*sym, next);
                    }
                }
            }
        }
    }

    /// Each clause starts from the state before the switch, joined with the clause falling into it; after: the breaks, the last clause, and no match without a default.
    fn walk_switch(&mut self, n: N, ctx: &mut Ctx) {
        self.walk(expression(n).expect("switch expression"), ctx);
        let outer = ctx.breaks.replace(Vec::new());
        let before = Self::snapshot(ctx);
        let mut fall: Option<State> = None;
        let clauses: Vec<N> = n
            .as_switch_statement()
            .case_block
            .as_case_block()
            .clauses
            .nodes()
            .to_vec();
        for clause in &clauses {
            let start = match fall.take() {
                Some(f) => join_states(vec![before.clone(), f], &before),
                None => before.clone(),
            };
            Self::restore(ctx, &start);
            if clause.kind() == Kind::CaseClause {
                self.walk(expression(*clause).expect("case expression"), ctx);
            }
            for s in clause.statements() {
                self.walk(*s, ctx);
            }
            let last = clause.statements().last().copied();
            fall = if last.is_some_and(exits) {
                None
            } else {
                Some(Self::snapshot(ctx))
            };
        }
        let breaks = std::mem::replace(&mut ctx.breaks, outer).unwrap_or_default();
        let mut states = breaks;
        states.extend(fall);
        if !clauses.iter().any(|c| c.kind() == Kind::DefaultClause) {
            states.push(before.clone());
        }
        let joined = join_states(states, &before);
        Self::restore(ctx, &joined);
    }

    /// A loop's body runs once; afterwards the state joins its end, its breaks and continues, and (but for do-while) no iteration.
    fn walk_loop(&mut self, n: N, ctx: &mut Ctx) {
        let outer_breaks = ctx.breaks.replace(Vec::new());
        let outer_continues = ctx.continues.replace(Vec::new());
        let before = Self::snapshot(ctx);
        for c in children(n) {
            self.walk(c, ctx);
        }
        let breaks = std::mem::replace(&mut ctx.breaks, outer_breaks).unwrap_or_default();
        let continues = std::mem::replace(&mut ctx.continues, outer_continues).unwrap_or_default();
        let mut states = vec![Self::snapshot(ctx)];
        states.extend(breaks);
        states.extend(continues);
        if n.kind() != Kind::DoStatement {
            states.push(before.clone());
        }
        let joined = join_states(states, &before);
        Self::restore(ctx, &joined);
    }

    /// Allowlist checks (includes/has/test) and prefix checks (startsWith) on a variable cut the matching rules; an
    /// equality check against a string literal (host === "a.com") makes the variable or access chain that constant.
    fn walk_if(&mut self, n: N, ctx: &mut Ctx) {
        let i = n.as_if_statement();
        let test = skip_cast(i.expression);
        self.walk(test, ctx);
        let mut cond = unwrap(test);
        let mut negated = false;
        while cond.kind() == Kind::PrefixUnaryExpression
            && cond.as_prefix_unary_expression().operator == Kind::ExclamationToken
        {
            negated = !negated;
            cond = unwrap(cond.as_prefix_unary_expression().operand);
        }
        let mut holds: Option<Setup> = None;
        let mut on_true = true;
        if let Some((subject, equal)) = constant_check(cond) {
            holds = Some(Setup::Pin(subject));
            on_true = equal != negated;
        } else {
            let mut guards: Vec<(P<Symbol>, Vec<String>)> = Vec::new();
            if cond.kind() == Kind::CallExpression {
                let callee = skip_cast(cond.expression().expect("callee"));
                if callee.kind() == Kind::PropertyAccessExpression {
                    let pa = callee.as_property_access_expression();
                    let name = pa.name.text();
                    let arg = call_args(cond).first().copied();
                    let recv = root_identifier(pa.expression);
                    if matches!(name, "includes" | "has" | "test")
                        && arg.is_some_and(|a| unwrap(a).kind() == Kind::Identifier)
                    {
                        if let Some(s) = self.symbol_of(unwrap(arg.unwrap())) {
                            guards.push((s, self.cfg.membership_guard.clone()));
                        }
                    } else if matches!(name, "startsWith" | "includes")
                        && let Some(r) = recv
                        && let Some(s) = self.symbol_of(r)
                    {
                        guards.push((
                            s,
                            if name == "startsWith" {
                                self.cfg.prefix_guard.clone()
                            } else {
                                vec![]
                            },
                        ));
                    }
                }
            }
            if !guards.is_empty() {
                holds = Some(Setup::Guards(guards));
                on_true = !negated;
            }
        }
        let h = holds.as_ref();
        self.branches(
            ctx,
            [
                (if on_true { h } else { None }, Some(i.then_statement)),
                (if on_true { None } else { h }, i.else_statement),
            ],
        );
    }

    /// Makes a variable or access chain hold a constant: no rule's taint.
    fn pin(&mut self, subject: N, ctx: &mut Ctx) {
        let x = unwrap(subject);
        if x.kind() == Kind::Identifier {
            if let Some(s) = self.symbol_of(x)
                && ctx.env.contains_key(&s)
            {
                ctx.env.insert(s, clean());
            }
            return;
        }
        if let Some(chain) = chain_of(x) {
            ctx.pinned.insert(chain);
        }
    }

    fn call_sinks(&mut self, call: N, ctx: &mut Ctx) {
        let lang = language_of_file(&ctx.file);
        let info = self.call_info(call);
        let call_text = text(call);
        let args = call_args(call);
        let cfg = self.cfg;
        for s in &cfg.sinks {
            if s.property.is_some()
                || s.jsx_attribute.is_some()
                || !applies(&s.m, lang)
                || (s.m.pattern.is_none() && s.m.module.is_none() && s.m.member.is_none())
                || !matches_call(&s.m, &info)
            {
                continue;
            }
            if s.when.as_ref().is_some_and(|w| !w.test(&call_text)) {
                continue;
            }
            if s.unless.as_ref().is_some_and(|u| u.test(&call_text)) {
                continue;
            }
            let picked: Vec<usize> = match &s.args {
                None => (0..args.len()).collect(),
                Some(a) => a.clone(),
            };
            for i in picked {
                let Some(arg) = args.get(i).copied() else {
                    continue;
                };
                if s.fixed_origin_safe && fixed_origin().test(&static_prefix(arg)) {
                    continue;
                }
                let t = self.eval(arg, ctx);
                self.report(&s.rule, &t, call, ctx);
            }
        }
    }

    fn property_sink(&mut self, target: N, t: &Taint, ctx: &Ctx) {
        let x = unwrap(target);
        if x.kind() != Kind::PropertyAccessExpression {
            return;
        }
        let name = x.as_property_access_expression().name.text();
        let lang = language_of_file(&ctx.file);
        let at_node = parent(x).expect("assignment");
        let cfg = self.cfg;
        for s in &cfg.sinks {
            if s.property.as_ref().is_some_and(|p| p.test(name)) && applies(&s.m, lang) {
                self.report(&s.rule, t, at_node, ctx);
            }
        }
    }

    fn report(&mut self, rule: &str, t: &Taint, node: N, ctx: &Ctx) {
        let Some(trace) = t.get(rule) else { return };
        let start_line = line(node);
        let end_line = line_of(sf_of(node), end(node)) as usize;
        let mut frames = ctx.frames.clone();
        frames.push(Frame {
            file: ctx.file.clone(),
            fn_start: ctx.fn_start,
            at: start_line,
        });
        self.hits.push(TaintHit {
            rule: rule.to_string(),
            trace: (**trace).clone(),
            sink: Sink {
                text: flat(&text(node)),
                file: ctx.file.clone(),
                start_line,
                end_line,
            },
            frames,
            source: "type",
            confidence: TYPE_TAINT_CONFIDENCE,
        });
    }
}

/// The subject of x === "lit" or "lit" !== x (either side), and whether the check is an equality.
fn constant_check(cond: N) -> Option<(N, bool)> {
    if cond.kind() != Kind::BinaryExpression {
        return None;
    }
    let b = cond.as_binary_expression();
    let k = b.operator_token.kind();
    let equal = matches!(k, Kind::EqualsEqualsEqualsToken | Kind::EqualsEqualsToken);
    if !equal
        && !matches!(
            k,
            Kind::ExclamationEqualsEqualsToken | Kind::ExclamationEqualsToken
        )
    {
        return None;
    }
    let left = unwrap(b.left);
    let right = unwrap(b.right());
    if string_like(right) {
        return Some((left, equal));
    }
    if string_like(left) {
        return Some((right, equal));
    }
    None
}
