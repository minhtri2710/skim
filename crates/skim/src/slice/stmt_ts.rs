//! TypeScript adapter of the statement core (src/slice/stmt-ts.ts): reads, writes and calls keyed by the checker's
//! symbols. tsrs positions are UTF-8 byte offsets; the Unit carries UTF-16 offsets as TypeScript 5 has them.

use std::cell::RefCell;
use std::collections::HashMap;

use tsrs_ast::{self as ast, Kind, Node, SourceFile, Symbol};
use tsrs_compiler::Checker;
use tsrs_core::P;

use super::stmt::{
    Bind, Branch, Call, Cases, Header, Key, Receiver, Ref, Role, Span, Stmt, StmtKind, Unit, Write,
    WriteKind, flat,
};
use crate::extract::util::{
    children, end, expression, initializer, parent, skip_cast, start, text_of, ts5_is_type_node,
};
use skim_core::js;
use skim_core::model::SymbolFact;

const MUTATING_METHODS: &[&str] = &[
    "push", "unshift", "splice", "set", "add", "delete", "clear", "assign", "sort", "reverse",
    "fill",
];

fn is_function_like(n: P<Node>) -> bool {
    matches!(
        n.kind(),
        Kind::FunctionDeclaration
            | Kind::MethodDeclaration
            | Kind::ArrowFunction
            | Kind::FunctionExpression
            | Kind::GetAccessor
            | Kind::SetAccessor
            | Kind::Constructor
    )
}

fn is_class_like(n: P<Node>) -> bool {
    matches!(n.kind(), Kind::ClassDeclaration | Kind::ClassExpression)
}

fn pos(n: P<Node>) -> u32 {
    n.pos().expect_source("parsed node")
}

fn within(inner: P<Node>, outer: P<Node>) -> bool {
    pos(inner) >= pos(outer) && end(inner) <= end(outer)
}

/// The node whose code belongs to a symbol: the function for function-like symbols, the declaration for variables
/// and classes, and the source file for module symbols; None for a declaration without a body or value (an interface or
/// abstract member, an enum member, a variable without initializer). No such node at the symbol's start is an error.
fn scope_of(sf: P<SourceFile>, symbol: &SymbolFact) -> Result<Option<P<Node>>, String> {
    let root = sf.as_node();
    if symbol.kind == "module" {
        return Ok(Some(root));
    }
    let lines = tsrs_scanner::get_ecma_line_starts(&*sf);
    let offset = tsrs_scanner::compute_position_of_line_and_utf16_character(
        lines,
        (symbol.range.start_line - 1) as usize,
        (symbol.range.start_col - 1) as u32,
        sf.text(),
        false,
    );
    let mut candidates = Vec::new();
    fn visit(n: P<Node>, offset: u32, out: &mut Vec<P<Node>>) {
        if end(n) < offset || pos(n) > offset {
            return;
        }
        if start(n) == offset {
            out.push(n);
        }
        for c in children(n) {
            visit(c, offset, out);
        }
    }
    visit(root, offset, &mut candidates);
    for &n in &candidates {
        if is_function_like(n) && n.body().is_some() {
            return Ok(Some(n));
        }
        if matches!(
            n.kind(),
            Kind::VariableDeclaration | Kind::PropertyAssignment | Kind::PropertyDeclaration
        ) && let Some(init) = initializer(n)
        {
            return Ok(Some(if is_function_like(init) { init } else { n }));
        }
        if is_class_like(n)
            || matches!(
                n.kind(),
                Kind::InterfaceDeclaration | Kind::TypeAliasDeclaration | Kind::EnumDeclaration
            )
        {
            return Ok(Some(n));
        }
    }
    if candidates.into_iter().any(|n| {
        is_function_like(n)
            || matches!(
                n.kind(),
                Kind::MethodSignature
                    | Kind::PropertySignature
                    | Kind::PropertyDeclaration
                    | Kind::VariableDeclaration
                    | Kind::EnumMember
            )
    }) {
        return Ok(None);
    }
    Err(format!(
        "no declaration for {} at {}:{}:{}; re-run skim index",
        symbol.id, symbol.file, symbol.range.start_line, symbol.range.start_col
    ))
}

/// Root identifier of an access chain: x for x.a.b[c] and x(...).y.
fn root_identifier(expr: P<Node>) -> Option<P<Node>> {
    let mut e = expr;
    loop {
        if e.kind() == Kind::Identifier {
            return Some(e);
        }
        if matches!(
            e.kind(),
            Kind::PropertyAccessExpression
                | Kind::ElementAccessExpression
                | Kind::NonNullExpression
                | Kind::ParenthesizedExpression
                | Kind::AsExpression
                | Kind::TypeAssertionExpression
                | Kind::SatisfiesExpression
        ) {
            e = e.expression()?;
        } else {
            return None;
        }
    }
}

/// True for identifiers that name a variable at this position (not property names, labels, or declarations).
fn is_value_read(id: P<Node>) -> bool {
    let Some(p) = parent(id) else { return true };
    let named = || p.name() == Some(id);
    match p.kind() {
        Kind::PropertyAccessExpression if p.as_property_access_expression().name == id => false,
        Kind::PropertyAssignment
        | Kind::PropertyDeclaration
        | Kind::MethodDeclaration
        | Kind::PropertySignature
            if named() =>
        {
            false
        }
        Kind::VariableDeclaration
        | Kind::Parameter
        | Kind::FunctionDeclaration
        | Kind::ClassDeclaration
        | Kind::FunctionExpression
            if named() =>
        {
            false
        }
        Kind::BindingElement if named() || p.property_name() == Some(id) => false,
        Kind::LabeledStatement | Kind::BreakStatement | Kind::ContinueStatement => false,
        Kind::ImportSpecifier
        | Kind::ImportClause
        | Kind::NamespaceImport
        | Kind::ExportSpecifier => false,
        Kind::TypeReference | Kind::QualifiedName | Kind::TypeParameter => false,
        _ => true,
    }
}

fn binding_names(name: Option<P<Node>>) -> Vec<P<Node>> {
    let Some(name) = name else { return vec![] };
    if name.kind() == Kind::Identifier {
        return vec![name];
    }
    name.elements()
        .iter()
        .filter(|e| e.kind() != Kind::OmittedExpression)
        .flat_map(|e| binding_names(e.name()))
        .collect()
}

fn binding_initializers(name: Option<P<Node>>) -> Vec<P<Node>> {
    let Some(name) = name.filter(|n| n.kind() != Kind::Identifier) else {
        return vec![];
    };
    let mut out = Vec::new();
    for e in name
        .elements()
        .iter()
        .filter(|e| e.kind() != Kind::OmittedExpression)
    {
        out.extend(initializer(*e));
        out.extend(binding_initializers(e.name()));
    }
    out
}

fn is_call(n: Option<P<Node>>) -> bool {
    n.is_some_and(|n| n.kind() == Kind::CallExpression)
}

/// "req.body.items" for access chains rooted at an identifier, else the identifier.
fn access_text(sf: P<SourceFile>, id: P<Node>) -> String {
    let mut n = id;
    let up = |n: P<Node>| {
        parent(n)
            .filter(|p| p.kind() == Kind::PropertyAccessExpression && expression(*p) == Some(n))
    };
    while let Some(p) = up(n).filter(|p| !is_call(parent(*p))) {
        n = p;
    }
    while let Some(p) =
        up(n).filter(|p| is_call(parent(*p)) && parent(*p).and_then(expression) != Some(*p))
    {
        n = p;
    }
    js::slice_utf16(&js::collapse_ws(&text_of(sf, n)), 0, 60)
}

#[derive(Default)]
struct Out {
    writes: Vec<Write>,
    calls: Vec<Call>,
    closures: Vec<Branch>,
}

fn with_controls(mut w: Write, controls: &[Header]) -> Write {
    w.controls = Some(controls.to_vec());
    w
}

/// A write into the value of the variable (x.f = 1, x[i]++, x.push(1)) leaves its earlier definitions visible.
fn weak(mut w: Write) -> Write {
    w.weak = true;
    w
}

struct Builder<'c> {
    sf: P<SourceFile>,
    scope: P<Node>,
    /// None: the unit's structure alone, with every read Unknown and every write keyed by its name.
    checker: RefCell<Option<&'c mut Checker>>,
    keys: RefCell<HashMap<P<Symbol>, String>>,
    /// UTF-16 offset of each byte offset of the text (at character boundaries).
    utf16: Vec<u32>,
}

impl<'c> Builder<'c> {
    fn new(sf: P<SourceFile>, scope: P<Node>, checker: Option<&'c mut Checker>) -> Self {
        let text = sf.text();
        let mut utf16 = vec![0u32; text.len() + 1];
        let mut u = 0u32;
        for (i, c) in text.char_indices() {
            utf16[i..i + c.len_utf8()].fill(u);
            u += c.len_utf16() as u32;
        }
        utf16[text.len()] = u;
        Builder {
            sf,
            scope,
            checker: RefCell::new(checker),
            keys: RefCell::default(),
            utf16,
        }
    }

    fn u(&self, byte: u32) -> usize {
        self.utf16[byte as usize] as usize
    }
    fn start(&self, n: P<Node>) -> usize {
        self.u(start(n))
    }
    fn end(&self, n: P<Node>) -> usize {
        self.u(end(n))
    }

    fn symbol(&self, id: P<Node>) -> Option<P<Symbol>> {
        let mut c = self.checker.borrow_mut();
        let c = c.as_mut()?;
        match parent(id) {
            Some(p) if p.kind() == Kind::ShorthandPropertyAssignment && p.name() == Some(id) => {
                c.get_shorthand_assignment_value_symbol(Some(p))
            }
            _ => c.get_symbol_at_location_exported(id),
        }
    }

    fn key_of(&self, s: P<Symbol>) -> String {
        let mut keys = self.keys.borrow_mut();
        let next = format!("s{}", keys.len());
        keys.entry(s).or_insert(next).clone()
    }

    /// The symbol's key when it is declared inside the unit, Outside when it is declared outside, Unknown without a
    /// symbol.
    fn reference(&self, id: P<Node>) -> Ref {
        let s = self.symbol(id);
        let key = match s {
            None => Key::Unknown,
            Some(s) => {
                let local = s.declarations().iter().any(|d| {
                    ast::get_source_file_of_node(*d) == Some(self.sf)
                        && within(*d, self.scope)
                        && *d != self.scope
                });
                if local {
                    Key::Local(self.key_of(s))
                } else {
                    Key::Outside
                }
            }
        };
        Ref {
            key,
            name: id.text().to_string(),
            access: access_text(self.sf, id),
            keyed: None,
        }
    }

    /// The items of the array literal after the statement text of a call: pool.query(sql, [a, b]). A parameter
    /// list held in a variable or spread stays unseen.
    fn binds(&self, call: P<Node>) -> Option<Vec<Bind>> {
        if call.kind() != Kind::CallExpression {
            return None;
        }
        let args = call.arguments();
        let at = args.iter().position(|a| {
            matches!(
                skip_cast(*a).kind(),
                Kind::StringLiteral
                    | Kind::NoSubstitutionTemplateLiteral
                    | Kind::TemplateExpression
            )
        })?;
        let list = skip_cast(*args.get(at + 1)?);
        if list.kind() != Kind::ArrayLiteralExpression
            || list
                .elements()
                .iter()
                .any(|e| e.kind() == Kind::SpreadElement)
        {
            return None;
        }
        Some(
            list.elements()
                .iter()
                .map(|e| Bind {
                    text: text_of(self.sf, *e),
                    reads: self.reads(Some(*e)),
                })
                .collect(),
        )
    }

    /// The positional arguments of a call or new, each with the values it reads; None with a spread, which
    /// leaves the positions of the arguments after it unknown.
    fn args(&self, call: P<Node>) -> Option<Vec<Bind>> {
        let args = call.arguments();
        if args
            .iter()
            .any(|a| skip_cast(*a).kind() == Kind::SpreadElement)
        {
            return None;
        }
        Some(
            args.iter()
                .map(|a| Bind {
                    text: text_of(self.sf, *a),
                    reads: self.reads(Some(*a)),
                })
                .collect(),
        )
    }

    /// Identifiers read inside a node (closures included), skipping type positions.
    fn reads(&self, node: Option<P<Node>>) -> Vec<Ref> {
        fn visit(b: &Builder, n: P<Node>, out: &mut Vec<Ref>) {
            if ts5_is_type_node(n) {
                return;
            }
            if n.kind() == Kind::Identifier {
                if is_value_read(n) {
                    out.push(b.reference(n));
                }
                return;
            }
            for c in children(n) {
                visit(b, c, out);
            }
        }
        let mut out = Vec::new();
        if let Some(n) = node {
            visit(self, n, &mut out);
        }
        out
    }

    fn write(
        &self,
        id: P<Node>,
        kind: WriteKind,
        span: Span,
        at: usize,
        value: &[P<Node>],
    ) -> Write {
        // a parameter property declares a parameter and a property; reads in the body see the parameter
        let param = parent(id).filter(|p| {
            p.kind() == Kind::Parameter
                && p.name() == Some(id)
                && parent(*p).is_some_and(|c| ast::is_parameter_property_declaration(*p, c))
        });
        let s = match param {
            Some(p) => self.checker.borrow_mut().as_mut().map(|c| {
                c.get_symbols_of_parameter_property_declaration(p, id.text())
                    .0
            }),
            None => self.symbol(id),
        };
        let key = match s {
            Some(s) => self.key_of(s),
            None => format!("?{}", id.text()),
        };
        Write {
            key,
            name: id.text().to_string(),
            kind,
            start: span.start,
            end: span.end,
            at,
            reads: value.iter().flat_map(|v| self.reads(Some(*v))).collect(),
            controls: None,
            weak: false,
        }
    }

    fn param_values(p: P<Node>) -> Vec<P<Node>> {
        let mut v: Vec<P<Node>> = initializer(p).into_iter().collect();
        v.extend(binding_initializers(p.name()));
        v
    }

    fn params(&self, f: P<Node>, controls: &[Header]) -> Vec<Write> {
        let mut out = Vec::new();
        for &p in f.parameters() {
            let span = Span {
                start: self.start(p),
                end: self.end(p),
            };
            for id in binding_names(p.name()) {
                out.push(with_controls(
                    self.write(
                        id,
                        WriteKind::Param,
                        span,
                        span.start,
                        &Self::param_values(p),
                    ),
                    controls,
                ));
            }
        }
        out
    }

    /// Calls and closures in parameter defaults, as a statement hidden from flow maps.
    fn defaults(&self, f: P<Node>) -> Vec<Stmt> {
        let inits: Vec<Option<P<Node>>> = f
            .parameters()
            .iter()
            .flat_map(|p| Self::param_values(*p))
            .map(Some)
            .collect();
        if inits.is_empty() {
            return vec![];
        }
        let ps = f.parameters();
        let mut st = self.stmt(
            StmtKind::Hidden,
            ps[0],
            self.end(ps[ps.len() - 1]),
            &inits,
            vec![],
            vec![],
        );
        st.reads = vec![];
        vec![st]
    }

    /// The statements of a function: parameter defaults, then the body.
    fn body(&self, f: P<Node>) -> Vec<Stmt> {
        let stmts = match f.body() {
            None => vec![],
            Some(b) if b.kind() == Kind::Block => self.stmts(b.statements()),
            Some(b) => vec![self.simple(StmtKind::Return, b, Some(b))],
        };
        let mut out = self.defaults(f);
        out.extend(stmts);
        out
    }

    /// A nested function's body as a closure branch.
    fn closure(&self, f: P<Node>, controls: &[Header]) -> Branch {
        let stmts = self.body(f);
        let params = self.params(f, controls);
        Branch {
            role: Role::Closure,
            stmts,
            label: None,
            params,
            controls: Some(controls.to_vec()),
        }
    }

    /// Writes, calls and closures of an expression region, not descending into nested functions.
    fn collect(&self, node: P<Node>, span: Span, out: &mut Out) {
        self.visit_collect(node, node, span, out, &[]);
    }

    fn visit_collect(
        &self,
        n: P<Node>,
        top: P<Node>,
        span: Span,
        out: &mut Out,
        controls: &[Header],
    ) {
        if ts5_is_type_node(n) {
            return;
        }
        if is_function_like(n) {
            out.closures.push(self.closure(n, controls));
            return;
        }
        if is_class_like(n) && n != top {
            for m in n.members() {
                self.visit_collect(*m, top, span, out, controls);
            }
            return;
        }
        let at = self.start(n);
        let plus = |k: Kind| k == Kind::PlusPlusToken || k == Kind::MinusMinusToken;
        if n.kind() == Kind::BinaryExpression
            && ast::is_assignment_operator(n.as_binary_expression().operator_token.kind())
        {
            let left = skip_cast(n.as_binary_expression().left);
            let mut ids = Vec::new();
            if matches!(
                left.kind(),
                Kind::ObjectLiteralExpression | Kind::ArrayLiteralExpression
            ) {
                fn find(x: P<Node>, ids: &mut Vec<P<Node>>) {
                    if x.kind() == Kind::Identifier {
                        if is_value_read(x) {
                            ids.push(x);
                        }
                    } else {
                        for c in children(x) {
                            find(c, ids);
                        }
                    }
                }
                find(left, &mut ids);
            } else {
                ids.extend(root_identifier(left));
            }
            let whole = left.kind() == Kind::Identifier
                || matches!(
                    left.kind(),
                    Kind::ObjectLiteralExpression | Kind::ArrayLiteralExpression
                );
            let op = n.as_binary_expression().operator_token.kind();
            // x += 1 reads x; so do the logical assignments, which may leave it unchanged
            let strong = whole && op == Kind::EqualsToken;
            // a plain assignment of the whole variable reads only its right side; the others read the target too
            let value = if strong {
                n.as_binary_expression().right.get()
            } else {
                n
            };
            for id in ids {
                let w = self.write(id, WriteKind::Assign, span, at, &[value]);
                out.writes
                    .push(with_controls(if strong { w } else { weak(w) }, controls));
            }
        } else if (n.kind() == Kind::PrefixUnaryExpression
            && plus(n.as_prefix_unary_expression().operator))
            || (n.kind() == Kind::PostfixUnaryExpression
                && plus(n.as_postfix_unary_expression().operator))
        {
            let operand = if n.kind() == Kind::PrefixUnaryExpression {
                n.as_prefix_unary_expression().operand
            } else {
                n.as_postfix_unary_expression().operand
            };
            if let Some(t) = root_identifier(skip_cast(operand)) {
                out.writes.push(with_controls(
                    weak(self.write(t, WriteKind::Assign, span, at, &[n])),
                    controls,
                ));
            }
        } else if n.kind() == Kind::CallExpression {
            let callee = expression(n).expect("callee");
            if callee.kind() == Kind::PropertyAccessExpression
                && MUTATING_METHODS.contains(&callee.as_property_access_expression().name.text())
                && let Some(t) = expression(callee).and_then(root_identifier)
            {
                out.writes.push(with_controls(
                    weak(self.write(t, WriteKind::Assign, span, at, &[n])),
                    controls,
                ));
            }
        }
        if matches!(n.kind(), Kind::CallExpression | Kind::NewExpression) {
            let callee = flat(&text_of(self.sf, expression(n).expect("callee")), 60);
            let col =
                tsrs_scanner::get_ecma_line_and_utf16_character_of_position(&*self.sf, start(n)).1
                    as usize
                    + 1;
            out.calls.push(Call {
                start: at,
                end: self.end(n),
                col,
                text: text_of(self.sf, n),
                callee: if n.kind() == Kind::NewExpression {
                    format!("new {callee}")
                } else {
                    callee
                },
                reads: self.reads(Some(n)),
                controls: controls.to_vec(),
                binds: self.binds(n),
                args: self.args(n),
            });
        }
        if n.kind() == Kind::ConditionalExpression {
            let c = n.as_conditional_expression();
            let cond = skip_cast(c.condition);
            self.visit_collect(cond, top, span, out, controls);
            let mut inner = controls.to_vec();
            inner.push(Header {
                start: at,
                end: self.end(n),
                reads: self.reads(Some(cond)),
            });
            self.visit_collect(skip_cast(c.when_true), top, span, out, &inner);
            self.visit_collect(skip_cast(c.when_false), top, span, out, &inner);
            return;
        }
        for c in children(n) {
            self.visit_collect(c, top, span, out, controls);
        }
    }

    fn stmt(
        &self,
        kind: StmtKind,
        n: P<Node>,
        header_end: usize,
        header: &[Option<P<Node>>],
        branches: Vec<Branch>,
        extra: Vec<Write>,
    ) -> Stmt {
        let start = self.start(n);
        let span = Span {
            start,
            end: header_end,
        };
        let mut out = Out {
            writes: extra,
            ..Default::default()
        };
        for h in header.iter().flatten() {
            self.collect(*h, span, &mut out);
        }
        let reads = header.iter().flat_map(|h| self.reads(*h)).collect();
        let mut all = out.closures;
        all.extend(branches);
        Stmt {
            kind,
            start,
            end: self.end(n),
            is_if: false,
            header_end,
            control_end: None,
            reads,
            writes: out.writes,
            calls: out.calls,
            branches: all,
            post_test: false,
            cases: Cases::Arms,
        }
    }

    /// A statement without sub-statements: every read, write and call in it.
    fn simple(&self, kind: StmtKind, n: P<Node>, read_from: Option<P<Node>>) -> Stmt {
        self.stmt(kind, n, self.end(n), &[read_from], vec![], vec![])
    }

    fn block(&self, s: P<Node>, role: Role) -> Branch {
        let stmts = if s.kind() == Kind::Block {
            self.stmts(s.statements())
        } else {
            self.stmts(&[s])
        };
        Branch {
            role,
            stmts,
            label: None,
            params: vec![],
            controls: None,
        }
    }

    fn stmts(&self, list: &[P<Node>]) -> Vec<Stmt> {
        list.iter().flat_map(|s| self.statement(*s)).collect()
    }

    fn statement(&self, s: P<Node>) -> Vec<Stmt> {
        let expr_end = |s: P<Node>| self.end(expression(s).expect("expression")) + 1;
        match s.kind() {
            Kind::Block => self.stmts(s.statements()),
            Kind::LabeledStatement => self.statement(s.as_labeled_statement().statement),
            Kind::IfStatement => {
                let i = s.as_if_statement();
                let mut branches = vec![self.block(i.then_statement, Role::Controlled)];
                if let Some(e) = i.else_statement {
                    branches.push(self.block(e, Role::Controlled));
                }
                let mut st = self.stmt(
                    StmtKind::Decision,
                    s,
                    expr_end(s),
                    &[expression(s)],
                    branches,
                    vec![],
                );
                st.is_if = true;
                vec![st]
            }
            Kind::SwitchStatement => {
                let clauses = s
                    .as_switch_statement()
                    .case_block
                    .as_case_block()
                    .clauses
                    .nodes();
                let branches = clauses
                    .iter()
                    .map(|c| {
                        let stmts = self.stmts(c.statements());
                        let label = (c.kind() == Kind::CaseClause).then(|| {
                            let e = expression(*c).expect("case expression");
                            Header {
                                start: self.start(*c),
                                end: self.end(e) + 1,
                                reads: self.reads(Some(e)),
                            }
                        });
                        Branch {
                            role: Role::Controlled,
                            stmts,
                            label,
                            params: vec![],
                            controls: None,
                        }
                    })
                    .collect();
                let mut st = self.stmt(
                    StmtKind::Decision,
                    s,
                    expr_end(s),
                    &[expression(s)],
                    branches,
                    vec![],
                );
                st.cases = Cases::Fallthrough;
                vec![st]
            }
            Kind::ForStatement => {
                let f = s.as_for_statement();
                let init = f.initializer.map(skip_cast);
                let body = f.statement();
                let header_end = self.u(pos(body));
                let span = Span {
                    start: self.start(s),
                    end: header_end,
                };
                let decls: &[P<Node>] = match init {
                    Some(i) if i.kind() == Kind::VariableDeclarationList => {
                        i.as_variable_declaration_list().declarations.nodes()
                    }
                    _ => &[],
                };
                let mut writes = Vec::new();
                for d in decls {
                    for id in binding_names(d.name()) {
                        let value: Vec<P<Node>> = initializer(*d).into_iter().collect();
                        writes.push(self.write(id, WriteKind::Decl, span, self.start(*d), &value));
                    }
                }
                let branches = vec![self.block(body, Role::Controlled)];
                vec![self.stmt(
                    StmtKind::Loop,
                    s,
                    header_end,
                    &[
                        init,
                        f.condition.map(skip_cast),
                        f.incrementor.map(skip_cast),
                    ],
                    branches,
                    writes,
                )]
            }
            Kind::ForInStatement | Kind::ForOfStatement => {
                let f = s.as_for_in_or_of_statement();
                let header_end = self.u(pos(f.statement));
                let span = Span {
                    start: self.start(s),
                    end: header_end,
                };
                let init = skip_cast(f.initializer);
                let ids = if init.kind() == Kind::VariableDeclarationList {
                    init.as_variable_declaration_list()
                        .declarations
                        .nodes()
                        .iter()
                        .flat_map(|d| binding_names(d.name()))
                        .collect()
                } else {
                    root_identifier(init).into_iter().collect::<Vec<_>>()
                };
                let e = expression(s).expect("iterated expression");
                let writes: Vec<Write> = ids
                    .into_iter()
                    .map(|id| self.write(id, WriteKind::Loop, span, span.start, &[e]))
                    .collect();
                let branches = vec![self.block(f.statement, Role::Controlled)];
                vec![self.stmt(StmtKind::Loop, s, header_end, &[Some(e)], branches, writes)]
            }
            Kind::WhileStatement => {
                let branches =
                    vec![self.block(s.as_while_statement().statement(), Role::Controlled)];
                vec![self.stmt(
                    StmtKind::Loop,
                    s,
                    expr_end(s),
                    &[expression(s)],
                    branches,
                    vec![],
                )]
            }
            Kind::DoStatement => {
                let branches = vec![self.block(s.as_do_statement().statement(), Role::Controlled)];
                let mut st = self.stmt(
                    StmtKind::Loop,
                    s,
                    self.start(s) + 2,
                    &[expression(s)],
                    branches,
                    vec![],
                );
                st.control_end = Some(self.end(s));
                st.post_test = true;
                vec![st]
            }
            Kind::TryStatement => {
                let t = s.as_try_statement();
                let mut branches = vec![self.block(t.try_block, Role::Controlled)];
                if let Some(c) = t.catch_clause {
                    let cc = c.as_catch_clause();
                    let v = cc.variable_declaration;
                    let span = match v {
                        Some(v) => Span {
                            start: self.start(v),
                            end: self.end(v),
                        },
                        None => Span {
                            start: self.start(c),
                            end: self.start(c),
                        },
                    };
                    let stmts = self.stmts(cc.block.statements());
                    let params = match v {
                        Some(v) => binding_names(v.name())
                            .into_iter()
                            .map(|id| self.write(id, WriteKind::Decl, span, span.start, &[]))
                            .collect(),
                        None => vec![],
                    };
                    branches.push(Branch {
                        role: Role::Free,
                        stmts,
                        label: None,
                        params,
                        controls: None,
                    });
                }
                if let Some(f) = t.finally_block {
                    branches.push(self.block(f, Role::Free));
                }
                vec![self.stmt(
                    StmtKind::Try,
                    s,
                    self.start(t.try_block) + 1,
                    &[],
                    branches,
                    vec![],
                )]
            }
            Kind::ReturnStatement => vec![self.simple(StmtKind::Return, s, expression(s))],
            Kind::ThrowStatement => vec![self.simple(StmtKind::Throw, s, expression(s))],
            Kind::BreakStatement | Kind::ContinueStatement => {
                vec![self.simple(StmtKind::Jump, s, None)]
            }
            Kind::FunctionDeclaration | Kind::ClassDeclaration => {
                let span = Span {
                    start: self.start(s),
                    end: self.end(s),
                };
                let writes = s
                    .name()
                    .map(|n| vec![self.write(n, WriteKind::Decl, span, span.start, &[])])
                    .unwrap_or_default();
                let function = s.kind() == Kind::FunctionDeclaration;
                let closures = if function {
                    vec![self.closure(s, &[])]
                } else {
                    vec![]
                };
                let header = if function { vec![] } else { vec![Some(s)] };
                vec![self.stmt(StmtKind::Hidden, s, self.end(s), &header, closures, writes)]
            }
            Kind::InterfaceDeclaration | Kind::TypeAliasDeclaration => {
                // declares a name local to the unit, though no value reads it
                let span = Span {
                    start: self.start(s),
                    end: self.end(s),
                };
                let w = self.write(
                    s.name().expect("declaration name"),
                    WriteKind::Decl,
                    span,
                    span.start,
                    &[],
                );
                vec![self.stmt(StmtKind::Hidden, s, self.end(s), &[], vec![], vec![w])]
            }
            Kind::ImportDeclaration | Kind::EmptyStatement => {
                vec![self.stmt(StmtKind::Hidden, s, self.end(s), &[], vec![], vec![])]
            }
            Kind::VariableStatement => {
                let span = Span {
                    start: self.start(s),
                    end: self.end(s),
                };
                let mut writes = Vec::new();
                for d in s
                    .as_variable_statement()
                    .declaration_list
                    .as_variable_declaration_list()
                    .declarations
                    .nodes()
                {
                    for id in binding_names(d.name()) {
                        let mut value: Vec<P<Node>> = initializer(*d).into_iter().collect();
                        value.extend(binding_initializers(d.name()));
                        writes.push(self.write(id, WriteKind::Decl, span, span.start, &value));
                    }
                }
                vec![self.stmt(StmtKind::Action, s, self.end(s), &[Some(s)], vec![], writes)]
            }
            _ => vec![self.simple(StmtKind::Action, s, Some(s))],
        }
    }

    fn unit(&self) -> Unit {
        let scope = self.scope;
        let text = self.sf.text().to_string();
        if scope.kind() == Kind::SourceFile {
            return Unit {
                text,
                entry: None,
                params: vec![],
                body: self.stmts(scope.statements()),
                receiver: Receiver::Absent,
                ecma_lines: true,
            };
        }
        if is_function_like(scope) {
            let header = scope.body().map_or(self.end(scope), |b| self.start(b));
            let params = self.params(scope, &[]);
            return Unit {
                text,
                entry: Some(Span {
                    start: self.start(scope),
                    end: header,
                }),
                // function f(this: T, a): the this parameter is no argument
                receiver: if scope
                    .parameters()
                    .first()
                    .and_then(|p| p.name())
                    .is_some_and(|n| n.kind() == Kind::Identifier && n.text() == "this")
                {
                    Receiver::First
                } else {
                    Receiver::Absent
                },
                params,
                body: self.body(scope),
                ecma_lines: true,
            };
        }
        let span = Span {
            start: self.start(scope),
            end: self.end(scope),
        };
        let writes = if scope.kind() == Kind::VariableDeclaration {
            let value: Vec<P<Node>> = initializer(scope).into_iter().collect();
            binding_names(scope.name())
                .into_iter()
                .map(|id| self.write(id, WriteKind::Decl, span, span.start, &value))
                .collect()
        } else {
            vec![]
        };
        Unit {
            text,
            entry: None,
            params: vec![],
            receiver: Receiver::Absent,
            ecma_lines: true,
            body: vec![self.stmt(
                StmtKind::Action,
                scope,
                self.end(scope),
                &[Some(scope)],
                vec![],
                writes,
            )],
        }
    }
}

/// The statement unit of a TS/JS symbol. Without a checker its statements, calls and control flow are the same, but no
/// read or write is bound to a symbol: what needs bindings (slices, values) cannot be read from it. None for a
/// declaration without a body or value.
pub fn ts_unit(
    sf: P<SourceFile>,
    symbol: &SymbolFact,
    checker: Option<&mut Checker>,
) -> Result<Option<Unit>, String> {
    Ok(scope_of(sf, symbol)?.map(|scope| Builder::new(sf, scope, checker).unit()))
}
