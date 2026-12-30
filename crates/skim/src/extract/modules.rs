//! Import edges and the import graph of TS/JS files (src/extract/modules.ts).
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use tsrs_ast::{self as ast, Kind, Node, SourceFile, Symbol, SymbolFlags};
use tsrs_compiler::Checker;
use tsrs_core::{ModuleKind, P, ResolutionMode};
use tsrs_scanner::Scanner;

use super::program::{Project, is_declaration};
use super::symbols::Checkers;
use super::util::{children, decl_name, line_of, start, text_of};
use crate::config::DEPENDENCY_TYPES;
use crate::lang::{is_typescript_family, language_of};
use crate::manifests::ManifestIndex;
use crate::npath;
use skim_core::js;
use skim_core::model::{EdgeFact, Provenance, module_id, sha256};
use skim_core::sort::sort_by;

/// node:module's builtinModules without the internal (_-prefixed) ones, as the reference's runtime lists them.
const BUILTINS: &[&str] = &[
    "assert",
    "assert/strict",
    "async_hooks",
    "buffer",
    "bun:ffi",
    "bun:jsc",
    "bun:sqlite",
    "bun:test",
    "bun",
    "child_process",
    "cluster",
    "console",
    "constants",
    "crypto",
    "dgram",
    "diagnostics_channel",
    "dns",
    "dns/promises",
    "domain",
    "events",
    "fs",
    "fs/promises",
    "http",
    "http2",
    "https",
    "inspector",
    "inspector/promises",
    "module",
    "net",
    "node:sqlite",
    "os",
    "path",
    "path/posix",
    "path/win32",
    "perf_hooks",
    "process",
    "punycode",
    "querystring",
    "readline",
    "readline/promises",
    "repl",
    "stream",
    "stream/consumers",
    "stream/promises",
    "stream/web",
    "string_decoder",
    "sys",
    "timers",
    "timers/promises",
    "tls",
    "trace_events",
    "tty",
    "undici",
    "url",
    "util",
    "util/types",
    "v8",
    "vm",
    "wasi",
    "worker_threads",
    "ws",
    "zlib",
];

/// Package of a bare specifier: "@scope/name/sub" -> "@scope/name", "fs/promises" -> "node:fs/promises".
pub fn package_of_specifier(spec: &str) -> String {
    let bare = spec.strip_prefix("node:").unwrap_or(spec);
    if BUILTINS.contains(&bare) {
        return format!("node:{bare}");
    }
    let parts: Vec<&str> = spec.split('/').collect();
    if spec.starts_with('@') {
        parts[..parts.len().min(2)].join("/")
    } else {
        parts[0].to_string()
    }
}

/// Package that owns a declaration, from its file path the way DefinitelyTyped lays packages out:
/// node_modules/<pkg>/... or node_modules/@types/<pkg>/... (with @types/scope__name -> @scope/name).
/// Declarations inside an ambient `declare module "x"` belong to x. TypeScript lib files are "global".
pub fn package_of_declaration(display_path: &str, decl: Option<P<Node>>) -> String {
    let mut n = decl;
    while let Some(x) = n {
        if x.kind() == Kind::ModuleDeclaration
            && let Some(name) = decl_name(x).filter(|m| m.kind() == Kind::StringLiteral)
        {
            return package_of_specifier(name.text());
        }
        n = x.parent();
    }
    if skim_core::re!(r"^lib(\.[\w-]+)*\.d\.ts$").test(display_path) {
        return "global".into();
    }
    let segs: Vec<&str> = display_path.split('/').collect();
    let Some(nm) = segs.iter().rposition(|s| *s == "node_modules") else {
        return display_path.to_string();
    };
    match segs.get(nm + 1) {
        Some(&"@types") => {
            let name = segs.get(nm + 2).copied().unwrap_or("");
            if name.contains("__") {
                format!("@{}", name.replacen("__", "/", 1))
            } else {
                package_of_specifier(name)
            }
        }
        Some(first) if first.starts_with('@') => {
            format!("{first}/{}", segs.get(nm + 2).copied().unwrap_or(""))
        }
        Some(first) => first.to_string(),
        None => display_path.to_string(),
    }
}

fn first_declaration(checker: &mut Checker, n: P<Node>) -> Option<P<Node>> {
    checker
        .get_symbol_at_location_exported(n)?
        .declarations()
        .first()
        .copied()
}

/// Package named by the bare import an expression's root identifier comes from ("@nestjs/common" for Get in
/// import { Get } from "@nestjs/common"), whether it resolves to node_modules or, through tsconfig paths, to
/// project source; None for local names and relative imports.
pub fn imported_package(expr: P<Node>, checker: &mut Checker) -> Option<String> {
    let mut root = expr;
    while matches!(
        root.kind(),
        Kind::PropertyAccessExpression
            | Kind::CallExpression
            | Kind::ElementAccessExpression
            | Kind::ParenthesizedExpression
            | Kind::NonNullExpression
    ) {
        root = root.expression()?;
    }
    if root.kind() != Kind::Identifier {
        return None;
    }
    import_of(first_declaration(checker, root)?).map(|(pkg, _)| pkg)
}

/// The argument of require("x"), or None.
fn require_specifier(expr: Option<P<Node>>) -> Option<P<Node>> {
    let e = expr?;
    if e.kind() != Kind::CallExpression {
        return None;
    }
    let callee = e.expression()?;
    let args = e.arguments();
    (callee.kind() == Kind::Identifier && callee.text() == "require" && args.len() == 1)
        .then(|| args[0])
}

/// Bare package a binding declaration imports, with the exported name it binds (None for a default or namespace
/// binding): ES imports, import = require, const x = require("x") and const { a } = require("x"); None otherwise.
fn import_of(decl: P<Node>) -> Option<(String, Option<String>)> {
    let (spec, name) = match decl.kind() {
        Kind::ImportSpecifier | Kind::ImportClause | Kind::NamespaceImport => {
            let name = (decl.kind() == Kind::ImportSpecifier).then(|| {
                let s = decl.as_import_specifier();
                s.property_name()
                    .unwrap_or_else(|| s.name())
                    .text()
                    .to_string()
            });
            let mut n = decl;
            while n.kind() != Kind::ImportDeclaration {
                match n.parent() {
                    Some(p) => n = p,
                    None => break,
                }
            }
            (
                (n.kind() == Kind::ImportDeclaration)
                    .then(|| n.as_import_declaration().module_specifier),
                name,
            )
        }
        Kind::ImportEqualsDeclaration => {
            let r = decl.as_import_equals_declaration().module_reference;
            (
                (r.kind() == Kind::ExternalModuleReference)
                    .then(|| r.as_external_module_reference().expression()),
                None,
            )
        }
        Kind::BindingElement => {
            let p = decl.parent()?;
            let v = p.parent()?;
            if p.kind() != Kind::ObjectBindingPattern || v.kind() != Kind::VariableDeclaration {
                return None;
            }
            let key = decl.property_name().or_else(|| decl_name(decl))?;
            if key.kind() != Kind::Identifier {
                return None;
            }
            (
                require_specifier(v.initializer()),
                Some(key.text().to_string()),
            )
        }
        Kind::VariableDeclaration => (require_specifier(decl.initializer()), None),
        _ => (None, None),
    };
    let spec = spec.filter(|s| ast::is_string_literal_like(*s))?;
    let text = spec.text();
    (!text.starts_with('.') && !text.starts_with('/')).then(|| (package_of_specifier(text), name))
}

const MAX_BINDING_HOPS: u32 = 8;

/// The package and qualified name syntax alone gives an expression: the import its root binding comes from, followed
/// through local variables initialized from a call, `new` or member access. "app.post" with `const app = express()`
/// gives ("express", "express.post"); "pool.query" with `const pool = new Pool()` and Pool from "pg" gives
/// ("pg", "Pool.query"). None for project code, parameters and relative imports.
pub fn syntactic_import(
    expr: P<Node>,
    checker: &mut Checker,
    hops: u32,
) -> Option<(String, String)> {
    let mut x = expr;
    while matches!(
        x.kind(),
        Kind::ParenthesizedExpression
            | Kind::NonNullExpression
            | Kind::AsExpression
            | Kind::SatisfiesExpression
            | Kind::TypeAssertionExpression
            | Kind::AwaitExpression
    ) {
        x = x.expression()?;
    }
    if x.kind() == Kind::PropertyAccessExpression {
        let pa = x.as_property_access_expression();
        let (pkg, name) = syntactic_import(pa.expression, checker, hops)?;
        return Some((pkg, format!("{name}.{}", pa.name.text())));
    }
    // the value a call or construction returns comes from the same package: express() is an express application
    if matches!(x.kind(), Kind::CallExpression | Kind::NewExpression) {
        return syntactic_import(x.expression()?, checker, hops);
    }
    if x.kind() != Kind::Identifier || hops > MAX_BINDING_HOPS {
        return None;
    }
    let decl = first_declaration(checker, x)?;
    if let Some((pkg, name)) = import_of(decl) {
        return Some((pkg, name.unwrap_or_else(|| x.text().to_string())));
    }
    if decl.kind() == Kind::VariableDeclaration
        && decl_name(decl).is_some_and(|n| n.kind() == Kind::Identifier)
    {
        return syntactic_import(decl.initializer()?, checker, hops + 1);
    }
    None
}

fn external_module_id(pkg: &str) -> String {
    format!("ext:{pkg}#<module>")
}

/// How a specifier is used apart from its target: erased at compile time, loaded by import(), loaded by a configured
/// require-like function, or none of these (None).
type ImportMode = Option<&'static str>;

/// Value names an import clause binds (inline "type" specifiers excluded).
fn bound_names(clause: P<Node>) -> Vec<P<Node>> {
    let c = clause.as_import_clause();
    let mut names = Vec::new();
    names.extend(c.name());
    if let Some(b) = c.named_bindings() {
        if b.kind() == Kind::NamespaceImport {
            names.push(b.as_namespace_import().name());
        } else if b.kind() == Kind::NamedImports {
            for &e in b.elements() {
                if !e.as_import_specifier().is_type_only {
                    names.push(e.as_import_specifier().name());
                }
            }
        }
    }
    names
}

/// For each import alias of a file that is used at all: whether some use is in a value position (one walk per file).
fn alias_uses(sf: P<SourceFile>, checker: &mut Checker) -> HashMap<P<Symbol>, bool> {
    let mut out: HashMap<P<Symbol>, bool> = HashMap::new();
    let mut stack = vec![sf.as_node()];
    while let Some(node) = stack.pop() {
        if node.kind() == Kind::ImportDeclaration {
            continue;
        }
        if node.kind() == Kind::Identifier {
            let parent = node.parent();
            let sym = match parent {
                Some(p)
                    if p.kind() == Kind::ShorthandPropertyAssignment
                        && decl_name(p) == Some(node) =>
                {
                    checker.get_shorthand_assignment_value_symbol(Some(p))
                }
                _ => checker.get_symbol_at_location_exported(node),
            };
            if let Some(s) = sym.filter(|s| s.flags().intersects(SymbolFlags::Alias)) {
                let v = out.get(&s).copied().unwrap_or(false) || !ast::is_part_of_type_node(node);
                out.insert(s, v);
            }
        }
        stack.extend(children(node).into_iter().rev());
    }
    out
}

struct Specifier {
    node: P<Node>,
    mode: ImportMode,
}

fn specifier_nodes(
    sf: P<SourceFile>,
    checker: &mut Checker,
    exotic: &HashSet<String>,
) -> Vec<Specifier> {
    let mut out = Vec::new();
    let mut uses: Option<HashMap<P<Symbol>, bool>> = None;
    let mut stack = vec![sf.as_node()];
    while let Some(node) = stack.pop() {
        match node.kind() {
            Kind::ImportDeclaration
                if ast::is_string_literal_like(node.as_import_declaration().module_specifier) =>
            {
                let d = node.as_import_declaration();
                // type-only: every bound name is used, and only in type positions (an unused name may be a value kept
                // for its side effects)
                let type_only = d.import_clause.is_some_and(|c| {
                    c.is_type_only() || {
                        let uses = uses.get_or_insert_with(|| alias_uses(sf, checker));
                        bound_names(c).into_iter().all(|n| {
                            checker
                                .get_symbol_at_location_exported(n)
                                .is_some_and(|s| uses.get(&s) == Some(&false))
                        })
                    }
                });
                out.push(Specifier {
                    node: d.module_specifier,
                    mode: type_only.then_some("type-only"),
                });
            }
            Kind::ExportDeclaration
                if node
                    .as_export_declaration()
                    .module_specifier
                    .is_some_and(ast::is_string_literal_like) =>
            {
                let d = node.as_export_declaration();
                let type_only = d.is_type_only
                    || d.export_clause.is_some_and(|c| {
                        c.kind() == Kind::NamedExports
                            && !c.elements().is_empty()
                            && c.elements()
                                .iter()
                                .all(|e| e.as_export_specifier().is_type_only)
                    });
                out.push(Specifier {
                    node: d.module_specifier.unwrap(),
                    mode: type_only.then_some("type-only"),
                });
            }
            Kind::ImportEqualsDeclaration => {
                let d = node.as_import_equals_declaration();
                let r = d.module_reference;
                if r.kind() == Kind::ExternalModuleReference
                    && ast::is_string_literal_like(r.as_external_module_reference().expression())
                {
                    out.push(Specifier {
                        node: r.as_external_module_reference().expression(),
                        mode: d.is_type_only.then_some("type-only"),
                    });
                }
            }
            Kind::CallExpression if node.arguments().len() == 1 => {
                let arg = node.arguments()[0];
                let callee = node.as_call_expression().expression;
                let is_import = callee.kind() == Kind::ImportKeyword;
                let is_require = callee.kind() == Kind::Identifier && callee.text() == "require";
                let is_exotic = !is_import
                    && !is_require
                    && !exotic.is_empty()
                    && exotic.contains(&text_of(sf, callee));
                if (is_import || is_require || is_exotic) && ast::is_string_literal_like(arg) {
                    out.push(Specifier {
                        node: arg,
                        mode: if is_import {
                            Some("dynamic-import")
                        } else if is_exotic {
                            Some("exotic-require")
                        } else {
                            None
                        },
                    });
                }
            }
            Kind::ImportType => {
                let a = node.as_import_type_node().argument;
                if a.kind() == Kind::LiteralType
                    && a.as_literal_type_node().literal.kind() == Kind::StringLiteral
                {
                    out.push(Specifier {
                        node: a.as_literal_type_node().literal,
                        mode: Some("type-only"),
                    });
                }
            }
            _ => {}
        }
        stack.extend(children(node).into_iter().rev());
    }
    out
}

/// What a file depends on besides project files. The NUL inside keeps the names apart from every path, and from the
/// group nodes of the import graph, which start with one.
const OUTSIDE: &str = "outside\0";
const NOTHING: &str = "nothing\0";

/// The path of a dependency that is no project file: a logical path, or relative to the project root when it lies
/// outside the project.
pub fn outside_file(dependency: &str) -> Option<&str> {
    dependency.strip_prefix(OUTSIDE)
}

/// Whether a dependency is an import that resolved to no file.
pub fn is_unresolved_import(dependency: &str) -> bool {
    dependency.starts_with(NOTHING)
}

/// Whether imports have to be resolved again although neither the importing file nor the listing changed: one
/// resolved to nothing or to a file that is not listed, or goes on through the imports of a file outside the programs.
/// Listed declaration files are inputs of the whole project.
pub fn resolves_anew(dependency: &str, listed: &HashSet<&str>) -> bool {
    is_unresolved_import(dependency)
        || outside_file(dependency).is_some_and(|f| {
            !listed.contains(f) || is_typescript_family(language_of(f)) && !is_declaration(f)
        })
}

/// The dependency on a resolved file, by its real path when it was found through node_modules (a linked package of the
/// workspace); None for a file that really is in there. A project can itself lie in node_modules, so its own files are
/// judged by their path in it.
fn dependency_on(p: &Project, file_name: &str) -> Option<String> {
    let in_node_modules = |f: &str| {
        let rel = p.rel_path(f);
        let path = rel.as_deref().unwrap_or(f);
        path.split('/').any(|s| s == "node_modules")
    };
    let mut file = file_name.to_string();
    if in_node_modules(&file) {
        file = p.fs().realpath(&file);
        if in_node_modules(&file) {
            return None;
        }
    }
    Some(match p.rel_path(&file) {
        Some(f) if p.is_project_file(&f) => f,
        Some(f) => format!("{OUTSIDE}{f}"),
        None => format!("{OUTSIDE}{}", npath::relative(&p.root, &file)),
    })
}

fn is_relative(specifier: &str) -> bool {
    specifier.starts_with('.') || specifier.starts_with('/')
}

/// Sorts dependency types into DEPENDENCY_TYPES order.
fn order_types(types: &[&str]) -> Vec<String> {
    DEPENDENCY_TYPES
        .iter()
        .filter(|t| types.contains(t))
        .map(|t| t.to_string())
        .collect()
}

enum Resolved {
    Project(String),
    External {
        pkg: String,
        resolved_file: Option<String>,
    },
    Unresolved,
    /// A relative import of a non-source project file such as JSON or a .d.ts.
    Other,
}

pub struct ModuleResolver<'p, 'w> {
    project: &'p Project,
    manifests: &'p ManifestIndex<'w>,
    /// Callee texts (want, window.require) whose string argument is imported, as exotic-require.
    exotic: HashSet<String>,
}

impl<'p, 'w> ModuleResolver<'p, 'w> {
    pub fn new(
        project: &'p Project,
        manifests: &'p ManifestIndex<'w>,
        exotic_requires: &[String],
    ) -> Self {
        ModuleResolver {
            project,
            manifests,
            exotic: exotic_requires.iter().cloned().collect(),
        }
    }

    /// The one resolution path for both import edges and the Merkle dependency graph.
    fn resolve(
        &self,
        file: &str,
        specifier: &str,
        mode: ResolutionMode,
    ) -> Result<Resolved, String> {
        let p = self.project;
        let resolved = p.resolve_module(file, specifier, mode)?;
        let rel = resolved
            .as_ref()
            .and_then(|r| p.rel_path(r.resolved_file_name));
        if let (Some(r), Some(rel)) = (&resolved, &rel)
            && !r.is_external_library_import
            && p.is_project_file(rel)
        {
            return Ok(Resolved::Project(rel.clone()));
        }
        let resolved_file = resolved
            .as_ref()
            .map(|r| p.display_path(r.resolved_file_name));
        // a relative path into node_modules imports a file of that package (one its exports map does not expose)
        if is_relative(specifier) && specifier.split('/').any(|s| s == "node_modules") {
            return Ok(Resolved::External {
                pkg: package_of_declaration(specifier, None),
                resolved_file,
            });
        }
        if is_relative(specifier) {
            return Ok(if resolved.is_some() {
                Resolved::Other
            } else {
                Resolved::Unresolved
            });
        }
        Ok(Resolved::External {
            pkg: package_of_specifier(specifier),
            resolved_file,
        })
    }

    /// What a file imports, from a cheap pre-parse of its text (no program needed): the project files, and as
    /// outside_file and is_unresolved_import tell the files that are none, with what those import in turn, and the
    /// imports that resolve to nothing. Packages in node_modules are left out: the lockfile stands for them.
    pub fn imported_files(&self, file: &str, text: &str) -> Result<Vec<String>, String> {
        let p = self.project;
        let mut out = HashSet::new();
        let mut pending = self.direct_imports(file, &p.abs_path(file)?, text)?;
        while let Some(dependency) = pending.pop() {
            if let Some(f) = outside_file(&dependency)
                && !out.contains(&dependency)
                && is_typescript_family(language_of(f))
            {
                let key = (p.program_index(file)?, f.to_string());
                let known = p.followed.borrow().get(&key).cloned();
                let imports = match known {
                    Some(v) => v,
                    None => {
                        let abs = p.outside_path(f);
                        let text = p.fs().read_file(&abs).unwrap_or_default();
                        let v = Rc::new(self.direct_imports(file, &abs, &text)?);
                        p.followed.borrow_mut().insert(key, Rc::clone(&v));
                        v
                    }
                };
                pending.extend(imports.iter().cloned());
            }
            out.insert(dependency);
        }
        let mut v: Vec<String> = out.into_iter().collect();
        js::sort_strings(&mut v);
        Ok(v)
    }

    /// The dependencies the imports and reference paths of one text name; from is its file's absolute path, and the
    /// options are those of file.
    fn direct_imports(&self, file: &str, from: &str, text: &str) -> Result<Vec<String>, String> {
        let p = self.project;
        // only a digest is stored: the text can be that of a file git ignores
        let nothing = |spec: &str| {
            format!(
                "{NOTHING}{}",
                sha256(&format!("{}\0{spec}", p.display_path(from)))
            )
        };
        let mut out = Vec::new();
        for spec in pre_process_imports(text) {
            match p.resolve_from(file, from, &spec, ModuleKind::NONE)? {
                Some(r) => out.extend(dependency_on(p, r.resolved_file_name)),
                // a name of the project's own, which a new file can satisfy; a package comes with the lockfile
                None if is_relative(&spec) || spec.starts_with('#') || p.maps(file, &spec)? => {
                    out.push(nothing(&spec));
                }
                None => {}
            }
        }
        if text.contains("<reference") {
            let path = skim_core::re!("^\\s*///\\s*<reference\\s+path\\s*=\\s*[\"']([^\"']+)[\"']");
            for m in text.lines().filter_map(|l| path.exec(l)) {
                let name = m.get(1).unwrap_or_default();
                let abs = npath::resolve(&[&npath::dirname(from), &name]);
                let found = ["", ".ts", ".tsx", ".d.ts"]
                    .iter()
                    .map(|e| format!("{abs}{e}"))
                    .find(|f| p.fs().file_exists(f));
                match found {
                    Some(f) => out.extend(dependency_on(p, &f)),
                    None => out.push(nothing(&name)),
                }
            }
        }
        Ok(out)
    }

    /// Sorted imports edges from a module to project modules and ext:<pkg>#<module>.
    pub fn edges(&self, file: &str, cx: &Checkers) -> Result<Vec<EdgeFact>, String> {
        let sf = self.project.source_file(file)?;
        let specs = specifier_nodes(sf, cx.of(file)?.c(), &self.exotic);
        let from = module_id(file);
        let mut order: Vec<String> = Vec::new();
        let mut edges: HashMap<String, (EdgeFact, Vec<&'static str>, Vec<ImportMode>)> =
            HashMap::new();
        for Specifier { node: spec, mode } in specs {
            let text = spec.text();
            let (to_id, detail, confidence, base) = match self.resolve(
                file,
                text,
                self.project.mode_for_usage_location(file, sf, spec)?,
            )? {
                Resolved::Other => continue,
                Resolved::Project(f) => {
                    // a bare specifier reaching a project file went through tsconfig paths or package.json imports (#subpath)
                    let base = if is_relative(text) {
                        vec!["local"]
                    } else {
                        vec!["local", "aliased"]
                    };
                    (module_id(&f), text.to_string(), 1.0, base)
                }
                Resolved::Unresolved => (
                    format!("unresolved:{text}"),
                    format!("unresolved {text}"),
                    0.5,
                    vec!["unknown"],
                ),
                Resolved::External { pkg, resolved_file } => {
                    let (detail, confidence) = match &resolved_file {
                        Some(r) => (format!("{text} -> {r}"), 1.0),
                        None => (format!("{text} (unresolved)"), 0.5),
                    };
                    (
                        external_module_id(&pkg),
                        detail,
                        confidence,
                        self.manifests.package_types(file, &pkg)?,
                    )
                }
            };
            let line = line_of(sf, start(spec));
            let key = format!("{to_id}|{line}");
            if let Some(seen) = edges.get_mut(&key) {
                seen.2.push(mode);
            } else {
                let provenance = Provenance {
                    source: "ast".into(),
                    file: file.to_string(),
                    start_line: line,
                    end_line: line,
                    confidence,
                    detail,
                };
                let edge = EdgeFact {
                    from_id: from.clone(),
                    to_id,
                    kind: "imports".into(),
                    dependency_types: None,
                    provenance,
                };
                order.push(key.clone());
                edges.insert(key, (edge, base, vec![mode]));
            }
        }
        // a mode holds for an edge only when every specifier behind it has it (one value import on the line wins)
        let typed: Vec<EdgeFact> = order
            .into_iter()
            .map(|k| {
                let (mut edge, mut base, modes) = edges.remove(&k).unwrap();
                if let Some(m) = modes[0].filter(|_| modes.iter().all(|x| *x == modes[0])) {
                    base.push(m);
                }
                edge.dependency_types = Some(order_types(&base));
                edge
            })
            .collect();
        Ok(sort_by(typed, |e| {
            skim_core::keys![&e.to_id, e.provenance.start_line]
        }))
    }
}

/// The specifiers ts.preProcessFile(text, true, true) reports as imported files, in its order: a token scan for
/// import/export/require/define forms and ambient module declarations, without a parse.
pub fn pre_process_imports(text: &str) -> Vec<String> {
    let cp = tsrs_core::arena_checkpoint();
    let out = {
        let mut sc = Scanner::new();
        sc.set_text(tsrs_core::alloc_str(text));
        let mut p = Pre {
            sc,
            last: Kind::Unknown,
            cur: Kind::Unknown,
            braces: 0,
            external: false,
            imported: Vec::new(),
            ambient: Vec::new(),
        };
        p.process();
        let Pre {
            external,
            mut imported,
            ambient,
            ..
        } = p;
        for (name, depth) in ambient {
            if external || depth != 0 {
                imported.push(name);
            }
        }
        imported
    };
    tsrs_core::arena_rewind(cp);
    out
}

struct Pre {
    sc: Scanner,
    last: Kind,
    cur: Kind,
    braces: i32,
    external: bool,
    imported: Vec<String>,
    /// Ambient external module names with their brace depth.
    ambient: Vec<(String, i32)>,
}

fn ident_or_keyword(k: Kind) -> bool {
    k == Kind::Identifier || ast::is_keyword(k)
}

impl Pre {
    fn next(&mut self) -> Kind {
        self.last = self.cur;
        self.cur = self.sc.scan();
        if self.cur == Kind::OpenBraceToken {
            self.braces += 1;
        } else if self.cur == Kind::CloseBraceToken {
            self.braces -= 1;
        }
        self.cur
    }

    fn look_ahead(&mut self, f: impl FnOnce(Kind) -> bool) -> bool {
        let state = self.sc.mark();
        let t = self.sc.scan();
        let r = f(t);
        self.sc.rewind(state);
        r
    }

    fn record_module_name(&mut self) {
        self.imported.push(self.sc.token_value().to_string());
        if self.braces == 0 {
            self.external = true;
        }
    }

    fn try_declare(&mut self) -> bool {
        if self.sc.token() != Kind::DeclareKeyword {
            return false;
        }
        if self.next() == Kind::ModuleKeyword && self.next() == Kind::StringLiteral {
            self.ambient
                .push((self.sc.token_value().to_string(), self.braces));
        }
        true
    }

    fn try_import(&mut self) -> bool {
        if self.last == Kind::DotToken || self.sc.token() != Kind::ImportKeyword {
            return false;
        }
        let mut token = self.next();
        if token == Kind::OpenParenToken {
            token = self.next();
            if token == Kind::StringLiteral || token == Kind::NoSubstitutionTemplateLiteral {
                self.record_module_name();
                return true;
            }
        } else if token == Kind::StringLiteral {
            self.record_module_name();
            return true;
        } else {
            if token == Kind::TypeKeyword
                && self.look_ahead(|t| {
                    t != Kind::FromKeyword
                        && (t == Kind::AsteriskToken
                            || t == Kind::OpenBraceToken
                            || ident_or_keyword(t))
                })
            {
                token = self.next();
            }
            if ident_or_keyword(token) {
                token = self.next();
                if token == Kind::FromKeyword {
                    if self.next() == Kind::StringLiteral {
                        self.record_module_name();
                        return true;
                    }
                } else if token == Kind::EqualsToken {
                    if self.try_require(true, false) {
                        return true;
                    }
                } else if token == Kind::CommaToken {
                    token = self.next();
                } else {
                    return true;
                }
            }
            if token == Kind::OpenBraceToken {
                self.skip_braced_from();
            } else if token == Kind::AsteriskToken
                && self.next() == Kind::AsKeyword
                && ident_or_keyword(self.next())
                && self.next() == Kind::FromKeyword
                && self.next() == Kind::StringLiteral
            {
                self.record_module_name();
            }
        }
        true
    }

    /// { ... } from "x", the current token being the opening brace.
    fn skip_braced_from(&mut self) {
        let mut token = self.next();
        while token != Kind::CloseBraceToken && token != Kind::EndOfFile {
            token = self.next();
        }
        if token == Kind::CloseBraceToken
            && self.next() == Kind::FromKeyword
            && self.next() == Kind::StringLiteral
        {
            self.record_module_name();
        }
    }

    fn try_export(&mut self) -> bool {
        if self.sc.token() != Kind::ExportKeyword {
            return false;
        }
        if self.braces == 0 {
            self.external = true;
        }
        let mut token = self.next();
        if token == Kind::TypeKeyword
            && self.look_ahead(|t| t == Kind::AsteriskToken || t == Kind::OpenBraceToken)
        {
            token = self.next();
        }
        if token == Kind::OpenBraceToken {
            self.skip_braced_from();
        } else if token == Kind::AsteriskToken {
            if self.next() == Kind::FromKeyword && self.next() == Kind::StringLiteral {
                self.record_module_name();
            }
        } else if token == Kind::ImportKeyword {
            token = self.next();
            if token == Kind::TypeKeyword && self.look_ahead(ident_or_keyword) {
                token = self.next();
            }
            if ident_or_keyword(token)
                && self.next() == Kind::EqualsToken
                && self.try_require(true, false)
            {
                return true;
            }
        }
        true
    }

    fn try_require(&mut self, skip_current: bool, allow_templates: bool) -> bool {
        let token = if skip_current {
            self.next()
        } else {
            self.sc.token()
        };
        if token != Kind::RequireKeyword {
            return false;
        }
        if self.next() == Kind::OpenParenToken {
            let t = self.next();
            if t == Kind::StringLiteral
                || (allow_templates && t == Kind::NoSubstitutionTemplateLiteral)
            {
                self.record_module_name();
            }
        }
        true
    }

    fn try_define(&mut self) -> bool {
        if self.sc.token() != Kind::Identifier || self.sc.token_value() != "define" {
            return false;
        }
        let mut token = self.next();
        if token != Kind::OpenParenToken {
            return true;
        }
        token = self.next();
        if token == Kind::StringLiteral || token == Kind::NoSubstitutionTemplateLiteral {
            token = self.next();
            if token == Kind::CommaToken {
                token = self.next();
            } else {
                return true;
            }
        }
        if token != Kind::OpenBracketToken {
            return true;
        }
        token = self.next();
        while token != Kind::CloseBracketToken && token != Kind::EndOfFile {
            if token == Kind::StringLiteral || token == Kind::NoSubstitutionTemplateLiteral {
                self.record_module_name();
            }
            token = self.next();
        }
        true
    }

    fn process(&mut self) {
        self.next();
        loop {
            if self.sc.token() == Kind::EndOfFile {
                break;
            }
            if self.sc.token() == Kind::TemplateHead {
                let mut stack = vec![Kind::TemplateHead];
                while !stack.is_empty() {
                    match self.sc.scan() {
                        Kind::EndOfFile => break,
                        Kind::ImportKeyword => {
                            self.try_import();
                        }
                        Kind::TemplateHead => stack.push(Kind::TemplateHead),
                        Kind::OpenBraceToken => stack.push(Kind::OpenBraceToken),
                        Kind::CloseBraceToken => {
                            if stack.last() == Some(&Kind::TemplateHead) {
                                if self.sc.re_scan_template_token(false) == Kind::TemplateTail {
                                    stack.pop();
                                }
                            } else {
                                stack.pop();
                            }
                        }
                        _ => {}
                    }
                }
                self.next();
            }
            if self.try_declare()
                || self.try_import()
                || self.try_export()
                || self.try_require(false, true)
                || self.try_define()
            {
                continue;
            }
            self.next();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;
    use crate::tmpdir::TmpDir;
    use crate::workspace::{discover_files, load_workspace};
    use skim_core::js::{Object, Value};

    /// Import edges and pre-parsed imports of synthetic workspaces against the reference's ModuleResolver
    /// (tests/fixtures/modules.json from yp/modgen.ts).
    #[test]
    fn modules_match_reference() {
        let cases = js::parse_json(include_str!("../../tests/fixtures/modules.json")).unwrap();
        let mut failures = Vec::new();
        for sc in cases.as_array().unwrap() {
            let sc = sc.as_object().unwrap();
            let name = sc.get("name").unwrap().as_str().unwrap();
            let tmp = TmpDir::new(&format!("mod-{name}"));
            let dir = std::fs::canonicalize(&tmp)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            for (p, c) in sc.get("files").unwrap().as_object().unwrap().iter() {
                let path = std::path::Path::new(&dir).join(&p);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, c.as_str().unwrap()).unwrap();
            }
            Command::new("git")
                .args(["init", "-q"])
                .current_dir(&dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output()
                .unwrap();
            let ws = load_workspace(&dir).unwrap();
            let want_projects = sc.get("projects").unwrap().as_array().unwrap();
            for (wp, want) in ws.projects.iter().zip(want_projects) {
                let project = Project::load(wp, &discover_files(&ws, wp).unwrap()).unwrap();
                let manifests = ManifestIndex::new(&ws);
                let resolver = ModuleResolver::new(
                    &project,
                    &manifests,
                    &ws.config.strings("exoticRequireStrings"),
                );
                let cx = crate::extract::symbols::Checkers::new(&project);
                let want_files = want
                    .as_object()
                    .unwrap()
                    .get("files")
                    .unwrap()
                    .as_object()
                    .unwrap();
                let mut got_files = Object::new();
                for f in &project.files {
                    let text = std::fs::read_to_string(project.abs_path(f).unwrap()).unwrap();
                    let mut o = Object::new();
                    let imported = resolver.imported_files(f, &text).unwrap();
                    o.insert(
                        "importedFiles".into(),
                        Value::Array(imported.into_iter().map(Value::String).collect()),
                    );
                    let edges = resolver.edges(f, &cx).unwrap();
                    o.insert(
                        "edges".into(),
                        Value::Array(edges.iter().map(EdgeFact::to_js).collect()),
                    );
                    got_files.insert(f.clone(), Value::Object(o));
                }
                for (f, w) in want_files.iter() {
                    let w = w.as_object().unwrap();
                    let g = got_files.get(&f).and_then(Value::as_object);
                    for k in ["importedFiles", "edges"] {
                        let gv = g.and_then(|g| g.get(k)).cloned().unwrap_or(Value::Null);
                        let wv = w.get(k).cloned().unwrap_or(Value::Null);
                        if gv != wv {
                            failures.push(format!(
                                "{name} {f} {k}\n  got  {}\n  want {}",
                                gv.to_json(),
                                wv.to_json()
                            ));
                        }
                    }
                }
                if got_files.len() != want_files.len() {
                    failures.push(format!(
                        "{name}: {} files, want {}",
                        got_files.len(),
                        want_files.len()
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn pre_process_matches_typescript_forms() {
        let t = "import a from 'a'; import type { B } from 'b'; export * from 'c'; export { d } from 'd'; import * as e from 'e';\nconst f = require('f'); import g = require('g'); define(['h', 'i'], () => 0); x.import('no'); import('j');\nconst t = `${import('k')}`; declare module 'amb' {}";
        assert_eq!(
            pre_process_imports(t),
            ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "amb"]
        );
        assert_eq!(
            pre_process_imports("declare module 'top' { import 'inner'; }"),
            ["inner"]
        );
    }
}
