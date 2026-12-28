//! Per-file symbol extraction (src/extract/symbols.ts): functions, classes and their members, interfaces, types, enums,
//! module-level variables and the anonymous callbacks registered as route handlers or consumers.
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::rc::Rc;

use tsrs_ast::{self as ast, Kind, Node, SourceFile, Symbol, SymbolFlags};
use tsrs_checker::{SignatureKind, TypeFormatFlags};
use tsrs_compiler::Checker;
use tsrs_core::{P, ScriptTarget};
use tsrs_scanner::Scanner;

use super::program::{Project, ProjectChecker};
use super::util::{
    children, decl_name, decorators, end, expression, has_modifier, initializer, is_reparsed,
    line_of, name_text, parent, range_of, skip_cast, start, text_of,
};
use skim_core::js;
use skim_core::model::{MODULE_NAME, SymbolFact, module_id, sha256, symbol_id};
use skim_core::sort::sort_by;

/// Types are printed in full and then bounded: the checker's own truncation ("... n more ...") depends on what it has
/// already resolved, so the same declaration would print differently in an incremental and a full index.
const SIGNATURE_FLAGS: TypeFormatFlags =
    TypeFormatFlags::NoTruncation.union(TypeFormatFlags::WriteArrowStyleSignature);
const HTTP_METHODS: &[&str] = &[
    "get", "post", "put", "patch", "delete", "all", "head", "options",
];
const CONSUMER_CALLBACK_PROPS: &[&str] = &[
    "eachMessage",
    "eachBatch",
    "handleMessage",
    "handleMessageBatch",
];
const CONSUMER_REGISTRATION_METHODS: &[&str] = &["consume", "process"];
pub const SIGNATURE_LIMIT: usize = 300;

/// The checkers an extraction holds, one per program, acquired on first use. A program's checker is a lock that is
/// not reentrant, so everything that needs the checker of a file goes through one Checkers.
pub struct Checkers<'p> {
    project: &'p Project,
    held: RefCell<HashMap<usize, Box<ProjectChecker<'p>>>>,
}

/// A checker held by a Checkers, for as long as the Checkers is borrowed. Each use borrows it for that use only
/// (ck.c().method(...)), so two Ck of one program never hand out overlapping borrows; each use goes through the
/// ProjectChecker, which makes its project's region the allocation target.
#[derive(Clone, Copy)]
pub struct Ck<'c>(NonNull<ProjectChecker<'c>>);

impl Ck<'_> {
    #[allow(clippy::mut_from_ref)]
    pub fn c(&self) -> &mut Checker {
        // SAFETY: the checker lives in a Box of its Checkers, which outlives the Ck, until release, which no caller
        // does while a Ck is in use; each borrow ends before the next one of the same checker starts (single-threaded,
        // one use at a time).
        unsafe { &mut *self.0.as_ptr() }
    }
}

impl<'p> Checkers<'p> {
    pub fn new(project: &'p Project) -> Self {
        Checkers {
            project,
            held: RefCell::default(),
        }
    }

    pub fn of(&self, file: &str) -> Result<Ck<'_>, String> {
        let i = self.project.program_index(file)?;
        let mut held = self.held.borrow_mut();
        if let std::collections::hash_map::Entry::Vacant(e) = held.entry(i) {
            e.insert(Box::new(self.project.checker(file)?));
        }
        let h: &mut ProjectChecker<'p> = held.get_mut(&i).unwrap();
        Ok(Ck(NonNull::from(h)))
    }

    /// Gives back the checker of a file's program (before the program is released); no Ck of it may be in use.
    pub fn release(&self, file: &str) {
        if let Ok(i) = self.project.program_index(file) {
            self.held.borrow_mut().remove(&i);
        }
    }
}

/// The node of a declaration a symbol fact is anchored on: the variable, property or field of a function or class
/// expression, the class of a constructor.
pub fn anchor_of(decl: P<Node>) -> P<Node> {
    if matches!(
        decl.kind(),
        Kind::ArrowFunction | Kind::FunctionExpression | Kind::ClassExpression
    ) && let Some(p) = parent(decl).filter(|p| {
        matches!(
            p.kind(),
            Kind::VariableDeclaration | Kind::PropertyAssignment | Kind::PropertyDeclaration
        )
    }) {
        return p;
    }
    if decl.kind() == Kind::Constructor {
        return anchor_of(parent(decl).expect("constructor in a class"));
    }
    decl
}

pub fn resolve_alias(checker: &mut Checker, symbol: Option<P<Symbol>>) -> Option<P<Symbol>> {
    symbol.map(|s| {
        if s.flags().intersects(SymbolFlags::Alias) {
            checker.get_aliased_symbol(s)
        } else {
            s
        }
    })
}

/// The file name of the file a node is in.
pub fn file_name_of(n: P<Node>) -> String {
    ast::get_source_file_of_node(n)
        .expect("node in a file")
        .file_name()
        .to_string()
}

pub struct FileSymbols {
    /// Sorted by range, then id. The module symbol comes first.
    pub symbols: Vec<SymbolFact>,
    /// [start, end) of each symbol, in the order of symbols.
    spans: Vec<(u32, u32)>,
    by_start: HashMap<u32, String>,
}

impl FileSymbols {
    /// Id of the symbol whose declaration node starts exactly at this offset.
    pub fn at_declaration(&self, start: u32) -> Option<String> {
        self.by_start.get(&start).cloned()
    }

    /// Id of the innermost symbol containing the offset; the module symbol when no other does.
    pub fn owner_at(&self, offset: u32) -> String {
        let mut best = 0;
        for (i, &(s, e)) in self.spans.iter().enumerate() {
            if s > offset {
                break;
            }
            let (bs, be) = self.spans[best];
            if offset < e && e - s <= be - bs {
                best = i;
            }
        }
        self.symbols[best].id.clone()
    }
}

/// Per-file symbol extraction, cached for the lifetime of a Project.
pub struct SymbolTable<'p> {
    pub project: &'p Project,
    cache: RefCell<HashMap<String, Rc<FileSymbols>>>,
}

impl<'p> SymbolTable<'p> {
    pub fn new(project: &'p Project) -> Self {
        SymbolTable {
            project,
            cache: RefCell::default(),
        }
    }

    pub fn for_file(&self, file: &str, cx: &Checkers) -> Result<Rc<FileSymbols>, String> {
        if let Some(c) = self.cache.borrow().get(file) {
            return Ok(Rc::clone(c));
        }
        let sf = self.project.source_file(file)?;
        let ck = cx.of(file)?;
        let tokens = code_tokens(sf);
        let collected = Collector::collect(self.project, file, sf, &tokens, ck.c());
        let mut by_start = HashMap::new();
        for c in &collected {
            if c.fact.kind != "module" {
                by_start.insert(c.start, c.fact.id.clone());
            }
        }
        let mut sorted = sort_by(collected, |c| {
            skim_core::keys![c.start as i64, -(c.end as i64), &c.fact.id]
        });
        hash_bodies(&tokens, &mut sorted);
        let spans = sorted.iter().map(|c| (c.start, c.end)).collect();
        let symbols = sorted.into_iter().map(|c| c.fact).collect();
        let result = Rc::new(FileSymbols {
            symbols,
            spans,
            by_start,
        });
        self.cache
            .borrow_mut()
            .insert(file.to_string(), Rc::clone(&result));
        Ok(result)
    }
}

struct Collected {
    fact: SymbolFact,
    start: u32,
    end: u32,
}

fn callee_name(expr: P<Node>) -> Option<&'static str> {
    match expr.kind() {
        Kind::PropertyAccessExpression => Some(expr.as_property_access_expression().name.text()),
        Kind::Identifier => Some(expr.text()),
        _ => None,
    }
}

fn is_fn_init(n: Option<P<Node>>) -> bool {
    n.is_some_and(|n| matches!(n.kind(), Kind::ArrowFunction | Kind::FunctionExpression))
}

fn includes(list: &[P<Node>], n: P<Node>) -> bool {
    list.iter().any(|a| skip_cast(*a) == n)
}

/// Role of an anonymous function passed to a route registration (router.post("/x", fn)) or a queue consumer
/// registration (consumer.run({ eachMessage: fn }), channel.consume(q, fn), queue.process(fn), new Worker("q", fn),
/// emitter.on("message", fn)). Only these anonymous functions become symbols; other anonymous functions belong to
/// their enclosing symbol.
fn anonymous_callback_role(f: P<Node>) -> Option<&'static str> {
    let p = parent(f)?;
    if matches!(p.kind(), Kind::CallExpression | Kind::NewExpression) && includes(p.arguments(), f)
    {
        let callee = expression(p)?;
        let name = callee_name(callee);
        let first = p.arguments().first().map(|a| skip_cast(*a));
        let first_is_string = first.is_some_and(ast::is_string_literal_like);
        if p.kind() == Kind::CallExpression && callee.kind() == Kind::PropertyAccessExpression {
            if name.is_some_and(|n| HTTP_METHODS.contains(&n)) && first_is_string {
                return Some("route-handler");
            }
            if name.is_some_and(|n| CONSUMER_REGISTRATION_METHODS.contains(&n)) {
                return Some("consumer");
            }
            if name == Some("on") && first_is_string && first.unwrap().text() == "message" {
                return Some("consumer");
            }
        }
        if p.kind() == Kind::NewExpression && name == Some("Worker") && first_is_string {
            return Some("consumer");
        }
        return None;
    }
    if p.kind() == Kind::PropertyAssignment && initializer(p) == Some(f) {
        let prop = name_text(decl_name(p));
        let obj = parent(p)?;
        if prop.is_some_and(|n| CONSUMER_CALLBACK_PROPS.contains(&n))
            && obj.kind() == Kind::ObjectLiteralExpression
        {
            let call = parent(obj)?;
            if call.kind() == Kind::CallExpression && includes(call.arguments(), obj) {
                return Some("consumer");
            }
        }
    }
    None
}

/// Decorator names of a class or member as written: "Get" for @Get("/x"), "ns.Dec" for @ns.Dec.
fn decorator_names(sf: P<SourceFile>, node: P<Node>) -> Vec<String> {
    let target = match initializer(node) {
        Some(i)
            if node.kind() == Kind::VariableDeclaration && i.kind() == Kind::ClassExpression =>
        {
            i
        }
        _ => node,
    };
    decorators(target)
        .into_iter()
        .map(|d| {
            let e = expression(d).expect("decorator expression");
            let callee = if e.kind() == Kind::CallExpression {
                expression(e).expect("callee")
            } else {
                e
            };
            js::strip_ws(&text_of(sf, callee))
        })
        .collect()
}

/// Rewrites the checker's relative module specifiers (import("../a/b.ts"), relative to the declaring file) to the
/// logical path without extension that TypeScript 5's absolute specifiers become (import("src/a/b")). Specifiers that
/// leave the project or are bare package names are kept as printed.
fn root_relative_specifiers(text: &str, file: &str) -> String {
    const OPEN: &str = "import(\"";
    const EXTS: [&str; 11] = [
        ".d.ts", ".d.mts", ".d.cts", ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs",
    ];
    let dir: Vec<&str> = match file.rfind('/') {
        Some(i) => file[..i].split('/').collect(),
        None => Vec::new(),
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i + OPEN.len()]);
        rest = &rest[i + OPEN.len()..];
        let Some(j) = rest.find('"') else { break };
        let spec = &rest[..j];
        let mapped = (spec.starts_with("./") || spec.starts_with("../"))
            .then(|| {
                let mut parts = dir.clone();
                for seg in spec.split('/') {
                    match seg {
                        "." | "" => {}
                        ".." => {
                            parts.pop()?;
                        }
                        s => parts.push(s),
                    }
                }
                let joined = parts.join("/");
                Some(
                    EXTS.iter()
                        .find_map(|e| joined.strip_suffix(e))
                        .unwrap_or(&joined)
                        .to_string(),
                )
            })
            .flatten();
        out.push_str(mapped.as_deref().unwrap_or(spec));
        rest = &rest[j..];
    }
    out.push_str(rest);
    single_quoted_specifiers(&out)
}

/// import('x') as TypeScript 5 prints a specifier it reuses from the source: double-quoted, the text kept.
fn single_quoted_specifiers(text: &str) -> String {
    const OPEN: &str = "import('";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&rest[..i]);
        rest = &rest[i + OPEN.len()..];
        match rest.find('\'') {
            Some(j) if !rest[..j].contains(['"', '\\']) => {
                out.push_str("import(\"");
                out.push_str(&rest[..j]);
                out.push('"');
                rest = &rest[j + 1..];
            }
            _ => out.push_str(OPEN),
        }
    }
    out.push_str(rest);
    out
}

/// Past the limit the text is cut and a hash of the whole stands for the rest, so any change still changes it.
pub fn bounded(text: String) -> String {
    if js::utf16_len(&text) <= SIGNATURE_LIMIT {
        return text;
    }
    format!(
        "{} ... #{}",
        js::slice_utf16(&text, 0, SIGNATURE_LIMIT),
        &sha256(&text)[..12]
    )
}

/// A code token of a file: where it is and its text.
pub struct Token {
    pub start: u32,
    pub end: u32,
    pub text: Cow<'static, str>,
}

/// The tokens the scanner cannot tell without the parser: the parts of a template after a substitution, regular
/// expressions, JSX text and strings (a JSX attribute has no escapes), in source order.
fn parsed_tokens(n: P<Node>, out: &mut Vec<Token>) {
    let k = n.kind();
    if k == Kind::JsxText {
        // its own whitespace is text; a line break and the indentation around it are layout
        let (from, to) = (n.pos().expect_source("parsed node"), end(n));
        let sf = ast::get_source_file_of_node(n).expect("node in a file");
        let text = &sf.text()[from as usize..to as usize];
        let last = text.split('\n').count() - 1;
        let lines: Vec<&str> = text
            .split('\n')
            .enumerate()
            .map(|(i, l)| if i > 0 { l.trim_start() } else { l })
            .enumerate()
            .map(|(i, l)| if i < last { l.trim_end() } else { l })
            .filter(|l| !l.is_empty())
            .collect();
        out.push(Token {
            start: from,
            end: to,
            text: Cow::Owned(lines.join(" ")),
        });
        return;
    }
    if matches!(
        k,
        Kind::TemplateMiddle
            | Kind::TemplateTail
            | Kind::RegularExpressionLiteral
            | Kind::StringLiteral
    ) {
        let sf = ast::get_source_file_of_node(n).expect("node in a file");
        let (from, to) = (start(n), end(n));
        out.push(Token {
            start: from,
            end: to,
            text: Cow::Borrowed(&sf.text()[from as usize..to as usize]),
        });
        return;
    }
    for c in children(n) {
        parsed_tokens(c, out);
    }
}

/// Every code token of a file in order, comments and layout left out: the scanner's, with those only the parser can
/// tell taken from the tree.
pub fn code_tokens(sf: P<SourceFile>) -> Vec<Token> {
    let mut parsed = Vec::new();
    parsed_tokens(sf.as_node(), &mut parsed);
    parsed.retain(|t| t.start < t.end);
    parsed.sort_by_key(|t| t.start);
    let mut parsed = parsed.into_iter().peekable();
    let mut sc = Scanner::new();
    sc.set_text(sf.text());
    sc.set_script_target(ScriptTarget::LATEST);
    sc.set_language_variant(sf.language_variant());
    sc.set_skip_trivia(true);
    let mut out = Vec::new();
    loop {
        let k = sc.scan();
        let at = if k == Kind::EndOfFile {
            u32::MAX
        } else {
            sc.token_start()
        };
        if let Some(t) = parsed.next_if(|t| t.start <= at) {
            sc.reset_token_state(t.end);
            if !t.text.is_empty() {
                out.push(t);
            }
            continue;
        }
        if k == Kind::EndOfFile {
            return out;
        }
        out.push(Token {
            start: at,
            end: sc.token_end(),
            text: Cow::Borrowed(sc.token_text()),
        });
    }
}

/// The tokens that start in [from, to).
pub fn tokens_in(tokens: &[Token], from: u32, to: u32) -> &[Token] {
    let a = tokens.partition_point(|t| t.start < from);
    let b = tokens.partition_point(|t| t.start < to);
    &tokens[a..b.max(a)]
}

/// The contract of an interface, type alias or enum: its tokens without comments and export modifiers.
fn declaration_text(tokens: &[Token], node: P<Node>) -> String {
    tokens_in(tokens, start(node), end(node))
        .iter()
        .map(|t| t.text.as_ref())
        .skip_while(|t| matches!(*t, "export" | "default" | "declare"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Outermost bodies of functions, methods, constructors, accessors and arrows below n, in source order.
fn body_spans(n: P<Node>, out: &mut Vec<(u32, u32, &'static str)>) {
    for c in children(n) {
        if ast::is_function_like(c)
            && let Some(body) = c.body()
        {
            out.push((start(body), end(body), "body"));
        } else {
            body_spans(c, out);
        }
    }
}

/// What other files can see of a TypeScript file: its code tokens with every function body replaced by a marker
/// (initializers, types, declarations and decorators stay), and the id, kind, export status, decorators and the
/// checker's printed signature of every symbol (a signature carries a return type inferred from a body, and an id of
/// an anonymous callback its line). Editing a body without changing any of these leaves it unchanged. A call that
/// resolves through a type that prints the same from different declarations is the one case it cannot tell apart.
pub fn interface_hash(sf: P<SourceFile>, symbols: &[SymbolFact]) -> String {
    let mut bodies = Vec::new();
    body_spans(sf.as_node(), &mut bodies);
    let tokens = token_text(&code_tokens(sf), 0, end(sf.as_node()), &bodies);
    let mut parts = vec![js::quote(&tokens)];
    for s in symbols {
        parts.push(format!(
            "[{},{},{},{},{}]",
            js::quote(&s.id),
            js::quote(&s.kind),
            s.exported,
            js::quote(&s.signature),
            js::quote(&s.decorators.join(","))
        ));
    }
    sha256(&parts.join(","))
}

/// Code tokens in [start, end), skipping comments and whitespace. Nested symbols are replaced by their kind, so a
/// parent's hash does not change when a child changes or moves (anonymous callback ids carry their line).
fn token_text(tokens: &[Token], from: u32, to: u32, nested: &[(u32, u32, &str)]) -> String {
    let mut out: Vec<&str> = Vec::new();
    let mut i = 0;
    for t in tokens_in(tokens, from, to) {
        while i < nested.len() && nested[i].1 <= t.start {
            i += 1;
        }
        if let Some(&(s, _, kind)) = nested.get(i)
            && s <= t.start
        {
            if out.last() != Some(&kind) {
                out.push(kind);
            }
            continue;
        }
        out.push(&t.text);
    }
    out.join(" ")
}

/// Fills bodyHash: each symbol hashes its own tokens with its direct children replaced by placeholders.
fn hash_bodies(tokens: &[Token], sorted: &mut [Collected]) {
    let spans: Vec<(u32, u32)> = sorted.iter().map(|c| (c.start, c.end)).collect();
    let mut same: HashMap<(u32, u32), usize> = HashMap::new();
    for s in &spans {
        *same.entry(*s).or_default() += 1;
    }
    let mut hashes = Vec::with_capacity(sorted.len());
    for (ci, c) in sorted.iter().enumerate() {
        // the others inside c, in sorted order; direct when no other of them (a different one) contains it
        let inside: Vec<usize> = (0..spans.len())
            .filter(|&o| o != ci && spans[o].0 >= c.start && spans[o].1 <= c.end)
            .collect();
        let mut max_end: Option<u32> = None;
        let mut direct = Vec::new();
        for &o in &inside {
            let (s, e) = spans[o];
            // another inside with the identical range contains it; so does an earlier one (sorted by start, then
            // longest first) reaching at least as far
            let twin = same[&(s, e)] > if (c.start, c.end) == (s, e) { 2 } else { 1 };
            if !twin && max_end.is_none_or(|m| m < e) {
                direct.push((s, e, sorted[o].fact.kind.as_str()));
            }
            max_end = Some(max_end.map_or(e, |m| m.max(e)));
        }
        hashes.push(sha256(&token_text(tokens, c.start, c.end, &direct)));
    }
    for (c, h) in sorted.iter_mut().zip(hashes) {
        c.fact.body_hash = h;
    }
}

struct Collector<'a> {
    project: &'a Project,
    file: &'a str,
    sf: P<SourceFile>,
    tokens: &'a [Token],
    checker: &'a mut Checker,
    out: Vec<Collected>,
    used: HashSet<String>,
    exports: HashSet<P<Symbol>>,
}

impl<'a> Collector<'a> {
    fn collect(
        project: &'a Project,
        file: &'a str,
        sf: P<SourceFile>,
        tokens: &'a [Token],
        checker: &'a mut Checker,
    ) -> Vec<Collected> {
        let mut exports = HashSet::new();
        if let Some(m) = checker.get_symbol_at_location_exported(sf.as_node()) {
            for e in checker.get_exports_of_module_exported(m) {
                exports.insert(e);
                if e.flags().intersects(SymbolFlags::Alias) {
                    exports.insert(checker.get_aliased_symbol(e));
                }
            }
        }
        let mut c = Collector {
            project,
            file,
            sf,
            tokens,
            checker,
            out: Vec::new(),
            used: HashSet::new(),
            exports,
        };
        let sf_end = end(sf.as_node());
        c.out.push(Collected {
            fact: SymbolFact {
                id: module_id(file),
                kind: "module".into(),
                name: MODULE_NAME.into(),
                file: file.to_string(),
                range: range_of(sf, 0, sf_end),
                exported: false,
                signature: String::new(),
                body_hash: String::new(),
                decorators: Vec::new(),
                concealed: String::new(),
            },
            start: 0,
            end: sf_end,
        });
        c.used.insert(MODULE_NAME.into());
        for &s in sf.as_node().statements() {
            if !is_reparsed(s) {
                c.visit(s, &[]);
            }
        }
        c.out
    }

    fn is_exported(&mut self, name: Option<P<Node>>) -> bool {
        let Some(name) = name else { return false };
        let Some(s) = self.checker.get_symbol_at_location_exported(name) else {
            return false;
        };
        self.exports.contains(&s) || {
            let e = self.checker.get_export_symbol_of_symbol(s);
            self.exports.contains(&e)
        }
    }

    fn signature(&mut self, kind: &str, node: P<Node>, name: Option<P<Node>>) -> String {
        let c = &mut *self.checker;
        let text = match kind {
            "interface" | "type" | "enum" => declaration_text(self.tokens, node),
            "class" => {
                let sym = name.and_then(|n| c.get_symbol_at_location_exported(n));
                let t = match sym {
                    Some(s) => c
                        .get_type_of_symbol_at_location(s, Some(node))
                        .expect("type of a symbol"),
                    None => c.get_type_at_location(node),
                };
                let sigs = c
                    .get_signatures_of_type_exported(t, SignatureKind::Construct)
                    .to_vec();
                sigs.into_iter()
                    .map(|s| c.signature_to_string_ex(s, Some(node), SIGNATURE_FLAGS, None))
                    .collect::<Vec<_>>()
                    .join("; ")
            }
            "variable" | "field" => {
                let t = c.get_type_at_location(name.unwrap_or(node));
                c.type_to_string_ex(t, Some(node), SIGNATURE_FLAGS, None)
            }
            _ => {
                let f = if matches!(
                    node.kind(),
                    Kind::VariableDeclaration
                        | Kind::PropertyAssignment
                        | Kind::PropertyDeclaration
                ) {
                    initializer(node)
                } else {
                    Some(node)
                };
                let sym = name.and_then(|n| c.get_symbol_at_location_exported(n));
                let overloaded = sym.is_some_and(|s| s.declarations().len() > 1)
                    && node.kind() == Kind::FunctionDeclaration;
                let sigs = if overloaded {
                    let t = c
                        .get_type_of_symbol_at_location(sym.unwrap(), Some(node))
                        .expect("type of a symbol");
                    c.get_signatures_of_type_exported(t, SignatureKind::Call)
                        .to_vec()
                } else if let Some(f) = f.filter(|f| ast::is_function_like(*f)) {
                    vec![c.get_signature_from_declaration_exported(f)]
                } else {
                    Vec::new()
                };
                sigs.into_iter()
                    .map(|s| c.signature_to_string_ex(s, Some(node), SIGNATURE_FLAGS, None))
                    .collect::<Vec<_>>()
                    .join("; ")
            }
        };
        let text = text
            .split(&format!("{}/", self.project.root))
            .collect::<Vec<_>>()
            .join(&self.project.prefix);
        bounded(root_relative_specifiers(&text, self.file))
    }

    fn add(
        &mut self,
        prefix: &[String],
        name: &str,
        kind: &'static str,
        node: P<Node>,
        name_node: Option<P<Node>>,
        exported: bool,
    ) -> Vec<String> {
        let mut qualified = prefix
            .iter()
            .map(String::as_str)
            .chain([name])
            .collect::<Vec<_>>()
            .join(".");
        let s = start(node);
        if self.used.contains(&qualified) {
            qualified = format!("{qualified}@{}", line_of(self.sf, s));
        }
        self.used.insert(qualified.clone());
        let e = end(node);
        let signature = self.signature(kind, node, name_node);
        self.out.push(Collected {
            fact: SymbolFact {
                id: symbol_id(self.file, &qualified),
                kind: kind.into(),
                name: name.into(),
                file: self.file.to_string(),
                range: range_of(self.sf, s, e),
                exported,
                signature,
                body_hash: String::new(),
                decorators: decorator_names(self.sf, node),
                concealed: String::new(),
            },
            start: s,
            end: e,
        });
        let last = if prefix.is_empty() {
            qualified
        } else {
            qualified[prefix.join(".").len() + 1..].to_string()
        };
        let mut v = prefix.to_vec();
        v.push(last);
        v
    }

    fn visit_children(&mut self, n: P<Node>, prefix: &[String]) {
        for c in children(n) {
            self.visit(c, prefix);
        }
    }

    fn visit_class(
        &mut self,
        node: P<Node>,
        name: &str,
        prefix: &[String],
        decl: P<Node>,
        exported: bool,
    ) {
        let name_node = decl_name(node).or_else(|| {
            if decl.kind() == Kind::VariableDeclaration {
                decl_name(decl)
            } else {
                None
            }
        });
        let inner = self.add(prefix, name, "class", decl, name_node, exported);
        for &m in node.members() {
            if is_reparsed(m) {
                continue;
            }
            let mn = decl_name(m);
            let member_name = name_text(mn);
            let member_exported = exported
                && !has_modifier(m, Kind::PrivateKeyword)
                && !mn.is_some_and(|n| n.kind() == Kind::PrivateIdentifier);
            let k = m.kind();
            if let Some(member_name) = member_name {
                if matches!(
                    k,
                    Kind::MethodDeclaration | Kind::GetAccessor | Kind::SetAccessor
                ) && let Some(body) = m.body()
                {
                    let p = self.add(&inner, member_name, "method", m, mn, member_exported);
                    self.visit_children(body, &p);
                    continue;
                }
                if k == Kind::MethodDeclaration
                    && has_modifier(m, Kind::AbstractKeyword)
                    && !self
                        .used
                        .contains(&format!("{}.{member_name}", inner.join(".")))
                {
                    // an abstract method: the target of calls through the base type (an overload signature without body is not)
                    self.add(&inner, member_name, "method", m, mn, member_exported);
                    continue;
                }
                if k == Kind::PropertyDeclaration && is_fn_init(initializer(m)) {
                    let init = initializer(m).unwrap();
                    let kind = if init.kind() == Kind::ArrowFunction {
                        "arrow"
                    } else {
                        "method"
                    };
                    let p = self.add(&inner, member_name, kind, m, mn, member_exported);
                    self.visit_children(init, &p);
                    continue;
                }
                if k == Kind::PropertyDeclaration && !has_modifier(m, Kind::DeclareKeyword) {
                    let field = self.add(&inner, member_name, "field", m, mn, member_exported);
                    if let Some(init) = initializer(m) {
                        self.visit(init, &field);
                    }
                    continue;
                }
            }
            self.visit_children(m, &inner);
        }
    }

    fn visit_object_literal(&mut self, node: P<Node>, prefix: &[String], exported: bool) {
        for &p in node.properties() {
            if is_reparsed(p) {
                continue;
            }
            let pn = decl_name(p);
            if let Some(name) = name_text(pn) {
                if p.kind() == Kind::MethodDeclaration
                    && let Some(body) = p.body()
                {
                    let q = self.add(prefix, name, "method", p, pn, exported);
                    self.visit_children(body, &q);
                    continue;
                }
                if p.kind() == Kind::PropertyAssignment && is_fn_init(initializer(p)) {
                    let init = initializer(p).unwrap();
                    let kind = if init.kind() == Kind::ArrowFunction {
                        "arrow"
                    } else {
                        "method"
                    };
                    let q = self.add(prefix, name, kind, p, pn, exported);
                    self.visit_children(init, &q);
                    continue;
                }
                if p.kind() == Kind::PropertyAssignment
                    && let Some(init) =
                        initializer(p).filter(|i| i.kind() == Kind::ObjectLiteralExpression)
                {
                    let mut q = prefix.to_vec();
                    q.push(name.to_string());
                    self.visit_object_literal(init, &q, exported);
                    continue;
                }
            }
            self.visit_children(p, prefix);
        }
    }

    fn visit(&mut self, node: P<Node>, prefix: &[String]) {
        let top = prefix.is_empty();
        match node.kind() {
            Kind::FunctionDeclaration => {
                let Some(body) = node.body() else { return };
                let is_default = has_modifier(node, Kind::DefaultKeyword);
                let nn = decl_name(node);
                let Some(name) = nn.map(|n| n.text()).or(is_default.then_some("default")) else {
                    return self.visit_children(body, prefix);
                };
                let exported = is_default || self.is_exported(nn);
                let p = self.add(prefix, name, "function", node, nn, exported);
                self.visit_children(body, &p)
            }
            Kind::ClassDeclaration => {
                let is_default = has_modifier(node, Kind::DefaultKeyword);
                let nn = decl_name(node);
                let Some(name) = nn.map(|n| n.text()).or(is_default.then_some("default")) else {
                    return self.visit_children(node, prefix);
                };
                let exported = is_default || self.is_exported(nn);
                self.visit_class(node, name, prefix, node, exported)
            }
            Kind::InterfaceDeclaration | Kind::TypeAliasDeclaration | Kind::EnumDeclaration => {
                let kind = match node.kind() {
                    Kind::InterfaceDeclaration => "interface",
                    Kind::TypeAliasDeclaration => "type",
                    _ => "enum",
                };
                let nn = decl_name(node);
                let exported = has_modifier(node, Kind::DefaultKeyword) || self.is_exported(nn);
                let inner = self.add(
                    prefix,
                    nn.expect("declaration name").text(),
                    kind,
                    node,
                    nn,
                    exported,
                );
                if node.kind() == Kind::EnumDeclaration {
                    for &m in node.members() {
                        if let Some(n) = name_text(decl_name(m)) {
                            self.add(&inner, n, "field", m, decl_name(m), exported);
                        }
                    }
                }
                // interface members are what calls through the interface type target (dispatched via overrides
                // edges); an overloaded member is one symbol, at its first signature
                if node.kind() == Kind::InterfaceDeclaration {
                    let mut seen = HashSet::new();
                    for &m in node.members() {
                        let Some(n) = name_text(decl_name(m)) else {
                            continue;
                        };
                        if is_reparsed(m) || !seen.insert(n) {
                            continue;
                        }
                        match m.kind() {
                            Kind::MethodSignature => {
                                self.add(&inner, n, "method", m, decl_name(m), exported);
                            }
                            Kind::PropertySignature => {
                                self.add(&inner, n, "field", m, decl_name(m), exported);
                            }
                            _ => {}
                        }
                    }
                }
            }
            Kind::VariableDeclaration
                if decl_name(node).is_some_and(|n| n.kind() == Kind::Identifier) =>
            {
                let nn = decl_name(node).unwrap();
                let name = nn.text();
                let init = initializer(node);
                let exported = top && self.is_exported(Some(nn));
                if is_fn_init(init) {
                    let init = init.unwrap();
                    let kind = if init.kind() == Kind::ArrowFunction {
                        "arrow"
                    } else {
                        "function"
                    };
                    let p = self.add(prefix, name, kind, node, Some(nn), exported);
                    return self.visit_children(init, &p);
                }
                if let Some(i) = init.filter(|i| i.kind() == Kind::ClassExpression) {
                    return self.visit_class(i, name, prefix, node, exported);
                }
                if let Some(i) = init.filter(|i| i.kind() == Kind::ObjectLiteralExpression) {
                    let inner = if top {
                        self.add(prefix, name, "variable", node, Some(nn), exported)
                    } else {
                        let mut v = prefix.to_vec();
                        v.push(name.to_string());
                        v
                    };
                    return self.visit_object_literal(i, &inner, exported);
                }
                if top {
                    let p = self.add(prefix, name, "variable", node, Some(nn), exported);
                    if let Some(i) = init {
                        self.visit(i, &p);
                    }
                    return;
                }
                self.visit_children(node, prefix)
            }
            Kind::ExportAssignment if is_fn_init(expression(node)) => {
                let e = expression(node).unwrap();
                let kind = if e.kind() == Kind::ArrowFunction {
                    "arrow"
                } else {
                    "function"
                };
                let p = self.add(prefix, "default", kind, e, None, true);
                self.visit_children(e, &p)
            }
            Kind::ArrowFunction | Kind::FunctionExpression => {
                if let Some(role) = anonymous_callback_role(node) {
                    let name = format!("callback@{}", line_of(self.sf, start(node)));
                    let p = self.add(prefix, &name, role, node, None, false);
                    return self.visit_children(node, &p);
                }
                self.visit_children(node, prefix)
            }
            _ => self.visit_children(node, prefix),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::testkit::{Scenario, diff_symbols};
    use crate::workspace::{discover_files, load_workspace};
    use skim_core::js::{self, Value};

    fn tokens_of(name: &str, text: &str) -> Vec<String> {
        let region = tsrs_core::arena::Region::new_scratch(64 << 10);
        let _scratch = region.enter_scratch();
        let sf = tsrs_parser::parse_source_file(
            ast::SourceFileParseOptions {
                file_name: name.into(),
                path: tsrs_core::tspath::Path::new(name),
                ..Default::default()
            },
            text,
            tsrs_core::ensure_script_kind_from_file_name(name),
        );
        code_tokens(sf)
            .into_iter()
            .map(|t| t.text.into_owned())
            .collect()
    }

    /// Code after a template, a regular expression or JSX text is read as code: what each holds never opens a string,
    /// a template or a comment for the scanner.
    #[test]
    fn tokens_after_templates_regular_expressions_and_jsx_text_are_code() {
        let t = tokens_of(
            "/a.ts",
            "f(`${amount.toFixed(2)} ${CURRENCY}`); x = `$${(c / 100)}`; y = `a`;",
        );
        assert_eq!(
            t,
            [
                "f", "(", "`${", "amount", ".", "toFixed", "(", "2", ")", "} ${", "CURRENCY", "}`",
                ")", ";", "x", "=", "`$${", "(", "c", "/", "100", ")", "}`", ";", "y", "=", "`a`",
                ";"
            ]
        );
        assert_eq!(
            tokens_of("/a.ts", "a = `x${ { k: `${b}}` } }y`; // c\nz"),
            [
                "a", "=", "`x${", "{", "k", ":", "`${", "b", "}}`", "}", "}y`", ";", "z"
            ]
        );
        assert_eq!(
            tokens_of("/a.ts", "r = /['\"`/*]\\//g; s = a / b / c; /* c */ q"),
            [
                "r",
                "=",
                "/['\"`/*]\\//g",
                ";",
                "s",
                "=",
                "a",
                "/",
                "b",
                "/",
                "c",
                ";",
                "q"
            ]
        );
        assert_eq!(
            tokens_of("/a.tsx", "j = <a t=\"\\\">\n  don't // `go`\n  {v}</a>; k"),
            [
                "j",
                "=",
                "<",
                "a",
                "t",
                "=",
                "\"\\\"",
                ">",
                "don't // `go`",
                "{",
                "v",
                "}",
                "</",
                "a",
                ">",
                ";",
                "k"
            ]
        );
    }

    /// Symbols of every project file against the reference's SymbolTable (yp/factgen.ts).
    #[test]
    fn symbols_match_reference() {
        let cases = js::parse_json(include_str!("../../tests/fixtures/ts-facts.json")).unwrap();
        let mut failures = Vec::new();
        let mut deltas = std::collections::BTreeMap::new();
        for sc in cases.as_array().unwrap() {
            let scenario = Scenario::create(sc, "sym");
            let name = sc
                .as_object()
                .unwrap()
                .get("name")
                .unwrap()
                .as_str()
                .unwrap();
            let ws = load_workspace(&scenario.dir).unwrap();
            let want_projects = sc
                .as_object()
                .unwrap()
                .get("projects")
                .unwrap()
                .as_array()
                .unwrap();
            for (wp, want) in ws.projects.iter().zip(want_projects) {
                let project = Project::load(wp, &discover_files(&ws, wp).unwrap()).unwrap();
                let table = SymbolTable::new(&project);
                let cx = Checkers::new(&project);
                for (f, w) in want
                    .as_object()
                    .unwrap()
                    .get("facts")
                    .unwrap()
                    .as_object()
                    .unwrap()
                    .iter()
                {
                    let want_syms = w
                        .as_object()
                        .unwrap()
                        .get("symbols")
                        .unwrap()
                        .as_array()
                        .unwrap();
                    let got: Vec<Value> = table
                        .for_file(&f, &cx)
                        .unwrap()
                        .symbols
                        .iter()
                        .map(SymbolFact::to_js)
                        .collect();
                    diff_symbols(
                        &format!("{name} {f}"),
                        &got,
                        want_syms,
                        &mut deltas,
                        &mut failures,
                    );
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        // the approved printer deltas this fixture shows; a new one is a change to classify, not to absorb
        assert_eq!(
            deltas,
            [("package-path", 2), ("union-order", 1)]
                .into_iter()
                .collect()
        );
    }
}
