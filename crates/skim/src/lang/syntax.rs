//! Syntax-level facts of the tree-sitter languages of one workspace project (SyntaxProject of src/lang/syntax.ts):
//! symbols, imports resolved to project files from their literal paths, and calls resolved through lexical scopes,
//! declared or inferred types and the class hierarchy (see scope.rs). Files are parsed once and cached.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::{IndexMap, IndexSet};

use super::args::{Arg, Decorator, args_of, decorator_of, rust_attribute};
use super::catalog::{
    CallView, Catalog, EntryMatch, EntryView, On, Pattern, match_effect, match_entries,
};
use super::layout::{PackageLayout, dir_of, is_sibling, package_ext};
use super::occurrences::{Occurrence, collect_occurrences, field_decls, range_of};
use super::overload::{self, Fit};
use super::scope::{
    DefScope, DefView, Expr, FileScopes, Held, Local, Slot, TypeRef, analyze_scopes, expr_of,
    held_by, implicit_this, operands,
};
use super::specs::{LanguageSpec, try_spec};
use super::tree::{self, Node};
use crate::lsp::LspSite;
use crate::reads::Reads;
use skim_core::js;
use skim_core::model::{
    DYNAMIC_MEMBER_ACCESS, EdgeFact, EffectFact, EntryPointFact, MODULE_NAME, Provenance, Range,
    RefFact, SymbolFact, module_id, sha256, symbol_id,
};
use skim_core::sort::sort_by;
use skim_core::{keys, re};

/// Confidence of call edges from the scope resolver (provenance "scope").
pub const TYPED_CONFIDENCE: f64 = 0.85;
const HIERARCHY_CONFIDENCE: f64 = 0.75;
pub const DISPATCH_CONFIDENCE: f64 = 0.7;
pub const NAME_CONFIDENCE: f64 = 0.6;
const UNRESOLVED_CONFIDENCE: f64 = 0.3;
/// The detail of an unresolved call through a parameter, a variable or a field that holds a function.
pub const FUNCTION_VALUE: &str = "call through a function value";
/// The detail of an unresolved call on a receiver whose type is not known, or that has no such member.
pub const UNKNOWN_MEMBER: &str = "no member of that name is known for the receiver";
/// A call whose function is itself computed, so that it has no name to look up.
struct Computed {
    def: Option<usize>,
    line: i64,
    /// The call that gives the function; None for an element.
    made_by: Option<Expr>,
    text: String,
}

/// Effects and entry points matched by file-level imports only.
const SYNTAX_CONFIDENCE: f64 = 0.6;
/// Bound on nested type inference.
const MAX_INFER_DEPTH: usize = 8;
const IMPORT_CONFIDENCE: f64 = 0.9;
const IMPORTED_MATCH_CONFIDENCE: f64 = 0.8;

#[derive(Clone, Debug)]
pub struct Def {
    pub qualified: String,
    pub name: String,
    pub kind: &'static str,
    pub range: Range,
    pub start: usize,
    pub end: usize,
    pub exported: bool,
    pub signature: String,
    pub body_hash: String,
    /// Qualified name of the class whose member this is, for calls through self/this.
    pub owner: Option<String>,
    pub decorators: Vec<Decorator>,
    pub scope: DefScope,
}

impl DefView for Def {
    fn qualified(&self) -> &str {
        &self.qualified
    }
    fn kind(&self) -> &str {
        self.kind
    }
    fn start(&self) -> usize {
        self.start
    }
    fn end(&self) -> usize {
        self.end
    }
    fn owner(&self) -> Option<&str> {
        self.owner.as_deref()
    }
    fn decorator_names(&self) -> Vec<&str> {
        self.decorators.iter().map(|d| d.name.as_str()).collect()
    }
    fn scope(&self) -> &DefScope {
        &self.scope
    }
    fn scope_mut(&mut self) -> &mut DefScope {
        &mut self.scope
    }
}

/// What an imported local name refers to.
#[derive(Clone, Debug, PartialEq)]
enum Binding {
    Module {
        files: Vec<String>,
        ext: Option<String>,
    },
    Name {
        files: Vec<String>,
        name: String,
        ext: Option<String>,
    },
}

#[derive(Clone, Debug)]
struct Import {
    line: i64,
    specifier: String,
    files: Vec<String>,
    ext: Option<String>,
    bindings: Vec<(String, Binding)>,
    star: bool,
}

#[derive(Clone, Debug)]
struct Call {
    line: i64,
    start_col: i64,
    name_line: i64,
    name_col: i64,
    pos: usize,
    callee: String,
    receiver: Option<String>,
    recv: Option<Expr>,
    opaque: bool,
    /// The receiver is a literal of a builtin type.
    builtin: bool,
    is_new: bool,
    def: Option<usize>,
    range: Range,
    args: Vec<Arg>,
    /// One operand per argument (scope::operands), for picking among overloads.
    operands: Vec<Option<Expr>>,
}

#[derive(Clone, Debug)]
struct FieldDef {
    qualified: String,
    name: String,
    owner: String,
    range: Range,
    exported: bool,
    signature: String,
    body_hash: String,
    decorators: Vec<String>,
}

struct ParsedFile {
    file: String,
    lang: &'static str,
    /// sha256 of the text parsed.
    hash: String,
    lines: i64,
    last_col: i64,
    defs: Vec<Rc<Def>>,
    fields: Vec<FieldDef>,
    occurrences: Vec<Occurrence>,
    imports: Vec<Import>,
    calls: Vec<Call>,
    /// Calls of what an element or another call gives: xs[0](), make()().
    computed: Vec<Computed>,
    scopes: FileScopes,
    /// The positions in scopes.locals of the locals of each name.
    locals_by_name: IndexMap<String, Vec<usize>>,
    bindings: HashMap<String, Binding>,
    module_table: Option<String>,
    /// A Go file's package clause: it names the unaliased imports of its package in other files.
    package: Option<String>,
}

impl ParsedFile {
    /// The locals named name, in the order of scopes.locals.
    fn locals_named(&self, name: &str) -> impl Iterator<Item = &Local> {
        let at = self.locals_by_name.get(name).map_or(&[][..], Vec::as_slice);
        at.iter().map(|&i| &self.scopes.locals[i])
    }
}

/// The innermost definition a node is in.
fn def_around(defs: &[Def], n: &Node) -> Option<usize> {
    let mut def: Option<usize> = None;
    for (i, d) in defs.iter().enumerate() {
        if d.start <= n.start()
            && n.end() <= d.end
            && def.is_none_or(|b| d.end - d.start <= defs[b].end - defs[b].start)
        {
            def = Some(i);
        }
    }
    def
}

/// See Computed, of the languages that record unresolved calls.
fn computed_calls(lang: &str, spec: &LanguageSpec, root: Node, defs: &[Def]) -> Vec<Computed> {
    if !super::records_unresolved(Some(lang)) {
        return vec![];
    }
    root.descendants_of_type(&["call", "call_expression"])
        .into_iter()
        .filter_map(|n| {
            let f = n.field("function")?;
            let made = matches!(f.kind(), "call" | "call_expression");
            (made || matches!(f.kind(), "subscript" | "index_expression")).then(|| Computed {
                def: def_around(defs, &n),
                line: f.end_pos().row as i64 + 1,
                made_by: if made {
                    expr_of(lang, Some(f), spec.self_names)
                } else {
                    None
                },
                text: js::slice_utf16(&js::collapse_ws(&f.text()), 0, 60),
            })
        })
        .collect()
}

/// The types Go and Python declare in every file.
fn predeclared(lang: &str, name: &str) -> bool {
    match lang {
        "go" => matches!(
            name,
            "any"
                | "bool"
                | "byte"
                | "comparable"
                | "complex64"
                | "complex128"
                | "error"
                | "float32"
                | "float64"
                | "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "rune"
                | "string"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "uintptr"
        ),
        "python" => matches!(
            name,
            "bool"
                | "bytearray"
                | "bytes"
                | "complex"
                | "dict"
                | "float"
                | "frozenset"
                | "int"
                | "list"
                | "range"
                | "set"
                | "str"
                | "tuple"
        ),
        _ => false,
    }
}

/// Whether a Go package outside the project is not of the standard library.
fn third_party(package: &str) -> bool {
    package
        .split('/')
        .next()
        .is_some_and(|host| host.contains('.'))
}

/// Whether a type of the Go standard library is known to be no interface and to have no field that holds a function:
/// what a call on it names is then a method of that type.
fn concrete(package: &str, ty: &str) -> bool {
    match package {
        "bytes" | "container/list" | "log" | "math/big" | "net/http/httptest" | "net/url"
        | "regexp" | "strings" | "sync/atomic" | "text/template" | "time" => true,
        "database/sql" => !matches!(ty, "Result" | "Scanner"),
        "os" => ty == "File",
        "sync" => !matches!(ty, "Locker" | "Pool"),
        _ => false,
    }
}

/// Whether a function of a package outside the project may be generic, so that its result may be a value of the
/// project: any third-party one, whose signature is not read, and those of the standard library that are.
fn may_return_project_value(lang: &str, package: &str, name: &str) -> bool {
    lang == "go"
        && (third_party(package)
            || matches!(
                package,
                "cmp" | "iter" | "maps" | "slices" | "unique" | "weak"
            )
            || matches!(
                (package, name),
                ("errors", "AsType") | ("sync", "OnceValue" | "OnceValues")
            ))
}

/// The package a Go file's clause declares.
fn go_package_clause(text: &str) -> Option<String> {
    re!(r"^package\s+(\w+)", "m")
        .exec(text)
        .and_then(|m| m.get(1))
}

/// A project class or type in a file.
#[derive(Clone, Debug)]
struct ClassRef {
    file: String,
    def: Rc<Def>,
}

#[derive(Default)]
struct PackageIndex {
    classes: HashMap<String, Vec<ClassRef>>,
    qualified: HashMap<String, Vec<ClassRef>>,
    methods: HashMap<String, Vec<ClassRef>>,
    by_owner: HashMap<String, Vec<ClassRef>>,
    globals: HashMap<String, Vec<String>>,
}

#[derive(Clone, Copy)]
enum PkgMap {
    Classes,
    Qualified,
    Methods,
    ByOwner,
}

/// What an expression evaluates to, as far as scope analysis can tell, with the confidence of that inference.
#[derive(Clone, Debug)]
enum Val {
    Class {
        cref: ClassRef,
        is_static: bool,
        conf: f64,
    },
    /// An external module path (value false) or a value of an external type; ty None when unknown.
    Ext {
        module: String,
        ty: Option<String>,
        value: bool,
        conf: f64,
        gives: Gives,
    },
    Module {
        files: Vec<String>,
        ext: Option<String>,
    },
}

/// What calls on an external value yield.
#[derive(Clone, Debug, Default)]
enum Gives {
    /// Values of the external module.
    #[default]
    Own,
    /// Values that may be the project's: it has type arguments, or a function that may be generic returned it.
    Any,
    /// This from Load: a sync/atomic Pointer to it.
    Pointee(Box<Val>),
}

impl Gives {
    /// Of a value taken from this one.
    fn within(&self) -> Gives {
        match self {
            Gives::Own => Gives::Own,
            Gives::Any | Gives::Pointee(_) => Gives::Any,
        }
    }

    /// What the member name of a value of the external module gives when called.
    fn called(&self, lang: &str, module: &str, name: &str) -> Gives {
        match self {
            Gives::Pointee(_) if name == "Load" => self.clone(),
            Gives::Own if may_return_project_value(lang, module, name) => Gives::Any,
            _ => self.within(),
        }
    }
}

#[derive(Clone, Debug)]
struct Target {
    id: String,
    kind: &'static str,
}

/// A call site as the resolver sees it.
struct Site {
    recv: Option<Expr>,
    opaque: bool,
    name: String,
    pos: usize,
    /// One operand per argument; for a method named as a handler (call false) no arguments are known.
    args: Vec<Option<Expr>>,
    call: bool,
    is_new: bool,
}

#[derive(Clone, Debug, Default)]
struct Resolution {
    targets: Vec<Target>,
    hits: Vec<ClassRef>,
    confidence: f64,
    detail: String,
    module: Option<String>,
    receiver_type: Option<String>,
    ambiguous: bool,
    /// The receiver came from the external module but may be a value of the project (Gives::Any).
    open: bool,
    /// What the member of an external base gives.
    gives: Gives,
}

fn none() -> Resolution {
    Resolution::default()
}

pub struct SyntaxFacts {
    pub symbols: Vec<SymbolFact>,
    pub edges: Vec<EdgeFact>,
    pub effects: Vec<EffectFact>,
    pub entry_points: Vec<EntryPointFact>,
    pub refs: Vec<RefFact>,
    /// Call sites left unresolved or below the typed confidence, for the opt-in LSP backend.
    pub lsp_sites: Vec<LspSite>,
}

const RECEIVER_FIELDS: &[&str] = &[
    "object",
    "operand",
    "value",
    "argument",
    "expression",
    "receiver",
    "scope",
    "path",
];

fn is_comment(t: &str) -> bool {
    t.contains("comment")
}

fn collapse(text: &str) -> String {
    js::collapse_ws(text)
}

fn named_all<'t>(n: Option<Node<'t>>) -> Vec<Node<'t>> {
    n.map(|n| n.named_children()).unwrap_or_default()
}

fn string_content(n: Option<Node>) -> Option<String> {
    let n = n?;
    let t = n.kind();
    if t.contains("string_content") || t.contains("string_fragment") {
        return Some(n.text());
    }
    if matches!(
        t,
        "string"
            | "string_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
            | "encapsed_string"
            | "system_lib_string"
    ) {
        let inner = n
            .named_children()
            .into_iter()
            .find(|c| c.kind().contains("content") || c.kind().contains("fragment"));
        return Some(match inner {
            Some(i) => i.text(),
            None => re!("^[<\"'`]|[>\"'`]$").replace_all(&n.text(), ""),
        });
    }
    n.named_children()
        .into_iter()
        .find_map(|c| string_content(Some(c)))
}

/// The identifier of a Lua file's top-level return statement (return M), or None.
fn lua_module_table(root: Node) -> Option<String> {
    let ret = root
        .named_children()
        .into_iter()
        .find(|c| c.kind() == "return_statement");
    let value = named_all(
        named_all(ret)
            .into_iter()
            .find(|c| c.kind() == "expression_list"),
    )
    .into_iter()
    .next();
    value.filter(|v| v.kind() == "identifier").map(|v| v.text())
}

fn normalize_path(path: &str) -> Option<String> {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            out.pop()?;
        } else {
            out.push(seg);
        }
    }
    Some(out.join("/"))
}

fn last_after(s: &str, sep: char) -> &str {
    s.rfind(sep).map_or(s, |i| &s[i + sep.len_utf8()..])
}

/// String.prototype.slice(0, end) with a possibly negative end, in UTF-16 units.
fn slice_to(s: &str, end: i64) -> String {
    let len = js::utf16_len(s) as i64;
    let e = if end < 0 {
        (len + end).max(0)
    } else {
        end.min(len)
    };
    js::slice_utf16(s, 0, e as usize)
}

fn uniq_sorted(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = items
        .into_iter()
        .collect::<IndexSet<String>>()
        .into_iter()
        .collect();
    js::sort_strings(&mut v);
    v
}

fn java_lang(name: &str) -> bool {
    matches!(
        name,
        "Boolean"
            | "Byte"
            | "Character"
            | "CharSequence"
            | "Class"
            | "Double"
            | "Float"
            | "Integer"
            | "Iterable"
            | "Long"
            | "Math"
            | "Number"
            | "Object"
            | "Process"
            | "ProcessBuilder"
            | "Runtime"
            | "Short"
            | "String"
            | "StringBuffer"
            | "StringBuilder"
            | "System"
            | "Thread"
    )
}

/// "a.b.c" as a name/field chain (self names become self).
fn dotted_expr(text: Option<&str>, pos: usize, self_names: &[&str]) -> Option<Expr> {
    let segs: Vec<String> = re!(r"\.|::|\\|->")
        .split(text?)
        .into_iter()
        .map(|s| s.unwrap_or_default())
        .filter(|s| !s.is_empty())
        .collect();
    let first = segs.first()?;
    let mut e = if self_names.contains(&first.as_str()) {
        Expr::This { pos }
    } else {
        Expr::Name {
            name: first.clone(),
            pos,
        }
    };
    for s in &segs[1..] {
        e = Expr::Field {
            of: Box::new(e),
            name: s.clone(),
            pos,
        };
    }
    Some(e)
}

fn dotted_text(e: &Expr) -> Option<String> {
    match e {
        Expr::Name { name, .. } => Some(name.clone()),
        Expr::Field { of, name, .. } => dotted_text(of).map(|o| format!("{o}.{name}")),
        _ => None,
    }
}

/// A value with its inference confidence capped (module bindings carry none).
fn lowered(v: Val, c: f64) -> Val {
    match v {
        Val::Class {
            cref,
            is_static,
            conf,
        } => Val::Class {
            cref,
            is_static,
            conf: conf.min(c),
        },
        Val::Ext {
            module,
            ty,
            value,
            conf,
            gives,
        } => Val::Ext {
            module,
            ty,
            value,
            conf: conf.min(c),
            gives,
        },
        m => m,
    }
}

fn same_val(a: &Val, b: &Val) -> bool {
    match (a, b) {
        (
            Val::Class {
                cref: x,
                is_static: s,
                ..
            },
            Val::Class {
                cref: y,
                is_static: t,
                ..
            },
        ) => x.file == y.file && x.def.qualified == y.def.qualified && s == t,
        (
            Val::Ext {
                module: m,
                ty: t,
                value: v,
                ..
            },
            Val::Ext {
                module: n,
                ty: u,
                value: w,
                ..
            },
        ) => m == n && t == u && v == w,
        (Val::Module { files: f, ext: e }, Val::Module { files: g, ext: h }) => {
            f.join(",") == g.join(",") && e == h
        }
        _ => false,
    }
}

/// An "overrides" edge found by the scope resolver.
struct Override {
    from_id: String,
    to_id: String,
    line: i64,
    confidence: f64,
    detail: String,
}

fn site_of(call: &Call) -> Site {
    Site {
        recv: call.recv.clone(),
        opaque: call.opaque,
        name: call.callee.clone(),
        pos: call.pos,
        args: call.operands.clone(),
        call: true,
        is_new: call.is_new,
    }
}

/// Version of the import-resolution inputs outside the file graph (go.mod, Cargo.toml) for the Merkle salt.
pub fn syntax_salt_inputs(files: &[String]) -> Vec<String> {
    let mut v: Vec<String> = files
        .iter()
        .filter(|f| re!(r"(^|\/)(go\.mod|Cargo\.toml)$").test(f))
        .cloned()
        .collect();
    js::sort_strings(&mut v);
    v
}

fn lang_of(file: &str) -> Option<&'static str> {
    super::language_of(file)
}

fn edge(
    from_id: &str,
    to_id: &str,
    kind: &str,
    dependency_types: Option<Vec<String>>,
    provenance: Provenance,
) -> EdgeFact {
    EdgeFact {
        from_id: from_id.into(),
        to_id: to_id.into(),
        kind: kind.into(),
        dependency_types,
        provenance,
    }
}

fn prov(
    source: &str,
    file: &str,
    start_line: i64,
    end_line: i64,
    confidence: f64,
    detail: &str,
) -> Provenance {
    Provenance {
        source: source.into(),
        file: file.into(),
        start_line,
        end_line,
        confidence,
        detail: detail.into(),
    }
}

type Shared<T> = RefCell<HashMap<String, T>>;

/// Loads a project file's text (an absolute path of a logical path).
pub type AbsPath = Box<dyn Fn(&str) -> PathBuf>;

pub struct SyntaxProject {
    parsed: Shared<Rc<ParsedFile>>,
    file_set: HashSet<String>,
    layout: PackageLayout,
    files_by_base: HashMap<String, Vec<String>>,
    dirs_by_base: HashMap<String, Vec<String>>,
    packages: Shared<Rc<PackageIndex>>,
    deps: Shared<Rc<Vec<String>>>,
    go_modules: RefCell<HashMap<String, Option<(String, String)>>>,
    /// The package clause the Go files of a directory agree on, by directory (None when they disagree or have none).
    go_packages: Shared<Option<String>>,
    prefix: String,
    abs_path: AbsPath,
    catalog: Rc<Catalog>,
    /// Build flags of C and C++ translation units, from compile_commands.json when the project has one.
    compile: super::compile_db::CompileDb,
    reads: Option<Arc<Reads>>,
}

fn push_to(m: &mut HashMap<String, Vec<String>>, k: &str, v: String) {
    m.entry(k.to_string()).or_default().push(v);
}

impl SyntaxProject {
    /// prefix: logical path prefix of the project ("" or "<name>/"); files: logical paths of every discovered file
    /// of the project (all languages); abs_path: absolute path of a logical path.
    pub fn new(prefix: &str, files: &[String], abs_path: AbsPath, catalog: Rc<Catalog>) -> Self {
        let layout = PackageLayout::new(files);
        let mut dirs_by_base = HashMap::new();
        for d in layout.dirs() {
            push_to(&mut dirs_by_base, last_after(d, '/'), d.to_string());
        }
        let mut sorted = files.to_vec();
        js::sort_strings(&mut sorted);
        let mut files_by_base = HashMap::new();
        for f in sorted {
            push_to(
                &mut files_by_base,
                last_after(&f, '/').to_string().as_str(),
                f.clone(),
            );
        }
        SyntaxProject {
            parsed: RefCell::new(HashMap::new()),
            file_set: files.iter().cloned().collect(),
            layout,
            files_by_base,
            dirs_by_base,
            packages: RefCell::new(HashMap::new()),
            deps: RefCell::new(HashMap::new()),
            go_modules: RefCell::new(HashMap::new()),
            go_packages: RefCell::new(HashMap::new()),
            prefix: prefix.to_string(),
            abs_path,
            catalog,
            compile: super::compile_db::CompileDb::default(),
            reads: None,
        }
    }

    /// Notes what is read. A file that is gone then reads as empty: whoever takes the facts has to compare the notes
    /// with what it expects.
    pub fn noting(mut self, reads: Arc<Reads>) -> Self {
        self.reads = Some(reads);
        self
    }

    /// Resolves C and C++ includes and preprocessor branches with the flags of a compile database.
    pub fn with_compile_db(mut self, db: super::compile_db::CompileDb) -> Self {
        self.compile = db;
        self
    }

    /// True when a preprocessor branch around n is decided false by the -D and -U flags of the file's build: its
    /// text is not compiled. A condition the flags do not decide keeps both branches.
    fn dead_branch(&self, unit: &super::compile_db::Unit, n: Node) -> bool {
        let taken = |p: Node| -> Option<bool> {
            match p.kind() {
                "preproc_ifdef" => {
                    let name = p.field("name")?.text();
                    let on = unit.defined(&name)?;
                    let negated = p.children().iter().any(|c| c.kind() == "#ifndef");
                    Some(on != negated)
                }
                "preproc_if" | "preproc_elif" => unit.condition(&p.field("condition")?.text()),
                _ => None,
            }
        };
        let mut child = n;
        let mut cur = n.parent();
        while let Some(p) = cur {
            if matches!(p.kind(), "preproc_ifdef" | "preproc_if" | "preproc_elif") {
                let in_alternative = p.field("alternative").is_some_and(|a| a.id() == child.id());
                let in_head = p.field("condition").is_some_and(|c| c.id() == child.id())
                    || p.field("name").is_some_and(|c| c.id() == child.id());
                if !in_head {
                    match (taken(p), in_alternative) {
                        (Some(false), false) | (Some(true), true) => return true,
                        _ => {}
                    }
                }
            }
            child = p;
            cur = p.parent();
        }
        false
    }

    /// Build flags of a C or C++ file, or None when the project has no compile database.
    fn build_flags(&self, file: &str) -> Option<super::compile_db::Unit> {
        (!self.compile.units.is_empty()).then(|| self.compile.flags_for(file))
    }

    fn read(&self, file: &str) -> String {
        let path = (self.abs_path)(file);
        let text = crate::fsx::read_utf8(&path);
        let Some(reads) = &self.reads else {
            return text.unwrap_or_else(|e| panic!("{e}"));
        };
        let name = path.to_string_lossy();
        match text {
            Ok(t) => {
                reads.text(&name, &t);
                t
            }
            Err(e) if crate::fsx::is_gone(&e) => {
                reads.missing(&name);
                String::new()
            }
            Err(e) => panic!("{e}"),
        }
    }

    fn file(&self, file: &str) -> Rc<ParsedFile> {
        if let Some(p) = self.parsed.borrow().get(file) {
            return p.clone();
        }
        let p = Rc::new(self.parse(file));
        self.parsed.borrow_mut().insert(file.to_string(), p.clone());
        p
    }

    /// Type of the expression spanning [start, end) (tree-sitter indexes) in a file, as the scope resolver infers it:
    /// a project class by its qualified name, an external type as module.Type (or the module for a value of unknown
    /// type); None when nothing is inferred.
    pub fn type_at(&self, file: &str, start: usize, end: usize) -> Option<String> {
        let p = self.file(file);
        let text = self.read(file);
        let t = tree::parse(p.lang, &text).unwrap_or_else(|e| panic!("{e}"));
        let n = t.root().named_descendant_for_index(start, end);
        let e = n
            .filter(|n| n.start() == start && n.end() == end)
            .and_then(|n| expr_of(p.lang, Some(n), super::specs::spec(p.lang).self_names));
        match e.and_then(|e| self.type_of(&p, &e, 0)) {
            Some(Val::Class { cref, .. }) => Some(cref.def.qualified.clone()),
            Some(Val::Ext { module, ty, .. }) => Some(match ty {
                None => module,
                Some(t) => format!("{module}.{t}"),
            }),
            _ => None,
        }
    }

    /// What other files can see of a file: its definitions with their scope facts (types, bases, field slots, return
    /// expressions), fields, imports and bindings, and its local bindings. Calls and occurrences are the file's own
    /// facts, and a body hash is only the file's. Byte offsets are only ever compared with each other (containment and
    /// order inside one file), so each is replaced by its rank among the file's offsets: an edit that moves them all,
    /// or changes a body without changing what scope analysis recorded, leaves the hash alone. Of the ranges only a
    /// definition's first line stays: the one fact another file's edges take from it (structural overrides).
    pub fn interface_hash(&self, file: &str) -> String {
        let p = self.file(file);
        let mut offsets: Vec<usize> = Vec::new();
        interface_text(&p, &mut |x| {
            offsets.push(x);
            String::new()
        });
        offsets.sort_unstable();
        offsets.dedup();
        sha256(&interface_text(&p, &mut |x| {
            offsets.binary_search(&x).map_or(0, |i| i + 1).to_string()
        }))
    }

    /// sha256 of the text of a file its facts come from (parses the file).
    pub fn source_hash(&self, file: &str) -> String {
        self.file(file).hash.clone()
    }

    /// Project files a file depends on: resolved imports plus same-package files (Go, Java).
    pub fn dependencies(&self, file: &str) -> Rc<Vec<String>> {
        if let Some(d) = self.deps.borrow().get(file) {
            return d.clone();
        }
        let lang = lang_of(file).unwrap_or("");
        let mut all = self.imported_files(file);
        all.extend(self.layout.siblings(file, lang));
        let d = Rc::new(uniq_sorted(all));
        self.deps.borrow_mut().insert(file.to_string(), d.clone());
        d
    }

    /// Sorted project files a file's imports resolve to (parses the file).
    pub fn imported_files(&self, file: &str) -> Vec<String> {
        let p = self.file(file);
        uniq_sorted(
            p.imports
                .iter()
                .flat_map(|i| i.files.iter().cloned())
                .filter(|f| f != file),
        )
    }

    pub fn facts(&self, file: &str) -> SyntaxFacts {
        let p = self.file(file);
        let m = module_id(file);
        let mut symbols = vec![SymbolFact {
            id: m.clone(),
            kind: "module".into(),
            name: MODULE_NAME.into(),
            file: file.into(),
            range: Range {
                start_line: 1,
                start_col: 1,
                end_line: p.lines,
                end_col: p.last_col,
            },
            exported: false,
            signature: String::new(),
            body_hash: String::new(),
            decorators: vec![],
            concealed: String::new(),
        }];
        for d in &p.defs {
            symbols.push(SymbolFact {
                id: symbol_id(file, &d.qualified),
                kind: d.kind.into(),
                name: d.name.clone(),
                file: file.into(),
                range: d.range,
                exported: d.exported,
                signature: d.signature.clone(),
                body_hash: d.body_hash.clone(),
                decorators: d.decorators.iter().map(|x| x.name.clone()).collect(),
                concealed: String::new(),
            });
        }
        for f in &p.fields {
            symbols.push(SymbolFact {
                id: symbol_id(file, &f.qualified),
                kind: "field".into(),
                name: f.name.clone(),
                file: file.into(),
                range: f.range,
                exported: f.exported,
                signature: f.signature.clone(),
                body_hash: f.body_hash.clone(),
                decorators: f.decorators.clone(),
                concealed: String::new(),
            });
        }
        let edges: RefCell<IndexMap<String, EdgeFact>> = RefCell::new(IndexMap::new());
        let add = |from_id: &str,
                   to_id: &str,
                   kind: &str,
                   line: i64,
                   confidence: f64,
                   detail: &str,
                   source: &str| {
            let key = format!("{from_id}|{to_id}|{kind}|{line}");
            let mut e = edges.borrow_mut();
            if !e.contains_key(&key) {
                e.insert(
                    key,
                    edge(
                        from_id,
                        to_id,
                        kind,
                        None,
                        prov(source, file, line, line, confidence, detail),
                    ),
                );
            }
        };
        let add_import = |to_id: &str, line: i64, confidence: f64, detail: &str, ty: &str| {
            let key = format!("{m}|{to_id}|imports|{line}");
            let mut e = edges.borrow_mut();
            if !e.contains_key(&key) {
                e.insert(
                    key,
                    edge(
                        &m,
                        to_id,
                        "imports",
                        Some(vec![ty.into()]),
                        prov("syntax", file, line, line, confidence, detail),
                    ),
                );
            }
        };
        for imp in &p.imports {
            for f in &imp.files {
                add_import(
                    &module_id(f),
                    imp.line,
                    IMPORT_CONFIDENCE,
                    &imp.specifier,
                    "local",
                );
            }
            if imp.files.is_empty() {
                match &imp.ext {
                    Some(ext) => add_import(
                        &format!("ext:{ext}#{MODULE_NAME}"),
                        imp.line,
                        IMPORT_CONFIDENCE,
                        &format!("{} (external)", imp.specifier),
                        "unknown",
                    ),
                    None => add_import(
                        &format!("unresolved:{}", imp.specifier),
                        imp.line,
                        0.5,
                        &format!("unresolved {}", imp.specifier),
                        "unknown",
                    ),
                }
            }
        }
        let resolutions: Vec<Resolution> = p
            .calls
            .iter()
            .map(|c| self.resolve(&p, &site_of(c), 0))
            .collect();
        let mut lsp_sites = Vec::new();
        for (i, call) in p.calls.iter().enumerate() {
            let from_id = match call.def {
                None => m.clone(),
                Some(d) => symbol_id(file, &p.defs[d].qualified),
            };
            let r = &resolutions[i];
            let mut replaces = Vec::new();
            if let Some(why) = self.unsettled(&p, call, r) {
                let to = format!("unresolved:{}", call.callee);
                add(
                    &from_id,
                    &to,
                    "calls",
                    call.line,
                    UNRESOLVED_CONFIDENCE,
                    &why,
                    "scope",
                );
                replaces.push((to, "calls".to_string()));
            }
            for t in &r.targets {
                if t.id == from_id {
                    continue;
                }
                let kind = if call.is_new || t.kind == "class" {
                    "instantiates"
                } else {
                    "calls"
                };
                add(
                    &from_id,
                    &t.id,
                    kind,
                    call.line,
                    r.confidence,
                    &r.detail,
                    "scope",
                );
                replaces.push((t.id.clone(), kind.to_string()));
            }
            if r.targets.is_empty() || r.confidence < TYPED_CONFIDENCE {
                lsp_sites.push(LspSite {
                    file: file.into(),
                    from_id: from_id.clone(),
                    line: call.line,
                    name_line: call.name_line,
                    name_col: call.name_col,
                    replaces,
                });
            }
        }
        for c in &p.computed {
            // a function an external call returns is external as well
            if let Some(Val::Ext {
                gives: Gives::Own, ..
            }) = c.made_by.as_ref().and_then(|e| self.type_of(&p, e, 1))
                && !c.made_by.as_ref().is_some_and(|e| self.loose(&p, e, 1))
            {
                continue;
            }
            let from_id = match c.def {
                None => m.clone(),
                Some(d) => symbol_id(file, &p.defs[d].qualified),
            };
            add(
                &from_id,
                &format!("unresolved:{}", c.text),
                "calls",
                c.line,
                UNRESOLVED_CONFIDENCE,
                FUNCTION_VALUE,
                "scope",
            );
        }
        for o in self.overrides(&p) {
            add(
                &o.from_id,
                &o.to_id,
                "overrides",
                o.line,
                o.confidence,
                &o.detail,
                "scope",
            );
        }
        let (effects, entry_points) =
            self.behavior(&p, &resolutions, &|from_id, to_id, kind, line, detail| {
                add(
                    from_id,
                    to_id,
                    kind,
                    line,
                    IMPORTED_MATCH_CONFIDENCE,
                    detail,
                    "syntax",
                )
            });
        let edges: Vec<EdgeFact> = edges.into_inner().into_values().collect();
        SyntaxFacts {
            symbols: sort_by(symbols, |s| {
                keys![s.range.start_line, s.range.start_col, &s.id]
            }),
            edges: sort_by(edges, |e| {
                keys![&e.from_id, &e.to_id, &e.kind, e.provenance.start_line]
            }),
            refs: self.refs(&p, &resolutions),
            effects,
            entry_points,
            lsp_sites,
        }
    }

    /// Why a call has no target although it may reach the project; None when it has one or is known to be external or
    /// builtin.
    fn unsettled(&self, p: &ParsedFile, call: &Call, r: &Resolution) -> Option<String> {
        if r.ambiguous {
            return Some(r.detail.clone());
        }
        if !r.targets.is_empty() || !super::records_unresolved(Some(p.lang)) {
            return None;
        }
        let name = call.callee.as_str();
        let through_value = Some(FUNCTION_VALUE.to_string());
        let unknown = Some(UNKNOWN_MEMBER.to_string());
        let Some(recv) = &call.recv else {
            if call.opaque {
                return unknown.filter(|_| !call.builtin);
            }
            let within = |pos: usize| enclosing(p, pos).map(|d| d.start);
            let value = match self.local_at(p, name, call.pos) {
                // the calls of a function literal are recorded as those of the function it is written in
                Some(l) => l.held != Held::Closure || within(l.pos) != within(call.pos),
                None => {
                    matches!(p.bindings.get(name), Some(Binding::Name { ext: None, .. }))
                        || self.has_global(&self.star_files(p), name)
                        || self.has_global(&self.layout.siblings(&p.file, p.lang), name)
                }
            };
            return through_value.filter(|_| value);
        };
        match self.type_of(p, recv, 1) {
            Some(Val::Class { cref, .. })
                if self.lineage(&cref, 1).iter().any(|(c, _)| {
                    let cls = c.def.scope.cls.as_ref();
                    cls.is_some_and(|c| c.fields.contains_key(name))
                }) =>
            {
                through_value
            }
            Some(Val::Module { files, .. }) if self.has_global(&files, name) => through_value,
            // any other member of a Go package is a type: the call converts to it
            Some(Val::Module { .. }) if p.lang == "go" => None,
            _ if r.module.is_some() => unknown.filter(|_| r.open),
            _ if self.is_builtin(p, recv, 0) && !self.loose(p, recv, 1) => None,
            _ => unknown,
        }
    }

    /// Whether one of files declares a variable of that name at module or package level.
    fn has_global(&self, files: &[String], name: &str) -> bool {
        files.iter().any(|f| {
            self.exists(f)
                && lang_of(f).and_then(try_spec).is_some()
                && self.file(f).locals_named(name).any(|l| l.global)
        })
    }

    /// Whether an expression without a known type is a value of a builtin type.
    fn is_builtin(&self, p: &ParsedFile, e: &Expr, depth: usize) -> bool {
        match e {
            _ if depth > MAX_INFER_DEPTH => false,
            Expr::Name { name, pos } => self.local_at(p, name, *pos).is_some_and(|l| {
                l.held == Held::Builtin
                    || match (&l.ty, &l.init) {
                        (Some(t), _) => t.qualifier.is_none() && predeclared(p.lang, &t.name),
                        (None, Some(i)) => self.is_builtin(p, i, depth + 1),
                        _ => false,
                    }
            }),
            Expr::Call {
                recv: None,
                name,
                pos,
                ..
            } => {
                predeclared(p.lang, name)
                    && self.local_at(p, name, *pos).is_none()
                    && !p.bindings.contains_key(name)
            }
            // super() of a class without bases is object's
            Expr::Super { pos } => {
                p.lang == "python"
                    && self
                        .owner_at(p, *pos)
                        .and_then(|o| o.def.scope.cls.clone())
                        .is_some_and(|c| c.bases.is_empty())
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------------ effects and entry points

    #[allow(clippy::type_complexity)]
    fn behavior(
        &self,
        p: &ParsedFile,
        resolutions: &[Resolution],
        add_edge: &dyn Fn(&str, &str, &str, i64, &str),
    ) -> (Vec<EffectFact>, Vec<EntryPointFact>) {
        let file = p.file.as_str();
        let m = module_id(file);
        let modules = uniq_sorted(p.imports.iter().filter_map(|i| i.ext.clone()));
        let mut effects: IndexMap<String, EffectFact> = IndexMap::new();
        let entries: RefCell<IndexMap<String, EntryPointFact>> = RefCell::new(IndexMap::new());
        let id_of = |def: Option<usize>| match def {
            None => m.clone(),
            Some(d) => symbol_id(file, &p.defs[d].qualified),
        };
        let add_entry =
            |symbol: &str, em: &EntryMatch, line: i64, edge_from: Option<&str>, confidence: f64| {
                let key = format!("{symbol}|{}|{}", em.kind, em.detail);
                let mut e = entries.borrow_mut();
                if !e.contains_key(&key) {
                    e.insert(
                        key,
                        EntryPointFact {
                            symbol_id: symbol.into(),
                            kind: em.kind.clone(),
                            retryable: em.retryable,
                            detail: em.detail.clone(),
                            provenance: prov("syntax", file, line, line, confidence, &em.detail),
                        },
                    );
                }
                drop(e);
                let edge_kind = if em.kind == "queue" {
                    Some("consumes-queue")
                } else if em.kind == "cron" || em.kind == "cli" {
                    None
                } else {
                    Some("handles-route")
                };
                if let (Some(from), Some(k)) = (edge_from, edge_kind)
                    && from != symbol
                {
                    add_edge(from, symbol, k, line, &em.detail);
                }
            };
        for (i, call) in p.calls.iter().enumerate() {
            let from_id = id_of(call.def);
            let r = &resolutions[i];
            let project_call = r.confidence >= DISPATCH_CONFIDENCE
                && r.targets.iter().any(|t| !t.id.starts_with("ext:"));
            let receiver_module = r.module.as_deref();
            let matched = if project_call {
                None
            } else {
                match_effect(
                    &self.catalog,
                    &CallView {
                        language: p.lang,
                        callee: &call.callee,
                        receiver: call.receiver.as_deref(),
                        receiver_module,
                        receiver_type: r.receiver_type.as_deref(),
                        external: r
                            .targets
                            .first()
                            .and_then(|t| t.id.strip_prefix("ext:"))
                            .and_then(|t| Some(t.split_once('#')?.1)),
                        modules: &modules,
                        args: &call.args,
                    },
                )
            };
            for effect in matched.unwrap_or_default() {
                let scoped = receiver_module.is_some();
                let gated = if scoped {
                    TYPED_CONFIDENCE
                } else if !modules.is_empty() {
                    IMPORTED_MATCH_CONFIDENCE
                } else {
                    SYNTAX_CONFIDENCE
                };
                let key = format!(
                    "{from_id}|{}|{}|{}|{}|{}",
                    call.range.start_line,
                    call.range.start_col,
                    effect.kind,
                    effect.target,
                    effect.operation
                );
                if effects.contains_key(&key) {
                    continue;
                }
                let detail = format!(
                    "{}{}{}",
                    call.receiver
                        .as_ref()
                        .map(|r| format!("{r}."))
                        .unwrap_or_default(),
                    call.callee,
                    receiver_module
                        .map(|m| format!(" ({m})"))
                        .unwrap_or_default()
                );
                effects.insert(
                    key,
                    EffectFact {
                        symbol_id: from_id.clone(),
                        kind: effect.kind.clone(),
                        target: effect.target.clone(),
                        operation: effect.operation.clone(),
                        idempotent: effect.idempotent,
                        columns: effect.columns.clone(),
                        call_site: call.range,
                        provenance: prov(
                            if scoped { "scope" } else { "syntax" },
                            file,
                            call.range.start_line,
                            call.range.end_line,
                            effect.confidence.min(gated),
                            &detail,
                        ),
                    },
                );
            }
            let name = match &call.receiver {
                None => call.callee.clone(),
                Some(r) => format!("{r}.{}", call.callee),
            };
            let view = EntryView {
                language: p.lang,
                name: &name,
                args: &call.args,
                modules: &modules,
                class_decorators: &[],
                target: "",
                on: On::Call,
            };
            // a call skim resolves into the project is the project's function, not a framework's lookalike
            let entries = if project_call {
                vec![]
            } else {
                match_entries(&self.catalog, Pattern::Call, &view)
            };
            for em in entries {
                let handler_arg = em.handler.and_then(|h| {
                    let len = call.args.len() as i64;
                    let i = if h < 0 { len + h } else { h };
                    if i < 0 || i >= len {
                        None
                    } else {
                        call.args.get(i as usize)
                    }
                });
                let handlers: Vec<String> = match handler_arg.and_then(|a| a.reference.as_ref()) {
                    Some((receiver, hname)) => self
                        .resolve(
                            p,
                            &Site {
                                recv: dotted_expr(receiver.as_deref(), call.pos, &[]),
                                opaque: false,
                                name: hname.clone(),
                                pos: call.pos,
                                args: vec![],
                                call: false,
                                is_new: false,
                            },
                            0,
                        )
                        .targets
                        .into_iter()
                        .map(|t| t.id)
                        .filter(|id| !id.starts_with("ext:"))
                        .collect(),
                    None => vec![],
                };
                if handlers.is_empty() {
                    add_entry(
                        &from_id,
                        &em,
                        call.range.start_line,
                        None,
                        SYNTAX_CONFIDENCE,
                    );
                }
                for h in &handlers {
                    add_entry(
                        h,
                        &em,
                        call.range.start_line,
                        Some(&from_id),
                        IMPORTED_MATCH_CONFIDENCE,
                    );
                }
            }
        }
        for d in &p.defs {
            if d.decorators.is_empty() {
                continue;
            }
            let owner = d
                .owner
                .as_ref()
                .and_then(|o| p.defs.iter().find(|x| &x.qualified == o));
            let id = symbol_id(file, &d.qualified);
            for dec in &d.decorators {
                let view = EntryView {
                    language: p.lang,
                    name: &dec.name,
                    args: &dec.args,
                    modules: &modules,
                    class_decorators: owner.map(|o| o.decorators.as_slice()).unwrap_or(&[]),
                    target: &d.name,
                    on: if d.kind == "class" {
                        On::Class
                    } else {
                        On::Function
                    },
                };
                for em in match_entries(&self.catalog, Pattern::Decorator, &view) {
                    add_entry(
                        &id,
                        &em,
                        d.range.start_line,
                        Some(&m),
                        IMPORTED_MATCH_CONFIDENCE,
                    );
                }
            }
        }
        let effects = sort_by(effects.into_values().collect(), |e| {
            keys![
                &e.symbol_id,
                e.call_site.start_line,
                e.call_site.start_col,
                &e.kind,
                &e.target,
                &e.operation
            ]
        });
        let entries = sort_by(entries.into_inner().into_values().collect(), |e| {
            keys![&e.symbol_id, &e.kind, &e.detail]
        });
        (effects, entries)
    }

    // ------------------------------------------------------------------ parsing

    fn parse(&self, file: &str) -> ParsedFile {
        let lang = lang_of(file).expect("syntax file");
        let spec = super::specs::spec(lang);
        let text = self.read(file);
        let t = tree::parse(lang, &text).unwrap_or_else(|e| panic!("{e}"));
        let root = t.root();
        let (mut defs, nodes) = self.definitions(file, lang, spec, root);
        let scopes = analyze_scopes(lang, root, &mut defs, &nodes, spec.self_names);
        let fields = self.field_defs(lang, spec, root, &defs);
        let mut locals_by_name: IndexMap<String, Vec<usize>> = IndexMap::new();
        for (i, l) in scopes.locals.iter().enumerate() {
            locals_by_name.entry(l.name.clone()).or_default().push(i);
        }
        let imports = self.imports(file, lang, spec, root);
        let mut bindings = HashMap::new();
        for imp in &imports {
            for (local, b) in &imp.bindings {
                bindings.insert(local.clone(), b.clone());
            }
        }
        let lines: Vec<Option<String>> = re!(r"\r?\n").split(&text);
        let calls = self.calls(lang, spec, root, &defs);
        let computed = computed_calls(lang, spec, root, &defs);
        ParsedFile {
            file: file.into(),
            lang,
            hash: sha256(&text),
            lines: lines.len() as i64,
            last_col: lines
                .last()
                .cloned()
                .flatten()
                .map_or(0, |l| js::utf16_len(&l)) as i64
                + 1,
            defs: defs.into_iter().map(Rc::new).collect(),
            fields,
            occurrences: collect_occurrences(lang, root, spec.self_names),
            imports,
            calls,
            scopes,
            locals_by_name,
            bindings,
            computed,
            module_table: if lang == "lua" {
                lua_module_table(root)
            } else {
                None
            },
            package: if lang == "go" {
                go_package_clause(&text)
            } else {
                None
            },
        }
    }

    fn definitions<'t>(
        &self,
        file: &str,
        lang: &str,
        spec: &LanguageSpec,
        root: Node<'t>,
    ) -> (Vec<Def>, Vec<Node<'t>>) {
        struct Raw<'t> {
            node: Node<'t>,
            name_node: Node<'t>,
            role: &'static str,
            body: Option<Node<'t>>,
            end: usize,
        }
        let mut seen = HashSet::new();
        let mut raws: Vec<Raw> = Vec::new();
        let flags = self.build_flags(file);
        for m in tree::query(lang, spec.definitions).matches(root) {
            let node = m
                .iter()
                .find(|c| c.name == "class" || c.name == "function" || c.name == "container");
            let name_node = m.iter().find(|c| c.name == "name").map(|c| c.node);
            let (Some(node), Some(name_node)) = (node, name_node) else {
                continue;
            };
            if !seen.insert((node.node.start(), node.node.end())) {
                continue;
            }
            if flags
                .as_ref()
                .is_some_and(|u| self.dead_branch(u, node.node))
            {
                continue;
            }
            let body = m.iter().find(|c| c.name == "body").map(|c| c.node);
            raws.push(Raw {
                node: node.node,
                name_node,
                role: node.name,
                body,
                end: body.map_or(node.node.end(), |b| b.end()),
            });
        }
        let order = sort_by((0..raws.len()).collect::<Vec<_>>(), |&i| {
            keys![raws[i].node.start(), -(raws[i].end as f64)]
        });
        let mut out: Vec<Def> = Vec::new();
        let mut nodes: Vec<Node<'t>> = Vec::new();
        let mut used: HashSet<String> = HashSet::new();
        let mut stack: Vec<(usize, String, &'static str)> = Vec::new();
        let mut def_index: HashMap<usize, usize> = HashMap::new();
        for &ri in &order {
            let raw = &raws[ri];
            while stack
                .last()
                .is_some_and(|(r, _, _)| raws[*r].end <= raw.node.start())
            {
                stack.pop();
            }
            let parent = stack.last().cloned();
            let sep = if lang == "lua" {
                re!("[.:]")
            } else {
                re!(r"::|\\")
            };
            let segments: Vec<String> = sep
                .split(&raw.name_node.text())
                .into_iter()
                .map(|s| js::trim(&s.unwrap_or_default()).to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if segments.is_empty() {
                continue;
            }
            let mut owner_type: Option<String> = None;
            if lang == "go"
                && raw.node.kind() == "method_declaration"
                && let Some(id) = raw.node.field("receiver").and_then(|r| {
                    r.descendants_of_type(&["type_identifier"])
                        .into_iter()
                        .next()
                })
            {
                owner_type = Some(id.text());
            }
            let name = segments.last().unwrap().clone();
            let mut parts: Vec<String> = match (&owner_type, &parent) {
                (Some(o), _) => vec![o.clone()],
                (None, Some((_, q, _))) => vec![q.clone()],
                _ => vec![],
            };
            parts.extend(segments.iter().cloned());
            let mut qualified = parts.join(".");
            if raw.role == "container" {
                stack.push((ri, qualified, "container"));
                continue;
            }
            let in_class = owner_type.is_some()
                || parent.as_ref().is_some_and(|p| p.2 != "function")
                || segments.len() > 1;
            let kind: &'static str = if raw.role == "class" {
                "class"
            } else if in_class {
                "method"
            } else {
                "function"
            };
            let owner = if kind == "method" {
                let o = js::slice_utf16(
                    &qualified,
                    0,
                    js::utf16_len(&qualified).saturating_sub(js::utf16_len(&name) + 1),
                );
                if o.is_empty() { None } else { Some(o) }
            } else {
                None
            };
            if used.contains(&qualified) {
                qualified = format!("{qualified}@{}", raw.node.start_pos().row + 1);
            }
            used.insert(qualified.clone());
            let nested_in_function = stack.iter().any(|s| s.2 == "function");
            // a member is exported only when its enclosing class is
            let owner_exported = parent
                .as_ref()
                .and_then(|(pr, _, _)| def_index.get(pr))
                .is_none_or(|&i| out[i].exported);
            let body = raw.node.field(spec.body_field);
            let node_text = raw.node.text();
            let head = match body {
                Some(b) => js::slice_utf16(&node_text, 0, b.start() - raw.node.start()),
                None if raw.body.is_some() => node_text.clone(),
                None => node_text.split('\n').next().unwrap_or("").to_string(),
            };
            let mut range = range_of(&raw.node);
            if let Some(b) = raw.body {
                range.end_line = b.end_pos().row as i64 + 1;
                range.end_col = b.end_pos().column as i64 + 1;
            }
            def_index.insert(ri, out.len());
            nodes.push(raw.node);
            let sig = js::trim(&re!("[{:]$").replace_first(&collapse(&head), "")).to_string();
            out.push(Def {
                qualified: qualified.clone(),
                name: name.clone(),
                kind,
                range,
                start: raw.node.start(),
                end: raw.end,
                exported: !nested_in_function
                    && owner_exported
                    && (spec.exported)(&raw.node, &name),
                signature: js::slice_utf16(&sig, 0, 200),
                body_hash: String::new(),
                owner,
                decorators: decorators(raw.node),
                scope: DefScope::default(),
            });
            stack.push((ri, qualified, raw.role));
        }
        for &ri in &order {
            let Some(&i) = def_index.get(&ri) else {
                continue;
            };
            let raw = &raws[ri];
            let (ds, de) = (out[i].start, out[i].end);
            let nested: Vec<(usize, usize, &'static str)> = out
                .iter()
                .enumerate()
                .filter(|(j, o)| *j != i && o.start >= ds && o.end <= de)
                .map(|(_, o)| (o.start, o.end, o.kind))
                .collect();
            let mut tokens: Vec<String> = Vec::new();
            fn walk(n: Node, nested: &[(usize, usize, &'static str)], tokens: &mut Vec<String>) {
                if is_comment(n.kind()) {
                    return;
                }
                if let Some(inner) = nested.iter().find(|o| o.0 == n.start() && o.1 == n.end()) {
                    tokens.push(format!("<{}>", inner.2));
                    return;
                }
                if n.child_count() == 0 {
                    tokens.push(n.text());
                    return;
                }
                for c in n.children() {
                    walk(c, nested, tokens);
                }
            }
            walk(raw.node, &nested, &mut tokens);
            if let Some(b) = raw.body {
                walk(b, &nested, &mut tokens);
            }
            out[i].body_hash = sha256(&tokens.join(" "));
        }
        (out, nodes)
    }

    /// Fields (see field_decls), qualified by their class or struct; a Ruby instance variable is named without its @.
    fn field_defs(
        &self,
        lang: &str,
        spec: &LanguageSpec,
        root: Node,
        defs: &[Def],
    ) -> Vec<FieldDef> {
        let mut used: HashSet<String> = defs.iter().map(|d| d.qualified.clone()).collect();
        let mut out = Vec::new();
        for fd in field_decls(lang, root) {
            let decl = fd.decl;
            let mut owner: Option<&Def> = None;
            for d in defs {
                if d.kind == "class"
                    && d.start <= decl.start()
                    && decl.end() <= d.end
                    && owner.is_none_or(|o| d.end - d.start <= o.end - o.start)
                {
                    owner = Some(d);
                }
            }
            let Some(owner) = owner else { continue };
            let name = re!("^@").replace_first(&fd.name.text(), "");
            let mut qualified = format!("{}.{name}", owner.qualified);
            if used.contains(&qualified) {
                qualified = format!("{qualified}@{}", decl.start_pos().row + 1);
            }
            used.insert(qualified.clone());
            let text = collapse(&decl.text());
            let sig = re!(";$").replace_first(&text, "");
            out.push(FieldDef {
                qualified,
                name: name.clone(),
                owner: owner.qualified.clone(),
                range: range_of(&decl),
                exported: owner.exported && (spec.exported)(&decl, &name),
                signature: js::slice_utf16(&sig, 0, 200),
                body_hash: sha256(&text),
                decorators: decorators(decl).into_iter().map(|d| d.name).collect(),
            });
        }
        out
    }

    fn calls(&self, lang: &str, spec: &LanguageSpec, root: Node, defs: &[Def]) -> Vec<Call> {
        let mut out: Vec<Call> = Vec::new();
        let mut seen = HashSet::new();
        let query = tree::query(lang, spec.calls);
        let captures_receiver = query.capture_names().iter().any(|n| n == "receiver");
        for m in query.matches(root) {
            let call = m.iter().find(|c| c.name == "call").map(|c| c.node);
            let callee = m.iter().find(|c| c.name == "callee").map(|c| c.node);
            let (Some(call), Some(callee)) = (call, callee) else {
                continue;
            };
            if spec.is_call.is_some_and(|f| !f(&call)) {
                continue;
            }
            if !seen.insert((call.start(), callee.start())) {
                continue;
            }
            let parent = callee.parent();
            let mut receiver: Option<Node> = None;
            if captures_receiver {
                receiver = m.iter().find(|c| c.name == "receiver").map(|c| c.node);
            } else if let Some(par) = parent {
                let fields: &[&str] = if par != call {
                    RECEIVER_FIELDS
                } else {
                    &["object", "receiver", "scope"]
                };
                for f in fields {
                    if let Some(r) = par.field(f)
                        && r != callee
                    {
                        receiver = Some(r);
                        break;
                    }
                }
            }
            let def = def_around(defs, &call);
            let callee_text = re!(r"::|\\")
                .split(&callee.text())
                .pop()
                .flatten()
                .unwrap_or_default();
            let recv = receiver.and_then(|r| expr_of(lang, Some(r), spec.self_names));
            let mut range = range_of(&call);
            let first = match receiver {
                Some(r) if r.start() < callee.start() => r,
                _ => callee,
            };
            // A Dart call on another call starts where that call's arguments do: Random.secure().nextInt follows .secure
            let first = match first.field("arguments") {
                Some(a) if lang == "dart" && first.kind() == "call_expression" => a,
                _ => first,
            };
            if first.start() != call.start() {
                range.start_line = first.start_pos().row as i64 + 1;
                range.start_col = first.start_pos().column as i64 + 1;
            }
            let args_node = m
                .iter()
                .find(|c| c.name == "args")
                .map(|c| c.node)
                .or_else(|| call.field("arguments"));
            out.push(Call {
                line: range.start_line,
                start_col: range.start_col,
                pos: call.start(),
                name_line: callee.end_pos().row as i64,
                name_col: (callee.end_pos().column as i64 - js::utf16_len(&callee_text) as i64)
                    .max(0),
                callee: callee_text,
                receiver: receiver.map(|r| collapse(&r.text())),
                opaque: receiver.is_some() && recv.is_none(),
                builtin: held_by(lang, receiver) == Held::Builtin,
                recv,
                is_new: m.iter().any(|c| c.name == "new"),
                def,
                range,
                args: args_of(args_node),
                operands: operands(lang, args_node, spec.self_names),
            });
        }
        sort_by(out, |c| keys![c.line, c.start_col, &c.callee])
    }

    // ------------------------------------------------------------------ imports

    fn imports(&self, file: &str, lang: &str, _spec: &LanguageSpec, root: Node) -> Vec<Import> {
        let mut out: Vec<Import> = Vec::new();
        let spec = super::specs::spec(lang);
        for c in tree::query(lang, spec.imports).captures(root) {
            let n = c.node;
            let line = n.start_pos().row as i64 + 1;
            let imp = |specifier: String,
                       files: Vec<String>,
                       ext: Option<String>,
                       bindings: Vec<(String, Binding)>,
                       star: bool| Import {
                line,
                specifier,
                files,
                ext,
                bindings,
                star,
            };
            match lang {
                "python" => out.extend(self.python_import(file, n, line)),
                "go" => out.push(self.go_import(file, n, line)),
                "java" => out.push(self.java_import(n, line)),
                "rust" => out.extend(self.rust_import(file, n, line)),
                "ruby" => {
                    let method = n.field("method").map(|m| m.text());
                    let method = method.as_deref().unwrap_or("");
                    if method != "require" && method != "require_relative" && method != "load" {
                        continue;
                    }
                    let Some(sp) = string_content(n.field("arguments")) else {
                        continue;
                    };
                    let p = &self.prefix;
                    let files = if method == "require" {
                        self.first_existing(&[
                            Some(format!("{p}lib/{sp}.rb")),
                            Some(format!("{p}{sp}.rb")),
                            Some(format!("{p}lib/{sp}")),
                        ])
                    } else {
                        self.first_existing(&self.relative(file, &sp, &[".rb", ""]))
                    };
                    let ext = if files.is_empty() && method == "require" {
                        Some(sp.clone())
                    } else {
                        None
                    };
                    out.push(imp(sp, files, ext, vec![], true));
                }
                "php" => out.extend(self.php_import(file, n, line)),
                "csharp" => {
                    let t =
                        re!(r"^\s*(global\s+)?using\s+(static\s+)?").replace_first(&n.text(), "");
                    let t = re!(r";\s*$").replace_first(&t, "");
                    out.push(self.namespace_import(&t, ".cs", line));
                }
                "cpp" | "c" => {
                    let Some(path) = n.field("path") else {
                        continue;
                    };
                    let flags = self.build_flags(file);
                    if flags.as_ref().is_some_and(|u| self.dead_branch(u, n)) {
                        continue;
                    }
                    let sp = string_content(Some(path)).unwrap_or_else(|| path.text());
                    let system = path.kind() == "system_lib_string";
                    // -iquote directories are searched for "x.h" only; the includer's own directory comes first
                    let by_flags: Vec<String> = flags
                        .as_ref()
                        .map(|u| {
                            let mut dirs: Vec<Option<String>> = Vec::new();
                            if !system {
                                dirs.push(normalize_path(&format!("{}/{sp}", dir_of(file))));
                                dirs.extend(
                                    u.quote.iter().map(|d| normalize_path(&format!("{d}/{sp}"))),
                                );
                            }
                            dirs.extend(
                                u.include
                                    .iter()
                                    .map(|d| normalize_path(&format!("{d}/{sp}"))),
                            );
                            self.first_existing(&dirs)
                        })
                        .unwrap_or_default();
                    if system && by_flags.is_empty() {
                        out.push(imp(sp.clone(), vec![], Some(sp), vec![], true));
                        continue;
                    }
                    let files = if by_flags.is_empty() {
                        let mut cands = self.relative(file, &sp, &[""]);
                        cands.push(Some(format!("{}{sp}", self.prefix)));
                        cands.push(Some(format!("{}include/{sp}", self.prefix)));
                        self.first_existing(&cands)
                    } else {
                        by_flags
                    };
                    let found = if !files.is_empty() {
                        files
                    } else {
                        self.suffix_match(&sp)
                    };
                    let mut sources = Vec::new();
                    for h in &found {
                        let stem = re!(r"\.(h|hh|hpp|hxx)$").replace_first(h, "");
                        if &stem == h {
                            continue;
                        }
                        let c: Vec<Option<String>> = [".c", ".cc", ".cpp", ".cxx"]
                            .iter()
                            .map(|e| Some(format!("{stem}{e}")))
                            .collect();
                        sources.extend(self.first_existing(&c).into_iter().filter(|s| s != file));
                    }
                    let ext = if found.is_empty() {
                        Some(sp.clone())
                    } else {
                        None
                    };
                    let mut all = found;
                    all.extend(sources);
                    out.push(imp(sp, all, ext, vec![], true));
                }
                "bash" => {
                    let name = n.field("name").map(|x| x.text());
                    if name.as_deref() != Some("source") && name.as_deref() != Some(".") {
                        continue;
                    }
                    let Some(arg) = n.field("argument") else {
                        continue;
                    };
                    let sp = string_content(Some(arg)).unwrap_or_else(|| arg.text());
                    if sp.is_empty() {
                        continue;
                    }
                    let mut cands = self.relative(file, &sp, &[""]);
                    cands.push(Some(format!(
                        "{}{}",
                        self.prefix,
                        re!(r"^\.\/").replace_first(&sp, "")
                    )));
                    let files = self.first_existing(&cands);
                    out.push(imp(sp, files, None, vec![], true));
                }
                "kotlin" => {
                    let kids = n.named_children();
                    let Some(path) = kids
                        .iter()
                        .find(|c| c.kind() == "qualified_identifier")
                        .map(|c| js::strip_ws(&c.text()))
                    else {
                        continue;
                    };
                    if path.is_empty() {
                        continue;
                    }
                    let alias = kids
                        .iter()
                        .skip(1)
                        .find(|c| c.kind() == "identifier")
                        .map(|c| c.text());
                    let star = n.children().iter().any(|c| c.kind() == "*");
                    out.push(self.packaged_import(&path, alias, star, ".kt", line));
                }
                "scala" => {
                    let base = n
                        .fields("path")
                        .into_iter()
                        .filter(|c| c.is_named())
                        .map(|c| c.text())
                        .collect::<Vec<_>>()
                        .join(".");
                    if base.is_empty() {
                        continue;
                    }
                    let kids = n.named_children();
                    let selectors = kids.iter().find(|c| c.kind() == "namespace_selectors");
                    let wildcard = kids.iter().any(|c| c.kind() == "namespace_wildcard");
                    let Some(selectors) = selectors else {
                        out.push(self.packaged_import(&base, None, wildcard, ".scala", line));
                        continue;
                    };
                    for sel in selectors.named_children() {
                        if sel.kind() == "arrow_renamed_identifier"
                            || sel.kind() == "as_renamed_identifier"
                        {
                            let name = sel.field("name").map(|x| x.text());
                            let alias = sel.field("alias").map(|x| x.text());
                            if let Some(name) = name.filter(|s| !s.is_empty())
                                && alias.as_deref() != Some("_")
                            {
                                out.push(self.packaged_import(
                                    &format!("{base}.{name}"),
                                    alias,
                                    false,
                                    ".scala",
                                    line,
                                ));
                            }
                        } else if sel.kind() == "namespace_wildcard" {
                            out.push(self.packaged_import(&base, None, true, ".scala", line));
                        } else {
                            out.push(self.packaged_import(
                                &format!("{base}.{}", sel.text()),
                                None,
                                false,
                                ".scala",
                                line,
                            ));
                        }
                    }
                }
                "swift" => {
                    let Some(module) = n
                        .named_children()
                        .into_iter()
                        .find(|c| c.kind() == "identifier")
                        .map(|c| c.text().split('.').next().unwrap_or("").to_string())
                    else {
                        continue;
                    };
                    if module.is_empty() {
                        continue;
                    }
                    let files: Vec<String> = self
                        .dir_suffix_match(&format!("Sources/{module}"))
                        .iter()
                        .flat_map(|d| self.layout.files_in(d, ".swift"))
                        .collect();
                    let ext = if files.is_empty() {
                        Some(module.clone())
                    } else {
                        None
                    };
                    out.push(imp(module, files, ext, vec![], true));
                }
                "dart" => out.push(self.dart_import(file, n, line)),
                "lua" => {
                    if let Some(i) = self.lua_import(file, n, line) {
                        out.push(i);
                    }
                }
                "elixir" => {
                    if n.kind() == "alias" {
                        let head = n.text().split('.').next().unwrap_or("").to_string();
                        if out
                            .iter()
                            .any(|o| o.bindings.iter().any(|(l, _)| *l == head))
                        {
                            continue;
                        }
                    }
                    if let Some(i) = self.elixir_import(n, line)
                        && !out.iter().any(|o| {
                            o.specifier == i.specifier
                                && o.bindings
                                    .iter()
                                    .all(|(l, _)| i.bindings.iter().any(|(k, _)| k == l))
                        })
                    {
                        out.push(i);
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn exists(&self, file: &str) -> bool {
        self.file_set.contains(file)
    }

    fn first_existing(&self, candidates: &[Option<String>]) -> Vec<String> {
        candidates
            .iter()
            .flatten()
            .find(|c| self.exists(c))
            .cloned()
            .into_iter()
            .collect()
    }

    /// Candidates for a path relative to the importing file's directory, with each extension.
    fn relative(&self, file: &str, spec: &str, exts: &[&str]) -> Vec<Option<String>> {
        let dir = dir_of(file);
        exts.iter()
            .map(|ext| normalize_path(&format!("{dir}/{spec}{ext}")))
            .collect()
    }

    /// Project files whose path ends with the given relative path.
    fn suffix_match(&self, rel: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .files_by_base
            .get(last_after(rel, '/'))
            .map(|l| {
                l.iter()
                    .filter(|f| {
                        **f == format!("{}{rel}", self.prefix) || f.ends_with(&format!("/{rel}"))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        js::sort_strings(&mut v);
        v
    }

    /// Directories whose path ends with the given relative path.
    fn dir_suffix_match(&self, rel: &str) -> Vec<String> {
        let mut v: Vec<String> = self
            .dirs_by_base
            .get(last_after(rel, '/'))
            .map(|l| {
                l.iter()
                    .filter(|d| {
                        **d == format!("{}{rel}", self.prefix) || d.ends_with(&format!("/{rel}"))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        js::sort_strings(&mut v);
        v
    }

    fn python_module(&self, file: &str, dots: usize, dotted: &str) -> Vec<String> {
        let path = dotted
            .split('.')
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        let mut bases: Vec<String> = Vec::new();
        if dots > 0 {
            let mut dir = dir_of(file).to_string();
            for _ in 1..dots {
                dir = dir_of(&dir).to_string();
            }
            bases.push(dir);
        } else {
            bases.push(re!(r"\/$").replace_first(&self.prefix, ""));
            bases.push(format!("{}src", self.prefix));
            let mut dir = slice_to(
                file,
                file.rfind('/').map_or(0, |i| js::utf16_len(&file[..i])) as i64,
            );
            while js::utf16_len(&dir) >= js::utf16_len(&self.prefix) && !dir.is_empty() {
                if !bases.contains(&dir) && !self.exists(&format!("{dir}/__init__.py")) {
                    bases.push(dir.clone());
                }
                dir = slice_to(
                    &dir,
                    dir.rfind('/').map_or(0, |i| js::utf16_len(&dir[..i])) as i64,
                );
            }
        }
        for base in bases {
            let stem = [base.as_str(), path.as_str()]
                .iter()
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("/");
            let hit = if path.is_empty() {
                self.first_existing(&[Some(format!("{stem}/__init__.py"))])
            } else {
                self.first_existing(&[
                    Some(format!("{stem}.py")),
                    Some(format!("{stem}/__init__.py")),
                    Some(format!("{stem}.pyi")),
                ])
            };
            if !hit.is_empty() {
                return hit;
            }
        }
        Vec::new()
    }

    fn python_import(&self, file: &str, n: Node, line: i64) -> Vec<Import> {
        let mut out = Vec::new();
        if n.kind() == "import_statement" {
            for item in n.fields("name") {
                let aliased = item.kind() == "aliased_import";
                let dotted = if aliased {
                    item.field("name").unwrap().text()
                } else {
                    item.text()
                };
                let alias = if aliased {
                    item.field("alias").unwrap().text()
                } else {
                    dotted.clone()
                };
                let files = self.python_module(file, 0, &dotted);
                let ext = if files.is_empty() {
                    Some(dotted.clone())
                } else {
                    None
                };
                out.push(Import {
                    line,
                    specifier: dotted,
                    files: files.clone(),
                    ext: ext.clone(),
                    bindings: vec![(alias, Binding::Module { files, ext })],
                    star: false,
                });
            }
            return out;
        }
        let Some(module_node) = n.field("module_name") else {
            return out;
        };
        let rel = module_node.kind() == "relative_import";
        let dots = if rel {
            module_node
                .descendants_of_type(&["import_prefix"])
                .first()
                .map_or(1, |p| js::utf16_len(&p.text()))
        } else {
            0
        };
        let dotted = if rel {
            module_node
                .descendants_of_type(&["dotted_name"])
                .first()
                .map(|d| d.text())
                .unwrap_or_default()
        } else {
            module_node.text()
        };
        let module_files = self.python_module(file, dots, &dotted);
        let ext = if module_files.is_empty() && !rel {
            Some(dotted.clone())
        } else {
            None
        };
        let mut bindings = Vec::new();
        let mut files: IndexSet<String> = module_files.iter().cloned().collect();
        let star = n
            .named_children()
            .iter()
            .any(|c| c.kind() == "wildcard_import");
        for item in n.fields("name") {
            let aliased = item.kind() == "aliased_import";
            let name = if aliased {
                item.field("name").unwrap().text()
            } else {
                item.text()
            };
            let alias = if aliased {
                item.field("alias").unwrap().text()
            } else {
                name.clone()
            };
            let sub = self.python_module(
                file,
                dots,
                &if dotted.is_empty() {
                    name.clone()
                } else {
                    format!("{dotted}.{name}")
                },
            );
            if !sub.is_empty() {
                files.extend(sub.iter().cloned());
                bindings.push((
                    alias,
                    Binding::Module {
                        files: sub,
                        ext: None,
                    },
                ));
            } else {
                bindings.push((
                    alias,
                    Binding::Name {
                        files: module_files.clone(),
                        name,
                        ext: ext.clone(),
                    },
                ));
            }
        }
        let specifier = format!("{}{dotted}", ".".repeat(dots));
        out.push(Import {
            line,
            specifier,
            files: uniq_sorted(files),
            ext,
            bindings,
            star,
        });
        out
    }

    fn go_module(&self, dir: &str) -> Option<(String, String)> {
        if let Some(v) = self.go_modules.borrow().get(dir) {
            return v.clone();
        }
        let mut found = None;
        let mod_file = if dir.is_empty() {
            "go.mod".to_string()
        } else {
            format!("{dir}/go.mod")
        };
        if self.exists(&mod_file)
            && let Some(m) = re!(r"^module\s+(\S+)", "m").exec(&self.read(&mod_file))
        {
            found = Some((dir.to_string(), m.get(1).unwrap()));
        }
        if found.is_none() && !dir.is_empty() && format!("{dir}/") != self.prefix {
            found = self.go_module(dir_of(dir));
        }
        self.go_modules
            .borrow_mut()
            .insert(dir.to_string(), found.clone());
        found
    }

    /// An unaliased import is named by the package clause of its files (v2, gopkg.in/yaml.v3 and the like differ from
    /// the last path element); files that disagree leave the path element, which then resolves nothing. files are the
    /// non-test Go files of one directory, so the answer is kept per directory for the life of the project, like the
    /// parsed files.
    fn go_package(&self, files: &[String]) -> Option<String> {
        let dir = dir_of(files.first()?);
        if let Some(v) = self.go_packages.borrow().get(dir) {
            return v.clone();
        }
        let mut names = files.iter().map(|f| go_package_clause(&self.read(f)));
        let declared = names.next().flatten().and_then(|first| {
            names
                .all(|n| n.as_deref() == Some(first.as_str()))
                .then_some(first)
        });
        self.go_packages
            .borrow_mut()
            .insert(dir.to_string(), declared.clone());
        declared
    }

    fn go_import(&self, file: &str, n: Node, line: i64) -> Import {
        let path = string_content(n.field("path")).unwrap_or_default();
        let alias = n.field("name").map(|a| a.text());
        let mut files = Vec::new();
        if let Some((mdir, module)) = self.go_module(dir_of(file))
            && (path == module || path.starts_with(&format!("{module}/")))
        {
            let rest = re!(r"^\/").replace_first(
                &js::slice_utf16(&path, js::utf16_len(&module), js::utf16_len(&path)),
                "",
            );
            let d = [mdir.as_str(), rest.as_str()]
                .iter()
                .filter(|s| !s.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join("/");
            files = self
                .layout
                .files_in(&d, ".go")
                .into_iter()
                .filter(|f| !f.ends_with("_test.go"))
                .collect();
        }
        let ext = if files.is_empty() {
            Some(path.clone())
        } else {
            None
        };
        let local = match alias.as_deref() {
            Some(a) if !a.is_empty() && a != "_" && a != "." => a.to_string(),
            _ => self
                .go_package(&files)
                .unwrap_or_else(|| last_after(&path, '/').to_string()),
        };
        Import {
            line,
            specifier: path,
            files: files.clone(),
            ext: ext.clone(),
            bindings: vec![(local, Binding::Module { files, ext })],
            star: alias.as_deref() == Some("."),
        }
    }

    fn java_import(&self, n: Node, line: i64) -> Import {
        let is_static = n.children().iter().any(|c| c.kind() == "static");
        let wildcard = n.children().iter().any(|c| c.kind() == "asterisk");
        let path = js::strip_ws(
            &n.named_children()
                .into_iter()
                .find(|c| c.kind() == "scoped_identifier" || c.kind() == "identifier")
                .map(|c| c.text())
                .unwrap_or_default(),
        );
        let segs: Vec<String> = path.split('.').map(str::to_string).collect();
        if wildcard {
            let files: Vec<String> = self
                .dir_suffix_match(&segs.join("/"))
                .iter()
                .flat_map(|d| self.layout.files_in(d, ".java"))
                .collect();
            let ext = if files.is_empty() {
                Some(path.clone())
            } else {
                None
            };
            return Import {
                line,
                specifier: format!("{path}.*"),
                files,
                ext,
                bindings: vec![],
                star: true,
            };
        }
        let class_segs: Vec<String> = if is_static {
            segs[..segs.len() - 1].to_vec()
        } else {
            segs.clone()
        };
        let class_name = class_segs.last().cloned().unwrap_or_else(|| path.clone());
        let files = self.suffix_match(&format!("{}.java", class_segs.join("/")));
        let ext = if files.is_empty() {
            let p = if class_segs.is_empty() {
                String::new()
            } else {
                class_segs[..class_segs.len() - 1].join(".")
            };
            Some(if p.is_empty() { class_name.clone() } else { p })
        } else {
            None
        };
        let last = segs.last().unwrap().clone();
        let name = if is_static {
            format!("{class_name}.{last}")
        } else {
            class_name
        };
        Import {
            line,
            specifier: path,
            files: files.clone(),
            ext: ext.clone(),
            bindings: vec![(last, Binding::Name { files, name, ext })],
            star: false,
        }
    }

    fn rust_crate_src(&self, file: &str) -> String {
        let mut dir = dir_of(file).to_string();
        loop {
            if self.exists(&if dir.is_empty() {
                "Cargo.toml".to_string()
            } else {
                format!("{dir}/Cargo.toml")
            }) {
                return if dir.is_empty() {
                    "src".into()
                } else {
                    format!("{dir}/src")
                };
            }
            if dir.is_empty() || format!("{dir}/") == self.prefix {
                return format!("{}src", self.prefix);
            }
            dir = dir_of(&dir).to_string();
        }
    }

    fn rust_module_file(&self, dir: &str, segs: &[String]) -> Vec<String> {
        let mut parts: Vec<&str> = vec![dir];
        parts.extend(segs.iter().map(String::as_str));
        let stem = parts
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/");
        self.first_existing(&[Some(format!("{stem}.rs")), Some(format!("{stem}/mod.rs"))])
    }

    fn rust_import(&self, file: &str, n: Node, line: i64) -> Vec<Import> {
        let dir = dir_of(file).to_string();
        let mod_like = re!(r"(^|\/)(mod|lib|main)\.rs$").test(file);
        let base = if mod_like {
            dir.clone()
        } else {
            slice_to(file, -3)
        };
        if n.kind() == "mod_item" {
            if n.field("body").is_some() {
                return vec![];
            }
            let name = n.field("name").unwrap().text();
            let files = self.rust_module_file(&base, std::slice::from_ref(&name));
            return vec![Import {
                line,
                specifier: format!("mod {name}"),
                files: files.clone(),
                ext: None,
                bindings: vec![(name, Binding::Module { files, ext: None })],
                star: false,
            }];
        }
        let mut paths: Vec<(Vec<String>, Option<String>, bool)> = Vec::new();
        fn split_colons(s: &str) -> Vec<String> {
            s.split("::").map(str::to_string).collect()
        }
        fn walk(
            node: Node,
            prefix: &[String],
            paths: &mut Vec<(Vec<String>, Option<String>, bool)>,
        ) {
            match node.kind() {
                "scoped_use_list" => {
                    let p = node.field("path");
                    let list = node.field("list");
                    let mut next = prefix.to_vec();
                    if let Some(p) = p {
                        next.extend(split_colons(&p.text()));
                    }
                    if let Some(list) = list {
                        for c in list.named_children() {
                            walk(c, &next, paths);
                        }
                    }
                }
                "use_list" => {
                    for c in node.named_children() {
                        walk(c, prefix, paths);
                    }
                }
                "use_as_clause" => {
                    let mut segs = prefix.to_vec();
                    segs.extend(split_colons(&node.field("path").unwrap().text()));
                    paths.push((segs, Some(node.field("alias").unwrap().text()), false));
                }
                "use_wildcard" => {
                    let mut segs = prefix.to_vec();
                    segs.extend(split_colons(&re!(r"::\*$").replace_first(&node.text(), "")));
                    paths.push((segs.into_iter().filter(|s| s != "*").collect(), None, true));
                }
                _ => {
                    let mut segs = prefix.to_vec();
                    segs.extend(split_colons(&node.text()));
                    paths.push((segs, None, false));
                }
            }
        }
        if let Some(arg) = n.field("argument") {
            walk(arg, &[], &mut paths);
        }
        paths
            .into_iter()
            .map(|(segs, alias, star)| {
                let specifier = segs.join("::");
                let mut root: Option<String> = None;
                let mut rest: Vec<String> = segs.clone();
                let first = segs.first().cloned().unwrap_or_default();
                if first == "crate" {
                    root = Some(self.rust_crate_src(file));
                    rest = segs[1..].to_vec();
                } else if first == "self" {
                    root = Some(base.clone());
                    rest = segs[1..].to_vec();
                } else if first == "super" {
                    root = Some(if mod_like {
                        dir_of(&dir).to_string()
                    } else {
                        dir.clone()
                    });
                    rest = segs[1..].to_vec();
                } else if !self
                    .rust_module_file(&base, std::slice::from_ref(&first))
                    .is_empty()
                {
                    root = Some(base.clone());
                }
                let last = segs.last().cloned().unwrap_or_default();
                let local = alias.clone().unwrap_or_else(|| last.clone());
                let Some(root) = root else {
                    let take = if star {
                        segs.len()
                    } else {
                        segs.len().saturating_sub(1)
                    };
                    let e = segs[..take].join("::");
                    let ext = if e.is_empty() { first.clone() } else { e };
                    let bindings = if star {
                        vec![]
                    } else {
                        vec![(
                            local,
                            Binding::Name {
                                files: vec![],
                                name: last,
                                ext: Some(ext.clone()),
                            },
                        )]
                    };
                    return Import {
                        line,
                        specifier,
                        files: vec![],
                        ext: Some(ext),
                        bindings,
                        star,
                    };
                };
                for k in (1..=rest.len()).rev() {
                    let files = self.rust_module_file(&root, &rest[..k]);
                    if files.is_empty() {
                        continue;
                    }
                    if k == rest.len() {
                        let bindings = if star {
                            vec![]
                        } else {
                            vec![(
                                local,
                                Binding::Module {
                                    files: files.clone(),
                                    ext: None,
                                },
                            )]
                        };
                        return Import {
                            line,
                            specifier,
                            files,
                            ext: None,
                            bindings,
                            star,
                        };
                    }
                    return Import {
                        line,
                        specifier,
                        files: files.clone(),
                        ext: None,
                        bindings: vec![(
                            local,
                            Binding::Name {
                                files,
                                name: rest[k..].join("."),
                                ext: None,
                            },
                        )],
                        star: false,
                    };
                }
                let root_file = self.first_existing(&[
                    Some(format!("{root}/lib.rs")),
                    Some(format!("{root}/main.rs")),
                    Some(format!("{root}/mod.rs")),
                ]);
                Import {
                    line,
                    specifier,
                    files: root_file.clone(),
                    ext: None,
                    bindings: vec![(
                        local,
                        Binding::Name {
                            files: root_file,
                            name: rest.join("."),
                            ext: None,
                        },
                    )],
                    star,
                }
            })
            .collect()
    }

    fn php_import(&self, file: &str, n: Node, line: i64) -> Vec<Import> {
        if n.kind() != "namespace_use_declaration" {
            let Some(sp) = string_content(Some(n)) else {
                return vec![];
            };
            let rel = re!(r"^\/").replace_first(&sp, "");
            let mut c = self.relative(file, &rel, &[""]);
            c.push(Some(format!("{}{rel}", self.prefix)));
            let files = self.first_existing(&c);
            return vec![Import {
                line,
                specifier: sp,
                files,
                ext: None,
                bindings: vec![],
                star: true,
            }];
        }
        let mut out = Vec::new();
        for clause in n.descendants_of_type(&["namespace_use_clause"]) {
            let Some(name_node) = clause
                .named_children()
                .into_iter()
                .find(|c| c.kind() == "qualified_name" || c.kind() == "name")
            else {
                continue;
            };
            let path = re!(r"^\\").replace_first(&name_node.text(), "");
            let segs: Vec<String> = path.split('\\').map(str::to_string).collect();
            let alias = clause
                .field("alias")
                .map(|a| a.text())
                .unwrap_or_else(|| segs.last().unwrap().clone());
            let mut files: Vec<String> = Vec::new();
            let mut k = 0;
            while k < segs.len() && files.is_empty() {
                let rest = &segs[k..];
                if !(rest.len() < 2 && segs.len() >= 2 && k < segs.len() - 1) {
                    files = self.suffix_match(&format!("{}.php", rest.join("/")));
                }
                k += 1;
            }
            let ext = if files.is_empty() {
                let p = segs[..segs.len() - 1].join("\\");
                Some(if p.is_empty() { path.clone() } else { p })
            } else {
                None
            };
            out.push(Import {
                line,
                specifier: path,
                files: files.clone(),
                ext: ext.clone(),
                bindings: vec![(
                    alias,
                    Binding::Name {
                        files,
                        name: segs.last().unwrap().clone(),
                        ext,
                    },
                )],
                star: false,
            });
        }
        out
    }

    /// A Kotlin or Scala import of a.b.C (or a.b.* with star).
    fn packaged_import(
        &self,
        path: &str,
        alias: Option<String>,
        star: bool,
        ext: &str,
        line: i64,
    ) -> Import {
        let segs: Vec<String> = path.split('.').map(str::to_string).collect();
        if star {
            let files: Vec<String> = self
                .dir_suffix_match(&segs.join("/"))
                .iter()
                .flat_map(|d| self.layout.files_in(d, ext))
                .collect();
            let e = if files.is_empty() {
                Some(path.to_string())
            } else {
                None
            };
            return Import {
                line,
                specifier: format!("{path}.*"),
                files,
                ext: e,
                bindings: vec![],
                star: true,
            };
        }
        let name = segs.last().unwrap().clone();
        let pkg = &segs[..segs.len() - 1];
        let own = self.suffix_match(&format!("{}{ext}", segs.join("/")));
        let files: Vec<String> = if !own.is_empty() {
            own
        } else if !pkg.is_empty() {
            self.dir_suffix_match(&pkg.join("/"))
                .iter()
                .flat_map(|d| self.layout.files_in(d, ext))
                .collect()
        } else {
            vec![]
        };
        let external = if files.is_empty() {
            let p = pkg.join(".");
            Some(if p.is_empty() { name.clone() } else { p })
        } else {
            None
        };
        Import {
            line,
            specifier: path.to_string(),
            files: files.clone(),
            ext: external.clone(),
            bindings: vec![(
                alias.unwrap_or_else(|| name.clone()),
                Binding::Name {
                    files,
                    name,
                    ext: external,
                },
            )],
            star: false,
        }
    }

    /// A Dart import: relative or package: URI (package:<name>/<path> is lib/<path>), dart: libraries are external.
    fn dart_import(&self, file: &str, n: Node, line: i64) -> Import {
        let kids = n.named_children();
        let uri = string_content(
            kids.iter()
                .find(|c| c.kind() == "configurable_uri")
                .copied(),
        )
        .unwrap_or_default();
        let prefix = kids
            .iter()
            .find(|c| c.kind() == "identifier")
            .map(|c| c.text());
        let shown: Vec<String> = kids
            .iter()
            .filter(|c| c.kind() == "combinator" && c.text().starts_with("show"))
            .flat_map(|c| {
                c.named_children()
                    .into_iter()
                    .filter(|x| x.kind() == "identifier")
                    .map(|x| x.text())
            })
            .collect();
        let pkg = re!(r"^package:[^/]+\/(.+)$").exec(&uri);
        let files = if uri.starts_with("dart:") {
            vec![]
        } else if let Some(p) = pkg {
            self.suffix_match(&format!("lib/{}", p.get(1).unwrap()))
        } else {
            self.first_existing(&self.relative(file, &uri, &[""]))
        };
        let ext = if files.is_empty() {
            Some(uri.clone())
        } else {
            None
        };
        let star = prefix.is_none() && shown.is_empty();
        let bindings = match prefix {
            Some(p) => vec![(
                p,
                Binding::Module {
                    files: files.clone(),
                    ext: ext.clone(),
                },
            )],
            None => shown
                .into_iter()
                .map(|name| {
                    (
                        name.clone(),
                        Binding::Name {
                            files: files.clone(),
                            name,
                            ext: ext.clone(),
                        },
                    )
                })
                .collect(),
        };
        Import {
            line,
            specifier: uri,
            files,
            ext,
            bindings,
            star,
        }
    }

    /// A Lua require("a.b") with a literal name.
    fn lua_import(&self, file: &str, n: Node, line: i64) -> Option<Import> {
        let name = string_content(n.field("arguments").and_then(|a| {
            a.named_children()
                .into_iter()
                .find(|c| c.kind() == "string")
        }))?;
        if name.is_empty() {
            return None;
        }
        let path = name.split('.').collect::<Vec<_>>().join("/");
        let mut files;
        let mut dir = dir_of(file).to_string();
        loop {
            let stem = if dir.is_empty() {
                path.clone()
            } else {
                format!("{dir}/{path}")
            };
            files = self.first_existing(&[
                Some(format!("{stem}.lua")),
                Some(format!("{stem}/init.lua")),
            ]);
            if !files.is_empty()
                || dir.is_empty()
                || js::utf16_len(&dir) < js::utf16_len(&self.prefix)
            {
                break;
            }
            dir = dir_of(&dir).to_string();
        }
        let ext = if files.is_empty() {
            Some(name.clone())
        } else {
            None
        };
        let assign = n
            .parent()
            .filter(|p| p.kind() == "expression_list")
            .and_then(|p| p.parent())
            .filter(|g| g.kind() == "assignment_statement");
        let local = assign
            .and_then(|a| {
                a.named_children()
                    .into_iter()
                    .find(|c| c.kind() == "variable_list")
            })
            .and_then(|l| l.field("name"));
        let bindings = match local.filter(|l| l.kind() == "identifier") {
            Some(l) => vec![(
                l.text(),
                Binding::Module {
                    files: files.clone(),
                    ext: ext.clone(),
                },
            )],
            None => vec![],
        };
        Some(Import {
            line,
            specifier: name,
            files,
            ext,
            bindings,
            star: false,
        })
    }

    /// Project files of an Elixir module by the Mix convention.
    fn elixir_module(&self, name: &str) -> Vec<String> {
        let path = name
            .split('.')
            .map(|s| {
                let a = re!("([A-Z]+)([A-Z][a-z])").replace_with(s, |m| {
                    format!("{}_{}", m.get(1).unwrap(), m.get(2).unwrap())
                });
                js::to_lower(&re!(r"([a-z\d])([A-Z])").replace_with(&a, |m| {
                    format!("{}_{}", m.get(1).unwrap(), m.get(2).unwrap())
                }))
            })
            .collect::<Vec<_>>()
            .join("/");
        self.suffix_match(&format!("lib/{path}.ex"))
    }

    fn elixir_module_import(&self, name: &str, local: String, line: i64) -> Import {
        let erlang = name.starts_with(':');
        let files = if erlang {
            vec![]
        } else {
            self.elixir_module(name)
        };
        if files.is_empty() {
            let ext = re!("^:").replace_first(name, "");
            return Import {
                line,
                specifier: name.into(),
                files: files.clone(),
                ext: Some(ext.clone()),
                bindings: vec![(
                    local,
                    Binding::Module {
                        files,
                        ext: Some(ext),
                    },
                )],
                star: false,
            };
        }
        Import {
            line,
            specifier: name.into(),
            files: files.clone(),
            ext: None,
            bindings: vec![(
                local,
                Binding::Name {
                    files,
                    name: name.into(),
                    ext: None,
                },
            )],
            star: false,
        }
    }

    /// An Elixir alias, import, require or use, or a module named in a remote call.
    fn elixir_import(&self, n: Node, line: i64) -> Option<Import> {
        if n.kind() != "call" {
            return if n.kind() == "alias" || n.kind() == "atom" {
                Some(self.elixir_module_import(&n.text(), n.text(), line))
            } else {
                None
            };
        }
        let kw = n.field("target").map(|t| t.text());
        let args = n
            .named_children()
            .into_iter()
            .find(|c| c.kind() == "arguments");
        let first = args.and_then(|a| a.named_children().into_iter().next())?;
        if first.kind() == "dot" && first.field("right").is_some_and(|r| r.kind() == "tuple") {
            let base = first.field("left").map(|l| l.text()).unwrap_or_default();
            let parts: Vec<Import> = first
                .field("right")
                .map(|r| r.named_children())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.kind() == "alias")
                .map(|c| {
                    let t = c.text();
                    self.elixir_module_import(
                        &format!("{base}.{t}"),
                        last_after(&t, '.').to_string(),
                        line,
                    )
                })
                .collect();
            if parts.is_empty() {
                return None;
            }
            let spec = format!(
                "{base}.{{{}}}",
                parts
                    .iter()
                    .map(|p| p.bindings[0].0.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let ext = if parts.iter().all(|p| p.ext.is_some()) {
                Some(base.clone())
            } else {
                None
            };
            return Some(Import {
                line,
                specifier: spec,
                files: parts.iter().flat_map(|p| p.files.clone()).collect(),
                ext,
                bindings: parts.iter().flat_map(|p| p.bindings.clone()).collect(),
                star: false,
            });
        }
        if first.kind() != "alias" && first.kind() != "atom" {
            return None;
        }
        let as_name = args
            .and_then(|a| {
                a.named_children()
                    .into_iter()
                    .find(|c| c.kind() == "keywords")
            })
            .and_then(|k| {
                k.named_children().into_iter().find(|p| {
                    p.field("key")
                        .is_some_and(|key| re!(r"[:\s]+$").replace_first(&key.text(), "") == "as")
                })
            })
            .and_then(|p| p.field("value"))
            .map(|v| v.text());
        let ft = first.text();
        let local = as_name.unwrap_or_else(|| {
            if kw.as_deref() == Some("alias") {
                last_after(&ft, '.').to_string()
            } else {
                ft.clone()
            }
        });
        let mut imp = self.elixir_module_import(&ft, local, line);
        if kw.as_deref() == Some("import") {
            imp.star = true;
        }
        Some(imp)
    }

    fn namespace_import(&self, ns: &str, ext: &str, line: i64) -> Import {
        let alias = re!(r"^(\w+)\s*=\s*(.+)$").exec(ns);
        let path =
            js::trim(&alias.as_ref().map_or(ns.to_string(), |a| a.get(2).unwrap())).to_string();
        let files: Vec<String> = self
            .dir_suffix_match(&path.split('.').collect::<Vec<_>>().join("/"))
            .iter()
            .flat_map(|d| self.layout.files_in(d, ext))
            .collect();
        let external = if files.is_empty() {
            Some(path.clone())
        } else {
            None
        };
        let bindings = match &alias {
            Some(a) => vec![(
                a.get(1).unwrap(),
                Binding::Module {
                    files: files.clone(),
                    ext: external.clone(),
                },
            )],
            None => vec![],
        };
        Import {
            line,
            specifier: path,
            files,
            ext: external,
            bindings,
            star: alias.is_none(),
        }
    }

    // ------------------------------------------------------------------ references

    /// A Java or Go field named name of a class or its ancestors, with the level it was found at.
    fn field_in(&self, cref: &ClassRef, name: &str) -> Option<(String, usize)> {
        for (r, level) in self.lineage(cref, 0) {
            if !self.exists(&r.file) {
                continue;
            }
            let q = self.file(&r.file);
            if let Some(f) = q
                .fields
                .iter()
                .find(|x| x.owner == r.def.qualified && x.name == name)
            {
                return Some((symbol_id(&r.file, &f.qualified), level));
            }
        }
        None
    }

    /// The one project definition named name in files, or None when none or several match.
    fn single(&self, p: &ParsedFile, files: &[String], name: &str) -> Option<String> {
        only(&self.top_level(p, files, name, -1))
    }

    /// What a bare name refers to: a field through implicit this, an imported or same-file or same-package definition.
    fn name_target(&self, p: &ParsedFile, name: &str, pos: usize) -> Option<(String, f64)> {
        if self.local_at(p, name, pos).is_some() {
            return None;
        }
        if let Some(t) = self.local_type(p, name, pos) {
            return t.map(|t| (symbol_id(&t.file, &t.def.qualified), TYPED_CONFIDENCE));
        }
        if implicit_this(p.lang) {
            let encl = enclosing(p, pos);
            let owner = if encl.is_some_and(|e| e.kind == "method" || e.kind == "class") {
                self.owner_at(p, pos)
            } else {
                None
            };
            if let Some((id, level)) = owner.and_then(|o| self.field_in(&o, name)) {
                return Some((
                    id,
                    if level == 0 {
                        TYPED_CONFIDENCE
                    } else {
                        HIERARCHY_CONFIDENCE
                    },
                ));
            }
        }
        match p.bindings.get(name) {
            Some(Binding::Name {
                files, name: bname, ..
            }) => {
                return self
                    .single(p, files, bname)
                    .map(|id| (id, TYPED_CONFIDENCE));
            }
            Some(_) => return None,
            None => {}
        }
        let id = self
            .single(p, std::slice::from_ref(&p.file), name)
            .or_else(|| {
                only(&self.pick(
                    p,
                    self.in_package(p.file.as_str(), p.lang, PkgMap::Qualified, name),
                    -1,
                ))
            });
        id.map(|id| (id, TYPED_CONFIDENCE))
    }

    /// What obj.name refers to: a field or method of obj's class, or a definition of obj's module.
    fn member_target(&self, p: &ParsedFile, recv: &Expr, name: &str) -> Option<(String, f64)> {
        match self.type_of(p, recv, 0)? {
            Val::Module { files, .. } => self
                .single(p, &files, name)
                .map(|id| (id, TYPED_CONFIDENCE)),
            Val::Class { cref, conf, .. } => {
                if let Some((id, level)) = self.field_in(&cref, name) {
                    return Some((
                        id,
                        conf.min(if level == 0 {
                            TYPED_CONFIDENCE
                        } else {
                            HIERARCHY_CONFIDENCE
                        }),
                    ));
                }
                let m = self.members(&cref, name, Want::Any, 0);
                if m.hits.len() != 1 {
                    return None;
                }
                let level = if m.dispatch {
                    DISPATCH_CONFIDENCE
                } else if m.level == 0 {
                    TYPED_CONFIDENCE
                } else {
                    HIERARCHY_CONFIDENCE
                };
                Some((
                    symbol_id(&m.hits[0].file, &m.hits[0].def.qualified),
                    conf.min(level),
                ))
            }
            Val::Ext { .. } => None,
        }
    }

    /// Reference facts of a file: resolved calls at their called name, and names, member accesses, type names and
    /// imported names that resolve to a project symbol.
    fn refs(&self, p: &ParsedFile, resolutions: &[Resolution]) -> Vec<RefFact> {
        let file = p.file.as_str();
        let mut out: IndexMap<String, RefFact> = IndexMap::new();
        let owner = |pos: usize| match enclosing(p, pos) {
            Some(d) => symbol_id(file, &d.qualified),
            None => module_id(file),
        };
        let mut add =
            |pos: usize, to_id: &str, kind: &str, range: Range, confidence: f64, detail: &str| {
                let key = format!("{}:{}:{to_id}", range.start_line, range.start_col);
                if out.contains_key(&key) {
                    return;
                }
                out.insert(
                    key,
                    RefFact {
                        from_id: owner(pos),
                        to_id: to_id.into(),
                        kind: kind.into(),
                        range,
                        provenance: prov(
                            "scope",
                            file,
                            range.start_line,
                            range.end_line,
                            confidence,
                            detail,
                        ),
                    },
                );
            };
        for (i, call) in p.calls.iter().enumerate() {
            let r = &resolutions[i];
            let range = Range {
                start_line: call.name_line + 1,
                start_col: call.name_col + 1,
                end_line: call.name_line + 1,
                end_col: call.name_col + 1 + js::utf16_len(&call.callee) as i64,
            };
            for t in &r.targets {
                if !t.id.starts_with("ext:") {
                    add(call.pos, &t.id, "call", range, r.confidence, &r.detail);
                }
            }
            if p.lang == "python"
                && call.receiver.is_none()
                && matches!(
                    call.callee.as_str(),
                    "getattr" | "setattr" | "hasattr" | "delattr"
                )
                && ["self", "cls"]
                    .contains(&call.args.first().map(|a| a.text.as_str()).unwrap_or(""))
                && call.args.get(1).is_some_and(|a| a.str.is_none())
                && let Some(o) = self.owner_at(p, call.pos).filter(|o| o.file == file)
            {
                add(
                    call.pos,
                    &symbol_id(file, &o.def.qualified),
                    "read",
                    range,
                    TYPED_CONFIDENCE,
                    DYNAMIC_MEMBER_ACCESS,
                );
            }
        }
        for o in &p.occurrences {
            let (hit, kind, pos, range, k) = match o {
                Occurrence::Name {
                    name,
                    pos,
                    range,
                    write,
                } => (
                    self.name_target(p, name, *pos),
                    if *write { "write" } else { "read" },
                    *pos,
                    *range,
                    "name",
                ),
                Occurrence::Member {
                    recv,
                    name,
                    pos,
                    range,
                    write,
                } => (
                    self.member_target(p, recv, name),
                    if *write { "write" } else { "read" },
                    *pos,
                    *range,
                    "member",
                ),
                Occurrence::Type { ty, pos, range } => {
                    let hit = match self.resolve_type(p, ty, *pos, 0) {
                        Some(Val::Class { cref, .. }) => {
                            Some((symbol_id(&cref.file, &cref.def.qualified), TYPED_CONFIDENCE))
                        }
                        _ => None,
                    };
                    (hit, "type", *pos, *range, "type")
                }
                Occurrence::Import { local, pos, range } => {
                    let id = match p.bindings.get(local) {
                        Some(Binding::Name { files, name, .. }) => self.single(p, files, name),
                        _ => None,
                    };
                    (
                        id.map(|id| (id, IMPORT_CONFIDENCE)),
                        "import",
                        *pos,
                        *range,
                        "import",
                    )
                }
            };
            if let Some((id, conf)) = hit {
                add(pos, &id, kind, range, conf, k);
            }
        }
        sort_by(out.into_values().collect(), |r| {
            keys![r.range.start_line, r.range.start_col, &r.to_id]
        })
    }

    // ------------------------------------------------------------------ scope resolution

    /// The definitions index of the package of a file (None for languages without packages).
    fn package_index(&self, file: &str, lang: &str) -> Option<Rc<PackageIndex>> {
        let ext = package_ext(lang)?;
        let dir = dir_of(file);
        let key = format!("{dir}\0{ext}");
        if let Some(i) = self.packages.borrow().get(&key) {
            return Some(i.clone());
        }
        let mut idx = PackageIndex::default();
        for f in self.layout.package_files(lang, dir, ext) {
            let q = self.file(&f);
            for def in &q.defs {
                let r = ClassRef {
                    file: f.clone(),
                    def: def.clone(),
                };
                if def.scope.local {
                    if def.kind == "method" {
                        idx.methods.entry(def.name.clone()).or_default().push(r);
                    }
                    continue;
                }
                if def.kind == "class" {
                    idx.classes
                        .entry(def.name.clone())
                        .or_default()
                        .push(r.clone());
                }
                if def.kind == "method" {
                    idx.methods
                        .entry(def.name.clone())
                        .or_default()
                        .push(r.clone());
                }
                if def.kind == "method"
                    && let Some(o) = &def.owner
                {
                    idx.by_owner.entry(o.clone()).or_default().push(r.clone());
                }
                idx.qualified
                    .entry(def.qualified.split('@').next().unwrap_or("").to_string())
                    .or_default()
                    .push(r);
            }
            for name in q.locals_by_name.keys() {
                if q.locals_named(name).any(|l| l.global) {
                    idx.globals.entry(name.clone()).or_default().push(f.clone());
                }
            }
        }
        let idx = Rc::new(idx);
        self.packages.borrow_mut().insert(key, idx.clone());
        Some(idx)
    }

    /// Definitions of a file's package siblings (not the file itself) under a key of one of the package maps.
    fn in_package(&self, file: &str, lang: &str, map: PkgMap, key: &str) -> Vec<ClassRef> {
        let Some(idx) = self.package_index(file, lang) else {
            return vec![];
        };
        let m = match map {
            PkgMap::Classes => &idx.classes,
            PkgMap::Qualified => &idx.qualified,
            PkgMap::Methods => &idx.methods,
            PkgMap::ByOwner => &idx.by_owner,
        };
        m.get(key)
            .map(|l| {
                l.iter()
                    .filter(|r| is_sibling(file, lang, &r.file))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Methods of a class declared in its own file, then in the other files of its package (Go).
    fn package_methods(&self, cref: &ClassRef, lang: &str) -> Vec<ClassRef> {
        let local = cref.def.scope.local;
        // the methods of a Go type name it, also when a type inside a function took its qualified name
        let owner = if lang == "go" && !local {
            &cref.def.name
        } else {
            &cref.def.qualified
        };
        let mut own: Vec<ClassRef> = self
            .defs_of(&cref.file)
            .into_iter()
            .filter(|d| {
                d.kind == "method"
                    && d.owner.as_ref() == Some(owner)
                    && d.scope.local == local
                    && (!local || (cref.def.start <= d.start && d.end <= cref.def.end))
            })
            .map(|def| ClassRef {
                file: cref.file.clone(),
                def,
            })
            .collect();
        if !local {
            own.extend(self.in_package(&cref.file, lang, PkgMap::ByOwner, owner));
        }
        own
    }

    fn defs_of(&self, file: &str) -> Vec<Rc<Def>> {
        if self.exists(file) && lang_of(file).and_then(try_spec).is_some() {
            self.file(file).defs.clone()
        } else {
            vec![]
        }
    }

    fn find(&self, files: &[String], pred: impl Fn(&Def) -> bool) -> Vec<ClassRef> {
        let mut out = Vec::new();
        for f in files {
            for d in self.defs_of(f) {
                if pred(&d) {
                    out.push(ClassRef {
                        file: f.clone(),
                        def: d,
                    });
                }
            }
        }
        out
    }

    fn star_files(&self, p: &ParsedFile) -> Vec<String> {
        uniq_sorted(
            p.imports
                .iter()
                .filter(|i| i.star || i.bindings.is_empty())
                .flat_map(|i| i.files.iter().cloned()),
        )
    }

    /// The binding visible at pos with the latest declaration.
    fn local_at<'p>(&self, p: &'p ParsedFile, name: &str, pos: usize) -> Option<&'p Local> {
        let mut best: Option<&Local> = None;
        for l in p.locals_named(name) {
            if l.start <= pos
                && pos < l.end
                && best.is_none_or(|b| l.start > b.start || (l.start == b.start && l.pos > b.pos))
            {
                best = Some(l);
            }
        }
        best
    }

    /// The class whose member the code at pos is (self, this, implicit this).
    fn owner_at(&self, p: &ParsedFile, pos: usize) -> Option<ClassRef> {
        let d = enclosing(p, pos)?;
        let owner = if d.kind == "class" {
            d.qualified.clone()
        } else {
            d.owner.clone()?
        };
        if let Some(own) = p
            .defs
            .iter()
            .find(|x| x.kind == "class" && x.qualified == owner && x.scope.local == d.scope.local)
        {
            return Some(ClassRef {
                file: p.file.clone(),
                def: own.clone(),
            });
        }
        let found = self.find_class(p, last_after(&owner, '.'), pos);
        if found.0.len() == 1 {
            return found.0.into_iter().next();
        }
        let mut synth = (**d).clone();
        synth.qualified = owner;
        synth.kind = "class";
        synth.scope.cls = None;
        Some(ClassRef {
            file: p.file.clone(),
            def: Rc::new(synth),
        })
    }

    /// The type declared inside a Go function that name means at pos; Some(None) when it is one whose members are not
    /// known, such as an alias or a type parameter.
    fn local_type(&self, p: &ParsedFile, name: &str, pos: usize) -> Option<Option<ClassRef>> {
        let t = p
            .scopes
            .local_types
            .iter()
            .filter(|t| t.name == name && t.start <= pos && pos < t.end)
            .max_by_key(|t| t.start)?;
        let def = p
            .defs
            .iter()
            .find(|d| d.kind == "class" && d.scope.local && d.name == name && d.start == t.start);
        Some(def.map(|d| ClassRef {
            file: p.file.clone(),
            def: d.clone(),
        }))
    }

    /// Project classes named name visible at pos: same file, imported name, package, then wildcard imports.
    fn find_class(
        &self,
        p: &ParsedFile,
        name: &str,
        pos: usize,
    ) -> (Vec<ClassRef>, Option<String>) {
        if let Some(t) = self.local_type(p, name, pos) {
            return (t.into_iter().collect(), None);
        }
        let is_class = |d: &Def| d.kind == "class" && d.name == name && !d.scope.local;
        let same = self.find(std::slice::from_ref(&p.file), is_class);
        if !same.is_empty() {
            return (same, None);
        }
        if let Some(Binding::Name {
            files,
            name: bname,
            ext,
        }) = p.bindings.get(name)
        {
            let hit = self.find(files, |d| {
                d.kind == "class" && (d.qualified == *bname || d.name == *bname) && !d.scope.local
            });
            let e = if hit.is_empty() { ext.clone() } else { None };
            return (hit, e);
        }
        let siblings = self.in_package(&p.file, p.lang, PkgMap::Classes, name);
        if !siblings.is_empty() {
            return (siblings, None);
        }
        let star = self.find(&self.star_files(p), is_class);
        let ext = if star.is_empty() && p.lang == "java" && java_lang(name) {
            Some("java.lang".to_string())
        } else {
            None
        };
        (star, ext)
    }

    fn resolve_type(&self, p: &ParsedFile, t: &TypeRef, pos: usize, depth: usize) -> Option<Val> {
        if depth > MAX_INFER_DEPTH {
            return None;
        }
        if matches!(t.name.as_str(), "Self" | "self" | "static") {
            return self.owner_at(p, pos).map(|o| Val::Class {
                cref: o,
                is_static: false,
                conf: 1.0,
            });
        }
        if let Some(qual) = &t.qualifier {
            let q =
                dotted_expr(Some(qual), pos, &[]).and_then(|qe| self.type_of(p, &qe, depth + 1));
            match q {
                Some(Val::Module { files, ext }) => {
                    let hit = self.find(&files, |d| {
                        d.kind == "class" && d.name == t.name && !d.scope.local
                    });
                    if hit.len() == 1 {
                        return Some(Val::Class {
                            cref: hit.into_iter().next().unwrap(),
                            is_static: false,
                            conf: 1.0,
                        });
                    }
                    if hit.is_empty()
                        && let Some(e) = ext
                    {
                        let gives = match t.args.as_slice() {
                            [Some(to)] if e == "sync/atomic" && t.name == "Pointer" => {
                                self.resolve_type(p, to, pos, depth + 1).map_or_else(
                                    || self.given(p, &t.args, pos, depth),
                                    |v| Gives::Pointee(Box::new(v)),
                                )
                            }
                            args => self.given(p, args, pos, depth),
                        };
                        return Some(Val::Ext {
                            module: e,
                            ty: Some(t.name.clone()),
                            value: true,
                            conf: 1.0,
                            gives,
                        });
                    }
                    return None;
                }
                Some(Val::Class { cref, .. }) => {
                    let want = format!("{}.{}", cref.def.qualified, t.name);
                    let nested = self.find(std::slice::from_ref(&cref.file), |d| {
                        d.kind == "class" && d.qualified == want
                    });
                    return if nested.len() == 1 {
                        Some(Val::Class {
                            cref: nested.into_iter().next().unwrap(),
                            is_static: false,
                            conf: 1.0,
                        })
                    } else {
                        None
                    };
                }
                Some(Val::Ext { module, .. }) => {
                    return Some(Val::Ext {
                        module,
                        ty: Some(t.name.clone()),
                        value: true,
                        conf: 1.0,
                        gives: Gives::Own,
                    });
                }
                None => {
                    if let Some(fq) = self.java_qualified(p, qual, &t.name, pos) {
                        return Some(match fq {
                            Val::Class { cref, conf, .. } => Val::Class {
                                cref,
                                is_static: false,
                                conf,
                            },
                            Val::Ext {
                                module, ty, conf, ..
                            } => Val::Ext {
                                module,
                                ty,
                                value: true,
                                conf,
                                gives: Gives::Own,
                            },
                            m => m,
                        });
                    }
                }
            }
        }
        let (refs, ext) = self.find_class(p, &t.name, pos);
        if refs.len() == 1 {
            return Some(Val::Class {
                cref: refs.into_iter().next().unwrap(),
                is_static: false,
                conf: 1.0,
            });
        }
        if refs.is_empty()
            && let Some(e) = ext
        {
            return Some(Val::Ext {
                module: e,
                ty: Some(t.name.clone()),
                value: true,
                conf: 1.0,
                gives: self.given(p, &t.args, pos, depth),
            });
        }
        None
    }

    /// What calls on an external type with these type arguments yield: Any when one may be a type of the project.
    fn given(&self, p: &ParsedFile, args: &[Option<TypeRef>], pos: usize, depth: usize) -> Gives {
        let external = |a: &Option<TypeRef>| {
            a.as_ref().is_some_and(|t| {
                (t.qualifier.is_none() && predeclared(p.lang, &t.name))
                    || matches!(
                        self.resolve_type(p, t, pos, depth + 1),
                        Some(Val::Ext {
                            gives: Gives::Own,
                            ..
                        })
                    )
            })
        };
        if args.iter().all(external) {
            Gives::Own
        } else {
            Gives::Any
        }
    }

    /// A Java class named by its fully qualified name.
    fn java_qualified(
        &self,
        p: &ParsedFile,
        qualifier: &str,
        name: &str,
        pos: usize,
    ) -> Option<Val> {
        if p.lang != "java"
            || !re!(r"^[a-z_][\w$]*(\.[a-z_][\w$]*)+$").test(qualifier)
            || !re!("^[A-Z]").test(name)
        {
            return None;
        }
        let root = qualifier.split('.').next().unwrap_or("");
        if self.local_at(p, root, pos).is_some() || p.bindings.contains_key(root) {
            return None;
        }
        let files = self.suffix_match(&format!("{}/{name}.java", qualifier.replace('.', "/")));
        let cls = self.find(&files, |d| d.kind == "class" && d.qualified == name);
        if cls.len() == 1 {
            return Some(Val::Class {
                cref: cls.into_iter().next().unwrap(),
                is_static: true,
                conf: 1.0,
            });
        }
        if files.is_empty() {
            Some(Val::Ext {
                module: qualifier.into(),
                ty: Some(name.into()),
                value: false,
                conf: 1.0,
                gives: Gives::Own,
            })
        } else {
            None
        }
    }

    /// Module-level variables named name in files, typed in their own file.
    fn global_val(&self, files: &[String], name: &str, depth: usize) -> Option<Val> {
        for f in files {
            if !self.exists(f) || lang_of(f).and_then(try_spec).is_none() {
                continue;
            }
            let q = self.file(f);
            if let Some(g) = q.locals_named(name).find(|l| l.global) {
                return self.local_val(&q, g, depth + 1);
            }
        }
        None
    }

    fn local_val(&self, p: &ParsedFile, l: &Local, depth: usize) -> Option<Val> {
        if let Some(t) = &l.ty
            && let Some(v) = self.resolve_type(p, t, l.pos, depth + 1)
        {
            return Some(v);
        }
        if let Some((call, k)) = &l.part {
            return self.later_result(p, call, *k, depth + 1);
        }
        l.init.as_ref().and_then(|i| self.type_of(p, i, depth + 1))
    }

    /// Result k, not the first, of a Go call, from the type each project function it reaches declares.
    fn later_result(&self, p: &ParsedFile, call: &Expr, k: usize, depth: usize) -> Option<Val> {
        let Expr::Call {
            recv,
            name,
            pos,
            args,
        } = call
        else {
            return None;
        };
        let site = Site {
            recv: recv.as_deref().cloned(),
            opaque: false,
            name: name.clone(),
            pos: *pos,
            args: args.clone(),
            call: true,
            is_new: false,
        };
        let r = self.resolve(p, &site, depth + 1);
        let mut vals = r.hits.iter().map(|h| {
            let ty = h.def.scope.results.get(k)?.as_ref()?;
            self.resolve_type(&self.file(&h.file), ty, h.def.start + 1, depth + 1)
        });
        let first = vals.next()??;
        vals.all(|v| v.is_some_and(|v| same_val(&v, &first)))
            .then(|| lowered(first, r.confidence))
    }

    /// Whether e is taken from a Go variable that may hold a value of the project although its type is external: a
    /// named result, a later result of a call, or a variable a := reuses, unless that gives it an external value.
    fn loose(&self, p: &ParsedFile, e: &Expr, depth: usize) -> bool {
        if p.lang != "go" || depth > MAX_INFER_DEPTH {
            return false;
        }
        match e {
            Expr::Name { name, pos } => self.local_at(p, name, *pos).is_some_and(|l| {
                if l.loose {
                    let again = l.again.as_ref();
                    return !again.is_some_and(|v| {
                        !self.loose(p, v, depth + 1)
                            && matches!(
                                self.type_of(p, v, depth + 1),
                                Some(Val::Ext {
                                    gives: Gives::Own,
                                    ..
                                })
                            )
                    });
                }
                l.part.is_some()
                    || (l.ty.is_none()
                        && l.init.as_ref().is_some_and(|i| self.loose(p, i, depth + 1)))
            }),
            Expr::Field { of, .. } => self.loose(p, of, depth + 1),
            Expr::Call { recv: Some(r), .. } => self.loose(p, r, depth + 1),
            _ => false,
        }
    }

    /// Value of a field of a class or its ancestors, typed in the declaring file.
    fn field_val(&self, cref: &ClassRef, name: &str, depth: usize) -> Option<Val> {
        for (r, _) in self.lineage(cref, depth) {
            let slots = r
                .def
                .scope
                .cls
                .as_ref()
                .and_then(|c| c.fields.get(name))
                .cloned()
                .unwrap_or_default();
            let q = self.file(&r.file);
            for slot in slots {
                let v = match (&slot.ty, &slot.init) {
                    (Some(t), _) => self.resolve_type(&q, t, r.def.start, depth + 1),
                    (None, Some(i)) => self.type_of(&q, i, depth + 1),
                    _ => None,
                };
                if v.is_some() {
                    return v;
                }
            }
        }
        None
    }

    /// The class and its ancestors, breadth first, with their distance.
    fn lineage(&self, cref: &ClassRef, depth: usize) -> Vec<(ClassRef, usize)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut frontier = vec![cref.clone()];
        let mut level = 0;
        while !frontier.is_empty() && level <= MAX_INFER_DEPTH {
            let mut next = Vec::new();
            for r in frontier {
                let key = symbol_id(&r.file, &r.def.qualified);
                if !seen.insert(key) {
                    continue;
                }
                for b in self.bases(&r, depth) {
                    if let Val::Class { cref, .. } = b {
                        next.push(cref);
                    }
                }
                out.push((r, level));
            }
            frontier = next;
            level += 1;
        }
        out
    }

    fn bases(&self, cref: &ClassRef, depth: usize) -> Vec<Val> {
        if depth > MAX_INFER_DEPTH || !self.exists(&cref.file) {
            return vec![];
        }
        let q = self.file(&cref.file);
        let mut refs: Vec<TypeRef> = cref
            .def
            .scope
            .cls
            .as_ref()
            .map(|c| c.bases.clone())
            .unwrap_or_default();
        for i in &q.scopes.trait_impls {
            if i.ty == cref.def.name {
                refs.push(i.trait_ref.clone());
            }
        }
        refs.iter()
            .filter_map(|t| self.resolve_type(&q, t, cref.def.start, depth + 1))
            .collect()
    }

    /// Methods named name of a class or its nearest ancestor that has one; for a Java call, the one overload of the
    /// class and its ancestors the arguments select (none and ambiguous when that is not certain).
    fn members(&self, cref: &ClassRef, name: &str, want: Want, depth: usize) -> Members {
        let lineage = self.lineage(cref, depth);
        if let Want::Java { p, args } = want {
            return self.java_members(&lineage, name, p, args, depth);
        }
        for (r, level) in &lineage {
            let mut hits: Vec<ClassRef> = if lang_of(&r.file) == Some("go") {
                self.package_methods(r, "go")
                    .into_iter()
                    .filter(|h| h.def.name == name)
                    .collect()
            } else {
                self.find(std::slice::from_ref(&r.file), |d| {
                    d.kind == "method"
                        && d.owner.as_deref() == Some(r.def.qualified.as_str())
                        && d.name == name
                })
            };
            if let Want::Overridden(params) = want {
                hits.retain(|h| same_parameters(&h.def.scope.params, params));
            }
            if hits.is_empty() {
                continue;
            }
            if let Want::Arity(args) = want {
                let exact: Vec<ClassRef> = hits
                    .iter()
                    .filter(|h| h.def.scope.params.len() == args)
                    .cloned()
                    .collect();
                if !exact.is_empty() {
                    hits = exact;
                }
            }
            let dispatch = level_dispatch(r, &hits);
            return Members {
                hits,
                level: *level,
                dispatch,
                ext: None,
                gives: Gives::Own,
                ambiguous: false,
            };
        }
        self.no_members(&lineage, name, depth)
    }

    fn no_members(&self, lineage: &[(ClassRef, usize)], name: &str, depth: usize) -> Members {
        let mut ext = None;
        let mut gives = Gives::Own;
        for (r, _) in lineage {
            for b in self.bases(r, depth) {
                let Val::Ext {
                    module, gives: g, ..
                } = b
                else {
                    continue;
                };
                // which of several external bases has the member is not known
                if matches!(gives, Gives::Own) {
                    gives = g.called(lang_of(&r.file).unwrap_or_default(), &module, name);
                }
                ext.get_or_insert(module);
            }
        }
        Members {
            hits: vec![],
            level: 0,
            dispatch: false,
            ext,
            gives,
            ambiguous: false,
        }
    }

    /// The overload a Java call selects among the methods named name of a class and its ancestors (a method an
    /// ancestor declares with the parameters of a nearer one is the one it overrides).
    fn java_members(
        &self,
        lineage: &[(ClassRef, usize)],
        name: &str,
        p: &ParsedFile,
        args: &[Option<Expr>],
        depth: usize,
    ) -> Members {
        let mut cands: Vec<(ClassRef, usize, bool)> = Vec::new();
        for (r, level) in lineage {
            let hits = self.find(std::slice::from_ref(&r.file), |d| {
                d.kind == "method"
                    && d.owner.as_deref() == Some(r.def.qualified.as_str())
                    && d.name == name
            });
            let dispatch = level_dispatch(r, &hits);
            for h in hits {
                if !cands
                    .iter()
                    .any(|(c, _, _)| same_parameters(&c.def.scope.params, &h.def.scope.params))
                {
                    cands.push((h, *level, dispatch));
                }
            }
        }
        if cands.is_empty() {
            return self.no_members(lineage, name, depth);
        }
        let chosen = if cands.len() == 1 {
            Some(0)
        } else {
            let types: Vec<Vec<PType>> = cands
                .iter()
                .map(|(h, _, _)| self.param_types(h, depth))
                .collect();
            let list: Vec<overload::Candidate<PType>> = cands
                .iter()
                .zip(&types)
                .map(|((h, _, _), t)| overload::Candidate {
                    params: t,
                    variadic: h.def.scope.variadic,
                })
                .collect();
            let arg_types: Vec<ArgTy> = args.iter().map(|a| self.arg_type(p, a, depth)).collect();
            match overload::select(
                &list,
                args.len(),
                |i, slot, phase| self.fits(&arg_types[i], slot, phase),
                |a, b| self.narrower(a, b),
            ) {
                overload::Choice::One(i) => Some(i),
                overload::Choice::Ambiguous => None,
                // none of the project's methods takes these arguments: one of an external base, when there is one
                overload::Choice::Inapplicable => {
                    let m = self.no_members(lineage, name, depth);
                    if m.ext.is_some() {
                        return m;
                    }
                    None
                }
            }
        };
        match chosen {
            Some(i) => {
                let (h, level, dispatch) = cands.swap_remove(i);
                Members {
                    hits: vec![h],
                    level,
                    dispatch,
                    ext: None,
                    gives: Gives::Own,
                    ambiguous: false,
                }
            }
            None => Members {
                hits: vec![],
                level: 0,
                dispatch: false,
                ext: None,
                gives: Gives::Own,
                ambiguous: true,
            },
        }
    }

    /// The parameter types of a Java method, resolved in its own file.
    fn param_types(&self, h: &ClassRef, depth: usize) -> Vec<PType> {
        let q = self.file(&h.file);
        h.def
            .scope
            .params
            .iter()
            .map(|t| match t {
                None => PType::Unknown,
                Some(t) if t.qualifier.is_none() && overload::primitive(&t.name) => {
                    PType::Prim(t.name.clone())
                }
                Some(t) => PType::Ref {
                    name: t.name.clone(),
                    val: self.resolve_type(&q, t, h.def.start + 1, depth + 1),
                },
            })
            .collect()
    }

    /// What the index knows of the type of a Java argument.
    fn arg_type(&self, p: &ParsedFile, e: &Option<Expr>, depth: usize) -> ArgTy {
        let Some(e) = e else {
            return ArgTy::Unknown;
        };
        if depth > MAX_INFER_DEPTH {
            return ArgTy::Unknown;
        }
        let prim = |t: Option<&TypeRef>| {
            t.filter(|t| t.qualifier.is_none() && overload::primitive(&t.name))
                .map(|t| ArgTy::Prim(t.name.clone()))
        };
        let declared = match e {
            Expr::Typed { ty, .. } if ty.qualifier.is_none() && ty.name == "null" => {
                return ArgTy::Null;
            }
            Expr::Typed { ty, .. } => prim(Some(ty)),
            Expr::Name { name, pos } => match self.local_at(p, name, *pos) {
                Some(l) => prim(l.ty.as_ref()),
                None => enclosing(p, *pos)
                    .filter(|d| d.kind == "method")
                    .and_then(|_| self.owner_at(p, *pos))
                    .and_then(|o| prim(self.field_type(&o, name, depth).as_ref())),
            },
            Expr::Field { of, name, .. } => match self.type_of(p, of, depth + 1) {
                Some(Val::Class { cref, .. }) => prim(self.field_type(&cref, name, depth).as_ref()),
                _ => None,
            },
            Expr::Op { op, of, .. } => {
                let of: Vec<ArgTy> = of.iter().map(|o| self.arg_type(p, o, depth + 1)).collect();
                return java_operator(op, &of);
            }
            Expr::Call {
                recv,
                name,
                pos,
                args,
            } => {
                let r = self.resolve(
                    p,
                    &Site {
                        recv: recv.as_deref().cloned(),
                        opaque: false,
                        name: name.clone(),
                        pos: *pos,
                        args: args.clone(),
                        call: true,
                        is_new: false,
                    },
                    depth + 1,
                );
                match r.hits.as_slice() {
                    [h] if !r.ambiguous => prim(h.def.scope.returns.as_ref()),
                    _ => None,
                }
            }
            _ => None,
        };
        declared.unwrap_or_else(|| match self.type_of(p, e, depth + 1) {
            Some(v) => ArgTy::Val(v),
            None => ArgTy::Unknown,
        })
    }

    /// The declared type of the first typed slot of a field of a class or its ancestors.
    fn field_type(&self, cref: &ClassRef, name: &str, depth: usize) -> Option<TypeRef> {
        self.lineage(cref, depth).into_iter().find_map(|(r, _)| {
            r.def
                .scope
                .cls
                .as_ref()
                .and_then(|c| c.fields.get(name))
                .and_then(|slots| slots.iter().find_map(|s| s.ty.clone()))
        })
    }

    /// Whether every ancestor of a class is a project class skim resolved, so its supertypes are all known.
    fn closed_lineage(&self, cref: &ClassRef, depth: usize) -> bool {
        self.lineage(cref, depth).iter().all(|(r, _)| {
            let declared = r.def.scope.cls.as_ref().map_or(0, |c| c.bases.len());
            let bases = self.bases(r, depth);
            bases.len() == declared && bases.iter().all(|b| matches!(b, Val::Class { .. }))
        })
    }

    fn is_subclass(&self, a: &ClassRef, b: &ClassRef, depth: usize) -> bool {
        self.lineage(a, depth)
            .iter()
            .any(|(r, _)| r.file == b.file && r.def.qualified == b.def.qualified)
    }

    /// Whether a Java argument can be passed to a parameter in a phase of overload resolution.
    fn fits(&self, arg: &ArgTy, slot: overload::Slot<PType>, phase: overload::Phase) -> Fit {
        use overload::{Phase, Slot, boxed, final_lang, lang_is, unboxed, widens};
        let yes = |b: bool| if b { Fit::Yes } else { Fit::No };
        let known = |b: Option<bool>| b.map_or(Fit::Maybe, yes);
        let wrapper = |v: &Val| match v {
            Val::Ext {
                ty: Some(t),
                value: true,
                ..
            } if final_lang(last_after(t, '.')) => Some(last_after(t, '.').to_string()),
            _ => None,
        };
        match slot {
            // a varargs parameter given one argument in a fixed-arity phase: an array or null
            Slot::Array => match arg {
                ArgTy::Null => Fit::Yes,
                ArgTy::Prim(_) | ArgTy::Val(Val::Class { .. }) => Fit::No,
                ArgTy::Val(v) if wrapper(v).is_some() => Fit::No,
                _ => Fit::Maybe,
            },
            Slot::Of(PType::Unknown) => Fit::Maybe,
            Slot::Of(PType::Prim(to)) => match arg {
                ArgTy::Prim(from) => yes(widens(from, to)),
                ArgTy::Null | ArgTy::Val(Val::Class { .. }) => Fit::No,
                ArgTy::Val(v) => match wrapper(v) {
                    Some(w) => match unboxed(&w) {
                        Some(from) => yes(phase != Phase::Strict && widens(from, to)),
                        None => Fit::No,
                    },
                    None => Fit::Maybe,
                },
                ArgTy::Unknown => Fit::Maybe,
            },
            Slot::Of(PType::Ref { name, val }) => match arg {
                ArgTy::Null => Fit::Yes,
                ArgTy::Prim(from) => {
                    if phase == Phase::Strict || matches!(val, Some(Val::Class { .. })) {
                        Fit::No
                    } else {
                        known(boxed(from).and_then(|b| lang_is(b, name)))
                    }
                }
                ArgTy::Val(Val::Class { cref, .. }) => match val {
                    Some(Val::Class { cref: to, .. }) => {
                        if self.is_subclass(cref, to, 0) {
                            Fit::Yes
                        } else if self.closed_lineage(cref, 0) {
                            Fit::No
                        } else {
                            Fit::Maybe
                        }
                    }
                    _ if name == "Object" => Fit::Yes,
                    _ if final_lang(name) => Fit::No,
                    _ => Fit::Maybe,
                },
                ArgTy::Val(v) => match wrapper(v) {
                    Some(_) if matches!(val, Some(Val::Class { .. })) => Fit::No,
                    Some(w) => known(lang_is(&w, name)),
                    None => Fit::Maybe,
                },
                ArgTy::Unknown => Fit::Maybe,
            },
        }
    }

    /// Whether parameter type a is a subtype of b, as far as the index knows (false when it does not).
    fn narrower(&self, a: &PType, b: &PType) -> bool {
        use overload::{final_lang, lang_is, widens};
        match (a, b) {
            (PType::Prim(x), PType::Prim(y)) => widens(x, y),
            (PType::Ref { .. }, PType::Ref { name, .. }) if name == "Object" => true,
            (
                PType::Ref {
                    val: Some(Val::Class { cref: x, .. }),
                    ..
                },
                PType::Ref {
                    val: Some(Val::Class { cref: y, .. }),
                    ..
                },
            ) => self.is_subclass(x, y, 0),
            (
                PType::Ref {
                    name: x,
                    val: Some(u @ Val::Ext { .. }),
                },
                PType::Ref {
                    name: y,
                    val: Some(v @ Val::Ext { .. }),
                },
            ) => same_val(u, v) || (final_lang(x) && lang_is(x, y) == Some(true)),
            _ => false,
        }
    }

    fn type_of(&self, p: &ParsedFile, e: &Expr, depth: usize) -> Option<Val> {
        if depth > MAX_INFER_DEPTH {
            return None;
        }
        if let (Some(dotted), Expr::Field { name, pos, .. }) = (dotted_text(e), e) {
            if let Some(Binding::Module { files, ext }) = p.bindings.get(&dotted) {
                return Some(Val::Module {
                    files: files.clone(),
                    ext: ext.clone(),
                });
            }
            let q = slice_to(
                &dotted,
                dotted
                    .rfind('.')
                    .map_or(-1, |i| js::utf16_len(&dotted[..i]) as i64),
            );
            if let Some(fq) = self.java_qualified(p, &q, name, *pos) {
                return Some(fq);
            }
        }
        match e {
            Expr::This { pos } => self.owner_at(p, *pos).map(|o| Val::Class {
                cref: o,
                is_static: false,
                conf: 1.0,
            }),
            Expr::Super { .. } => None,
            Expr::Name { name, pos } => {
                if let Some(l) = self.local_at(p, name, *pos) {
                    return self.local_val(p, l, depth);
                }
                if let Some(t) = self.local_type(p, name, *pos) {
                    return t.map(|cref| Val::Class {
                        cref,
                        is_static: true,
                        conf: 1.0,
                    });
                }
                if implicit_this(p.lang) {
                    let o = if enclosing(p, *pos).is_some_and(|d| d.kind == "method") {
                        self.owner_at(p, *pos)
                    } else {
                        None
                    };
                    if let Some(f) = o.and_then(|o| self.field_val(&o, name, depth + 1)) {
                        return Some(f);
                    }
                }
                match p.bindings.get(name) {
                    Some(Binding::Module { files, ext }) => {
                        return Some(Val::Module {
                            files: files.clone(),
                            ext: ext.clone(),
                        });
                    }
                    Some(Binding::Name {
                        files,
                        name: bname,
                        ext,
                    }) => {
                        let cls = self.find(files, |d| {
                            d.kind == "class" && (d.qualified == *bname || d.name == *bname)
                        });
                        if cls.len() == 1 {
                            return Some(Val::Class {
                                cref: cls.into_iter().next().unwrap(),
                                is_static: true,
                                conf: 1.0,
                            });
                        }
                        if let Some(g) = self.global_val(files, bname, depth) {
                            return Some(g);
                        }
                        return ext.as_ref().map(|e| Val::Ext {
                            module: e.clone(),
                            ty: Some(bname.clone()),
                            value: false,
                            conf: 1.0,
                            gives: Gives::Own,
                        });
                    }
                    None => {}
                }
                let (refs, ext) = self.find_class(p, name, *pos);
                if refs.len() == 1 {
                    return Some(Val::Class {
                        cref: refs.into_iter().next().unwrap(),
                        is_static: true,
                        conf: 1.0,
                    });
                }
                if refs.is_empty()
                    && let Some(e) = ext
                {
                    return Some(Val::Ext {
                        module: e,
                        ty: Some(name.clone()),
                        value: false,
                        conf: 1.0,
                        gives: Gives::Own,
                    });
                }
                let globals = self
                    .package_index(&p.file, p.lang)
                    .and_then(|i| i.globals.get(name).cloned())
                    .unwrap_or_default();
                let globals: Vec<String> = globals
                    .into_iter()
                    .filter(|f| is_sibling(&p.file, p.lang, f))
                    .collect();
                self.global_val(&globals, name, depth)
            }
            Expr::Field { of, name, .. } => match self.type_of(p, of, depth + 1)? {
                Val::Module { files, ext } => {
                    let cls = self.find(&files, |d| {
                        d.kind == "class" && d.qualified == *name && !d.scope.local
                    });
                    if cls.len() == 1 {
                        return Some(Val::Class {
                            cref: cls.into_iter().next().unwrap(),
                            is_static: true,
                            conf: 1.0,
                        });
                    }
                    if let Some(g) = self.global_val(&files, name, depth) {
                        return Some(g);
                    }
                    ext.map(|e| Val::Ext {
                        module: e,
                        ty: Some(name.clone()),
                        value: false,
                        conf: 1.0,
                        gives: Gives::Own,
                    })
                }
                Val::Class { cref, conf, .. } => self
                    .field_val(&cref, name, depth + 1)
                    .map(|f| lowered(f, conf)),
                Val::Ext {
                    module,
                    ty,
                    value,
                    conf,
                    gives,
                } => match ty {
                    Some(ty) if !value => Some(Val::Ext {
                        module,
                        ty: Some(format!("{ty}.{name}")),
                        value,
                        conf,
                        gives: Gives::Own,
                    }),
                    _ => Some(Val::Ext {
                        module,
                        ty: None,
                        value: true,
                        conf,
                        gives: gives.within(),
                    }),
                },
            },
            Expr::New { ty, pos } | Expr::Typed { ty, pos } => {
                self.resolve_type(p, ty, *pos, depth + 1)
            }
            // a String concatenation is a java.lang.String; other operators yield primitives
            Expr::Op { .. } => match self.arg_type(p, &Some(e.clone()), depth + 1) {
                ArgTy::Val(v) => Some(v),
                _ => None,
            },
            Expr::Call {
                recv,
                name,
                pos,
                args,
            } => {
                let rv = recv.as_ref().and_then(|r| self.type_of(p, r, depth + 1));
                match &rv {
                    Some(Val::Ext {
                        gives: Gives::Pointee(to),
                        conf,
                        ..
                    }) if name == "Load" => return Some(lowered((**to).clone(), *conf)),
                    Some(Val::Ext {
                        module,
                        conf,
                        gives,
                        ..
                    }) => {
                        return Some(Val::Ext {
                            module: module.clone(),
                            ty: None,
                            value: true,
                            conf: *conf,
                            gives: gives.called(p.lang, module, name),
                        });
                    }
                    Some(Val::Module {
                        files,
                        ext: Some(e),
                    }) if files.is_empty() => {
                        return Some(Val::Ext {
                            module: e.clone(),
                            ty: None,
                            value: true,
                            conf: 1.0,
                            gives: if may_return_project_value(p.lang, e, name) {
                                Gives::Any
                            } else {
                                Gives::Own
                            },
                        });
                    }
                    _ => {}
                }
                let r = self.resolve(
                    p,
                    &Site {
                        recv: recv.as_deref().cloned(),
                        opaque: false,
                        name: name.clone(),
                        pos: *pos,
                        args: args.clone(),
                        call: true,
                        is_new: false,
                    },
                    depth + 1,
                );
                if r.ambiguous {
                    return None;
                }
                if r.hits.is_empty() {
                    if let Some(Val::Class {
                        cref,
                        is_static: true,
                        conf,
                    }) = &rv
                        && name == "new"
                    {
                        return Some(Val::Class {
                            cref: cref.clone(),
                            is_static: false,
                            conf: *conf,
                        });
                    }
                    if let Gives::Pointee(to) = r.gives {
                        return Some(lowered(*to, HIERARCHY_CONFIDENCE));
                    }
                    return r.module.map(|m| Val::Ext {
                        module: m,
                        ty: None,
                        value: true,
                        conf: 1.0,
                        gives: if r.open { Gives::Any } else { r.gives },
                    });
                }
                let results: Vec<Option<Val>> = r
                    .hits
                    .iter()
                    .map(|h| self.result_of(h, depth + 1))
                    .collect();
                let first = results.first().cloned().flatten()?;
                if results
                    .iter()
                    .any(|v| v.as_ref().is_none_or(|v| !same_val(v, &first)))
                {
                    return None;
                }
                Some(lowered(first, r.confidence))
            }
        }
    }

    /// What calling a definition yields: an instance of a class, else the declared or inferred return type.
    fn result_of(&self, h: &ClassRef, depth: usize) -> Option<Val> {
        if h.def.kind == "class" {
            return Some(Val::Class {
                cref: h.clone(),
                is_static: false,
                conf: 1.0,
            });
        }
        let q = self.file(&h.file);
        if let Some(r) = &h.def.scope.returns {
            return self.resolve_type(&q, r, h.def.start + 1, depth + 1);
        }
        let vals: Vec<Option<Val>> = h
            .def
            .scope
            .return_exprs
            .iter()
            .map(|x| self.type_of(&q, x, depth + 1))
            .collect();
        let first = vals.first().cloned().flatten()?;
        if vals
            .iter()
            .all(|v| v.as_ref().is_some_and(|v| same_val(v, &first)))
        {
            Some(first)
        } else {
            None
        }
    }

    fn found(&self, hits: Vec<ClassRef>, confidence: f64, detail: &str) -> Resolution {
        let targets = sort_by(
            hits.iter()
                .map(|h| Target {
                    id: symbol_id(&h.file, &h.def.qualified),
                    kind: h.def.kind,
                })
                .collect(),
            |t| keys![&t.id],
        );
        Resolution {
            targets,
            hits,
            confidence,
            detail: detail.into(),
            ..none()
        }
    }

    fn ext(&self, module: &str, name: &str, confidence: f64, detail: &str) -> Resolution {
        Resolution {
            targets: vec![Target {
                id: format!("ext:{module}#{name}"),
                kind: "function",
            }],
            confidence,
            detail: detail.into(),
            module: Some(module.into()),
            ..none()
        }
    }

    fn via_members(
        &self,
        p: &ParsedFile,
        cref: &ClassRef,
        site: &Site,
        conf: f64,
        skip_own: bool,
        depth: usize,
    ) -> Resolution {
        let start: Vec<ClassRef> = if skip_own {
            self.bases(cref, depth)
                .into_iter()
                .filter_map(|b| {
                    if let Val::Class { cref, .. } = b {
                        Some(cref)
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            vec![cref.clone()]
        };
        let want = if p.lang == "java" && site.call {
            Want::Java {
                p,
                args: &site.args,
            }
        } else {
            Want::Arity(site.args.len())
        };
        for s in start {
            let m = self.members(&s, &site.name, want, depth + 1);
            if m.ambiguous {
                return Resolution {
                    ambiguous: true,
                    detail: format!(
                        "overloads of {} named {}, the arguments do not settle which",
                        s.def.qualified, site.name
                    ),
                    ..none()
                };
            }
            if m.hits.is_empty() {
                if m.ext.is_some() {
                    return Resolution {
                        module: m.ext,
                        gives: m.gives,
                        ..none()
                    };
                }
                continue;
            }
            let level = if m.dispatch {
                DISPATCH_CONFIDENCE
            } else if m.level == 0 && !skip_own {
                TYPED_CONFIDENCE
            } else {
                HIERARCHY_CONFIDENCE
            };
            let how = if m.dispatch {
                "dispatch"
            } else if m.level == 0 && !skip_own {
                "declared type"
            } else {
                "inherited"
            };
            return self.found(
                m.hits,
                level.min(conf),
                &format!("{how} {}", s.def.qualified),
            );
        }
        none()
    }

    /// A receiver of unknown type: the method only when exactly one visible file declares one of that name.
    fn by_name(&self, p: &ParsedFile, site: &Site) -> Resolution {
        let pkg: Vec<String> = if self.package_index(&p.file, p.lang).is_none() {
            vec![]
        } else {
            let mut v = vec![p.file.clone()];
            v.extend(self.layout.siblings(&p.file, p.lang));
            v
        };
        let in_pkg: HashSet<&String> = pkg.iter().collect();
        let mut others: IndexSet<String> = IndexSet::new();
        if pkg.is_empty() {
            others.insert(p.file.clone());
        }
        for i in &p.imports {
            others.extend(i.files.iter().cloned());
        }
        let others: Vec<String> = others.into_iter().filter(|f| !in_pkg.contains(f)).collect();
        let mut hits: Vec<ClassRef> = Vec::new();
        if !pkg.is_empty() {
            hits.extend(self.find(std::slice::from_ref(&p.file), |d| {
                d.kind == "method" && d.name == site.name
            }));
            hits.extend(self.in_package(&p.file, p.lang, PkgMap::Methods, &site.name));
        }
        hits.extend(self.find(&others, |d| d.kind == "method" && d.name == site.name));
        let hits = sort_by(hits, |h| keys![&h.file, h.def.start]);
        if hits.len() == 1 {
            return self.found(hits, NAME_CONFIDENCE, "name match, receiver type unknown");
        }
        if hits.len() > 1 {
            return Resolution {
                ambiguous: true,
                detail: format!(
                    "{} candidates named {}, receiver type unknown",
                    hits.len(),
                    site.name
                ),
                ..none()
            };
        }
        none()
    }

    /// Top-level definitions named name in files (Python: the last definition wins).
    fn top_level(&self, p: &ParsedFile, files: &[String], name: &str, args: i64) -> Vec<ClassRef> {
        let at = format!("{name}@");
        self.pick(
            p,
            self.find(files, |d| {
                (d.qualified == name || d.qualified.starts_with(&at)) && !d.scope.local
            }),
            args,
        )
    }

    /// The definitions among same-name hits a call with args arguments means.
    fn pick(&self, p: &ParsedFile, found: Vec<ClassRef>, args: i64) -> Vec<ClassRef> {
        let mut hits = found;
        if hits.len() > 1 && p.lang == "python" {
            let mut a = hits[0].clone();
            for b in &hits[1..] {
                if b.def.start > a.def.start && b.file == a.file {
                    a = b.clone();
                }
            }
            hits = vec![a];
        }
        if hits.len() > 1 {
            let exact: Vec<ClassRef> = hits
                .iter()
                .filter(|h| h.def.scope.params.len() as i64 == args)
                .cloned()
                .collect();
            if !exact.is_empty() {
                hits = exact;
            }
        }
        hits
    }

    fn one(
        &self,
        hits: Vec<ClassRef>,
        confidence: f64,
        detail: &str,
        name: &str,
    ) -> Option<Resolution> {
        match hits.len() {
            0 => None,
            1 => Some(self.found(hits, confidence, detail)),
            n => Some(Resolution {
                ambiguous: true,
                detail: format!("{n} candidates named {name}"),
                ..none()
            }),
        }
    }

    fn resolve(&self, p: &ParsedFile, site: &Site, depth: usize) -> Resolution {
        if depth > MAX_INFER_DEPTH {
            return none();
        }
        let (name, pos) = (site.name.as_str(), site.pos);
        let args = site.args.len() as i64;
        if site.is_new {
            let (refs, ext) = self.find_class(p, name, pos);
            return self
                .one(refs, TYPED_CONFIDENCE, "constructor", name)
                .unwrap_or_else(|| match ext {
                    Some(e) => self.ext(&e, name, TYPED_CONFIDENCE, "constructor (external)"),
                    None => none(),
                });
        }
        let Some(recv) = &site.recv else {
            if site.opaque {
                return self.by_name(p, site);
            }
            if self.local_at(p, name, pos).is_some_and(|l| !l.global) {
                return none();
            }
            if let Some(t) = self.local_type(p, name, pos) {
                return self
                    .one(t.into_iter().collect(), TYPED_CONFIDENCE, "same file", name)
                    .unwrap_or_else(none);
            }
            let encl = enclosing(p, pos);
            if implicit_this(p.lang)
                && encl.is_some_and(|e| e.kind == "method" || e.kind == "class")
                && let Some(owner) = self.owner_at(p, pos)
            {
                let r = self.via_members(p, &owner, site, 1.0, false, depth);
                if !r.targets.is_empty() || r.ambiguous {
                    return r;
                }
            }
            if let Some(Binding::Name {
                files,
                name: bname,
                ext,
            }) = p.bindings.get(name)
            {
                let hits = self.top_level(p, files, bname, args);
                return self
                    .one(hits, TYPED_CONFIDENCE, "imported name", name)
                    .unwrap_or_else(|| match ext {
                        Some(e) => self.ext(e, bname, TYPED_CONFIDENCE, "imported name (external)"),
                        None => none(),
                    });
            }
            let me = std::slice::from_ref(&p.file);
            if let Some(r) = self.one(
                self.top_level(p, me, name, args),
                TYPED_CONFIDENCE,
                "same file",
                name,
            ) {
                return r;
            }
            let nested = self.find(me, |d| {
                d.name == name
                    && d.kind == "function"
                    && encl.is_some_and(|e| d.start > e.start && d.end <= e.end)
            });
            if let Some(r) = self.one(nested, TYPED_CONFIDENCE, "nested function", name) {
                return r;
            }
            if let Some(r) = self.one(
                self.pick(
                    p,
                    self.in_package(&p.file, p.lang, PkgMap::Qualified, name),
                    args,
                ),
                TYPED_CONFIDENCE,
                "same package",
                name,
            ) {
                return r;
            }
            if (p.lang == "c" || p.lang == "cpp")
                && let Some(r) = self.one(
                    self.top_level(p, &self.star_files(p), name, args),
                    TYPED_CONFIDENCE,
                    "declared by an include",
                    name,
                )
            {
                return r;
            }
            return self
                .one(
                    self.top_level(p, &self.star_files(p), name, args),
                    NAME_CONFIDENCE,
                    "name match in a wildcard import",
                    name,
                )
                .unwrap_or_else(none);
        };
        if let Expr::This { .. } | Expr::Super { .. } = recv {
            let is_super = matches!(recv, Expr::Super { .. });
            let Some(owner) = self.owner_at(p, pos) else {
                return self.by_name(p, site);
            };
            let r = self.via_members(p, &owner, site, 1.0, is_super, depth);
            return if !r.targets.is_empty() || r.module.is_some() || r.ambiguous {
                r
            } else if !is_super {
                self.by_name(p, site)
            } else {
                none()
            };
        }
        let Some(v) = self.type_of(p, recv, depth + 1) else {
            return self.by_name(p, site);
        };
        let mut typed = self.via_value(p, &v, site, depth);
        let certain = matches!(&v, Val::Ext { module, ty: Some(t), .. } if concrete(module, t));
        if typed.module.is_some() && !certain && self.loose(p, recv, depth + 1) {
            return self.by_name(p, site);
        }
        let receiver_type = match &v {
            Val::Class { cref, .. } => Some(cref.def.name.clone()),
            Val::Ext {
                ty: Some(t),
                value: true,
                ..
            } => Some(last_after(t, '.').to_string()),
            _ => None,
        };
        if receiver_type.is_some() {
            typed.receiver_type = receiver_type;
        }
        typed
    }

    fn via_value(&self, p: &ParsedFile, v: &Val, site: &Site, depth: usize) -> Resolution {
        let name = site.name.as_str();
        match v {
            Val::Module { files, ext } => {
                if p.lang == "lua" {
                    for f in files {
                        let table = if self.exists(f) {
                            self.file(f).module_table.clone()
                        } else {
                            None
                        };
                        let cls = match &table {
                            None => vec![],
                            Some(t) => self.find(std::slice::from_ref(f), |d| {
                                d.kind == "class" && d.qualified == *t
                            }),
                        };
                        if cls.len() == 1 {
                            let r = self.via_members(p, &cls[0], site, 1.0, false, depth);
                            if !r.targets.is_empty() {
                                return Resolution {
                                    detail: "module member".into(),
                                    ..r
                                };
                            }
                        }
                    }
                }
                let hits = self.top_level(p, files, name, site.args.len() as i64);
                self.one(hits, TYPED_CONFIDENCE, "module member", name)
                    .unwrap_or_else(|| match ext {
                        Some(e) => self.ext(e, name, TYPED_CONFIDENCE, "module member (external)"),
                        None => none(),
                    })
            }
            Val::Ext {
                module,
                ty,
                value,
                conf,
                gives,
            } => match ty {
                None => Resolution {
                    open: !matches!(gives, Gives::Own),
                    module: Some(module.clone()),
                    detail: "external value".into(),
                    ..none()
                },
                Some(t) => self.ext(
                    module,
                    &format!("{t}.{name}"),
                    TYPED_CONFIDENCE.min(*conf),
                    if *value {
                        "external type"
                    } else {
                        "external module member"
                    },
                ),
            },
            Val::Class {
                cref,
                is_static,
                conf,
            } => {
                let r = self.via_members(p, cref, site, *conf, false, depth);
                if !r.targets.is_empty() || r.module.is_some() || r.ambiguous {
                    return r;
                }
                if *is_static && name == "new" {
                    return self.found(
                        vec![cref.clone()],
                        TYPED_CONFIDENCE.min(*conf),
                        "constructor",
                    );
                }
                none()
            }
        }
    }

    /// "overrides" edges from methods to the member they implement in declared bases, plus structural ones.
    fn overrides(&self, p: &ParsedFile) -> Vec<Override> {
        let mut out = if p.lang == "go" || p.lang == "python" {
            self.structural_overrides(p)
        } else {
            vec![]
        };
        if p.lang == "go" {
            return out;
        }
        for d in &p.defs {
            if d.kind != "method" || d.owner.is_none() {
                continue;
            }
            let owner = p
                .defs
                .iter()
                .find(|x| x.kind == "class" && Some(&x.qualified) == d.owner.as_ref());
            let cref = match owner {
                Some(o) => ClassRef {
                    file: p.file.clone(),
                    def: o.clone(),
                },
                None => self.owner_at(p, d.start).unwrap_or_else(|| ClassRef {
                    file: p.file.clone(),
                    def: d.clone(),
                }),
            };
            let traits: Vec<Option<Val>> = p
                .scopes
                .trait_impls
                .iter()
                .filter(|t| t.start <= d.start && d.end <= t.end)
                .map(|t| self.resolve_type(p, &t.trait_ref, d.start, 1))
                .collect();
            let mut bases: Vec<Option<Val>> = if owner.is_some() {
                self.bases(&cref, 0).into_iter().map(Some).collect()
            } else {
                vec![]
            };
            bases.extend(traits);
            for b in bases.into_iter().flatten() {
                let Val::Class { cref: bref, .. } = b else {
                    continue;
                };
                let want = if p.lang == "java" {
                    Want::Overridden(&d.scope.params)
                } else {
                    Want::Arity(d.scope.params.len())
                };
                let m = self.members(&bref, &d.name, want, 1);
                for h in m.hits {
                    out.push(Override {
                        from_id: symbol_id(&p.file, &d.qualified),
                        to_id: symbol_id(&h.file, &h.def.qualified),
                        line: d.range.start_line,
                        confidence: TYPED_CONFIDENCE,
                        detail: format!("overrides {}", h.def.qualified),
                    });
                }
            }
        }
        out
    }

    /// Go interfaces and Python Protocols are satisfied structurally (see the reference).
    fn structural_overrides(&self, p: &ParsedFile) -> Vec<Override> {
        let deps: Vec<String> = self
            .dependencies(&p.file)
            .iter()
            .filter(|f| lang_of(f) == Some(p.lang))
            .cloned()
            .collect();
        let types_in = |files: &[String]| -> Vec<ClassRef> {
            files
                .iter()
                .flat_map(|f| {
                    self.file(f)
                        .defs
                        .iter()
                        .filter(|d| d.kind == "class")
                        .map(|def| ClassRef {
                            file: f.clone(),
                            def: def.clone(),
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let is_iface = |c: &ClassRef| c.def.scope.cls.as_ref().is_some_and(|c| c.iface);
        let own = types_in(std::slice::from_ref(&p.file));
        let mut pairs: Vec<(ClassRef, ClassRef)> = Vec::new();
        let mut all = vec![p.file.clone()];
        all.extend(deps.iter().cloned());
        let ifaces: Vec<ClassRef> = types_in(&all).into_iter().filter(is_iface).collect();
        for t in &own {
            if !is_iface(t) {
                for i in &ifaces {
                    pairs.push((t.clone(), i.clone()));
                }
            }
        }
        for i in &own {
            if !is_iface(i) {
                continue;
            }
            for t in types_in(&deps) {
                if is_iface(&t) || self.dependencies(&t.file).contains(&p.file) {
                    continue;
                }
                pairs.push((t, i.clone()));
            }
        }
        let sets: RefCell<HashMap<String, Rc<IndexMap<String, ClassRef>>>> =
            RefCell::new(HashMap::new());
        fn method_set(
            sp: &SyntaxProject,
            lang: &str,
            t: &ClassRef,
            seen: &mut HashSet<String>,
            sets: &RefCell<HashMap<String, Rc<IndexMap<String, ClassRef>>>>,
        ) -> Rc<IndexMap<String, ClassRef>> {
            let key = symbol_id(&t.file, &t.def.qualified);
            if let Some(c) = sets.borrow().get(&key) {
                return c.clone();
            }
            let mut out: IndexMap<String, ClassRef> = IndexMap::new();
            if !seen.insert(key.clone()) {
                return Rc::new(out);
            }
            for m in sp.package_methods(t, lang) {
                if !out.contains_key(&m.def.name) {
                    out.insert(m.def.name.clone(), m);
                }
            }
            for base in sp.bases(t, 0) {
                let Val::Class { cref, .. } = base else {
                    continue;
                };
                for (n, m) in method_set(sp, lang, &cref, seen, sets).iter() {
                    if !out.contains_key(n) {
                        out.insert(n.clone(), m.clone());
                    }
                }
            }
            let out = Rc::new(out);
            sets.borrow_mut().insert(key, out.clone());
            out
        }
        let mut out = Vec::new();
        for (t, i) in pairs {
            let wanted = method_set(self, p.lang, &i, &mut HashSet::new(), &sets);
            if wanted.is_empty() {
                continue;
            }
            let have = method_set(self, p.lang, &t, &mut HashSet::new(), &sets);
            if !wanted.keys().all(|n| have.contains_key(n)) {
                continue;
            }
            if self
                .lineage(&t, 0)
                .iter()
                .any(|(c, _)| c.file == i.file && c.def.qualified == i.def.qualified)
            {
                continue;
            }
            for (n, im) in wanted.iter() {
                let m = &have[n];
                out.push(Override {
                    from_id: symbol_id(&m.file, &m.def.qualified),
                    to_id: symbol_id(&im.file, &im.def.qualified),
                    line: m.def.range.start_line,
                    confidence: DISPATCH_CONFIDENCE,
                    detail: format!(
                        "{} implements {} (method set)",
                        t.def.qualified, i.def.qualified
                    ),
                });
            }
        }
        out
    }
}

struct Members {
    hits: Vec<ClassRef>,
    level: usize,
    dispatch: bool,
    ext: Option<String>,
    /// What the member of that external base gives.
    gives: Gives,
    /// Several methods could be the one called and the arguments do not settle which.
    ambiguous: bool,
}

/// Which same-name methods members keeps.
#[derive(Clone, Copy)]
enum Want<'a> {
    /// Every one.
    Any,
    /// Those of this parameter count, when there are any.
    Arity(usize),
    /// Those a Java method with these parameters overrides.
    Overridden(&'a [Option<TypeRef>]),
    /// The one overload a Java call with these arguments selects.
    Java {
        p: &'a ParsedFile,
        args: &'a [Option<Expr>],
    },
}

/// A Java parameter type for overload selection.
enum PType {
    /// Not written or a type variable.
    Unknown,
    Prim(String),
    Ref {
        name: String,
        val: Option<Val>,
    },
}

/// What the index knows of the type of a Java argument.
enum ArgTy {
    Unknown,
    Null,
    Prim(String),
    Val(Val),
}

/// The type of a Java operator expression from the types of its operands (JLS 15.15-15.24): comparisons and logic
/// are boolean, + with a String is a String, arithmetic is the promoted type of its numeric operands.
fn java_operator(op: &str, of: &[ArgTy]) -> ArgTy {
    let string = |a: &ArgTy| matches!(a, ArgTy::Val(Val::Ext { ty: Some(t), value: true, .. }) if last_after(t, '.') == "String");
    // a numeric operand as a primitive: a wrapper unboxes
    let numeric = |a: &ArgTy| -> Option<&'static str> {
        let name = match a {
            ArgTy::Prim(p) => p.as_str(),
            ArgTy::Val(Val::Ext {
                ty: Some(t),
                value: true,
                ..
            }) => overload::unboxed(last_after(t, '.'))?,
            _ => return None,
        };
        ["byte", "short", "char", "int", "long", "float", "double"]
            .into_iter()
            .find(|p| *p == name)
    };
    let promoted = |ts: &[&'static str]| {
        ["double", "float", "long"]
            .into_iter()
            .find(|w| ts.contains(w))
            .unwrap_or("int")
    };
    match op {
        "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||" | "!" | "instanceof" => {
            ArgTy::Prim("boolean".into())
        }
        "+" if of.len() == 2 && of.iter().any(string) => {
            of.iter()
                .find(|a| string(a))
                .map_or(ArgTy::Unknown, |a| match a {
                    ArgTy::Val(v) => ArgTy::Val(v.clone()),
                    _ => ArgTy::Unknown,
                })
        }
        "<<" | ">>" | ">>>" => match of.first().and_then(numeric) {
            Some(t) => ArgTy::Prim(promoted(&[t]).into()),
            None => ArgTy::Unknown,
        },
        "+" | "-" | "*" | "/" | "%" | "~" | "&" | "|" | "^" => {
            let ts: Option<Vec<&'static str>> = of.iter().map(numeric).collect();
            match ts {
                Some(ts) if !ts.is_empty() => ArgTy::Prim(promoted(&ts).into()),
                _ => ArgTy::Unknown,
            }
        }
        _ => ArgTy::Unknown,
    }
}

/// Calls through an interface or abstract member dispatch to implementations.
fn level_dispatch(r: &ClassRef, hits: &[ClassRef]) -> bool {
    r.def.scope.cls.as_ref().is_some_and(|c| c.iface)
        || hits.iter().any(|h| h.def.scope.is_abstract)
}

/// Whether a Java method with parameters b overrides (or is overridden by) one with parameters a: the same arity and
/// at each position the same type, or a reference type against an unknown one (a type variable).
fn same_parameters(a: &[Option<TypeRef>], b: &[Option<TypeRef>]) -> bool {
    let reference = |t: &Option<TypeRef>| {
        t.as_ref()
            .is_none_or(|t| t.qualifier.is_some() || !overload::primitive(&t.name))
    };
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| match (x, y) {
            (Some(x), Some(y)) => x.name == y.name,
            _ => reference(x) && reference(y),
        })
}

fn only(hits: &[ClassRef]) -> Option<String> {
    if hits.len() == 1 {
        Some(symbol_id(&hits[0].file, &hits[0].def.qualified))
    } else {
        None
    }
}

fn expr_text(e: &Expr, at: &mut dyn FnMut(usize) -> String) -> String {
    match e {
        Expr::Name { name, pos } => format!("N({name:?},{})", at(*pos)),
        Expr::This { pos } => format!("T({})", at(*pos)),
        Expr::Super { pos } => format!("S({})", at(*pos)),
        Expr::Field { of, name, pos } => format!("F({},{name:?},{})", expr_text(of, at), at(*pos)),
        Expr::Call {
            recv,
            name,
            pos,
            args,
        } => {
            let args: Vec<String> = args
                .iter()
                .map(|a| a.as_ref().map_or(String::new(), |e| expr_text(e, at)))
                .collect();
            format!(
                "C({},{name:?},{},[{}])",
                recv.as_ref().map_or(String::new(), |r| expr_text(r, at)),
                at(*pos),
                args.join(",")
            )
        }
        Expr::New { ty, pos } => format!("W({ty:?},{})", at(*pos)),
        Expr::Typed { ty, pos } => format!("Y({ty:?},{})", at(*pos)),
        Expr::Op { op, of, pos } => {
            let of: Vec<String> = of
                .iter()
                .map(|a| a.as_ref().map_or(String::new(), |e| expr_text(e, at)))
                .collect();
            format!("O({op:?},[{}],{})", of.join(","), at(*pos))
        }
    }
}

fn slot_text(s: &Slot, at: &mut dyn FnMut(usize) -> String) -> String {
    format!(
        "({:?},{})",
        s.ty,
        s.init.as_ref().map_or(String::new(), |e| expr_text(e, at))
    )
}

/// The text interface_hash hashes, with at(offset) standing for each byte offset it holds.
fn interface_text(p: &ParsedFile, at: &mut dyn FnMut(usize) -> String) -> String {
    let mut out = format!("{}|{:?}|{:?}\n", p.lang, p.module_table, p.package);
    for d in &p.defs {
        let sc = &d.scope;
        let cls = sc.cls.as_ref().map(|c| {
            let fields: Vec<String> = c
                .fields
                .iter()
                .map(|(k, v)| {
                    let slots: Vec<String> = v.iter().map(|s| slot_text(s, at)).collect();
                    format!("{k:?}:[{}]", slots.join(","))
                })
                .collect();
            format!("{:?},{},{{{}}}", c.bases, c.iface, fields.join(","))
        });
        // returned expressions type a call only where no return type is declared
        let returns: Vec<String> = match sc.returns {
            None => sc.return_exprs.iter().map(|e| expr_text(e, at)).collect(),
            Some(_) => vec![],
        };
        // the line a structural override (Go, Python) takes from a definition in another file
        let line = if matches!(p.lang, "go" | "python") {
            d.range.start_line
        } else {
            0
        };
        out.push_str(&format!(
            "D {:?},{:?},{},{},{},{},{},{},{:?},{:?},{:?},{:?},{},{:?},{},{},{:?},[{}]\n",
            d.qualified,
            d.name,
            d.kind,
            line,
            at(d.start),
            at(d.start + 1),
            at(d.end),
            d.exported,
            d.signature,
            d.owner,
            d.decorators,
            (&sc.returns, &sc.results),
            sc.is_abstract,
            sc.params,
            sc.variadic,
            sc.local,
            cls,
            returns.join(",")
        ));
    }
    for f in &p.fields {
        out.push_str(&format!(
            "F {:?},{:?},{:?},{},{:?},{:?}\n",
            f.qualified, f.name, f.owner, f.exported, f.signature, f.decorators
        ));
    }
    for i in &p.imports {
        out.push_str(&format!(
            "I {:?},{:?},{:?},{:?},{}\n",
            i.specifier, i.files, i.ext, i.bindings, i.star
        ));
    }
    for l in &p.scopes.locals {
        out.push_str(&format!(
            "L {:?},{},{},{},{:?},{},{:?},{},{},{}\n",
            l.name,
            at(l.pos),
            at(l.start),
            at(l.end),
            l.ty,
            l.init.as_ref().map_or(String::new(), |e| expr_text(e, at)),
            l.part.as_ref().map(|(e, k)| (expr_text(e, at), k)),
            l.loose,
            l.again.as_ref().map_or(String::new(), |e| expr_text(e, at)),
            l.global
        ));
    }
    for t in &p.scopes.local_types {
        out.push_str(&format!("Y {:?},{},{}\n", t.name, at(t.start), at(t.end)));
    }
    for t in &p.scopes.trait_impls {
        out.push_str(&format!(
            "T {:?},{:?},{},{}\n",
            t.ty,
            t.trait_ref,
            at(t.start),
            at(t.end)
        ));
    }
    out
}

fn enclosing(p: &ParsedFile, pos: usize) -> Option<&Rc<Def>> {
    let mut best: Option<&Rc<Def>> = None;
    for d in &p.defs {
        if d.start <= pos && pos < d.end && best.is_none_or(|b| d.end - d.start <= b.end - b.start)
        {
            best = Some(d);
        }
    }
    best
}

/// Python decorators (on the enclosing decorated_definition), Java and Kotlin annotations (in the modifiers), C# attributes,
/// Rust outer attributes (sibling attribute_items before a function).
fn decorators(node: Node) -> Vec<Decorator> {
    if node.kind() == "function_item" {
        let mut out = Vec::new();
        let mut prev = node.prev_named_sibling();
        while let Some(p) = prev {
            if is_comment(p.kind()) {
            } else if let Some(d) = rust_attribute(p) {
                out.insert(0, d);
            } else if p.kind() != "attribute_item" {
                break;
            }
            prev = p.prev_named_sibling();
        }
        return out;
    }
    let holders: Vec<Node> = match node.parent() {
        Some(p) if p.kind() == "decorated_definition" => vec![p],
        _ => node
            .named_children()
            .into_iter()
            .filter(|c| c.kind() == "modifiers" || c.kind() == "attribute_list")
            .collect(),
    };
    holders
        .into_iter()
        .flat_map(|h| h.named_children().into_iter().filter_map(decorator_of))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::load_rules_config;
    use crate::lang::catalog::compile_catalog;
    use crate::tmpdir::TmpDir;
    use skim_core::model::from_js;
    use std::path::Path;

    fn ref_js(r: &RefFact) -> js::Value {
        let mut o = js::Object::new();
        o.insert("fromId".into(), js::Value::String(r.from_id.clone()));
        o.insert("toId".into(), js::Value::String(r.to_id.clone()));
        o.insert("kind".into(), js::Value::String(r.kind.clone()));
        o.insert("range".into(), r.range.to_js());
        o.insert("provenance".into(), r.provenance.to_js());
        js::Value::Object(o)
    }

    fn site_js(s: &LspSite) -> String {
        let rep = s
            .replaces
            .iter()
            .map(|(t, k)| {
                format!(
                    r#"{{"toId":{},"kind":{}}}"#,
                    js::Value::String(t.clone()).to_json(),
                    js::Value::String(k.clone()).to_json()
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{"file":{},"fromId":{},"line":{},"nameLine":{},"nameCol":{},"replaces":[{rep}]}}"#,
            js::Value::String(s.file.clone()).to_json(),
            js::Value::String(s.from_id.clone()).to_json(),
            s.line,
            s.name_line,
            s.name_col
        )
    }

    fn list(v: Option<&js::Value>) -> Vec<js::Value> {
        v.and_then(|x| x.as_array())
            .map(<[js::Value]>::to_vec)
            .unwrap_or_default()
    }

    /// (kind, target, operation) of every effect SyntaxProject extracts from one Kotlin file.
    fn kotlin_effects(src: &str) -> Vec<(String, String, String)> {
        let tmp = TmpDir::new("kt-effects");
        std::fs::write(tmp.join("A.kt"), src).unwrap();
        let root = tmp.to_path_buf();
        let sp = SyntaxProject::new(
            "",
            &["A.kt".to_string()],
            Box::new(move |f| root.join(f)),
            Rc::new(compile_catalog(&load_rules_config(&tmp).unwrap())),
        );
        sp.facts("A.kt")
            .effects
            .iter()
            .map(|e| (e.kind.clone(), e.target.clone(), e.operation.clone()))
            .collect()
    }

    #[test]
    fn kotlin_sql_effects_follow_the_text_reaching_the_call() {
        let src = r#"import java.sql.Connection
class R(private val conn: Connection) {
    fun a(id: Int) { conn.createStatement().executeQuery("SELECT 1 FROM orders WHERE u = " + id) }
    fun b(n: String) { conn.createStatement().executeQuery("SELECT 1 FROM users WHERE n = '$n'") }
    fun c(n: String) { conn.createStatement().executeQuery("DELETE FROM t WHERE n = '$n'") }
    fun d(n: String) { conn.createStatement().executeQuery(n) }
    fun e(n: String) { conn.createStatement().executeQuery("SELECT * FROM u WHERE n = $n") }
    fun f() { conn.createStatement().executeQuery("SELECT * FROM v LIMIT " + this.limit) }
    fun g() { conn.createStatement().executeQuery("UPDATE w SET x = 1") }
}
"#;
        let eff = |k: &str, t: &str, o: &str| (k.to_string(), t.to_string(), o.to_string());
        assert_eq!(
            kotlin_effects(src),
            vec![
                // "..." + id: the static prefix classifies, the operand is a hole
                eff("db-read", "orders", "select"),
                // $n in an ordinary string is an interpolation hole
                eff("db-read", "users", "select"),
                // \$n is literal text, so the statement is static
                eff("db-write", "t", "delete"),
                // a bare variable has no static text
                eff("db-write", "?", "dynamic"),
                // an unquoted hole and a member operand classify like Java's "..." + name
                eff("db-read", "u", "select"),
                eff("db-read", "v", "select"),
                // a static statement is classified too: the old grammar's argument list hid every Kotlin argument
                eff("db-write", "w", "update"),
            ]
        );
    }

    #[test]
    fn syntax_facts_match_reference() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let fixture = js::parse_json(include_str!("../../tests/fixtures/syntax.json")).unwrap();
        let mut failures: Vec<String> = Vec::new();
        let mut checked = 0;
        for proj in fixture.as_array().unwrap() {
            let proj = proj.as_object().unwrap();
            let dir = repo.join(proj.get("dir").unwrap().as_str().unwrap());
            let files: Vec<String> = list(proj.get("files"))
                .iter()
                .map(|f| f.as_str().unwrap().to_string())
                .collect();
            let catalog = compile_catalog(&load_rules_config(&dir).unwrap());
            let root = dir.clone();
            let sp = SyntaxProject::new(
                "",
                &files,
                Box::new(move |f| root.join(f)),
                Rc::new(catalog),
            );
            for per in list(proj.get("per")) {
                let per = per.as_object().unwrap();
                let file = per.get("file").unwrap().as_str().unwrap();
                let want = per.get("facts").unwrap().as_object().unwrap();
                let got = sp.facts(file);
                checked += 1;
                let mut cmp = |what: &str, g: Vec<String>, w: Vec<String>| {
                    if g != w {
                        let gs: HashSet<&String> = g.iter().collect();
                        let ws: HashSet<&String> = w.iter().collect();
                        let missing: Vec<&String> =
                            w.iter().filter(|x| !gs.contains(x)).take(4).collect();
                        let extra: Vec<&String> =
                            g.iter().filter(|x| !ws.contains(x)).take(4).collect();
                        failures.push(format!("{} {file} {what}: want {} got {}\n  missing {missing:?}\n  extra {extra:?}", proj.get("dir").unwrap().as_str().unwrap(), w.len(), g.len()));
                    }
                };
                cmp(
                    "symbols",
                    got.symbols.iter().map(|s| s.to_js().to_json()).collect(),
                    list(want.get("symbols"))
                        .iter()
                        .map(|s| from_js::symbol(s).to_js().to_json())
                        .collect(),
                );
                cmp(
                    "edges",
                    got.edges.iter().map(|s| s.to_js().to_json()).collect(),
                    list(want.get("edges"))
                        .iter()
                        .map(|s| from_js::edge(s).to_js().to_json())
                        .collect(),
                );
                cmp(
                    "effects",
                    got.effects.iter().map(|s| s.to_js().to_json()).collect(),
                    list(want.get("effects"))
                        .iter()
                        .map(|s| from_js::effect(s).to_js().to_json())
                        .collect(),
                );
                cmp(
                    "entryPoints",
                    got.entry_points
                        .iter()
                        .map(|s| s.to_js().to_json())
                        .collect(),
                    list(want.get("entryPoints"))
                        .iter()
                        .map(|s| from_js::entry_point(s).to_js().to_json())
                        .collect(),
                );
                cmp(
                    "refs",
                    got.refs.iter().map(|s| ref_js(s).to_json()).collect(),
                    list(want.get("refs")).iter().map(|s| s.to_json()).collect(),
                );
                cmp(
                    "lspSites",
                    got.lsp_sites.iter().map(site_js).collect(),
                    list(want.get("lspSites"))
                        .iter()
                        .map(|s| s.to_json())
                        .collect(),
                );
                cmp(
                    "deps",
                    sp.dependencies(file).iter().cloned().collect(),
                    list(per.get("deps"))
                        .iter()
                        .map(|s| s.as_str().unwrap().to_string())
                        .collect(),
                );
                cmp(
                    "imported",
                    sp.imported_files(file),
                    list(per.get("imported"))
                        .iter()
                        .map(|s| s.as_str().unwrap().to_string())
                        .collect(),
                );
            }
        }
        assert_eq!(checked, 115);
        assert!(
            failures.is_empty(),
            "{} mismatches:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    fn run_captured(projects: &[js::Value], blobs: Option<&js::Object>) -> (usize, Vec<String>) {
        let mut failures = Vec::new();
        let mut checked = 0;
        for (i, proj) in projects.iter().enumerate() {
            let proj = proj.as_object().unwrap();
            let tmp = TmpDir::new(&format!("syntax-cap-{i}"));
            for (f, t) in proj.get("texts").unwrap().as_object().unwrap().iter() {
                let text = match blobs {
                    Some(b) => b.get(t.as_str().unwrap()).unwrap().as_str().unwrap(),
                    None => t.as_str().unwrap(),
                };
                let p = tmp.join(f);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(p, text).unwrap();
            }
            let rules = match proj.get("rules").and_then(|r| r.as_str()) {
                Some(r) => {
                    std::fs::write(tmp.join(".skim-rules.yaml"), r).unwrap();
                    load_rules_config(&tmp).unwrap()
                }
                None => load_rules_config(&tmp.join("nonexistent")).unwrap(),
            };
            let catalog = compile_catalog(&rules);
            let files: Vec<String> = list(proj.get("files"))
                .iter()
                .map(|f| f.as_str().unwrap().to_string())
                .collect();
            let prefix = proj.get("prefix").unwrap().as_str().unwrap().to_string();
            let root = tmp.to_path_buf();
            let sp = SyntaxProject::new(
                &prefix,
                &files,
                Box::new(move |f| root.join(f)),
                Rc::new(catalog),
            );
            for per in list(proj.get("per")) {
                let per = per.as_object().unwrap();
                let file = per.get("file").unwrap().as_str().unwrap();
                checked += 1;
                compare(&format!("#{i}"), file, &sp, per, &mut failures);
            }
        }
        (checked, failures)
    }

    fn compare(
        label: &str,
        file: &str,
        sp: &SyntaxProject,
        per: &js::Object,
        failures: &mut Vec<String>,
    ) {
        let want = per.get("facts").unwrap().as_object().unwrap();
        let got = sp.facts(file);
        let mut cmp = |what: &str, g: Vec<String>, w: Vec<String>| {
            if g != w {
                let gs: HashSet<&String> = g.iter().collect();
                let ws: HashSet<&String> = w.iter().collect();
                let missing: Vec<&String> = w.iter().filter(|x| !gs.contains(x)).take(4).collect();
                let extra: Vec<&String> = g.iter().filter(|x| !ws.contains(x)).take(4).collect();
                failures.push(format!("{label} {file} {what}: want {} got {}\n  missing {missing:?}\n  extra {extra:?}", w.len(), g.len()));
            }
        };
        cmp(
            "symbols",
            got.symbols.iter().map(|s| s.to_js().to_json()).collect(),
            list(want.get("symbols"))
                .iter()
                .map(|s| from_js::symbol(s).to_js().to_json())
                .collect(),
        );
        cmp(
            "edges",
            got.edges.iter().map(|s| s.to_js().to_json()).collect(),
            list(want.get("edges"))
                .iter()
                .map(|s| from_js::edge(s).to_js().to_json())
                .collect(),
        );
        cmp(
            "effects",
            got.effects.iter().map(|s| s.to_js().to_json()).collect(),
            list(want.get("effects"))
                .iter()
                .map(|s| from_js::effect(s).to_js().to_json())
                .collect(),
        );
        cmp(
            "entryPoints",
            got.entry_points
                .iter()
                .map(|s| s.to_js().to_json())
                .collect(),
            list(want.get("entryPoints"))
                .iter()
                .map(|s| from_js::entry_point(s).to_js().to_json())
                .collect(),
        );
        cmp(
            "refs",
            got.refs.iter().map(|s| ref_js(s).to_json()).collect(),
            list(want.get("refs")).iter().map(|s| s.to_json()).collect(),
        );
        cmp(
            "lspSites",
            got.lsp_sites.iter().map(site_js).collect(),
            list(want.get("lspSites"))
                .iter()
                .map(|s| s.to_json())
                .collect(),
        );
        cmp(
            "deps",
            sp.dependencies(file).iter().cloned().collect(),
            list(per.get("deps"))
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect(),
        );
        cmp(
            "imported",
            sp.imported_files(file),
            list(per.get("imported"))
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect(),
        );
    }

    /// Every SyntaxProject the reference test suite built, with the facts it produced.
    #[test]
    fn syntax_facts_match_reference_suite() {
        let fixture =
            js::parse_json(include_str!("../../tests/fixtures/syntax-suite.json")).unwrap();
        let o = fixture.as_object().unwrap();
        let (checked, failures) = run_captured(
            o.get("projects").unwrap().as_array().unwrap(),
            o.get("blobs").unwrap().as_object(),
        );
        assert!(checked > 500, "{checked}");
        assert!(
            failures.is_empty(),
            "{} mismatches:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }
}
