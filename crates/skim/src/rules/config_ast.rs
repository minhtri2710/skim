//! Static facts of tool config files (src/rules/config-ast.ts): entries and packages jest, vitest, vite, webpack, rollup,
//! playwright, babel, postcss, eslint, prettier, tsconfig, Nx and similar configs name, read from their syntax alone.

use std::collections::{BTreeSet, HashMap, HashSet};

use tsrs_ast::{self as ast, Kind, Node, SourceFileParseOptions};
use tsrs_core::{P, ScriptKind, tspath};

use crate::extract::util::children;
use crate::js::{self, Value};
use crate::npath;

pub fn is_config_file(file: &str) -> bool {
    crate::re!(r"(^|\/)([^/]+\.config(\.[\w-]+)*\.([cm]?[jt]s|json)|\.[\w-]+rc(\.(json|ya?ml|[cm]?[jt]s))?|[jt]sconfig(\.[\w-]+)*\.json|project\.json|nx\.json|vitest\.workspace\.[cm]?[jt]s)$").test(file)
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
    crate::re!(r"rc$").replace_first(first, "")
}

fn package_name(spec: &str) -> String {
    spec.split('/')
        .take(if spec.starts_with('@') { 2 } else { 1 })
        .collect::<Vec<_>>()
        .join("/")
}

/// Packages a string may name in a tool's config: the package itself, its shorthand expansions, and a webpack loader.
fn packages_of(text: &str, tool: &str) -> Vec<String> {
    let bare = crate::re!(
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
    let ext = if crate::re!(r"^\.[\w-]+rc$").test(&base) {
        String::new()
    } else {
        npath::extname(file)
    };
    if ext.is_empty() && !RC_TOOLS.contains(&tool_of(file).as_str()) {
        return None;
    }
    let region = tsrs_core::arena::Region::new_scratch(64 << 10);
    let (source, kind) = if crate::re!(r"^\.[cm]?[jt]s$").test(&ext) {
        (
            text.to_string(),
            if crate::re!(r"^\.[cm]?ts$").test(&ext) {
                ScriptKind::TS
            } else {
                ScriptKind::JS
            },
        )
    } else if ext == ".json" || (ext.is_empty() && crate::re!(r"^\s*[{[]").test(text)) {
        (text.to_string(), ScriptKind::JSON)
    } else if ext == ".yaml" || ext == ".yml" || ext.is_empty() {
        // a YAML document parses to a JSON text, as the reference stringifies it (undefined becomes null)
        match crate::yaml::parse(text) {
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

fn unwrap(e: P<Node>) -> P<Node> {
    let mut x = e;
    while matches!(
        x.kind(),
        Kind::ParenthesizedExpression
            | Kind::AsExpression
            | Kind::SatisfiesExpression
            | Kind::NonNullExpression
    ) {
        x = crate::extract::util::expression(x).expect("wrapper expression");
    }
    x
}

fn property_name(n: P<Node>) -> Option<String> {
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
    pa.expression.kind() == Kind::MetaProperty && matches!(pa.name.text(), "dirname" | "url")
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

/// Entries and packages of one config file; None when it does not parse.
pub fn config_facts(file: &str, text: &str, known: &HashSet<String>) -> Option<ConfigFacts> {
    let (sf, _region) = parse(file, text)?;
    let tool = tool_of(file);
    let d = npath::dirname(file);
    let dir = if d == "." { String::new() } else { d };
    let root = sf.as_node();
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
