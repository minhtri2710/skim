//! Call, instantiation, reference and override edges of a file (src/extract/calls.ts), with the call sites the
//! effect and entry-point extractors classify.
use std::collections::{HashMap, HashSet};

use tsrs_ast::{self as ast, Kind, Node};
use tsrs_compiler::Checker;
use tsrs_core::P;

use super::modules::{package_of_declaration, syntactic_import};
use super::program::Project;
use super::symbols::{Checkers, Ck, SymbolTable, anchor_of, file_name_of, resolve_alias};
use super::util::{
    children, decl_name, expression, has_modifier, initializer, is_reparsed, line_of, parent,
    skip_cast, start, text_of, ts5_is_declaration_statement, ts5_is_type_node,
};
use crate::js;
use crate::model::{EdgeFact, Provenance};
use crate::sort::sort_by;

#[derive(Clone, Debug, PartialEq)]
pub struct ExternalTarget {
    /// Package from the declaration path, e.g. "pg" for node_modules/@types/pg/index.d.ts, or "global".
    pub pkg: String,
    /// Qualified declaration name, e.g. "Pool.query".
    pub name: String,
    /// Last segment of name, e.g. "query".
    pub member: String,
    /// Display path of the declaration file; the package name when it has no declarations (see untyped_target).
    pub decl_file: String,
}

#[derive(Clone, Debug)]
pub struct CallTarget {
    pub to_id: String,
    pub source: &'static str,
    pub confidence: f64,
    pub detail: String,
    pub external: Option<ExternalTarget>,
}

pub struct CallSite {
    pub from_id: String,
    pub file: String,
    pub kind: &'static str,
    /// A CallExpression or NewExpression.
    pub node: P<Node>,
    pub line: i64,
    /// Sorted by to_id.
    pub targets: Vec<CallTarget>,
}

pub struct FileCalls {
    /// Sorted by source position.
    pub calls: Vec<CallSite>,
    /// Sorted calls, instantiates, references, reads and overrides edges.
    pub edges: Vec<EdgeFact>,
}

/// Confidence of an external call target inferred from imports when the callee has no declaration.
const UNTYPED_CONFIDENCE: f64 = 0.85;

const NAMED_CONTAINERS: &[Kind] = &[
    Kind::FunctionDeclaration,
    Kind::MethodDeclaration,
    Kind::MethodSignature,
    Kind::PropertySignature,
    Kind::PropertyDeclaration,
    Kind::PropertyAssignment,
    Kind::GetAccessor,
    Kind::SetAccessor,
    Kind::ClassDeclaration,
    Kind::ClassExpression,
    Kind::InterfaceDeclaration,
    Kind::ModuleDeclaration,
    Kind::VariableDeclaration,
    Kind::EnumDeclaration,
    Kind::TypeAliasDeclaration,
];

/// The text of an Identifier, string literal or PrivateIdentifier name.
fn member_name(decl: P<Node>) -> Option<&'static str> {
    let n = decl_name(decl)?;
    matches!(
        n.kind(),
        Kind::Identifier
            | Kind::StringLiteral
            | Kind::NoSubstitutionTemplateLiteral
            | Kind::PrivateIdentifier
    )
    .then(|| n.text())
}

/// "Pool.query" for the query method of class Pool; namespaces are included, string-named ambient modules end the walk.
pub fn qualified_declaration_name(decl: P<Node>) -> String {
    let mut parts = Vec::new();
    let mut n = Some(decl);
    while let Some(x) = n {
        if x.kind() == Kind::SourceFile {
            break;
        }
        if x.kind() == Kind::ModuleDeclaration
            && decl_name(x).is_some_and(|m| m.kind() != Kind::Identifier)
        {
            break;
        }
        if NAMED_CONTAINERS.contains(&x.kind())
            && let Some(t) = member_name(x)
        {
            parts.push(t);
        }
        n = parent(x);
    }
    parts.reverse();
    if parts.is_empty() {
        "<anonymous>".into()
    } else {
        parts.join(".")
    }
}

pub fn callee_name_node(expr: P<Node>) -> P<Node> {
    match expr.kind() {
        Kind::PropertyAccessExpression => expr.as_property_access_expression().name,
        Kind::ElementAccessExpression => {
            skip_cast(expr.as_element_access_expression().argument_expression)
        }
        _ => expr,
    }
}

fn is_abstract_or_interface_member(decl: P<Node>) -> bool {
    let Some(p) = parent(decl) else { return false };
    p.kind() == Kind::InterfaceDeclaration
        || (ast::is_class_like(p) && has_modifier(decl, Kind::AbstractKeyword))
}

fn is_fn(n: Option<P<Node>>) -> bool {
    n.is_some_and(|n| matches!(n.kind(), Kind::ArrowFunction | Kind::FunctionExpression))
}

fn is_function_like_value(decl: P<Node>) -> bool {
    match decl.kind() {
        Kind::FunctionDeclaration
        | Kind::MethodDeclaration
        | Kind::FunctionExpression
        | Kind::ArrowFunction => true,
        Kind::VariableDeclaration | Kind::PropertyAssignment | Kind::PropertyDeclaration => {
            is_fn(initializer(decl))
        }
        _ => false,
    }
}

/// A signature TypeScript 5 declares in JSDoc (a @callback); tsrs makes it a reparsed function type.
fn is_jsdoc_signature(decl: P<Node>) -> bool {
    decl.kind() == Kind::JSDocSignature
        || (is_reparsed(decl)
            && decl.kind() == Kind::FunctionType
            && decl
                .parent()
                .is_some_and(|p| p.kind() == Kind::JSTypeAliasDeclaration))
}

/// text.replace(/\s+/g, " ") without trimming.
fn spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        if js::is_js_whitespace(c) {
            if !space {
                out.push(' ');
            }
            space = true;
        } else {
            out.push(c);
            space = false;
        }
    }
    out
}

fn value_declaration(s: Option<P<tsrs_ast::Symbol>>) -> Option<P<Node>> {
    s.and_then(|s| s.value_declaration())
}

fn first_declaration(s: Option<P<tsrs_ast::Symbol>>) -> Option<P<Node>> {
    s.and_then(|s| {
        s.value_declaration()
            .or_else(|| s.declarations().first().copied())
    })
}

/// The symbol an expression's callee name refers to, through aliases.
fn callee_symbol(checker: &mut Checker, expr: P<Node>) -> Option<P<tsrs_ast::Symbol>> {
    let s = checker.get_symbol_at_location_exported(callee_name_node(expr));
    resolve_alias(checker, s)
}

pub struct CallExtractor<'a, 'p> {
    project: &'p Project,
    symbols: &'a SymbolTable<'p>,
    cx: &'a Checkers<'p>,
}

type AddEdge<'e> = dyn FnMut(&str, &'static str, &CallTarget, i64) + 'e;

impl<'a, 'p> CallExtractor<'a, 'p> {
    pub fn new(project: &'p Project, symbols: &'a SymbolTable<'p>, cx: &'a Checkers<'p>) -> Self {
        CallExtractor {
            project,
            symbols,
            cx,
        }
    }

    /// The project file of a declaration, when it is in one.
    fn project_file(&self, decl: P<Node>) -> Option<String> {
        self.project
            .rel_path(&file_name_of(decl))
            .filter(|r| self.project.is_project_file(r))
    }

    fn exact_project_symbol(&self, file: &str, decl: P<Node>) -> Result<Option<String>, String> {
        Ok(self
            .symbols
            .for_file(file, self.cx)?
            .at_declaration(start(anchor_of(decl))))
    }

    /// Stable id of any declaration: a project symbol id, "<relpath>#<Qualified.name>" for project declarations without
    /// a symbol (interface members), or ext:.
    fn declaration_id(&self, decl: P<Node>) -> Result<CallTarget, String> {
        let Some(rel) = self.project_file(decl) else {
            return Ok(self.external_target(decl));
        };
        let exact = self.exact_project_symbol(&rel, decl)?;
        Ok(CallTarget {
            to_id: exact.unwrap_or_else(|| format!("{rel}#{}", qualified_declaration_name(decl))),
            source: "type",
            confidence: 1.0,
            detail: "resolved".into(),
            external: None,
        })
    }

    /// The external declaration an expression refers to (e.g. the class in "new SendMessageCommand()"), or None for
    /// project code.
    pub fn external_of(&self, expr: P<Node>, ck: Ck) -> Option<ExternalTarget> {
        let symbol = callee_symbol(ck.c(), expr);
        let Some(decl) = first_declaration(symbol) else {
            return self.untyped_target(expr, ck).and_then(|t| t.external);
        };
        if self.project_file(decl).is_some() {
            return None;
        }
        self.external_target(decl).external
    }

    /// Project symbol an expression refers to when it names a function, method, class or module-level variable
    /// declared in the project.
    pub fn project_symbol_of(&self, expr: P<Node>, ck: Ck) -> Result<Option<String>, String> {
        let symbol = callee_symbol(ck.c(), expr);
        let Some(decl) = value_declaration(symbol) else {
            return Ok(None);
        };
        match self.project_file(decl) {
            Some(rel) => self.exact_project_symbol(&rel, decl),
            None => Ok(None),
        }
    }

    fn external_target(&self, decl: P<Node>) -> CallTarget {
        let decl_file = self.project.display_path(&file_name_of(decl));
        let pkg = package_of_declaration(&decl_file, Some(decl));
        let named = if decl.kind() == Kind::Constructor {
            parent(decl).unwrap_or(decl)
        } else {
            decl
        };
        let name = qualified_declaration_name(named);
        let member = name.rsplit('.').next().unwrap_or(&name).to_string();
        CallTarget {
            to_id: format!("ext:{pkg}#{name}"),
            source: "type",
            confidence: 1.0,
            detail: decl_file.clone(),
            external: Some(ExternalTarget {
                pkg,
                name,
                member,
                decl_file,
            }),
        }
    }

    /// The external target of a callee without any declaration, as when the package's types are not installed: the
    /// import its receiver binding comes from names the package (see syntactic_import). Inferred from syntax, so
    /// below the confidence of a declaration.
    fn untyped_target(&self, expr: P<Node>, ck: Ck) -> Option<CallTarget> {
        let (pkg, name) = syntactic_import(expr, ck.c(), 0)?;
        let member = name.rsplit('.').next().unwrap_or(&name).to_string();
        Some(CallTarget {
            to_id: format!("ext:{pkg}#{name}"),
            source: "ast",
            confidence: UNTYPED_CONFIDENCE,
            detail: format!("no declaration; import of {pkg}"),
            external: Some(ExternalTarget {
                pkg: pkg.clone(),
                name,
                member,
                decl_file: pkg,
            }),
        })
    }

    fn resolve_targets(
        &self,
        call: P<Node>,
        ck: Ck,
        from_id: &str,
        sf_text: &dyn Fn(P<Node>) -> String,
    ) -> Result<Vec<CallTarget>, String> {
        let callee = expression(call).expect("callee");
        let callee_sym = callee_symbol(ck.c(), callee);
        let callee_decl = first_declaration(callee_sym);
        // a call of a function or method declared once runs that declaration: there is no overload to resolve
        let single = call.kind() == Kind::CallExpression
            && callee_decl.is_some_and(|d| {
                callee_sym.unwrap().declarations().len() == 1
                    && matches!(
                        d.kind(),
                        Kind::FunctionDeclaration | Kind::MethodDeclaration | Kind::MethodSignature
                    )
            });
        let signature_decl = if single {
            callee_decl
        } else {
            ck.c().get_resolved_signature_exported(call).declaration()
        };
        let named =
            signature_decl.is_some_and(|d| !is_jsdoc_signature(d) && member_name(d).is_some());
        let ctor = signature_decl.unwrap_or(call).kind() == Kind::Constructor;
        let decl = (if named || ctor { signature_decl } else { None })
            .or(callee_decl)
            .or(signature_decl);
        let Some(decl) = decl.filter(|d| !is_jsdoc_signature(*d)) else {
            if let Some(t) = self.untyped_target(callee, ck) {
                return Ok(vec![t]);
            }
            let text = js::slice_utf16(&spaces(&sf_text(callee)), 0, 80);
            return Ok(vec![CallTarget {
                to_id: format!("unresolved:{text}"),
                source: "ast",
                confidence: 0.3,
                detail: "no declaration".into(),
                external: None,
            }]);
        };
        let rel = self.project_file(decl);
        if is_abstract_or_interface_member(decl) {
            // dispatch is resolved at query time through "overrides" edges, so this file's facts never depend on
            // implementers
            let mut t = self.declaration_id(decl)?;
            t.confidence = 0.8;
            t.detail = format!("dispatch {}", qualified_declaration_name(decl));
            return Ok(vec![t]);
        }
        let Some(rel) = rel else {
            return Ok(vec![self.external_target(decl)]);
        };
        let exact = self.exact_project_symbol(&rel, decl)?;
        let to_id = match &exact {
            Some(id) => id.clone(),
            None => self.symbols.for_file(&rel, self.cx)?.owner_at(start(decl)),
        };
        if exact.is_none() && to_id == from_id {
            return Ok(vec![]);
        }
        let (confidence, detail) = if exact.is_some() {
            (1.0, "resolved")
        } else {
            (0.9, "enclosing symbol of local function")
        };
        Ok(vec![CallTarget {
            to_id,
            source: "type",
            confidence,
            detail: detail.into(),
            external: None,
        }])
    }

    pub fn for_file(&self, file: &str) -> Result<FileCalls, String> {
        let sf = self.project.source_file(file)?;
        let ck = self.cx.of(file)?;
        let table = self.symbols.for_file(file, self.cx)?;
        let mut calls: Vec<CallSite> = Vec::new();
        let mut order: Vec<String> = Vec::new();
        let mut edges: HashMap<String, EdgeFact> = HashMap::new();
        let mut add_edge = |from_id: &str, kind: &'static str, t: &CallTarget, line: i64| {
            let key = format!("{from_id}|{}|{kind}|{line}", t.to_id);
            if edges.contains_key(&key) {
                return;
            }
            let provenance = Provenance {
                source: t.source.into(),
                file: file.to_string(),
                start_line: line,
                end_line: line,
                confidence: t.confidence,
                detail: t.detail.clone(),
            };
            edges.insert(
                key.clone(),
                EdgeFact {
                    from_id: from_id.to_string(),
                    to_id: t.to_id.clone(),
                    kind: kind.into(),
                    dependency_types: None,
                    provenance,
                },
            );
            order.push(key);
        };
        let mut callee_names: HashSet<P<Node>> = HashSet::new();
        let text = |n: P<Node>| text_of(sf, n);
        let mut stack = vec![sf.as_node()];
        while let Some(node) = stack.pop() {
            if ts5_is_type_node(node)
                || matches!(
                    node.kind(),
                    Kind::ImportDeclaration
                        | Kind::ExportDeclaration
                        | Kind::InterfaceDeclaration
                        | Kind::TypeAliasDeclaration
                )
            {
                continue;
            }
            if ast::is_class_like(node) {
                self.add_overrides(node, ck, &table, &mut add_edge)?;
            }
            if matches!(node.kind(), Kind::CallExpression | Kind::NewExpression) {
                let callee = expression(node).expect("callee");
                if callee.kind() != Kind::ImportKeyword {
                    callee_names.insert(callee_name_node(callee));
                    let s = start(node);
                    let from_id = table.owner_at(s);
                    let kind = if node.kind() == Kind::NewExpression {
                        "instantiates"
                    } else {
                        "calls"
                    };
                    let targets = sort_by(self.resolve_targets(node, ck, &from_id, &text)?, |t| {
                        crate::keys![&t.to_id]
                    });
                    let line = line_of(sf, s);
                    for t in &targets {
                        add_edge(&from_id, kind, t, line);
                    }
                    if !targets.is_empty() {
                        calls.push(CallSite {
                            from_id,
                            file: file.to_string(),
                            kind,
                            node,
                            line,
                            targets,
                        });
                    }
                }
            } else if node.kind() == Kind::Identifier
                && !callee_names.contains(&node)
                && !is_declaration_name(node)
            {
                self.add_reference(node, ck, &table.owner_at(start(node)), sf, &mut add_edge)?;
            }
            stack.extend(children(node).into_iter().rev());
        }
        let edges: Vec<EdgeFact> = order
            .into_iter()
            .map(|k| edges.remove(&k).unwrap())
            .collect();
        Ok(FileCalls {
            calls,
            edges: sort_by(edges, |e| {
                crate::keys![&e.from_id, &e.to_id, &e.kind, e.provenance.start_line]
            }),
        })
    }

    /// "overrides" edges from each method or property of a class to the member it implements or overrides in its direct
    /// base types.
    fn add_overrides(
        &self,
        node: P<Node>,
        ck: Ck,
        table: &super::symbols::FileSymbols,
        add_edge: &mut AddEdge,
    ) -> Result<(), String> {
        let sf = ast::get_source_file_of_node(node).expect("node in a file");
        let mut bases = Vec::new();
        if let Some(clauses) = node.class_like_data().and_then(|d| d.heritage_clauses()) {
            for &c in clauses.nodes() {
                if is_reparsed(c) {
                    continue;
                }
                for &t in c.as_heritage_clause().types().nodes() {
                    if !is_reparsed(t) {
                        bases.push(ck.c().get_type_at_location(t));
                    }
                }
            }
        }
        if bases.is_empty() {
            return Ok(());
        }
        for &member in node.members() {
            if is_reparsed(member) {
                continue;
            }
            let Some(name) = member_name(member) else {
                continue;
            };
            if !(matches!(
                member.kind(),
                Kind::MethodDeclaration
                    | Kind::GetAccessor
                    | Kind::SetAccessor
                    | Kind::PropertyDeclaration
            ) || is_function_like_value(member))
            {
                continue;
            }
            let Some(from_id) = table.at_declaration(start(member)) else {
                continue;
            };
            for &base in &bases {
                let prop = ck.c().get_property_of_type_exported(base, name);
                let Some(decl) = prop.and_then(|p| p.declarations().first().copied()) else {
                    continue;
                };
                let mut target = self.declaration_id(decl)?;
                target.detail = format!("overrides {}", qualified_declaration_name(decl));
                add_edge(&from_id, "overrides", &target, line_of(sf, start(member)));
            }
        }
        Ok(())
    }

    fn getter_target(&self, decl: P<Node>, from_id: &str) -> Result<Option<CallTarget>, String> {
        if is_abstract_or_interface_member(decl) {
            let mut t = self.declaration_id(decl)?;
            t.confidence = 0.8;
            t.detail = format!("dispatch {}", qualified_declaration_name(decl));
            return Ok(Some(t));
        }
        let Some(rel) = self.project_file(decl) else {
            return Ok(None);
        };
        let to_id = self.exact_project_symbol(&rel, decl)?;
        Ok(to_id.filter(|t| t != from_id).map(|to_id| CallTarget {
            to_id,
            source: "type",
            confidence: 1.0,
            detail: "getter".into(),
            external: None,
        }))
    }

    fn add_reference(
        &self,
        node: P<Node>,
        ck: Ck,
        from_id: &str,
        sf: P<tsrs_ast::SourceFile>,
        add_edge: &mut AddEdge,
    ) -> Result<(), String> {
        let s = ck.c().get_symbol_at_location_exported(node);
        let symbol = resolve_alias(ck.c(), s);
        let value_decl = value_declaration(symbol);
        let decl = match value_decl {
            Some(v) if v.kind() == Kind::ExportAssignment => {
                wrapped_declaration(expression(v).expect("export expression"), ck)
            }
            v => v,
        };
        let Some(decl) = decl else { return Ok(()) };
        let line = line_of(sf, start(node));
        if decl.kind() == Kind::GetAccessor && !is_assignment_target(node) {
            // reading an accessor property runs the getter: a call (overriding getters are reached through dispatch)
            if let Some(t) = self.getter_target(decl, from_id)? {
                add_edge(from_id, "calls", &t, line);
            }
            return Ok(());
        }
        if decl.kind() == Kind::GetAccessor {
            return Ok(());
        }
        let is_function = is_function_like_value(decl);
        if !is_function && decl.kind() != Kind::VariableDeclaration {
            return Ok(());
        }
        let Some(rel) = self.project_file(decl) else {
            return Ok(());
        };
        let Some(to_id) = self
            .exact_project_symbol(&rel, decl)?
            .filter(|t| t != from_id)
        else {
            return Ok(());
        };
        let (kind, detail) = if is_function {
            ("references", "value reference")
        } else {
            ("reads", "variable read")
        };
        add_edge(
            from_id,
            kind,
            &CallTarget {
                to_id,
                source: "type",
                confidence: 1.0,
                detail: detail.into(),
                external: None,
            },
            line,
        );
        Ok(())
    }
}

/// The declaration a default export wraps in higher-order calls: X in "export default observer(X)",
/// "withRouter(observer(X))" or "connect(map)(X)" (the first argument, innermost first); None otherwise.
fn wrapped_declaration(expr: P<Node>, ck: Ck) -> Option<P<Node>> {
    let mut e = expr;
    while e.kind() == Kind::CallExpression && !e.arguments().is_empty() {
        e = skip_cast(e.arguments()[0]);
    }
    if e == expr || e.kind() != Kind::Identifier {
        return None;
    }
    let s = ck.c().get_symbol_at_location_exported(e);
    value_declaration(resolve_alias(ck.c(), s))
}

fn is_assignment_target(node: P<Node>) -> bool {
    let access = parent(node)
        .filter(|p| {
            p.kind() == Kind::PropertyAccessExpression
                && p.as_property_access_expression().name == node
        })
        .unwrap_or(node);
    let Some(p) = parent(access) else {
        return false;
    };
    p.kind() == Kind::BinaryExpression
        && skip_cast(p.as_binary_expression().left) == access
        && ast::is_assignment_operator(p.as_binary_expression().operator_token.kind())
}

fn is_declaration_name(node: P<Node>) -> bool {
    let Some(p) = parent(node) else { return false };
    let decl_kind = ts5_is_declaration_statement(p)
        || matches!(
            p.kind(),
            Kind::VariableDeclaration
                | Kind::Parameter
                | Kind::PropertyAssignment
                | Kind::MethodDeclaration
                | Kind::PropertyDeclaration
                | Kind::BindingElement
                | Kind::FunctionExpression
                | Kind::ClassExpression
                | Kind::ImportSpecifier
                | Kind::ImportClause
                | Kind::NamespaceImport
        );
    decl_kind && decl_name(p) == Some(node)
}
