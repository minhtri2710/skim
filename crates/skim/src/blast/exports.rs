//! What a TypeScript or JavaScript file gives to its users, read from its syntax tree: the names of its own exports,
//! re-exports, CommonJS exports and the keys of a default object. One walk builds the table; the tree is dropped then.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::names::{Gives, Imports, Listed, Reexport};
use crate::extract::util::{
    children, decl_name, end, expression, has_modifier, line_of, name_text, range_of, start,
    text_of,
};
use crate::lang::{is_typescript_family, language_of};
use skim_core::model::SymbolFact;
use tsrs_ast::{self as ast, Kind, Node, NodeFlags, SourceFile, SourceFileParseOptions};
use tsrs_core::{P, tspath};

/// Line and column as the index counts them.
type Place = (i64, i64);

/// A declaration with an export modifier: the name it gives, and its lines.
struct Own {
    name: String,
    first: i64,
    last: i64,
}

/// The name under which "export = x" stands among the names of a file.
pub const EQUALS: &str = "export =";

/// A value a file exports as a whole: the index has no symbol of most of them.
pub struct Value {
    /// The expression without layout and comments; of "export =" without the bodies of functions, too.
    pub text: String,
    /// The keys of an object.
    pub keys: Listed,
}

/// A statement or call that names another file.
pub struct Import {
    /// The line of its specifier, which is the one the index keeps.
    line: i64,
    spec: String,
    /// It takes the default export.
    pub default: bool,
    /// It takes the module as a whole: what of it is used is not read.
    pub whole: bool,
}

/// A syntax error the parser reported.
#[derive(PartialEq)]
struct Fault {
    code: i32,
    line: String,
    in_export: bool,
}

#[derive(Default)]
pub struct Exports {
    own: HashMap<String, Vec<Own>>,
    /// By declared name: the names "export { x as y }" and "export default x" give it, and whether as a type only.
    aliases: HashMap<String, Vec<(String, bool)>>,
    /// Every name the file exports of its own, with its line.
    pub names: BTreeMap<String, i64>,
    /// Those of names that give a value, and not only a type.
    pub values: HashSet<String>,
    /// Names that pass on "import x = require()", with the file of the project it names: what that file assigns by
    /// "export =" says whether it is a value.
    pub required: HashMap<String, Option<String>>,
    pub reexports: Vec<Reexport>,
    /// Names given as types only: export type { x }.
    pub typed: HashSet<String>,
    /// Where the file declares what "export import x = a.b" stands for: the name, and from where to where.
    pub stands_for: HashMap<String, Vec<(String, Place, Place)>>,
    /// Names taken out of a value: export const { a, b } = c.
    pub destructured: BTreeSet<String>,
    /// A default export that is an expression and no name of the file.
    pub default: Option<Value>,
    /// What "export =" gives.
    pub assigned: Option<Value>,
    /// By "default" or "export =": the object it gives when that is written elsewhere in the file.
    pub elsewhere: HashMap<&'static str, Listed>,
    /// Whether that is a value (true) or a type only; None when the text does not settle it.
    pub assigns: Option<bool>,
    pub cjs: Listed,
    /// Whether it exports in the way of ES modules.
    pub module: bool,
    pub imports: Vec<Import>,
    faults: Vec<Fault>,
    /// Export statements that hold an error.
    pub broken: BTreeSet<String>,
}

impl Exports {
    pub fn new(file: &str, text: &str, known: &Imports) -> Exports {
        let region = tsrs_core::arena::Region::new_scratch(64 << 10);
        let _scratch = region.enter_scratch();
        // the parser wants an absolute name; the logical path under a root gives its script kind
        let name = format!("/{file}");
        let opts = SourceFileParseOptions {
            file_name: name.clone(),
            path: tspath::Path::new(name.as_str()),
            ..Default::default()
        };
        let sf = tsrs_parser::parse_source_file(
            opts,
            text,
            tsrs_core::ensure_script_kind_from_file_name(&name),
        );
        let mut out = Exports::default();
        out.statements(sf, known);
        out.faults(sf, text);
        if text.contains("import") || text.contains("require") {
            out.calls(sf);
        }
        if text.contains("exports") {
            out.cjs = CommonJs::new(sf).read();
        }
        out
    }

    /// The names under which the file exports a symbol that stands directly in it; None when it does not show them.
    pub fn names_of(&self, s: &SymbolFact) -> Option<BTreeSet<String>> {
        if !s.exported {
            return Some(BTreeSet::new());
        }
        let own = self.own.get(&s.name).into_iter().flatten();
        let mut out: BTreeSet<String> = own
            .filter(|o| o.first <= s.range.start_line && s.range.start_line <= o.last)
            .map(|o| o.name.clone())
            .collect();
        let typed = matches!(s.kind.as_str(), "type" | "interface");
        let aliases = self.aliases.get(&s.name).into_iter().flatten();
        out.extend(aliases.filter(|a| !a.1 || typed).map(|a| a.0.clone()));
        (!out.is_empty()).then_some(out)
    }

    /// The names an export of a declaration gives, whatever they stand for.
    pub fn exported_as(&self, local: &str) -> Vec<&str> {
        let own = self.own.get(local).into_iter().flatten();
        let aliases = self.aliases.get(local).into_iter().flatten();
        own.map(|o| o.name.as_str())
            .chain(aliases.map(|a| a.0.as_str()))
            .collect()
    }

    /// Whether a declaration of this name is exported.
    pub fn declares(&self, name: &str) -> bool {
        self.own.contains_key(name) || self.aliases.contains_key(name)
    }

    /// Whether an error may have hidden names of the head: one inside an export statement, or one the base has not.
    pub fn faulty(&self, base: &Exports) -> bool {
        base.faults.iter().any(|f| f.in_export)
            || self.faults.iter().any(|f| {
                f.in_export
                    || !base
                        .faults
                        .iter()
                        .any(|b| b.code == f.code && b.line == f.line)
            })
    }

    /// Whether the file takes the default export of a module; None when that is not known. known: what the index says of
    /// the imports of this file.
    pub fn takes_default(&self, known: &Imports, module: &str) -> Option<bool> {
        let mut open = false;
        for i in self.imports.iter().filter(|i| i.default || i.whole) {
            let mine = match known.specs.get(&(i.line, i.spec.clone())) {
                Some(id) => id == module,
                // the index keeps one import of a file per line: another specifier there may name the same file
                None => {
                    let line = known.modules.get(&i.line);
                    open |= line.is_some_and(|ids| ids.iter().any(|id| id == module));
                    false
                }
            };
            if mine && i.default {
                return Some(true);
            }
            open |= mine;
        }
        (!open).then_some(false)
    }

    fn give(&mut self, name: &str, line: i64) {
        self.names.entry(name.to_string()).or_insert(line);
    }

    fn statements(&mut self, sf: P<SourceFile>, known: &Imports) {
        let top: Vec<P<Node>> = children(sf.as_node());
        let mut declared: HashSet<&str> = HashSet::new();
        let mut valued: HashSet<&str> = HashSet::new();
        // names that are values for certain: a namespace may hold types only
        let mut solid: HashSet<&str> = HashSet::new();
        let mut required: HashMap<&str, Option<String>> = HashMap::new();
        // by local name: what it is imported from, whether as a type only, and the line of the specifier
        let mut imported: HashMap<&str, (String, String, bool, i64)> = HashMap::new();
        // the file of the project a specifier names
        let project = |line: i64, spec: &str| -> Option<String> {
            let id = known.specs.get(&(line, spec.to_string())).or_else(|| {
                // the index keeps one import of a file per line
                let all = known.modules.get(&line)?;
                (all.len() == 1).then(|| &all[0])
            })?;
            let file = id.split('#').next().unwrap_or_default();
            let ours = !id.starts_with("ext:") && !id.starts_with("unresolved:");
            (ours && is_typescript_family(language_of(file))).then(|| file.to_string())
        };
        // a file beside this one that the index does not have is kept as written: its text is not known
        let wanted = |line: i64, spec: &str| -> Option<String> {
            let unknown = spec.starts_with('.') && !spec.ends_with(".json");
            project(line, spec).or_else(|| unknown.then(|| spec.to_string()))
        };
        for n in &top {
            for d in declarations(*n) {
                declared.extend(name_text(Some(d)));
                if !is_type_declaration(*n) {
                    valued.extend(name_text(Some(d)));
                }
                if declares_value(*n) {
                    solid.extend(name_text(Some(d)));
                }
            }
            if n.kind() == Kind::ImportEqualsDeclaration {
                let d = n.as_import_equals_declaration();
                let of = d.module_reference;
                if of.kind() == Kind::ExternalModuleReference
                    && let Some(at) = first_string(of)
                    && let (Some(local), Some(spec)) = (name_text(n.name()), name_text(Some(at)))
                {
                    let line = line_of(sf, start(at));
                    imported.insert(local, ("*".into(), spec.into(), d.is_type_only, line));
                    required.insert(local, wanted(line, spec));
                }
                continue;
            }
            // asked of another kind of statement, the tree panics
            let at = matches!(n.kind(), Kind::ImportDeclaration | Kind::ExportDeclaration)
                .then(|| n.module_specifier())
                .flatten();
            let (Some(at), Some(spec)) = (at, name_text(at)) else {
                continue;
            };
            let mut import = Import {
                line: line_of(sf, start(at)),
                spec: spec.to_string(),
                default: false,
                whole: false,
            };
            if n.kind() == Kind::ImportDeclaration
                && let Some(clause) = n.import_clause()
            {
                let all = clause.is_type_only();
                if let Some(local) = name_text(clause.name()) {
                    import.default = true;
                    imported.insert(local, ("default".into(), spec.into(), all, import.line));
                }
                if let Some(b) = clause.as_import_clause().named_bindings {
                    if b.kind() == Kind::NamespaceImport {
                        import.whole = true;
                        if let Some(local) = name_text(b.name()) {
                            imported.insert(local, ("*".into(), spec.into(), all, import.line));
                        }
                    } else {
                        for s in b.elements() {
                            let taken = name_text(s.property_name_or_name()).unwrap_or_default();
                            import.default |= taken == "default";
                            if let Some(local) = name_text(s.name()) {
                                let typed = all || s.is_type_only();
                                let from = (taken.into(), spec.into(), typed, import.line);
                                imported.insert(local, from);
                            }
                        }
                    }
                }
            } else if n.kind() == Kind::ExportDeclaration {
                match n.as_export_declaration().export_clause {
                    Some(c) if c.kind() == Kind::NamedExports => {
                        import.default = c
                            .elements()
                            .iter()
                            .any(|s| name_text(s.property_name_or_name()) == Some("default"));
                    }
                    // the module as one object
                    Some(_) => import.whole = true,
                    // "*" does not bring the default export
                    None => {}
                }
            }
            self.imports.push(import);
        }
        for n in top {
            let (first, last) = (line_of(sf, start(n)), line_of(sf, end(n)));
            match n.kind() {
                Kind::ExportDeclaration => {
                    self.module = true;
                    let d = n.as_export_declaration();
                    let spec = d.module_specifier.and_then(|s| name_text(Some(s)));
                    let module = d.module_specifier.zip(spec).and_then(|(at, spec)| {
                        known.specs.get(&(line_of(sf, start(at)), spec.to_string()))
                    });
                    let from = module
                        .cloned()
                        .or(spec.map(str::to_string))
                        .unwrap_or_default();
                    let mut add = |name: &str, of: String, line: i64, type_only: bool| {
                        self.reexports.push(Reexport {
                            name: name.into(),
                            of,
                            line,
                            type_only,
                            inner: false,
                            sure: true,
                            via: None,
                            item: None,
                            conditions: BTreeSet::new(),
                        });
                    };
                    let Some(clause) = d.export_clause else {
                        add("*", from, first, d.is_type_only);
                        continue;
                    };
                    if clause.kind() != Kind::NamedExports {
                        if let Some(name) = name_text(clause.name()) {
                            add(name, format!("* of {from}"), first, d.is_type_only);
                        }
                        continue;
                    }
                    for s in clause.elements() {
                        let (Some(at), Some(name)) =
                            (s.property_name_or_name(), name_text(s.name()))
                        else {
                            continue;
                        };
                        let taken = name_text(Some(at)).unwrap_or_default();
                        if name.is_empty() || taken.is_empty() {
                            continue;
                        }
                        let place = range_of(sf, start(at), end(at));
                        let mut typed = d.is_type_only || s.is_type_only();
                        if spec.is_none() && declared.contains(taken) {
                            if typed {
                                self.typed.insert(name.into());
                            } else if valued.contains(taken) {
                                self.values.insert(name.into());
                            }
                            self.aliases
                                .entry(taken.into())
                                .or_default()
                                .push((name.into(), typed));
                            self.names.entry(name.into()).or_insert(place.start_line);
                            continue;
                        }
                        let symbol = known.symbols.get(&(place.start_line, place.start_col));
                        let of = match (symbol, imported.get(taken)) {
                            (Some(id), _) => id.clone(),
                            (None, Some((what, spec, ..))) if d.module_specifier.is_none() => {
                                format!("{what} of {spec}")
                            }
                            _ => format!("{taken} of {from}"),
                        };
                        let via = match (d.module_specifier.zip(spec), imported.get(taken)) {
                            (Some((at, spec)), _) => {
                                project(line_of(sf, start(at)), spec).zip(Some(taken.to_string()))
                            }
                            (None, Some((what, spec, _, line))) if what != "*" => {
                                project(*line, spec).zip(Some(what.clone()))
                            }
                            _ => None,
                        };
                        typed |= d.module_specifier.is_none()
                            && imported.get(taken).is_some_and(|i| i.2);
                        // a module as a whole is a value, whatever it holds, but for what "export =" may give
                        if !typed
                            && d.module_specifier.is_none()
                            && imported.get(taken).is_some_and(|i| i.0 == "*")
                        {
                            if let Some(file) = required.get(taken) {
                                self.required.insert(name.into(), file.clone());
                            } else {
                                self.values.insert(name.into());
                            }
                        }
                        self.reexports.push(Reexport {
                            name: name.into(),
                            of,
                            line: place.start_line,
                            type_only: typed,
                            inner: false,
                            sure: true,
                            via,
                            item: None,
                            conditions: BTreeSet::new(),
                        });
                    }
                }
                Kind::ExportAssignment => {
                    self.module = true;
                    let equals = n.as_export_assignment().is_export_equals;
                    let name = if equals { EQUALS } else { "default" };
                    let Some(value) = expression(n) else { continue };
                    self.give(name, first);
                    let inner = unwrapped(value);
                    let given = || Value {
                        text: canon(sf, inner, !equals),
                        keys: if inner.kind() == Kind::ObjectLiteralExpression {
                            keys(sf, inner)
                        } else {
                            Listed::default()
                        },
                    };
                    // export default a ? b : c
                    let direct = arms(inner).len() > 1;
                    let own = direct
                        || inner.kind() == Kind::CallExpression
                        || inner.kind() == Kind::Identifier && declared.contains(inner.text());
                    if own {
                        let file = CommonJs::new(sf);
                        let made = file.made(inner, 0).or_else(|| {
                            let returns = file.several(inner)?;
                            // the text of the expression itself would hold the values, too
                            let text = (!direct).then(|| canon(sf, inner, false));
                            Some(Listed {
                                any: true,
                                others: text.into_iter().chain([returns.clone()]).collect(),
                                returns: vec![returns],
                                ..Listed::default()
                            })
                        });
                        self.elsewhere.extend(made.map(|m| (name, m)));
                    }
                    if equals {
                        self.assigned = Some(given());
                        // a.b may be a type, and so may a name that is imported
                        self.assigns = match inner.kind() {
                            Kind::Identifier if solid.contains(inner.text()) => Some(true),
                            Kind::Identifier => {
                                let own = declared.contains(inner.text());
                                (own && !valued.contains(inner.text())).then_some(false)
                            }
                            Kind::PropertyAccessExpression => None,
                            _ => Some(true),
                        };
                    }
                    if inner.kind() == Kind::Identifier && declared.contains(inner.text()) {
                        self.aliases
                            .entry(inner.text().into())
                            .or_default()
                            .push((name.into(), false));
                        continue;
                    }
                    // an arrow or class of its own has a symbol named "default"
                    self.own.entry("default".into()).or_default().push(Own {
                        name: name.into(),
                        first,
                        last,
                    });
                    if !equals {
                        self.default = Some(given());
                    }
                }
                _ if has_modifier(n, Kind::ExportKeyword) => {
                    self.module = true;
                    let default = has_modifier(n, Kind::DefaultKeyword);
                    if n.kind() == Kind::VariableStatement {
                        for d in variables(n) {
                            let whole = d.name().is_some_and(|x| x.kind() == Kind::Identifier);
                            for x in bound(d.name()) {
                                let Some(name) = name_text(Some(x)) else {
                                    continue;
                                };
                                self.give(name, line_of(sf, start(x)));
                                self.values.insert(name.into());
                                if !whole {
                                    self.destructured.insert(name.into());
                                }
                                self.own.entry(name.into()).or_default().push(Own {
                                    name: name.into(),
                                    first: line_of(sf, start(d)).min(first),
                                    last: line_of(sf, end(d)),
                                });
                            }
                        }
                        continue;
                    }
                    let local = name_text(n.name()).unwrap_or("default");
                    let name = if default { "default" } else { local };
                    if n.kind() == Kind::ImportEqualsDeclaration {
                        let of = n.as_import_equals_declaration().module_reference;
                        if of.kind() != Kind::ExternalModuleReference {
                            self.stands_for.insert(name.into(), declared_at(sf, of));
                        }
                    }
                    self.give(name, first);
                    let module = (n.kind() == Kind::ImportEqualsDeclaration)
                        .then(|| n.as_import_equals_declaration().module_reference)
                        .filter(|of| of.kind() == Kind::ExternalModuleReference)
                        .and_then(first_string);
                    if is_type_declaration(n) {
                    } else if let Some((at, spec)) = module.zip(name_text(module)) {
                        let file = wanted(line_of(sf, start(at)), spec);
                        self.required.insert(name.into(), file);
                    } else {
                        self.values.insert(name.into());
                    }
                    self.own.entry(local.into()).or_default().push(Own {
                        name: name.into(),
                        first,
                        last,
                    });
                }
                _ => {}
            }
        }
    }

    fn faults(&mut self, sf: P<SourceFile>, text: &str) {
        // what the parser says of types in a JavaScript file (js_diagnostics) is no error of the syntax
        let all = sf.diagnostics();
        if all.is_empty() {
            return;
        }
        let lines: Vec<&str> = text.lines().collect();
        let forms: Vec<(u32, u32, P<Node>)> = children(sf.as_node())
            .into_iter()
            .filter(|n| {
                matches!(n.kind(), Kind::ExportDeclaration | Kind::ExportAssignment)
                    || has_modifier(*n, Kind::ExportKeyword)
            })
            .map(|n| {
                // what a function or class does inside is no export form
                let body = children(n)
                    .into_iter()
                    .find(|c| matches!(c.kind(), Kind::Block | Kind::ModuleBlock))
                    .or_else(|| n.members_or_none());
                (start(n), body.map_or(end(n), start), n)
            })
            .collect();
        for d in all {
            let at = d.pos().unwrap_or_default();
            let form = forms.iter().find(|f| f.0 <= at && at <= f.1);
            if let Some(f) = form {
                self.broken.insert(canon(sf, f.2, false));
            }
            let line = line_of(sf, at.min(end(sf.as_node())));
            self.faults.push(Fault {
                code: d.code(),
                line: lines
                    .get(line as usize - 1)
                    .map_or(String::new(), |l| l.trim().to_string()),
                in_export: form.is_some(),
            });
        }
    }

    /// Imports that are no statement: import(), require() and import types.
    fn calls(&mut self, sf: P<SourceFile>) {
        walk(sf.as_node(), &mut |n| {
            let argument = match n.kind() {
                Kind::CallExpression => {
                    let callee = n.expression();
                    let asks = callee.is_some_and(|c| {
                        c.kind() == Kind::ImportKeyword
                            || c.kind() == Kind::Identifier && c.text() == "require"
                    });
                    n.arguments().first().copied().filter(|_| asks)
                }
                Kind::ImportType | Kind::ExternalModuleReference => first_string(n),
                _ => None,
            };
            if let (Some(at), Some(spec)) = (argument, name_text(argument)) {
                self.imports.push(Import {
                    line: line_of(sf, start(at)),
                    spec: spec.into(),
                    default: false,
                    whole: true,
                });
            }
            true
        });
    }
}

trait Body {
    fn members_or_none(&self) -> Option<P<Node>>;
}

impl Body for P<Node> {
    /// The first member of a class, interface or enum.
    fn members_or_none(&self) -> Option<P<Node>> {
        matches!(
            self.kind(),
            Kind::ClassDeclaration | Kind::InterfaceDeclaration | Kind::EnumDeclaration
        )
        .then(|| self.members().first().copied())
        .flatten()
    }
}

/// Visits every node below one in source order; what visit refuses is not entered.
fn walk(root: P<Node>, visit: &mut dyn FnMut(P<Node>) -> bool) {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if visit(n) {
            stack.extend(children(n).into_iter().rev());
        }
    }
}

fn first_string(n: P<Node>) -> Option<P<Node>> {
    let mut out = None;
    walk(n, &mut |x| {
        if out.is_none() && x.kind() == Kind::StringLiteral {
            out = Some(x);
        }
        out.is_none()
    });
    out
}

fn is_wrapper(k: Kind) -> bool {
    crate::rules::config_ast::is_wrapper(k)
}

/// The expression inside parentheses, casts, satisfies and !.
fn unwrapped(mut n: P<Node>) -> P<Node> {
    while is_wrapper(n.kind()) {
        let Some(inner) = expression(n) else { break };
        n = inner;
    }
    n
}

/// The node around an expression, parentheses and casts left out, and the outermost of those.
fn around(mut n: P<Node>) -> (Option<P<Node>>, P<Node>) {
    loop {
        match n.parent() {
            Some(p) if is_wrapper(p.kind()) => n = p,
            p => return (p, n),
        }
    }
}

/// The names a name or a pattern binds.
fn bound(name: Option<P<Node>>) -> Vec<P<Node>> {
    let mut out = Vec::new();
    let mut todo: Vec<P<Node>> = name.into_iter().collect();
    while let Some(n) = todo.pop() {
        match n.kind() {
            Kind::Identifier => out.push(n),
            Kind::ObjectBindingPattern | Kind::ArrayBindingPattern => {
                let elements = n.elements().iter().rev();
                todo.extend(
                    elements
                        .filter(|e| e.kind() == Kind::BindingElement)
                        .filter_map(|e| e.name()),
                );
            }
            _ => {}
        }
    }
    out
}

fn variables(statement: P<Node>) -> Vec<P<Node>> {
    children(statement)
        .into_iter()
        .filter(|c| c.kind() == Kind::VariableDeclarationList)
        .flat_map(children)
        .filter(|d| d.kind() == Kind::VariableDeclaration)
        .collect()
}

/// Whether a statement declares a value for certain; a namespace does when something in it does.
fn declares_value(n: P<Node>) -> bool {
    match n.kind() {
        Kind::VariableStatement
        | Kind::FunctionDeclaration
        | Kind::ClassDeclaration
        | Kind::EnumDeclaration => true,
        Kind::ModuleDeclaration => children(n).into_iter().any(|c| match c.kind() {
            Kind::ModuleBlock => children(c).into_iter().any(declares_value),
            Kind::ModuleDeclaration => declares_value(c),
            _ => false,
        }),
        _ => false,
    }
}

/// Whether a statement declares a type and no value.
fn is_type_declaration(n: P<Node>) -> bool {
    match n.kind() {
        Kind::InterfaceDeclaration | Kind::TypeAliasDeclaration => true,
        Kind::ImportEqualsDeclaration => n.as_import_equals_declaration().is_type_only,
        _ => false,
    }
}

/// The names a top-level statement declares.
fn declarations(n: P<Node>) -> Vec<P<Node>> {
    match n.kind() {
        Kind::VariableStatement => variables(n)
            .into_iter()
            .flat_map(|d| bound(d.name()))
            .collect(),
        Kind::FunctionDeclaration
        | Kind::ClassDeclaration
        | Kind::InterfaceDeclaration
        | Kind::TypeAliasDeclaration
        | Kind::EnumDeclaration
        | Kind::ModuleDeclaration => n.name().into_iter().collect(),
        _ => vec![],
    }
}

/// The statements that declare what a name like a.b stands for, in the namespaces of the file.
fn declared_at(sf: P<SourceFile>, path: P<Node>) -> Vec<(String, Place, Place)> {
    let path: String = text_of(sf, path).split_whitespace().collect();
    let mut steps: Vec<&str> = path.split('.').collect();
    let last = steps.pop().unwrap_or_default();
    let mut scope = children(sf.as_node());
    for step in steps {
        scope = scope
            .into_iter()
            .filter(|n| n.kind() == Kind::ModuleDeclaration && name_text(n.name()) == Some(step))
            .flat_map(children)
            .flat_map(|n| match n.kind() {
                Kind::ModuleBlock => children(n),
                // namespace a.b { }
                Kind::ModuleDeclaration => vec![n],
                _ => vec![],
            })
            .collect();
    }
    scope
        .into_iter()
        .filter(|n| {
            declarations(*n)
                .into_iter()
                .any(|d| name_text(Some(d)) == Some(last))
        })
        .map(|n| {
            let r = range_of(sf, start(n), end(n));
            let to = (r.end_line, r.end_col);
            (last.to_string(), (r.start_line, r.start_col), to)
        })
        .collect()
}

/// An expression without layout and comments; bodies: with the bodies of the functions in it.
fn canon(sf: P<SourceFile>, root: P<Node>, bodies: bool) -> String {
    let mut out = String::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if !bodies && n.kind() == Kind::Block && n.parent().is_some_and(ast::is_function_like) {
            out.push_str("{} ");
            continue;
        }
        let below = children(n);
        if below.is_empty() {
            out.push_str(&text_of(sf, n));
            out.push(' ');
        } else {
            out.push_str(&format!("{:?}{}", n.kind(), below.len()));
            if n.kind() == Kind::PrefixUnaryExpression {
                out.extend(text_of(sf, n).chars().next());
            }
            out.push(' ');
        }
        stack.extend(below.into_iter().rev());
    }
    out
}

/// The keys of an object literal; what gives keys no text shows stands under others.
fn keys(sf: P<SourceFile>, object: P<Node>) -> Listed {
    let mut out = Listed {
        any: true,
        ..Listed::default()
    };
    for p in object.properties() {
        let name = p.name().and_then(|n| {
            if n.kind() == Kind::ComputedPropertyName {
                expression(n).filter(|e| e.kind() == Kind::StringLiteral)
            } else {
                Some(n)
            }
        });
        match name_text(name) {
            Some(k) if p.kind() != Kind::SpreadAssignment => {
                out.names.entry(k.into()).or_insert(line_of(sf, start(*p)));
                if p.kind() == Kind::PropertyAssignment && p.initializer().is_some_and(is_blank) {
                    out.blank.insert(k.into());
                }
            }
            _ => out.others.push(canon(sf, *p, false)),
        }
    }
    out.others.sort();
    out
}

/// What a name of a CommonJS file stands for.
#[derive(Clone, Copy, PartialEq)]
enum Object {
    Module,
    Exports,
}

/// A call, the function it calls, and how many arguments stand before its own.
type Called = (P<Node>, P<Node>, usize);

/// What the walk over the uses of module.exports keeps. The text does not show when the body of a function runs whose
/// call is not followed: what stands there holds wherever it stands.
#[derive(Default)]
struct Reading {
    /// exports.x is no longer what users get: module.exports is another object, until one is set to the other again.
    apart: bool,
    /// That happens on a condition.
    maybe: bool,
    /// The body of a function sets one of the two to the other.
    rejoined: bool,
    /// What bodies of functions set to void 0, and parts of them that are not read; with each, whether it is written
    /// as exports, not as module.exports.
    marks: Vec<(String, bool)>,
    parts: Vec<(String, bool, Gives)>,
    /// The text of what stands on a condition or in a function, in the order of the source.
    texts: Vec<String>,
    /// Listed.returns of what bodies of functions give.
    returns: Vec<String>,
    /// TypeScript marks what it makes from an ES module: Object.defineProperty(exports, "__esModule", ...).
    marked: bool,
}

impl Reading {
    /// One of the two is set to the other: in the body of a function (late), always, or on a condition.
    fn join(&mut self, late: bool, always: bool) {
        if late {
            self.rejoined = true;
        } else if always {
            self.apart = false;
        } else {
            self.maybe = true;
        }
    }

    /// Whether exports.x means nothing for certain.
    fn parted(&self) -> bool {
        self.apart && !self.rejoined && !self.maybe
    }
}

/// What the uses of a variable do with the object it holds.
#[derive(Default)]
struct Touched {
    /// Other values the variable gets.
    set: Vec<P<Node>>,
    /// The text of uses that may change the object, in the order of the source.
    texts: Vec<String>,
}

struct CommonJs {
    sf: P<SourceFile>,
    /// By name and scope: the first declaration there.
    bindings: HashMap<&'static str, HashMap<P<Node>, P<Node>>>,
    /// Calls of a function the text shows: the function, and how many arguments stand before its own.
    called: HashMap<P<Node>, (P<Node>, usize)>,
    /// The same by function: the call that runs it.
    followed: HashMap<P<Node>, P<Node>>,
    /// Declarations that stand for the module's own object.
    aliases: HashMap<P<Node>, Object>,
    /// Parameters that stand for a function written where their own function is called.
    handed: HashMap<P<Node>, P<Node>>,
    /// By declaration: the identifiers that mean it, in the order of the source.
    uses: std::cell::OnceCell<HashMap<P<Node>, Vec<P<Node>>>>,
}

impl CommonJs {
    fn new(sf: P<SourceFile>) -> CommonJs {
        let mut out = CommonJs {
            sf,
            bindings: HashMap::new(),
            called: HashMap::new(),
            followed: HashMap::new(),
            aliases: HashMap::new(),
            handed: HashMap::new(),
            uses: std::cell::OnceCell::new(),
        };
        let mut calls: Vec<Called> = Vec::new();
        let mut by_name = Vec::new();
        let mut set = Vec::new();
        walk(sf.as_node(), &mut |n| {
            if let Some(scope) = binding_scope(n) {
                for x in names_bound(n) {
                    let scopes = out.bindings.entry(x.text()).or_default();
                    scopes.entry(scope).or_insert(n);
                }
            }
            if n.kind() == Kind::VariableDeclaration
                && n.name().is_some_and(|x| x.kind() == Kind::Identifier)
                && n.initializer().is_some()
            {
                set.push(n);
            } else if let Some((f, shift)) = called_function(n) {
                calls.push((n, f, shift));
            } else if n.kind() == Kind::CallExpression
                && let Some(callee) = n.expression().map(unwrapped)
                && callee.kind() == Kind::Identifier
            {
                by_name.push((n, callee));
            }
            true
        });
        let (more, handed) = out.handed_in(&calls, &by_name);
        calls.extend(more);
        out.handed = handed;
        out.called = calls
            .iter()
            .map(|(c, f, shift)| (*c, (*f, *shift)))
            .collect();
        out.followed = calls.iter().map(|(c, f, _)| (*f, *c)).collect();
        // an alias of an alias is one, too
        loop {
            let before = out.aliases.len();
            for d in &set {
                let value = d.initializer().expect("filtered above");
                if !out.aliases.contains_key(d)
                    && let Some(o) = out.object(value)
                {
                    out.aliases.insert(*d, o);
                }
            }
            for (c, f, shift) in &calls {
                for (i, a) in c.arguments().iter().skip(*shift).enumerate() {
                    if let Some(p) = f.parameters().get(i)
                        && !out.aliases.contains_key(p)
                        && let Some(o) = out.object(*a)
                    {
                        out.aliases.insert(*p, o);
                    }
                }
            }
            if out.aliases.len() == before {
                return out;
            }
        }
    }

    /// Calls of a parameter that stands for a function written where its own function is called, as UMD wrappers do.
    /// One that is called more than once is not followed.
    fn handed_in(
        &self,
        calls: &[Called],
        by_name: &[(P<Node>, P<Node>)],
    ) -> (Vec<Called>, HashMap<P<Node>, P<Node>>) {
        let mut functions: HashMap<P<Node>, P<Node>> = HashMap::new();
        let mut names: HashSet<&str> = HashSet::new();
        for (c, f, shift) in calls {
            for (i, a) in c.arguments().iter().skip(*shift).enumerate() {
                if let (Some(p), Some(g)) = (f.parameters().get(i), function_in(*a))
                    && let Some(name) = name_text(p.name())
                {
                    functions.insert(*p, g);
                    names.insert(name);
                }
            }
        }
        let found: Vec<(P<Node>, P<Node>)> = by_name
            .iter()
            .filter(|(_, callee)| names.contains(callee.text()))
            .filter_map(|(c, callee)| Some((*c, self.declaration(*callee)?)))
            .collect();
        let mut times: HashMap<P<Node>, usize> = HashMap::new();
        for (_, p) in &found {
            *times.entry(*p).or_default() += 1;
        }
        let once = found
            .into_iter()
            .filter(|(_, p)| times[p] == 1)
            .filter_map(|(c, p)| Some((c, *functions.get(&p)?, 0)))
            .collect();
        (once, functions)
    }

    fn uses(&self) -> &HashMap<P<Node>, Vec<P<Node>>> {
        self.uses.get_or_init(|| {
            let mut out: HashMap<P<Node>, Vec<P<Node>>> = HashMap::new();
            walk(self.sf.as_node(), &mut |n| {
                if n.kind() == Kind::Identifier
                    && let Some(d) = self.declaration(n)
                {
                    out.entry(d).or_default().push(n);
                }
                true
            });
            out
        })
    }

    /// The keys of the object an expression gives when an object literal of the file makes it: one in a variable, or
    /// one a function called there returns. What else may set keys on it stands under others.
    fn made(&self, value: P<Node>, depth: usize) -> Option<Listed> {
        let value = unwrapped(value);
        if depth > 8 {
            return None;
        }
        match value.kind() {
            Kind::ObjectLiteralExpression => Some(keys(self.sf, value)),
            Kind::Identifier => self.held(self.declaration(value)?, depth),
            Kind::CallExpression => {
                if let Some((held, how)) = self.frozen(value) {
                    // a literal that is given out so is compared as text
                    if depth == 0 && held.kind() == Kind::ObjectLiteralExpression {
                        return None;
                    }
                    let mut out = self.made(held, depth + 1)?;
                    out.others.push(how.into());
                    out.others.sort();
                    return Some(out);
                }
                let mut out = self.made(returned(self.function_of(value)?)?, depth + 1)?;
                // the text of a function written in the call would hold the object itself
                let how = if called_function(value).is_some() {
                    let own = value.arguments().iter();
                    let own: Vec<String> = own.map(|a| canon(self.sf, *a, false)).collect();
                    format!("called on the spot with {}", own.join(", "))
                } else {
                    canon(self.sf, value, false)
                };
                out.others.push(how);
                out.others.sort();
                Some(out)
            }
            _ => None,
        }
    }

    /// Where made() does not read the keys: what a function called there returns in several places or on a condition, or
    /// what "a ? b : c" gives, as one text in the order of the source. None when no object literal is among it.
    fn several(&self, value: P<Node>) -> Option<String> {
        let mut at = unwrapped(value);
        let mut texts: Vec<String> = Vec::new();
        for _ in 0..8 {
            if at.kind() == Kind::Identifier {
                let d = self.declaration(at)?;
                let named = d.name().is_some_and(|n| n.kind() == Kind::Identifier);
                if d.kind() != Kind::VariableDeclaration || !named || self.aliases.contains_key(&d)
                {
                    return None;
                }
                let mut touched = Touched::default();
                self.touch(d, d, None, &mut touched, &mut HashSet::new());
                if !touched.set.is_empty() {
                    return None;
                }
                texts.extend(touched.texts);
                at = unwrapped(d.initializer()?);
            } else if at.kind() == Kind::CallExpression {
                if let Some((held, _)) = self.frozen(at) {
                    at = held;
                    continue;
                }
                let body = body_of(self.function_of(at)?)?;
                if body.kind() != Kind::Block {
                    at = unwrapped(body);
                    continue;
                }
                let all = returns_in(body);
                match all[..] {
                    [only] if only.parent() == Some(body) => at = unwrapped(expression(only)?),
                    _ => {
                        let given = all.into_iter().map(expression).collect();
                        return self.shapes(given, texts);
                    }
                }
            } else {
                let given = arms(at);
                if given.len() < 2 {
                    return None;
                }
                return self.shapes(given.into_iter().map(Some).collect(), texts);
            }
        }
        None
    }

    /// The text of what several places give, object literals by their keys; None when there is no literal. Calls are not
    /// followed from here.
    fn shapes(&self, given: Vec<Option<P<Node>>>, mut texts: Vec<String>) -> Option<String> {
        let mut literal = false;
        // a variable that is given again is read once
        let mut seen: HashMap<P<Node>, usize> = HashMap::new();
        for value in given {
            let Some(value) = value else {
                texts.push("nothing".into());
                continue;
            };
            for n in arms(value) {
                let variable = (n.kind() == Kind::Identifier)
                    .then(|| self.declaration(n))
                    .flatten();
                if let Some(at) = variable.and_then(|d| seen.get(&d)) {
                    texts.push(format!("again {at}"));
                    continue;
                }
                let read = (!self.reaches_call(n)).then(|| self.made(n, 1)).flatten();
                let Some(k) = read else {
                    texts.push(canon(self.sf, n, false));
                    continue;
                };
                literal = true;
                if let Some(d) = variable {
                    seen.insert(d, seen.len());
                }
                let names = k.names.into_keys().filter(|x| !k.blank.contains(x));
                let names: Vec<String> = names.collect();
                texts.push(format!("{{{}}} {}", names.join(" "), k.others.join(" ")));
            }
        }
        literal.then(|| texts.join("; "))
    }

    /// Whether a value comes out of a call, itself or through variables; Object.freeze(x) and Object.seal(x) are none.
    fn reaches_call(&self, value: P<Node>) -> bool {
        let mut at = unwrapped(value);
        for _ in 0..8 {
            at = match at.kind() {
                Kind::CallExpression => match self.frozen(at) {
                    Some((held, _)) => held,
                    None => return true,
                },
                Kind::Identifier => {
                    let d = self.declaration(at);
                    let d = d.filter(|d| d.kind() == Kind::VariableDeclaration);
                    match d.and_then(|d| d.initializer()) {
                        Some(v) => unwrapped(v),
                        None => return false,
                    }
                }
                _ => return false,
            };
        }
        true
    }

    /// The object in Object.freeze(x) or Object.seal(x), which adds no keys, and which of the two it is.
    fn frozen(&self, call: P<Node>) -> Option<(P<Node>, &'static str)> {
        let callee = call.expression().map(unwrapped)?;
        if callee.kind() != Kind::PropertyAccessExpression {
            return None;
        }
        let how = member(callee).filter(|m| matches!(*m, "freeze" | "seal"))?;
        let of = callee.expression().map(unwrapped)?;
        let global = of.kind() == Kind::Identifier
            && of.text() == "Object"
            && self.declaration(of).is_none();
        let first = call.arguments().first().copied()?;
        global.then(|| (unwrapped(first), how))
    }

    /// The function a call runs: one called on the spot, one handed in, or one of the file called without arguments.
    fn function_of(&self, call: P<Node>) -> Option<P<Node>> {
        if let Some((f, _)) = self.called.get(&call) {
            return Some(*f);
        }
        let callee = call.expression().map(unwrapped)?;
        if callee.kind() != Kind::Identifier {
            return None;
        }
        let d = self.declaration(callee)?;
        match d.kind() {
            Kind::Parameter => self.handed.get(&d).copied(),
            _ if !call.arguments().is_empty() => None,
            Kind::FunctionDeclaration => Some(d),
            Kind::VariableDeclaration => {
                let mut touched = Touched::default();
                self.touch(d, d, None, &mut touched, &mut HashSet::new());
                let f = function_in(d.initializer()?)?;
                touched.set.is_empty().then_some(f)
            }
            _ => None,
        }
    }

    /// The object a variable holds; None when no object literal is put into it.
    fn held(&self, d: P<Node>, depth: usize) -> Option<Listed> {
        let named = d.name().is_some_and(|n| n.kind() == Kind::Identifier);
        if d.kind() != Kind::VariableDeclaration || !named || self.aliases.contains_key(&d) {
            return None;
        }
        let first = d.initializer();
        let literal = first
            .map(unwrapped)
            .filter(|n| n.kind() == Kind::ObjectLiteralExpression);
        let own = first.and_then(|v| self.made(v, depth + 1));
        let mut touched = Touched::default();
        self.touch(d, d, literal, &mut touched, &mut HashSet::new());
        if touched.set.is_empty() {
            let mut own = own?;
            if !touched.texts.is_empty() {
                own.others.push(touched.texts.join("; "));
                own.others.sort();
            }
            return Some(own);
        }
        // it is set again: which of the objects is given is not read
        let is_literal = |n: &P<Node>| unwrapped(*n).kind() == Kind::ObjectLiteralExpression;
        if own.is_none() && !touched.set.iter().any(is_literal) {
            return None;
        }
        let shape = |n: P<Node>| {
            if !is_literal(&n) {
                return canon(self.sf, n, false);
            }
            let k = keys(self.sf, unwrapped(n));
            let names: Vec<String> = k.names.into_keys().collect();
            format!("{{{}}} {}", names.join(" "), k.others.join(" "))
        };
        let mut texts: Vec<String> = first.into_iter().chain(touched.set).map(shape).collect();
        texts.extend(touched.texts);
        Some(Listed {
            any: true,
            others: vec![texts.join("; ")],
            ..Listed::default()
        })
    }

    /// Reads the uses of a variable that holds an object, and of others that get it: root is the first one.
    fn touch(
        &self,
        d: P<Node>,
        root: P<Node>,
        literal: Option<P<Node>>,
        out: &mut Touched,
        seen: &mut HashSet<P<Node>>,
    ) {
        if !seen.insert(d) {
            return;
        }
        let text = |n: P<Node>| canon(self.sf, n, false);
        for n in self.uses().get(&d).into_iter().flatten().copied() {
            let Some(parent) = n.parent().filter(|p| *p != d || d.name() != Some(n)) else {
                continue;
            };
            if parent.kind() == Kind::VariableDeclaration && parent.name() == Some(n) {
                // var api = ..; var api = ..;
                match parent.initializer() {
                    Some(v) if d == root => out.set.push(v),
                    Some(v) => out.texts.push(text(v)),
                    None => {}
                }
                continue;
            }
            if !is_value(n) {
                continue;
            }
            let (Some(p), outer) = around(n) else {
                continue;
            };
            match p.kind() {
                Kind::ExportAssignment
                | Kind::ExpressionStatement
                | Kind::IfStatement
                | Kind::WhileStatement
                | Kind::DoStatement
                | Kind::TypeOfExpression
                | Kind::TypeQuery
                | Kind::PrefixUnaryExpression
                | Kind::SpreadAssignment => {}
                Kind::ReturnStatement if function_around(n) == function_around(root) => {}
                Kind::VariableDeclaration if p.initializer() == Some(outer) => {
                    // a pattern only reads
                    if p.name().is_some_and(|x| x.kind() == Kind::Identifier) {
                        self.touch(p, root, literal, out, seen);
                    }
                }
                Kind::PropertyAccessExpression | Kind::ElementAccessExpression
                    if p.expression() == Some(outer) =>
                {
                    if let Some(use_of) = self.sets_key(p, literal) {
                        out.texts.push(text(use_of));
                    }
                }
                Kind::BinaryExpression => {
                    let b = p.as_binary_expression();
                    let op = b.operator_token.kind();
                    if ast::is_assignment_operator(op) && b.left == outer {
                        if d == root {
                            out.set.push(b.right());
                        } else {
                            out.texts.push(text(p));
                        }
                    } else if op == Kind::EqualsToken {
                        // module.exports = api, and module.exports.default = api
                        let left = unwrapped(b.left);
                        let given = self.object(left) == Some(Object::Exports)
                            || matches!(
                                left.kind(),
                                Kind::PropertyAccessExpression | Kind::ElementAccessExpression
                            ) && left
                                .expression()
                                .is_some_and(|o| self.object(o) == Some(Object::Exports));
                        if !given {
                            out.texts.push(text(p));
                        }
                    } else if !matches!(
                        op,
                        Kind::EqualsEqualsToken
                            | Kind::EqualsEqualsEqualsToken
                            | Kind::ExclamationEqualsToken
                            | Kind::ExclamationEqualsEqualsToken
                            | Kind::InKeyword
                            | Kind::InstanceOfKeyword
                    ) {
                        out.texts.push(text(p));
                    }
                }
                // one more object that holds it: its other elements say nothing
                Kind::ArrayLiteralExpression => out.texts.push(format!("[{}]", n.text())),
                _ => out.texts.push(text(p)),
            }
        }
    }

    /// The expression that may change the keys of an object through one access to it; None for a plain read.
    fn sets_key(&self, access: P<Node>, literal: Option<P<Node>>) -> Option<P<Node>> {
        let (q, outer) = around(access);
        let q = q?;
        let changes = match q.kind() {
            Kind::BinaryExpression => {
                let b = q.as_binary_expression();
                b.left == outer && ast::is_assignment_operator(b.operator_token.kind())
            }
            Kind::DeleteExpression | Kind::PostfixUnaryExpression => true,
            Kind::PrefixUnaryExpression => {
                let text = text_of(self.sf, q);
                text.starts_with("++") || text.starts_with("--")
            }
            Kind::CallExpression if q.expression() == Some(outer) => {
                let plain = member(access)
                    .zip(literal)
                    .is_some_and(|(name, object)| self.without_this(object, name));
                !plain
            }
            // [api.b] = [b]
            Kind::ArrayLiteralExpression | Kind::PropertyAssignment => {
                let mut at = q;
                while let Some(p) = at.parent()
                    && matches!(
                        p.kind(),
                        Kind::ArrayLiteralExpression
                            | Kind::ObjectLiteralExpression
                            | Kind::PropertyAssignment
                    )
                {
                    at = p;
                }
                let (to, at) = around(at);
                return to.filter(|p| {
                    p.kind() == Kind::BinaryExpression
                        && p.as_binary_expression().left == at
                        && p.as_binary_expression().operator_token.kind() == Kind::EqualsToken
                });
            }
            _ => false,
        };
        changes.then_some(q)
    }

    /// Whether the text shows that a method of an object literal does not use "this".
    fn without_this(&self, object: P<Node>, name: &str) -> bool {
        let mut found =
            object.properties().iter().copied().filter(|p| {
                p.kind() == Kind::SpreadAssignment || name_text(p.name()) == Some(name)
            });
        let (Some(p), None) = (found.next(), found.next()) else {
            return false;
        };
        let of = |id: P<Node>| {
            let d = self.declaration(id)?;
            match d.kind() {
                Kind::FunctionDeclaration => Some(d),
                Kind::VariableDeclaration => function_in(d.initializer()?),
                _ => None,
            }
        };
        let f = match p.kind() {
            Kind::MethodDeclaration => Some(p),
            Kind::ShorthandPropertyAssignment => p.name().and_then(of),
            Kind::PropertyAssignment => p.initializer().map(unwrapped).and_then(|v| {
                if v.kind() == Kind::Identifier {
                    of(v)
                } else {
                    function_in(v)
                }
            }),
            _ => None,
        };
        let Some(f) = f else { return false };
        let mut plain = true;
        walk(f, &mut |n| {
            plain &= n.kind() != Kind::ThisKeyword;
            plain
        });
        plain
    }

    /// The declaration an identifier means; None when no scope around it binds the name.
    fn declaration(&self, id: P<Node>) -> Option<P<Node>> {
        let scopes = self.bindings.get(id.text())?;
        let mut at = Some(id);
        while let Some(n) = at {
            if let Some(d) = scopes.get(&n) {
                return Some(*d);
            }
            at = n.parent();
        }
        None
    }

    /// Whether an expression is the module's own object.
    fn object(&self, n: P<Node>) -> Option<Object> {
        let n = unwrapped(n);
        match n.kind() {
            Kind::Identifier => match self.declaration(n) {
                Some(d) => self.aliases.get(&d).copied(),
                None if n.text() == "exports" => Some(Object::Exports),
                None if n.text() == "module" => Some(Object::Module),
                None => None,
            },
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression => {
                let of = n.expression()?;
                (member(n) == Some("exports") && self.object(of) == Some(Object::Module))
                    .then_some(Object::Exports)
            }
            Kind::BinaryExpression => {
                let b = n.as_binary_expression();
                if b.operator_token.kind() != Kind::EqualsToken {
                    return None;
                }
                // "module.exports = {}" is the new object
                self.object(b.right())
                    .or_else(|| self.whole(b.left).then_some(Object::Exports))
            }
            _ => None,
        }
    }

    /// Whether an expression is written as module.exports.
    fn whole(&self, n: P<Node>) -> bool {
        let n = unwrapped(n);
        n.kind() != Kind::Identifier
            && n.kind() != Kind::BinaryExpression
            && self.object(n) == Some(Object::Exports)
    }

    fn read(&self) -> Listed {
        let mut out = Listed::default();
        let mut state = Reading::default();
        walk(self.sf.as_node(), &mut |n| {
            if !is_value(n)
                || self.object(n) != Some(Object::Exports)
                || n.kind() == Kind::BinaryExpression
            {
                return true;
            }
            let bare = n.kind() == Kind::Identifier && self.declaration(n).is_none();
            self.reference(n, bare, &mut state, &mut out);
            false
        });
        // exports.x in a body means nothing once module.exports is another object
        let live = |bare: bool| !bare || !state.parted();
        for (text, bare, gives) in &state.parts {
            if live(*bare) {
                out.others.push(text.clone());
                out.gives.insert(gives.clone());
            }
        }
        for (name, bare) in &state.marks {
            let given = out.names.contains_key(name)
                || out.perhaps.get(name).is_some_and(|places| *places > 0)
                || out.may_give(name);
            if live(*bare) && given {
                out.taken_back.entry(name.clone()).or_default().1 += 1;
            }
        }
        out.others.sort();
        out.unread = out.others.clone();
        // not in unread: a name that is lost without them stays lost
        out.returns.append(&mut state.returns);
        out.by_text = !out.returns.is_empty();
        out.others
            .extend(out.returns.iter().map(|r| format!("returns {r}")));
        // hand-written text has more forms than the rules know: there every change of such an assignment counts, also
        // of their order, as the last one decides. A file with the mark on one side only differs by it.
        if state.marked {
            out.others.push("__esModule".into());
        } else if !state.texts.is_empty() {
            out.by_text = true;
            // an empty part ends what is not read: a text on one side of it is not the same on the other
            out.others.push(String::new());
            out.others.append(&mut state.texts);
        }
        out
    }

    /// Whether a variable keeps the value of its declaration for certain: beside one use it is only compared, as in
    /// "if (v !== undefined) module.exports = v".
    fn only_compared(&self, variable: P<Node>, used: P<Node>) -> bool {
        let Some(name) = name_text(variable.name()) else {
            return false;
        };
        let mut only = true;
        walk(
            binding_scope(variable).unwrap_or(self.sf.as_node()),
            &mut |n| {
                if n.kind() == Kind::Identifier
                    && n.text() == name
                    && n != used
                    && n.parent() != Some(variable)
                    && self.declaration(n) == Some(variable)
                {
                    only &= around(n).0.is_some_and(|p| {
                        p.kind() == Kind::BinaryExpression
                            && matches!(
                                p.as_binary_expression().operator_token.kind(),
                                Kind::EqualsEqualsToken
                                    | Kind::EqualsEqualsEqualsToken
                                    | Kind::ExclamationEqualsToken
                                    | Kind::ExclamationEqualsEqualsToken
                            )
                    });
                }
                only
            },
        );
        only
    }

    /// What the value of an assignment to module.exports may give, when it is not read. A UMD wrapper assigns what its
    /// factory returns: nothing, when that has no "return x".
    fn gives(&self, value: P<Node>) -> Gives {
        let value = unwrapped(value);
        let call = (value.kind() == Kind::Identifier)
            .then(|| self.declaration(value))
            .flatten()
            .filter(|d| d.kind() == Kind::VariableDeclaration && self.only_compared(*d, value))
            .and_then(|d| d.initializer())
            .map(unwrapped);
        let Some((f, _)) = call.and_then(|c| self.called.get(&c)) else {
            return Gives::Any;
        };
        let mut returns = !children(*f).iter().any(|c| c.kind() == Kind::Block);
        walk(*f, &mut |n| {
            returns |= n.kind() == Kind::ReturnStatement && expression(n).is_some();
            n == *f || !ast::is_function_like(n)
        });
        if returns { Gives::Any } else { Gives::Nothing }
    }

    /// Whether a node stands in the body of a function whose call is not followed, or in the value of a field, which
    /// runs with "new".
    fn deferred(&self, n: P<Node>) -> bool {
        let mut at = n;
        while let Some(p) = at.parent() {
            if p.kind() == Kind::PropertyDeclaration
                && !has_modifier(p, Kind::StaticKeyword)
                && p.initializer() == Some(at)
            {
                return true;
            }
            // a computed key runs where the class or object stands, not with the method it names
            let key = at.kind() == Kind::ComputedPropertyName;
            at = p;
            if ast::is_function_like(p) && !key {
                match self.followed.get(&p) {
                    Some(call) => at = *call,
                    None => return true,
                }
            }
        }
        false
    }

    /// Reads one use of the exports object.
    fn reference(&self, n: P<Node>, bare: bool, state: &mut Reading, out: &mut Listed) {
        let late = self.deferred(n);
        let (Some(p), n) = around(n) else { return };
        let line = |x: P<Node>| line_of(self.sf, start(x));
        let unread = |part: P<Node>, gives: Gives, state: &mut Reading, out: &mut Listed| {
            let text = canon(self.sf, part, false);
            if late || !unconditional(part) {
                state.texts.push(text.clone());
            }
            if late {
                state.parts.push((text, bare, gives));
            } else {
                out.others.push(text);
                out.gives.insert(gives);
            }
        };
        match p.kind() {
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression
                if p.expression() == Some(n) =>
            {
                let (Some(q), access) = around(p) else { return };
                let assigned = q.kind() == Kind::BinaryExpression
                    && q.as_binary_expression().left == access
                    && ast::is_assignment_operator(q.as_binary_expression().operator_token.kind());
                if q.kind() == Kind::DeleteExpression {
                    out.any = true;
                    unread(q, Gives::Nothing, state, out);
                } else if assigned {
                    out.any = true;
                    let plain = q.as_binary_expression().operator_token.kind() == Kind::EqualsToken;
                    match member(p) {
                        Some(name) if plain && unconditional(q) => {
                            if bare && state.apart {
                                // joined on a condition: so is a value, and void 0 may take one back
                                if state.parted() {
                                    return;
                                }
                                let places = out.perhaps.entry(name.into()).or_default();
                                if gives_value(q) {
                                    *places += 1;
                                } else if *places > 0
                                    || out.names.contains_key(name)
                                    || out.may_give(name)
                                {
                                    out.taken_back.entry(name.into()).or_default().0 += 1;
                                }
                                return;
                            }
                            // what is set whatever happens settles what conditions did before
                            out.taken_back.remove(name);
                            if gives_value(q) {
                                out.emptied.remove(name);
                                out.blank.remove(name);
                                out.names.entry(name.into()).or_insert(line(p));
                            } else {
                                // the last one decides, also over what a condition set before
                                out.names.remove(name);
                                out.perhaps.remove(name);
                                out.blank.insert(name.into());
                                if out.may_give(name) {
                                    out.emptied.insert(name.into());
                                }
                            }
                        }
                        Some(name) if plain => {
                            state.texts.push(canon(self.sf, q, false));
                            let places = out.perhaps.entry(name.into()).or_default();
                            if gives_value(q) {
                                *places += 1;
                            } else if late {
                                state.marks.push((name.into(), bare));
                            } else if *places > 0
                                || out.names.contains_key(name)
                                || !(bare && state.parted()) && out.may_give(name)
                            {
                                out.taken_back.entry(name.into()).or_default().0 += 1;
                            }
                        }
                        name => {
                            let gives = name.map_or(Gives::Any, |n| Gives::Name(n.into()));
                            unread(q, gives, state, out);
                        }
                    }
                }
            }
            Kind::BinaryExpression
                if p.as_binary_expression().left == n
                    && p.as_binary_expression().operator_token.kind() == Kind::EqualsToken =>
            {
                let value = p.as_binary_expression().right();
                out.any = true;
                if self.object(value) == Some(Object::Exports) {
                    if !unconditional(p) {
                        state.texts.push(canon(self.sf, p, false));
                    }
                    state.join(late, unconditional(p));
                    return;
                }
                let elsewhere = (unwrapped(value).kind() != Kind::ObjectLiteralExpression
                    && self.whole(n))
                .then(|| self.made(value, 0))
                .flatten();
                // beside the text of the value, which is compared as before
                let several = (elsewhere.is_none() && self.whole(n))
                    .then(|| self.several(value))
                    .flatten();
                if !self.whole(n) || !unconditional(p) {
                    if late {
                        state.returns.extend(several);
                    } else {
                        out.returns.extend(several);
                    }
                    if let Some(k) = elsewhere {
                        for name in k.names.into_keys().filter(|x| !k.blank.contains(x)) {
                            *out.perhaps.entry(name).or_default() += 1;
                        }
                        for text in k.others {
                            state.texts.push(text.clone());
                            if late {
                                state.parts.push((text, bare, Gives::Any));
                            } else {
                                out.others.push(text);
                                out.gives.insert(Gives::Any);
                            }
                        }
                    }
                    // module.exports = exports = ...
                    let outer = around(p).0.filter(|q| q.kind() == Kind::BinaryExpression);
                    if bare && outer.is_some_and(|q| self.whole(q.as_binary_expression().left)) {
                        state.join(late, unconditional(p));
                    }
                    unread(p, self.gives(value), state, out);
                    return;
                }
                out.names.clear();
                out.blank.clear();
                out.taken_back.clear();
                out.perhaps.clear();
                out.others.clear();
                out.returns.clear();
                out.returns.extend(several);
                out.gives.clear();
                out.emptied.clear();
                // "exports = module.exports = ..." keeps both one object
                let chained = around(p).0.is_some_and(|q| {
                    q.kind() == Kind::BinaryExpression
                        && self.object(q.as_binary_expression().left) == Some(Object::Exports)
                });
                state.apart = !chained;
                state.maybe = false;
                let object = unwrapped(value);
                let read = (object.kind() == Kind::ObjectLiteralExpression)
                    .then(|| keys(self.sf, object))
                    .filter(|k| k.others.is_empty())
                    .or(elsewhere);
                match read {
                    Some(k) => {
                        if !k.others.is_empty() {
                            out.gives.insert(Gives::Any);
                        }
                        out.others = k.others;
                        out.names = k.names;
                        out.names.retain(|name, _| !k.blank.contains(name));
                        out.blank = k.blank;
                    }
                    None => {
                        out.others.push(canon(self.sf, value, false));
                        out.gives.insert(self.gives(value));
                    }
                }
            }
            Kind::CallExpression | Kind::NewExpression if p.expression() != Some(n) => {
                // a function whose call is followed is read through its parameter
                if !self.called.contains_key(&p) {
                    out.any = true;
                    // Object.defineProperty(exports, "x", ...) gives x and nothing else
                    let defined = p
                        .expression()
                        .map(unwrapped)
                        .filter(|c| c.kind() == Kind::PropertyAccessExpression)
                        .filter(|c| member(*c) == Some("defineProperty"))
                        .and_then(|_| p.arguments().get(1).copied())
                        .filter(|a| a.kind() == Kind::StringLiteral);
                    let of = p.expression().map(unwrapped).filter(|_| defined.is_some());
                    let object = of.and_then(|c| c.expression()).map(unwrapped);
                    state.marked |= !late
                        && name_text(defined) == Some("__esModule")
                        && p.arguments().first().copied() == Some(n)
                        && object.is_some_and(|o| {
                            o.kind() == Kind::Identifier
                                && o.text() == "Object"
                                && self.declaration(o).is_none()
                        });
                    let gives = name_text(defined).map_or(Gives::Any, |n| Gives::Name(n.into()));
                    unread(p, gives, state, out);
                }
            }
            _ => {}
        }
    }
}

/// Whether an expression is void 0 or undefined.
fn is_blank(n: P<Node>) -> bool {
    let n = unwrapped(n);
    n.kind() == Kind::VoidExpression || n.kind() == Kind::Identifier && n.text() == "undefined"
}

/// Whether an assignment gives a value: "a = b = void 0", as TypeScript writes it ahead of the real one, does not.
fn gives_value(assignment: P<Node>) -> bool {
    let mut n = assignment;
    while n.kind() == Kind::BinaryExpression
        && n.as_binary_expression().operator_token.kind() == Kind::EqualsToken
    {
        n = unwrapped(n.as_binary_expression().right());
    }
    !is_blank(n)
}

/// The name an access takes, when the text shows it.
fn member(n: P<Node>) -> Option<&'static str> {
    if n.kind() == Kind::ElementAccessExpression {
        let a = n.as_element_access_expression().argument_expression;
        return name_text(Some(a)).filter(|_| a.kind() != Kind::Identifier);
    }
    name_text(n.name())
}

/// Whether an identifier or access stands where a value is used.
fn is_value(n: P<Node>) -> bool {
    match n.kind() {
        Kind::PropertyAccessExpression | Kind::ElementAccessExpression => true,
        Kind::Identifier => n.parent().is_some_and(|p| match p.kind() {
            Kind::PropertyAccessExpression => p.expression() == Some(n),
            Kind::PropertyAssignment => p.initializer() == Some(n),
            Kind::ShorthandPropertyAssignment => true,
            Kind::ImportSpecifier
            | Kind::ExportSpecifier
            | Kind::QualifiedName
            | Kind::JsxAttribute => false,
            // of an assignment or a call the tree makes a name of its own
            _ => decl_name(p) != Some(n),
        }),
        _ => false,
    }
}

/// The function a node stands in.
fn function_around(n: P<Node>) -> Option<P<Node>> {
    let mut at = n.parent();
    while let Some(p) = at.filter(|p| !ast::is_function_like(*p)) {
        at = p.parent();
    }
    at
}

/// The body of a function whose call gives what it returns: an async function gives a promise, a generator an iterator.
fn body_of(f: P<Node>) -> Option<P<Node>> {
    let below = children(f);
    if has_modifier(f, Kind::AsyncKeyword) || below.iter().any(|c| c.kind() == Kind::AsteriskToken)
    {
        return None;
    }
    let body = below.last().copied()?;
    (body.kind() == Kind::Block || f.kind() == Kind::ArrowFunction).then_some(body)
}

/// The "return" statements of a body, without those of functions in it.
fn returns_in(body: P<Node>) -> Vec<P<Node>> {
    let mut found = Vec::new();
    walk(body, &mut |n| {
        if n.kind() == Kind::ReturnStatement {
            found.push(n);
        }
        !ast::is_function_like(n)
    });
    found
}

/// What an expression may give, in the order of the source: both arms of "a ? b : c", both sides of "||", "&&", "??".
fn arms(value: P<Node>) -> Vec<P<Node>> {
    let mut out = Vec::new();
    let mut stack = vec![value];
    while let Some(n) = stack.pop() {
        let n = unwrapped(n);
        if n.kind() == Kind::ConditionalExpression {
            let c = n.as_conditional_expression();
            stack.extend([c.when_false, c.when_true]);
        } else if n.kind() == Kind::BinaryExpression
            && matches!(
                n.as_binary_expression().operator_token.kind(),
                Kind::BarBarToken | Kind::AmpersandAmpersandToken | Kind::QuestionQuestionToken
            )
        {
            let b = n.as_binary_expression();
            stack.extend([b.right(), b.left]);
        } else {
            out.push(n);
        }
    }
    out
}

/// What a function returns for certain: its only "return", directly in its body, or the expression of an arrow.
fn returned(f: P<Node>) -> Option<P<Node>> {
    let body = body_of(f)?;
    if body.kind() != Kind::Block {
        return Some(body);
    }
    let found = returns_in(body);
    let [only] = found[..] else { return None };
    expression(only).filter(|_| only.parent() == Some(body))
}

fn function_in(n: P<Node>) -> Option<P<Node>> {
    let n = unwrapped(n);
    matches!(n.kind(), Kind::FunctionExpression | Kind::ArrowFunction).then_some(n)
}

/// The function an expression calls on the spot, and how many arguments stand before its own.
fn called_function(call: P<Node>) -> Option<(P<Node>, usize)> {
    if call.kind() != Kind::CallExpression {
        return None;
    }
    let callee = unwrapped(call.expression()?);
    if let Some(f) = function_in(callee) {
        return Some((f, 0));
    }
    (callee.kind() == Kind::PropertyAccessExpression && member(callee) == Some("call"))
        .then(|| Some((function_in(callee.expression()?)?, 1)))
        .flatten()
}

/// Whether an expression is evaluated once, whatever happens, when the file is loaded.
fn unconditional(mut n: P<Node>) -> bool {
    while let Some(p) = n.parent() {
        let always = match p.kind() {
            Kind::SourceFile => return true,
            Kind::ExpressionStatement
            | Kind::VariableStatement
            | Kind::VariableDeclarationList
            | Kind::VariableDeclaration
            | Kind::PrefixUnaryExpression
            | Kind::VoidExpression
            | Kind::CallExpression
            | Kind::PropertyAccessExpression => true,
            Kind::BinaryExpression => {
                let b = p.as_binary_expression();
                b.left == n
                    || matches!(
                        b.operator_token.kind(),
                        Kind::EqualsToken | Kind::CommaToken
                    )
            }
            Kind::Block => p.parent().is_some_and(|q| {
                ast::is_function_like(q) || matches!(q.kind(), Kind::SourceFile | Kind::Block)
            }),
            Kind::FunctionExpression | Kind::ArrowFunction => {
                let mut at = p;
                while let Some(q) = at.parent()
                    && (is_wrapper(q.kind()) || q.kind() == Kind::PropertyAccessExpression)
                {
                    at = q;
                }
                at.parent()
                    .and_then(called_function)
                    .is_some_and(|(f, _)| f == p)
            }
            k => is_wrapper(k),
        };
        if !always {
            return false;
        }
        n = p;
    }
    true
}

/// The names a node binds itself.
fn names_bound(n: P<Node>) -> Vec<P<Node>> {
    match n.kind() {
        Kind::VariableDeclaration | Kind::Parameter => bound(n.name()),
        _ => n
            .name()
            .into_iter()
            .filter(|x| x.kind() == Kind::Identifier)
            .collect(),
    }
}

/// Where the names a node binds count; None for a node that binds nothing at run time.
fn binding_scope(n: P<Node>) -> Option<P<Node>> {
    let block = match n.kind() {
        Kind::Parameter => return n.parent(),
        Kind::FunctionExpression | Kind::ClassExpression => return n.name().map(|_| n),
        Kind::VariableDeclaration => {
            ast::get_combined_node_flags(n).intersects(NodeFlags::BlockScoped)
                || n.parent().is_some_and(|p| p.kind() == Kind::CatchClause)
        }
        Kind::FunctionDeclaration
        | Kind::ClassDeclaration
        | Kind::EnumDeclaration
        | Kind::ModuleDeclaration => true,
        Kind::ImportClause
        | Kind::ImportSpecifier
        | Kind::NamespaceImport
        | Kind::ImportEqualsDeclaration => false,
        _ => return None,
    };
    let mut at = n;
    while let Some(p) = at.parent() {
        // "declare" says that something else binds the name
        if at.flags().intersects(NodeFlags::Ambient) || has_modifier(at, Kind::DeclareKeyword) {
            return None;
        }
        at = p;
        if ast::is_function_like(at)
            || matches!(at.kind(), Kind::SourceFile | Kind::ModuleBlock)
            || block
                && matches!(
                    at.kind(),
                    Kind::Block
                        | Kind::ForStatement
                        | Kind::ForInStatement
                        | Kind::ForOfStatement
                        | Kind::CaseBlock
                        | Kind::CatchClause
                )
        {
            return Some(at);
        }
    }
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(file: &str, text: &str) -> Exports {
        Exports::new(file, text, &Imports::default())
    }

    #[test]
    fn a_reexport_is_read_with_its_name_and_place() {
        let e = read(
            "a.ts",
            "export { a, b as c } from \"./m\";\nexport {\n  d, // e\n  type T,\n} from \"./m\";\nexport type { U } from \"m\";\nexport * from \"m\";\nexport * as ns from \"m\";\nimport { g, type H } from \"n\";\nexport { g, H };\n/* export { x } from \"m\"; */\n",
        );
        let got: Vec<String> = e
            .reexports
            .iter()
            .map(|r| {
                format!(
                    "{}{}@{} {}",
                    if r.type_only { "type " } else { "" },
                    r.name,
                    r.line,
                    r.of
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                "a@1 a of ./m",
                "c@1 b of ./m",
                "d@3 d of ./m",
                "type T@4 T of ./m",
                "type U@6 U of m",
                "*@7 m",
                "ns@8 * of m",
                "g@10 g of n",
                "type H@10 H of n",
            ]
        );
    }

    #[test]
    fn the_names_of_commonjs_are_read_or_kept_as_text() {
        for (text, names, others) in [
            (
                "module.exports = { a, 'b': 1, async c() {}, get d() { return 1; } };",
                "a b c d",
                0,
            ),
            (
                "exports.a = 1;\nmodule.exports.b = 2;\nmodule[\"exports\"][\"c\"] = 3;",
                "a b c",
                0,
            ),
            ("exports.a = exports.b = 1;", "a b", 0),
            ("module.exports = { a };\nexports.b = 1;", "a", 0),
            (
                "exports = module.exports = { a };\nexports.b = 1;",
                "a b",
                0,
            ),
            ("var exports = module.exports = {};\nexports.b = 1;", "b", 0),
            ("const api = module.exports;\napi.a = 1;", "a", 0),
            ("module.exports = { a, ...b };", "", 1),
            ("module.exports = { [a]: 1 };", "", 1),
            ("module.exports = f;\nmodule.exports.a = 1;", "a", 1),
            ("Object.defineProperty(exports, \"a\", {});", "", 1),
            ("if (x) { exports.a = 1; }", "", 1),
            ("x && (exports.a = 1);", "", 1),
            ("function f() { exports.a = 1; }", "", 1),
            ("(function (e) { e.a = 1; })(exports);", "a", 0),
            ("(function () { exports.a = 1; }).call(this);", "a", 0),
            (
                "((e, m) => { m.exports = { a: 1 }; })(exports, module);",
                "a",
                0,
            ),
            ("(function (exports) { exports.a = 1; })({});", "", 0),
            ("function f(exports) { exports.a = 1; }", "", 0),
            (
                "{ const exports = {}; exports.a = 1; }\nexports.b = 1;",
                "b",
                0,
            ),
            ("try {} catch (exports) { exports.a = 1; }", "", 0),
            ("import { exports } from \"m\";\nexports.a = 1;", "", 0),
            (
                "const y = module.exports.a;\nfoo.exports = 1;\nz = { exports: 1 };",
                "",
                0,
            ),
        ] {
            let l = read("a.js", text).cjs;
            let got = l.names.into_keys().collect::<Vec<_>>().join(" ");
            let open = l.unread.len() + l.perhaps.len();
            assert_eq!((got.as_str(), open), (names, others), "{text}");
        }
        let l = read(
            "a.ts",
            "declare const module: any;\nmodule.exports = { a: 1 };",
        )
        .cjs;
        assert!(l.names.contains_key("a"));
        // comments, layout and what a function does inside are no part of a use
        let of = |t: &str| read("a.js", t).cjs.others;
        assert_eq!(
            of("fill(exports, () => { a(); });"),
            of("fill( // x\n  exports, () => { b(); });")
        );
        assert_ne!(of("fill(exports);"), of("fill(exports, 1);"));
    }

    #[test]
    fn the_names_of_own_exports_and_values_are_read() {
        let e = read(
            "a.tsx",
            "export const { a, b: [c] } = f(), d = 1;\nexport default { k, \"l\": 1, [\"m\"]: 2, ...n };\nfunction P() { return <p>export const x = \"//\"; :(</p>; }\nexport { P as Q };\n",
        );
        assert_eq!(
            e.names.keys().map(String::as_str).collect::<Vec<_>>(),
            ["Q", "a", "c", "d", "default"]
        );
        assert_eq!(
            e.destructured
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
        let keys = &e.default.as_ref().unwrap().keys;
        assert_eq!(
            keys.names.keys().map(String::as_str).collect::<Vec<_>>(),
            ["k", "l", "m"]
        );
        assert_eq!(keys.others.len(), 1);
        assert!(e.module && !e.cjs.any);
        let value = |t: &str| read("a.ts", t).default.unwrap().text;
        assert_eq!(
            value("export default new M();"),
            value("// n\nexport default (\n  new M()\n);")
        );
        assert_ne!(
            value("export default new M();"),
            value("export default new N();")
        );
    }

    #[test]
    fn an_import_is_matched_by_line_and_specifier() {
        let of = |text: &str, edges: &[(i64, &str, &str)]| {
            let mut known = Imports::default();
            for (line, spec, id) in edges {
                known
                    .specs
                    .insert((*line, spec.to_string()), id.to_string());
                known.modules.entry(*line).or_default().push(id.to_string());
            }
            Exports::new("u.ts", text, &known).takes_default(&known, "m")
        };
        let both: &[(i64, &str, &str)] = &[(1, "./k", "k"), (1, "./m", "m")];
        for (text, edges, want) in [
            (
                "import x from \"./k\"; import { o } from \"./m\";",
                both,
                Some(false),
            ),
            (
                "import { o } from \"./k\"; import x from \"./m\";",
                both,
                Some(true),
            ),
            (
                "import {\n  default as x,\n} from \"./m\";",
                &[(3, "./m", "m")],
                Some(true),
            ),
            (
                "export { default } from \"./m\";",
                &[(1, "./m", "m")],
                Some(true),
            ),
            ("export * from \"./m\";", &[(1, "./m", "m")], Some(false)),
            ("export * as x from \"./m\";", &[(1, "./m", "m")], None),
            ("import * as x from \"./m\";", &[(1, "./m", "m")], None),
            ("const x = () => import(\"./m\");", &[(1, "./m", "m")], None),
            ("const x = require(\"./m\");", &[(1, "./m", "m")], None),
            (
                "import { o } from \"./m\"; import x from \"@/m\";",
                &[(1, "./m", "m")],
                None,
            ),
            (
                "import { o } from \"./m\"; import x from \"@/m\";\nimport y from \"./m\";",
                &[(1, "./m", "m"), (2, "./m", "m")],
                Some(true),
            ),
            (
                "import \"./m\"; // import x from \"./m\";",
                &[(1, "./m", "m")],
                Some(false),
            ),
        ] {
            assert_eq!(of(text, edges), want, "{text}");
        }
    }

    #[test]
    fn an_error_matters_in_an_export_or_when_it_is_new() {
        let old = read("a.ts", "export const a = 1;\nconst b = ;\n");
        let same = read("a.ts", "// n\nexport const a = 1;\nconst b = ;\n");
        assert!(!same.faulty(&old));
        assert!(read("a.ts", "export const a = 1;\nconst b = ;\nconst c = ;\n").faulty(&old));
        assert!(read("a.ts", "export { a as };\nconst a = 1;\nconst b = ;\n").faulty(&old));
        // types in JavaScript, as Flow writes them, are read
        let flow = read(
            "a.js",
            "export function f(a: number): string { return a; }\n",
        );
        assert!(!flow.faulty(&read("a.js", "")));
    }
}
