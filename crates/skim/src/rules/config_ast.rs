//! Static facts of tool config files (src/rules/config-ast.ts): entries and packages jest, vitest, vite, webpack, rollup,
//! playwright, babel, postcss, eslint, prettier, tsconfig, Nx and similar configs name, read from their syntax alone.

use std::collections::{BTreeSet, HashMap, HashSet};

use tsrs_ast::{self as ast, Kind, Node, NodeFlags, SourceFileParseOptions};
use tsrs_core::{P, ScriptKind, tspath};

use crate::extract::util::children;
use crate::npath;
use skim_core::js::{self, Value};

pub fn is_config_file(file: &str) -> bool {
    skim_core::re!(r"(^|\/)([^/]+\.config(\.[\w-]+)*\.([cm]?[jt]s|json)|\.[\w-]+rc(\.(json|ya?ml|[cm]?[jt]s))?|[jt]sconfig(\.[\w-]+)*\.json|project\.json|nx\.json|vitest\.workspace\.[cm]?[jt]s)$").test(file)
}

#[derive(Debug, Default, Clone)]
pub struct ConfigFacts {
    /// Workspace files the config names as entries or setup files.
    pub entries: Vec<String>,
    /// Packages the config names: imports, requires, plugin and preset names with the tool's shorthands expanded.
    pub packages: Vec<String>,
}

const ENTRY_KEYS: &[&str] = &[
    "setupFiles",
    "setupFilesAfterEnv",
    "globalSetup",
    "globalTeardown",
    "preset",
    "testEnvironment",
    "entry",
    "input",
];
const EXTENSIONS: &[&str] = &[
    ".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs", ".json",
];
const RC_TOOLS: &[&str] = &[
    "eslint",
    "prettier",
    "babel",
    "stylelint",
    "lintstaged",
    "mocha",
    "swc",
    "postcss",
    "jest",
];

fn shorthands(tool: &str) -> &'static [&'static str] {
    match tool {
        "eslint" => &["eslint-plugin", "eslint-config"],
        "prettier" => &["prettier-plugin"],
        "babel" => &["babel-preset", "babel-plugin"],
        "postcss" => &["postcss"],
        "rollup" => &["rollup-plugin"],
        "vite" | "vitest" => &["vite-plugin"],
        "jest" => &["jest-environment", "jest-runner"],
        "stylelint" => &["stylelint-config", "stylelint-plugin"],
        _ => &[],
    }
}

fn tool_of(file: &str) -> String {
    let base = npath::basename(file);
    let base = base.strip_prefix('.').unwrap_or(&base);
    let first = base.split('.').next().unwrap_or("");
    skim_core::re!(r"rc$").replace_first(first, "")
}

fn package_name(spec: &str) -> String {
    spec.split('/')
        .take(if spec.starts_with('@') { 2 } else { 1 })
        .collect::<Vec<_>>()
        .join("/")
}

/// Packages a string may name in a tool's config: the package itself, its shorthand expansions, and a webpack loader.
fn packages_of(text: &str, tool: &str) -> Vec<String> {
    let bare = skim_core::re!(
        r"^(@[a-z0-9][\w.-]*\/)?[a-z0-9][\w.-]*(\/[\w.@/-]*)?$|^@[a-z0-9][\w.-]*$",
        "i"
    );
    let mut out = Vec::new();
    for seg in text.split(':') {
        if !bare.test(seg) {
            continue;
        }
        let name = package_name(seg);
        out.push(name.clone());
        let scoped = name.starts_with('@');
        if tool == "webpack" && !scoped {
            out.push(format!("{name}-loader"));
        }
        if tool == "babel" && name.starts_with("@babel/") {
            out.push(format!("@babel/preset-{}", &name[7..]));
            out.push(format!("@babel/plugin-{}", &name[7..]));
        }
        if tool == "rollup" && !scoped {
            out.push(format!("@rollup/plugin-{name}"));
        }
        if (tool == "vite" || tool == "vitest") && !scoped {
            out.push(format!("@vitejs/plugin-{name}"));
        }
        for prefix in shorthands(tool) {
            if !scoped {
                out.push(format!("{prefix}-{name}"));
            } else {
                let mut it = name.split('/');
                let scope = it.next().unwrap_or("");
                let rest = it.next();
                out.push(format!("{scope}/{prefix}"));
                if let Some(r) = rest {
                    out.push(format!("{scope}/{prefix}-{r}"));
                }
            }
        }
    }
    out
}

fn parse(file: &str, text: &str) -> Option<(P<tsrs_ast::SourceFile>, tsrs_core::arena::Region)> {
    let base = npath::basename(file);
    let ext = if skim_core::re!(r"^\.[\w-]+rc$").test(&base) {
        String::new()
    } else {
        npath::extname(file)
    };
    if ext.is_empty() && !RC_TOOLS.contains(&tool_of(file).as_str()) {
        return None;
    }
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let (source, kind) = if skim_core::re!(r"^\.[cm]?[jt]s$").test(&ext) {
        (
            text.to_string(),
            if skim_core::re!(r"^\.[cm]?ts$").test(&ext) {
                ScriptKind::TS
            } else {
                ScriptKind::JS
            },
        )
    } else if ext == ".json" || (ext.is_empty() && skim_core::re!(r"^\s*[{[]").test(text)) {
        (text.to_string(), ScriptKind::JSON)
    } else if ext == ".yaml" || ext == ".yml" || ext.is_empty() {
        // a YAML document parses to a JSON text, as the reference stringifies it (undefined becomes null)
        match skim_core::yaml::parse(text) {
            Ok(v) => (v.try_to_json().ok()?, ScriptKind::JSON),
            Err(_) => return None,
        }
    } else {
        return None;
    };
    let _scratch = region.enter_scratch();
    // the parser wants an absolute name; the workspace path is relative to the root
    let abs = format!("/{file}");
    let opts = SourceFileParseOptions {
        file_name: abs.clone(),
        path: tspath::Path::new(&abs),
        ..Default::default()
    };
    let sf = tsrs_parser::parse_source_file(opts, &source, kind);
    drop(_scratch);
    Some((sf, region))
}

/// A JSON text with comments and trailing commas (a tsconfig.json) as a value; None when its root is not a value the
/// converter knows.
pub fn parse_jsonc(file: &str, text: &str) -> Option<Value> {
    fn convert(n: P<Node>) -> Option<Value> {
        match n.kind() {
            Kind::TrueKeyword => Some(Value::Bool(true)),
            Kind::FalseKeyword => Some(Value::Bool(false)),
            Kind::NullKeyword => Some(Value::Null),
            Kind::StringLiteral => Some(Value::String(n.text().to_string())),
            Kind::NumericLiteral => Some(Value::Number(tsrs_core::jsnum::from_string(n.text()).0)),
            Kind::PrefixUnaryExpression => {
                let p = n.as_prefix_unary_expression();
                (p.operator == Kind::MinusToken && p.operand.kind() == Kind::NumericLiteral)
                    .then(|| Value::Number(-tsrs_core::jsnum::from_string(p.operand.text()).0))
            }
            Kind::ArrayLiteralExpression => Some(Value::Array(
                n.elements().iter().filter_map(|e| convert(*e)).collect(),
            )),
            Kind::ObjectLiteralExpression => {
                let mut o = js::Object::new();
                for p in n.properties() {
                    if p.kind() != Kind::PropertyAssignment {
                        continue;
                    }
                    if let (Some(k), Some(v)) = (
                        property_name(p.name().expect("name")),
                        convert(p.initializer().expect("initializer")),
                    ) {
                        o.insert(k, v);
                    }
                }
                Some(Value::Object(o))
            }
            _ => None,
        }
    }
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let scratch = region.enter_scratch();
    // the parser wants an absolute name; the workspace path is relative to the root
    let abs = if file.starts_with('/') {
        file.to_string()
    } else {
        format!("/{file}")
    };
    let opts = SourceFileParseOptions {
        file_name: abs.clone(),
        path: tspath::Path::new(&abs),
        ..Default::default()
    };
    let sf = tsrs_parser::parse_source_file(opts, text, ScriptKind::JSON);
    drop(scratch);
    let root = sf
        .as_node()
        .statements()
        .first()
        .and_then(|s| crate::extract::util::expression(*s))?;
    convert(root)
}

/// Parentheses, casts, satisfies and !: the value is the one of the expression inside.
pub(crate) fn is_wrapper(k: Kind) -> bool {
    matches!(
        k,
        Kind::ParenthesizedExpression
            | Kind::AsExpression
            | Kind::TypeAssertionExpression
            | Kind::SatisfiesExpression
            | Kind::NonNullExpression
    )
}

pub(crate) fn unwrap(e: P<Node>) -> P<Node> {
    let mut x = e;
    while is_wrapper(x.kind()) {
        x = crate::extract::util::expression(x).expect("wrapper expression");
    }
    x
}

/// Whether an expression is assigned to, in any form (=, ++, destructuring, for-of), through wrappers at any level: the
/// compiler's own test stops at a cast.
pub(crate) fn is_assigned(n: P<Node>) -> bool {
    let mut x = n;
    while let Some(p) = x.parent() {
        if ast::is_assignment_target(x) {
            return true;
        }
        let through = match p.kind() {
            Kind::PropertyAssignment => p.name() != Some(x),
            Kind::ShorthandPropertyAssignment => p.name() == Some(x),
            Kind::ArrayLiteralExpression
            | Kind::ObjectLiteralExpression
            | Kind::SpreadElement
            | Kind::SpreadAssignment => true,
            k => is_wrapper(k),
        };
        if !through {
            return false;
        }
        x = p;
    }
    false
}

pub(crate) fn property_name(n: P<Node>) -> Option<String> {
    (n.kind() == Kind::Identifier || ast::is_string_literal_like(n)).then(|| n.text().to_string())
}

/// The directory of the config itself: __dirname, import.meta.dirname, import.meta.url (in new URL(p, import.meta.url)).
fn is_here(e: P<Node>) -> bool {
    let x = unwrap(e);
    if x.kind() == Kind::Identifier {
        return x.text() == "__dirname";
    }
    if x.kind() != Kind::PropertyAccessExpression {
        return false;
    }
    let pa = x.as_property_access_expression();
    pa.expression.kind() == Kind::MetaProperty
        && matches!(pa.name.text(), "dirname" | "dir" | "url")
}

/// The file itself: __filename, import.meta.path, import.meta.filename, fileURLToPath(import.meta.url).
fn is_this_file(e: P<Node>) -> bool {
    let x = unwrap(e);
    match x.kind() {
        Kind::Identifier => x.text() == "__filename",
        Kind::PropertyAccessExpression => {
            let pa = x.as_property_access_expression();
            pa.expression.kind() == Kind::MetaProperty
                && matches!(pa.name.text(), "path" | "filename")
        }
        Kind::CallExpression => {
            let callee = unwrap(crate::extract::util::expression(x).expect("callee"));
            let args = x.arguments();
            callee.kind() == Kind::Identifier
                && callee.text() == "fileURLToPath"
                && args.len() == 1
                && unwrap(args[0]).kind() == Kind::PropertyAccessExpression
                && is_here(args[0])
                && unwrap(args[0]).as_property_access_expression().name.text() == "url"
        }
        _ => false,
    }
}

fn join_all(parts: &[&str]) -> String {
    npath::join(parts)
}

/// The paths (relative to the config's directory, "<rootDir>/..." for Jest) an expression may hold: literals, arrays
/// and object values, path.resolve/join with __dirname, require.resolve, new URL(p, import.meta.url), const bindings.
fn paths_of(e: P<Node>, consts: &HashMap<String, P<Node>>, depth: usize) -> Vec<String> {
    if depth > 8 {
        return Vec::new();
    }
    let x = unwrap(e);
    let rec = |y: P<Node>| paths_of(y, consts, depth + 1);
    if ast::is_string_literal_like(x) {
        return vec![x.text().to_string()];
    }
    if is_here(x) {
        return vec![".".into()];
    }
    match x.kind() {
        Kind::Identifier => consts.get(x.text()).map_or_else(Vec::new, |c| rec(*c)),
        Kind::ArrayLiteralExpression => x
            .elements()
            .iter()
            .flat_map(|el| {
                if el.kind() == Kind::SpreadElement {
                    Vec::new()
                } else {
                    rec(*el)
                }
            })
            .collect(),
        Kind::ObjectLiteralExpression => x
            .properties()
            .iter()
            .flat_map(|p| match p.kind() {
                Kind::PropertyAssignment => rec(p.initializer().expect("initializer")),
                Kind::ShorthandPropertyAssignment => rec(p.name().expect("name")),
                _ => Vec::new(),
            })
            .collect(),
        Kind::ConditionalExpression => {
            let c = x.as_conditional_expression();
            let mut v = rec(c.when_true);
            v.extend(rec(c.when_false));
            v
        }
        Kind::TemplateExpression => {
            let t = x.as_template_expression();
            let spans = t.template_spans.nodes();
            if t.head.text().is_empty()
                && spans.len() == 1
                && is_here(spans[0].as_template_span().expression)
            {
                vec![join_all(&[".", spans[0].as_template_span().literal.text()])]
            } else {
                Vec::new()
            }
        }
        Kind::BinaryExpression
            if x.as_binary_expression().operator_token.kind() == Kind::PlusToken =>
        {
            let b = x.as_binary_expression();
            let (l, r) = (rec(b.left()), rec(b.right()));
            if l.len() == 1 && r.len() == 1 {
                vec![format!("{}{}", l[0], r[0])]
            } else {
                Vec::new()
            }
        }
        Kind::CallExpression | Kind::NewExpression => {
            let callee = unwrap(crate::extract::util::expression(x).expect("callee"));
            let name = match callee.kind() {
                Kind::Identifier => callee.text().to_string(),
                Kind::PropertyAccessExpression => callee
                    .as_property_access_expression()
                    .name
                    .text()
                    .to_string(),
                _ => String::new(),
            };
            let args = x.arguments();
            if name == "resolve" || name == "join" {
                if callee.kind() == Kind::PropertyAccessExpression {
                    let obj = callee.as_property_access_expression().expression;
                    if obj.kind() == Kind::Identifier && obj.text() == "require" {
                        return args.first().map_or_else(Vec::new, |a| rec(*a));
                    }
                }
                let parts: Vec<Vec<String>> = args.iter().map(|a| rec(*a)).collect();
                return if parts.iter().all(|p| p.len() == 1) {
                    let refs: Vec<&str> = parts.iter().map(|p| p[0].as_str()).collect();
                    vec![join_all(&refs)]
                } else {
                    Vec::new()
                };
            }
            if name == "dirname" && args.len() == 1 && is_this_file(args[0]) {
                return vec![".".into()];
            }
            if name == "URL" && args.len() == 2 && is_here(args[1]) {
                return rec(args[0]);
            }
            if name == "fileURLToPath" && !args.is_empty() {
                return rec(args[0]);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// A config-relative path as a known workspace file: as written, with an extension, as a directory index or Jest preset.
fn file_at(dir: &str, root_dir: &str, p: &str, known: &HashSet<String>) -> Option<String> {
    if p.starts_with('/') {
        return None;
    }
    let full = npath::normalize(&if let Some(rest) = p.strip_prefix("<rootDir>") {
        join_all(&[root_dir, rest])
    } else {
        join_all(&[dir, p])
    });
    if full.starts_with("..") {
        return None;
    }
    let base = if full == "." { String::new() } else { full };
    let mut stems = vec![base.clone()];
    stems.extend(EXTENSIONS.iter().map(|e| format!("{base}{e}")));
    for n in ["index", "jest-preset"] {
        stems.extend(
            EXTENSIONS
                .iter()
                .map(|e| format!("{}{e}", join_all(&[&base, n]))),
        );
    }
    stems.into_iter().find(|f| known.contains(f))
}

struct Visitor<'a> {
    tool: &'a str,
    dir: &'a str,
    consts: &'a HashMap<String, P<Node>>,
    packages: BTreeSet<String>,
    entry_values: Vec<P<Node>>,
    root_dir: String,
}

impl Visitor<'_> {
    fn visit(&mut self, n: P<Node>, key: Option<&str>) {
        if ast::is_string_literal_like(n) {
            self.packages.extend(packages_of(n.text(), self.tool));
            return;
        }
        if matches!(
            n.kind(),
            Kind::PropertyAssignment | Kind::ShorthandPropertyAssignment
        ) {
            let name = property_name(n.name().expect("name"));
            if key == Some("plugins")
                && let Some(nm) = &name
            {
                self.packages.extend(packages_of(nm, self.tool));
            }
            let is_pa = n.kind() == Kind::PropertyAssignment;
            let value = if is_pa {
                n.initializer().expect("initializer")
            } else {
                n.name().expect("name")
            };
            if let Some(nm) = &name {
                if ENTRY_KEYS.contains(&nm.as_str()) {
                    self.entry_values.push(value);
                }
                if nm == "rootDir" {
                    let r = paths_of(value, self.consts, 0);
                    if r.len() == 1 {
                        let joined = npath::normalize(&join_all(&[self.dir, &r[0]]));
                        self.root_dir = if joined == "." { String::new() } else { joined };
                    }
                }
            }
            if is_pa {
                self.visit(value, name.as_deref());
            }
            return;
        }
        let pass = if n.kind() == Kind::ObjectLiteralExpression {
            key
        } else {
            None
        };
        for c in children(n) {
            self.visit(c, pass);
        }
    }
}

/// The top-level const and let bindings of a file with their initializers.
fn top_consts(root: P<Node>) -> HashMap<String, P<Node>> {
    let mut consts: HashMap<String, P<Node>> = HashMap::new();
    for s in root.statements() {
        if s.kind() != Kind::VariableStatement {
            continue;
        }
        for decl in s
            .as_variable_statement()
            .declaration_list
            .as_variable_declaration_list()
            .declarations
            .nodes()
        {
            let name = decl.name().expect("name");
            if name.kind() == Kind::Identifier
                && let Some(init) = crate::extract::util::initializer(*decl)
            {
                consts.insert(name.text().to_string(), init);
            }
        }
    }
    consts
}

/// The top-level const bindings whose name nothing else in the file declares: an identifier elsewhere may be a
/// shadowing parameter or local, so only these name a known initializer.
fn unique_consts(root: P<Node>, declared: &HashMap<String, usize>) -> HashMap<String, P<Node>> {
    let mut consts = HashMap::new();
    for s in root.statements() {
        if s.kind() != Kind::VariableStatement {
            continue;
        }
        let list = s.as_variable_statement().declaration_list;
        if !ast::get_combined_node_flags(list).intersects(NodeFlags::Const) {
            continue;
        }
        for decl in list.as_variable_declaration_list().declarations.nodes() {
            let name = decl.name().expect("name");
            if name.kind() == Kind::Identifier
                && declared.get(name.text()) == Some(&1)
                && let Some(init) = crate::extract::util::initializer(*decl)
            {
                consts.insert(name.text().to_string(), init);
            }
        }
    }
    consts
}

/// Entries and packages of one config file; None when it does not parse.
pub fn config_facts(file: &str, text: &str, known: &HashSet<String>) -> Option<ConfigFacts> {
    let (sf, _region) = parse(file, text)?;
    let tool = tool_of(file);
    let d = npath::dirname(file);
    let dir = if d == "." { String::new() } else { d };
    let root = sf.as_node();
    let consts = top_consts(root);
    let mut v = Visitor {
        tool: &tool,
        dir: &dir,
        consts: &consts,
        packages: BTreeSet::new(),
        entry_values: Vec::new(),
        root_dir: dir.clone(),
    };
    v.visit(root, None);
    let mut entries = BTreeSet::new();
    for value in &v.entry_values {
        for p in paths_of(*value, &consts, 0) {
            if let Some(f) = file_at(&dir, &v.root_dir, &p, known)
                && f != file
            {
                entries.insert(f);
            }
        }
    }
    let mut entries: Vec<String> = entries.into_iter().collect();
    let mut packages: Vec<String> = v.packages.into_iter().collect();
    js::sort_strings(&mut entries);
    js::sort_strings(&mut packages);
    Some(ConfigFacts { entries, packages })
}

/// What a script statically hands to a bundler or a worker.
#[derive(Debug, Default, Clone)]
pub struct BuildFacts {
    /// Workspace files a recognised bundler call names as entry points, whatever its options.
    pub built: Vec<String>,
    /// The built files whose every reachable import the call inlines into the bundle.
    pub bundled: Vec<String>,
    /// Workspace files a Worker is constructed from.
    pub workers: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Bundler {
    Bun,
    Esbuild,
}

/// The local names a file binds to the esbuild package, each only when exactly one declaration owns the name.
#[derive(Default)]
struct EsbuildBindings {
    /// Namespace or default locals (import * as esbuild, const esbuild = require("esbuild")).
    namespaces: HashSet<String>,
    /// Locals of build and buildSync.
    builds: HashSet<String>,
}

/// How many times each name is bound in a file: its declarations (imports, variables, parameters, functions, classes,
/// destructured names) and the assignments to it. A name bound more than once may be shadowed or hold another value,
/// so it identifies nothing.
pub(crate) fn declared_names(root: P<Node>) -> HashMap<String, usize> {
    let mut out: HashMap<String, usize> = HashMap::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if matches!(
            n.kind(),
            Kind::VariableDeclaration
                | Kind::Parameter
                | Kind::FunctionDeclaration
                | Kind::FunctionExpression
                | Kind::ClassDeclaration
                | Kind::ClassExpression
                | Kind::EnumDeclaration
                | Kind::ModuleDeclaration
                | Kind::BindingElement
                | Kind::ImportSpecifier
                | Kind::ImportClause
                | Kind::NamespaceImport
                | Kind::ImportEqualsDeclaration
        ) && let Some(name) = crate::extract::util::decl_name(n)
            && name.kind() == Kind::Identifier
        {
            *out.entry(name.text().to_string()).or_default() += 1;
        } else if n.kind() == Kind::Identifier && is_assigned(n) {
            *out.entry(n.text().to_string()).or_default() += 1;
        }
        stack.extend(children(n));
    }
    out
}

/// The names of a module's own bindings that code of the file assigns again, in any form (is_assigned); one a nearer declaration shadows is another binding.
pub(crate) fn assigned_names(root: P<Node>) -> HashSet<String> {
    fn scope(n: P<Node>) -> P<Node> {
        let hoisted = n.kind() == Kind::VariableDeclaration
            && !ast::get_combined_node_flags(n).intersects(NodeFlags::BlockScoped);
        let mut at = n;
        while let Some(p) = crate::extract::util::parent(at) {
            at = p;
            if ast::is_function_like(at)
                || matches!(at.kind(), Kind::SourceFile | Kind::ModuleBlock)
                || (!hoisted
                    && matches!(
                        at.kind(),
                        Kind::Block
                            | Kind::ForStatement
                            | Kind::ForInStatement
                            | Kind::ForOfStatement
                            | Kind::CaseBlock
                            | Kind::CatchClause
                    ))
            {
                break;
            }
        }
        at
    }
    let mut targets: Vec<P<Node>> = Vec::new();
    let mut declared: Vec<P<Node>> = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if n.kind() == Kind::Identifier && is_assigned(n) {
            targets.push(n);
        } else if matches!(
            n.kind(),
            Kind::VariableDeclaration
                | Kind::Parameter
                | Kind::BindingElement
                | Kind::FunctionDeclaration
                | Kind::ClassDeclaration
        ) {
            declared.push(n);
        }
        stack.extend(children(n));
    }
    if targets.is_empty() {
        return HashSet::new();
    }
    let mut inner: HashMap<&'static str, Vec<P<Node>>> = HashMap::new();
    for d in declared {
        if let Some(name) = crate::extract::util::decl_name(d)
            && name.kind() == Kind::Identifier
        {
            // a binding element belongs where its variable or parameter does
            let mut owner = d;
            while matches!(
                owner.kind(),
                Kind::BindingElement | Kind::ObjectBindingPattern | Kind::ArrayBindingPattern
            ) {
                let Some(p) = crate::extract::util::parent(owner) else {
                    break;
                };
                owner = p;
            }
            let s = scope(owner);
            if s != root {
                inner.entry(name.text()).or_default().push(s);
            }
        }
    }
    targets
        .into_iter()
        .filter(|t| {
            let scopes = inner.get(t.text());
            let mut at = Some(*t);
            while let Some(n) = at {
                if scopes.is_some_and(|s| s.contains(&n)) {
                    return false;
                }
                at = crate::extract::util::parent(n);
            }
            true
        })
        .map(|t| t.text().to_string())
        .collect()
}

/// The module a require("x") or import("x") expression (possibly awaited) names.
pub(crate) fn required_module(e: P<Node>) -> Option<String> {
    let mut x = unwrap(e);
    if x.kind() == Kind::AwaitExpression {
        x = unwrap(crate::extract::util::expression(x)?);
    }
    if x.kind() != Kind::CallExpression {
        return None;
    }
    let callee = unwrap(crate::extract::util::expression(x)?);
    let is_load = callee.kind() == Kind::ImportKeyword
        || (callee.kind() == Kind::Identifier && callee.text() == "require");
    let args = x.arguments();
    (is_load && args.len() == 1 && ast::is_string_literal_like(args[0]))
        .then(|| args[0].text().to_string())
}

fn esbuild_bindings(root: P<Node>, declared: &HashMap<String, usize>) -> EsbuildBindings {
    let mut out = EsbuildBindings::default();
    let unique = |n: P<Node>| n.kind() == Kind::Identifier && declared.get(n.text()) == Some(&1);
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            Kind::ImportDeclaration => {
                let d = n.as_import_declaration();
                if let Some(clause) = d.import_clause
                    && ast::is_string_literal_like(d.module_specifier)
                    && d.module_specifier.text() == "esbuild"
                {
                    let c = clause.as_import_clause();
                    if let Some(ns) = c.name()
                        && unique(ns)
                    {
                        out.namespaces.insert(ns.text().to_string());
                    }
                    if let Some(b) = c.named_bindings() {
                        if b.kind() == Kind::NamespaceImport {
                            let ns = b.as_namespace_import().name();
                            if unique(ns) {
                                out.namespaces.insert(ns.text().to_string());
                            }
                        } else if b.kind() == Kind::NamedImports {
                            for &e in b.elements() {
                                let s = e.as_import_specifier();
                                let imported = s.property_name().unwrap_or_else(|| s.name());
                                if !s.is_type_only
                                    && matches!(imported.text(), "build" | "buildSync")
                                    && unique(s.name())
                                {
                                    out.builds.insert(s.name().text().to_string());
                                }
                            }
                        }
                    }
                }
            }
            Kind::VariableDeclaration => {
                if let Some(init) = crate::extract::util::initializer(n)
                    && required_module(init).as_deref() == Some("esbuild")
                    && let Some(name) = n.name()
                {
                    if unique(name) {
                        out.namespaces.insert(name.text().to_string());
                    } else if name.kind() == Kind::ObjectBindingPattern {
                        for el in name.elements() {
                            let Some(local) = el.name() else { continue };
                            let imported = el.property_name().unwrap_or(local);
                            if property_name(imported)
                                .is_some_and(|i| i == "build" || i == "buildSync")
                                && unique(local)
                            {
                                out.builds.insert(local.text().to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        stack.extend(children(n));
    }
    out
}

/// The name and value of each property of an options object; None when a spread, computed key, method or accessor
/// leaves some option unknown.
fn static_options(obj: P<Node>) -> Option<Vec<(String, P<Node>)>> {
    obj.properties()
        .iter()
        .map(|p| match p.kind() {
            Kind::PropertyAssignment => Some((property_name(p.name()?)?, p.initializer()?)),
            Kind::ShorthandPropertyAssignment => Some((p.name()?.text().to_string(), p.name()?)),
            _ => None,
        })
        .collect()
}

/// The options of esbuild's build and Bun.build that change neither which imports are inlined nor how paths resolve.
/// Any other option (plugins, alias, conditions, absWorkingDir, one not yet known) may externalize or redirect an
/// import, so a call using one does not certainly inline its entries.
const INERT_OPTIONS: [&str; 24] = [
    "bundle",
    "outfile",
    "outdir",
    "outbase",
    "root",
    "format",
    "platform",
    "target",
    "minify",
    "minifyWhitespace",
    "minifyIdentifiers",
    "minifySyntax",
    "sourcemap",
    "write",
    "metafile",
    "logLevel",
    "splitting",
    "treeShaking",
    "naming",
    "banner",
    "footer",
    "define",
    "keepNames",
    "legalComments",
];

fn is_true(e: P<Node>, consts: &HashMap<String, P<Node>>) -> bool {
    let x = unwrap(e);
    match x.kind() {
        Kind::TrueKeyword => true,
        Kind::Identifier => consts
            .get(x.text())
            .is_some_and(|c| unwrap(*c).kind() == Kind::TrueKeyword),
        _ => false,
    }
}

/// The bundler a call invokes, when the file binds it unambiguously: Bun.build with Bun the global, or esbuild's
/// build and buildSync through a uniquely declared import of the package.
fn bundler_of(
    callee: P<Node>,
    declared: &HashMap<String, usize>,
    b: &EsbuildBindings,
) -> Option<Bundler> {
    let callee = unwrap(callee);
    match callee.kind() {
        Kind::Identifier => b.builds.contains(callee.text()).then_some(Bundler::Esbuild),
        Kind::PropertyAccessExpression => {
            let pa = callee.as_property_access_expression();
            let obj = unwrap(pa.expression);
            if obj.kind() != Kind::Identifier {
                return None;
            }
            match (obj.text(), pa.name.text()) {
                ("Bun", "build") => (!declared.contains_key("Bun")).then_some(Bundler::Bun),
                (ns, "build" | "buildSync") if b.namespaces.contains(ns) => Some(Bundler::Esbuild),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The files a bundler call's options name as entries, and whether the call certainly inlines every import they
/// reach: Bun.build unless bundle is set to anything but true, esbuild only with bundle: true. External, packages, a
/// spread or computed option leave some imports to the runtime, so the entries are built but not bundled.
fn build_entries(
    bundler: Bundler,
    options: P<Node>,
    consts: &HashMap<String, P<Node>>,
    dir: &str,
    known: &HashSet<String>,
) -> (Vec<String>, bool) {
    let props = static_options(options);
    let get = |key: &str| {
        props
            .iter()
            .flatten()
            .find(|(k, _)| k == key)
            .map(|(_, v)| *v)
    };
    let (bundle, key) = match bundler {
        Bundler::Esbuild => (
            get("bundle").is_some_and(|v| is_true(v, consts)),
            "entryPoints",
        ),
        Bundler::Bun => (
            get("bundle").is_none_or(|v| is_true(v, consts)),
            "entrypoints",
        ),
    };
    // absWorkingDir moves what the entry paths are relative to
    if get("absWorkingDir").is_some() {
        return (Vec::new(), false);
    }
    let certain = bundle
        && props.as_ref().is_some_and(|ps| {
            ps.iter()
                .all(|(k, _)| k == key || INERT_OPTIONS.contains(&k.as_str()))
        });
    let Some(entries) = get(key).map(unwrap) else {
        return (Vec::new(), false);
    };
    let mut paths = Vec::new();
    if entries.kind() == Kind::ArrayLiteralExpression {
        for el in entries.elements() {
            let el = unwrap(*el);
            if el.kind() == Kind::ObjectLiteralExpression {
                // esbuild's { in, out } entry
                for p in el.properties() {
                    if p.kind() == Kind::PropertyAssignment
                        && p.name().and_then(property_name).as_deref() == Some("in")
                    {
                        paths.extend(paths_of(p.initializer().expect("initializer"), consts, 0));
                    }
                }
            } else {
                paths.extend(paths_of(el, consts, 0));
            }
        }
    } else {
        paths.extend(paths_of(entries, consts, 0));
    }
    let files = paths
        .iter()
        .filter_map(|p| file_at(dir, dir, p, known))
        .collect();
    (files, certain)
}

/// Files a bundler call or a new Worker names by a path the syntax resolves (literals, join/resolve with the file's
/// directory, const bindings). The bundler must be one the file binds unambiguously (Bun.build, esbuild's build) and
/// must certainly bundle (see bundled_entries).
pub fn build_facts(file: &str, text: &str, known: &HashSet<String>) -> Option<BuildFacts> {
    let (sf, _region) = parse(file, text)?;
    let d = npath::dirname(file);
    let dir = if d == "." { String::new() } else { d };
    let root = sf.as_node();
    let declared = declared_names(root);
    let consts = unique_consts(root, &declared);
    let bindings = esbuild_bindings(root, &declared);
    let mut out = BuildFacts::default();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        match n.kind() {
            Kind::CallExpression => {
                let args = n.arguments();
                if let Some(first) = args.first().map(|a| unwrap(*a))
                    && first.kind() == Kind::ObjectLiteralExpression
                    && let Some(bundler) = bundler_of(
                        crate::extract::util::expression(n).expect("callee"),
                        &declared,
                        &bindings,
                    )
                {
                    let (files, certain) = build_entries(bundler, first, &consts, &dir, known);
                    if certain {
                        out.bundled.extend(files.iter().cloned());
                    }
                    out.built.extend(files);
                }
            }
            Kind::NewExpression => {
                let callee = unwrap(crate::extract::util::expression(n).expect("callee"));
                let name = match callee.kind() {
                    Kind::Identifier => callee.text().to_string(),
                    Kind::PropertyAccessExpression => callee
                        .as_property_access_expression()
                        .name
                        .text()
                        .to_string(),
                    _ => String::new(),
                };
                if name == "Worker"
                    && let Some(first) = n.arguments().first()
                {
                    for p in paths_of(*first, &consts, 0) {
                        out.workers.extend(file_at(&dir, &dir, &p, known));
                    }
                }
            }
            _ => {}
        }
        stack.extend(children(n));
    }
    out.built.sort();
    out.built.dedup();
    out.bundled.sort();
    out.bundled.dedup();
    out.workers.sort();
    out.workers.dedup();
    Some(out)
}
