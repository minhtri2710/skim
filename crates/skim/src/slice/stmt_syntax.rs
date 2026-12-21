//! Tree-sitter adapter of the statement core (src/slice/stmt-syntax.ts): statements by node type, and variables keyed
//! by the scope that binds them (the enclosing function in Python, Ruby and PHP, the enclosing block elsewhere).

use std::cell::RefCell;
use std::collections::HashSet;

use super::stmt::{
    Bind, Branch, Call, Cases, Header, Key, Receiver, Ref, Role, Span, Stmt, StmtKind, Unit, Write,
    WriteKind, flat,
};
use super::syntax_lang::{self as sl, Vocab, named, vocab};
use crate::lang::tree::{IdMap, IdSet, Node, Point};
use skim_core::js;
use skim_core::model::SymbolFact;
use skim_core::re;

/// Containers whose identifiers are all bound by an assignment.
fn is_pattern(t: &str) -> bool {
    re!(r"^(pattern_list|tuple_pattern|list_pattern|tuple|list|expression_list|as_pattern_target|list_splat_pattern|parenthesized_expression|left_assignment_list|rest_assignment|destructured_left_assignment|list_literal|pair|by_ref|multi_variable_declaration|variable_declaration|tuple_expression)$").test(t)
}
/// Member accesses through which a write reaches its object.
fn is_access(t: &str) -> bool {
    matches!(
        t,
        "attribute"
            | "dot_index_expression"
            | "method_index_expression"
            | "dot"
            | "selector_expression"
            | "field_access"
            | "field_expression"
            | "member_access_expression"
            | "nullsafe_member_access_expression"
            | "navigation_expression"
    )
}
/// String literals that index a map or dict like a field.
fn is_string_key(t: &str) -> bool {
    matches!(
        t,
        "string"
            | "string_literal"
            | "interpreted_string_literal"
            | "raw_string_literal"
            | "encapsed_string"
    )
}
/// Rust expressions that are statements of their own when they stand in an expression statement.
fn is_rust_compound(t: &str) -> bool {
    matches!(
        t,
        "if_expression"
            | "match_expression"
            | "for_expression"
            | "while_expression"
            | "loop_expression"
            | "block"
            | "unsafe_block"
            | "return_expression"
            | "break_expression"
            | "continue_expression"
    )
}
/// Ruby clauses of a method or begin body that run after (or instead of) its statements.
fn is_ruby_clause(t: &str) -> bool {
    matches!(t, "rescue" | "else" | "ensure")
}

fn nm<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    named(Some(n))
}

fn same(a: Option<Node>, b: Option<Node>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.id() == b.id())
}

fn static_lang(lang: &str) -> &'static str {
    sl::STATEMENT_LANGUAGES
        .iter()
        .copied()
        .find(|l| *l == lang)
        .unwrap_or_else(|| panic!("{lang} has no statement analysis"))
}

/// String.prototype.indexOf over UTF-16 units: -1 when absent.
fn index_of(units: &[u16], pat: &str, from: usize) -> i64 {
    let p: Vec<u16> = pat.encode_utf16().collect();
    if from > units.len() {
        return -1;
    }
    (from..=units.len().saturating_sub(p.len()))
        .find(|&i| i + p.len() <= units.len() && units[i..i + p.len()] == p[..])
        .map_or(-1, |i| i as i64)
}

/// String.prototype.lastIndexOf over UTF-16 units: the last occurrence starting at or before from; -1 when absent.
fn last_index_of(units: &[u16], pat: &str, from: usize) -> i64 {
    let p: Vec<u16> = pat.encode_utf16().collect();
    if p.len() > units.len() {
        return -1;
    }
    let max = from.min(units.len() - p.len());
    (0..=max)
        .rev()
        .find(|&i| units[i..i + p.len()] == p[..])
        .map_or(-1, |i| i as i64)
}

struct Binding {
    name: String,
    start: usize,
    /// Reads from here on see the binding: after its declaration in Rust and Kotlin (let x = x + 1 reads the old x).
    visible: usize,
}

/// Variables of one function, lambda or file, keyed by the scope that binds them.
pub struct Bindings<'t> {
    lang: &'static str,
    v: &'static Vocab,
    root: Node<'t>,
    /// Scope node id -> bindings it holds.
    bindings: IdMap<Vec<Binding>>,
    /// Identifiers that declare a variable (not reads).
    declaring: IdSet,
    /// Python and PHP: names a function declares global or nonlocal, by function node id.
    outer: IdMap<HashSet<String>>,
    /// Whether the vocabulary's scope pattern matches a node kind, by the grammar's kind id.
    scope_kinds: RefCell<Vec<Option<bool>>>,
}

impl<'t> Bindings<'t> {
    pub fn new(lang: &str, root: Node<'t>) -> Self {
        let lang = static_lang(lang);
        let mut b = Bindings {
            lang,
            v: vocab(lang),
            root,
            bindings: IdMap::default(),
            declaring: IdSet::default(),
            outer: IdMap::default(),
            scope_kinds: RefCell::default(),
        };
        b.collect(root);
        b
    }

    fn is_scope(&self, n: Node) -> bool {
        n.id() == self.root.id()
            || self.scope_kind(n)
            || sl::is_function(self.lang, n)
            || self.v.is_lambda(n.kind())
    }

    fn scope_kind(&self, n: Node) -> bool {
        let id = n.kind_id() as usize;
        let mut kinds = self.scope_kinds.borrow_mut();
        if id >= kinds.len() {
            kinds.resize(id + 1, None);
        }
        *kinds[id].get_or_insert_with(|| self.v.scopes.test(n.kind()))
    }

    /// The scope a binding at n belongs to: the nearest scope above it, within the unit (a Ruby assignment skips blocks).
    fn scope_above(&self, n: Node<'t>, assignment: bool) -> Node<'t> {
        let mut p = n.parent();
        while let Some(x) = p {
            if self.is_scope(x)
                && !(assignment
                    && self.lang == "ruby"
                    && self.v.is_lambda(x.kind())
                    && x.id() != self.root.id())
            {
                return x;
            }
            p = x.parent();
        }
        self.root
    }

    fn visible_from(&self, id: Node) -> usize {
        if !matches!(self.lang, "rust" | "kotlin" | "lua" | "elixir") {
            return id.start();
        }
        let mut p = id.parent();
        for _ in 0..4 {
            let Some(x) = p else { break };
            let declares = match self.lang {
                "lua" => x.kind() == "variable_declaration",
                "elixir" => {
                    x.kind() == "binary_operator"
                        && matches!(sl::elixir_op(x).as_deref(), Some("=" | "<-"))
                }
                _ => x.kind() == "let_declaration" || x.kind() == "property_declaration",
            };
            if declares {
                return x.end();
            }
            p = x.parent();
        }
        id.start()
    }

    fn bind(&mut self, id: Node, scope: Node) {
        self.declaring.insert(id.id());
        let b = Binding {
            name: id.text(),
            start: id.start(),
            visible: self.visible_from(id),
        };
        self.bindings.entry(scope.id()).or_default().push(b);
    }

    /// Identifiers a binding target names: a, (b, c), *d; the variables of a Rust pattern.
    pub fn pattern_ids(&self, n: Option<Node<'t>>) -> Vec<Node<'t>> {
        let Some(n) = n else { return vec![] };
        if self.lang == "rust" {
            return sl::pattern_names(self.lang, Some(n));
        }
        if self.lang == "swift" && n.kind() == "pattern" {
            return sl::swift_names(Some(n));
        }
        if sl::is_id(self.lang, Some(n)) {
            return vec![n];
        }
        if is_pattern(n.kind()) {
            return nm(n)
                .into_iter()
                .flat_map(|c| self.pattern_ids(Some(c)))
                .collect();
        }
        vec![]
    }

    fn collect(&mut self, top: Node<'t>) {
        let mut stack = vec![top];
        // visit order does not matter for the result except binding order within a scope, which follows document
        // order through a depth-first pre-order walk
        let mut order = Vec::new();
        while let Some(n) = stack.pop() {
            order.push(n);
            for c in nm(n).into_iter().rev() {
                stack.push(c);
            }
        }
        for n in order {
            if sl::is_function(self.lang, n) || self.v.is_lambda(n.kind()) {
                for p in sl::parameter_nodes(self.lang, n) {
                    self.bind(p.name, n);
                }
                if n.id() != top.id()
                    && self.lang == "python"
                    && let Some(name) = n.field("name")
                {
                    let s = self.scope_above(n, false);
                    self.bind(name, s);
                }
            }
            if self.lang == "lua"
                && n.kind() == "function_declaration"
                && n.id() != top.id()
                && let Some(name) = n.field("name").filter(|x| x.kind() == "identifier")
            {
                let s = self.scope_above(n, false);
                self.bind(name, s);
            }
            if self.lang == "python"
                && n.kind() == "class_definition"
                && n.id() != top.id()
                && let Some(name) = n.field("name")
            {
                let s = self.scope_above(n, false);
                self.bind(name, s);
            }
            if matches!(
                n.kind(),
                "global_statement" | "nonlocal_statement" | "global_declaration"
            ) {
                let f = self.scope_above(n, false);
                let set = self.outer.entry(f.id()).or_default();
                for id in nm(n) {
                    set.insert(id.text());
                }
            }
            if let Some(targets) = sl::binds(self.lang, n) {
                for target in targets {
                    for id in self.pattern_ids(Some(target)) {
                        let s = self.scope_above(id, true);
                        self.bind(id, s);
                    }
                }
            }
        }
    }

    /// True when the identifier declares a variable instead of reading one.
    pub fn declares(&self, id: Node) -> bool {
        self.declaring.contains(&id.id())
    }

    /// Key of the binding an identifier refers to; None when it is bound outside the unit.
    pub fn key(&self, id: Node<'t>) -> Option<String> {
        self.key_at(&id.text(), id.start(), id)
    }

    /// Key of the binding a name at pos inside node refers to.
    pub fn key_at(&self, name: &str, pos: usize, node: Node<'t>) -> Option<String> {
        let mut a = Some(node);
        while let Some(x) = a {
            if self.is_scope(x) {
                if self.v.function_scoped
                    && self.outer.get(&x.id()).is_some_and(|s| s.contains(name))
                {
                    return None;
                }
                let list: Vec<&Binding> = self
                    .bindings
                    .get(&x.id())
                    .map(|l| l.iter().filter(|b| b.name == name).collect())
                    .unwrap_or_default();
                if self.v.function_scoped {
                    if !list.is_empty() {
                        return Some(format!("{name}@{}", x.start()));
                    }
                } else {
                    let mut best: Option<&Binding> = None;
                    for b in list {
                        if b.start <= pos
                            && (b.visible <= pos || b.start == pos)
                            && best.is_none_or(|x| b.start > x.start)
                        {
                            best = Some(b);
                        }
                    }
                    if let Some(b) = best {
                        return Some(format!("{name}@{}", b.start));
                    }
                }
                if x.id() == self.root.id() {
                    return None;
                }
            }
            a = x.parent();
        }
        None
    }
}

#[derive(Default)]
struct Out {
    writes: Vec<Write>,
    calls: Vec<Call>,
    closures: Vec<Branch>,
}

type Opt<'t> = Option<Node<'t>>;

struct Builder<'t> {
    lang: &'static str,
    v: &'static Vocab,
    units: &'t [u16],
    scopes: Bindings<'t>,
    root: Node<'t>,
}

fn sp(start: usize, end: usize) -> Span {
    Span { start, end }
}

fn controlled(stmts: Vec<Stmt>) -> Branch {
    Branch {
        role: Role::Controlled,
        stmts,
        label: None,
        params: vec![],
        controls: None,
    }
}

fn with_controls(mut w: Write, controls: &[Header]) -> Write {
    w.controls = Some(controls.to_vec());
    w
}

fn if_stmt(mut s: Stmt) -> Stmt {
    s.is_if = true;
    s
}

fn kind_of(k: &str) -> StmtKind {
    match k {
        "return" => StmtKind::Return,
        "throw" => StmtKind::Throw,
        "jump" => StmtKind::Jump,
        _ => StmtKind::Action,
    }
}

fn at(n: i64) -> usize {
    n.max(0) as usize
}

impl<'t> Builder<'t> {
    fn new(lang: &str, root: Node<'t>) -> Self {
        let lang = static_lang(lang);
        Builder {
            lang,
            v: vocab(lang),
            units: root.source_units(),
            scopes: Bindings::new(lang, root),
            root,
        }
    }

    fn is_read(&self, id: Node<'t>) -> bool {
        if self.scopes.declares(id) {
            return false;
        }
        let Some(p) = id.parent() else { return true };
        !sl::not_read(self.lang, p).iter().any(|c| c.id() == id.id())
    }

    /// "request.args" for request.args.get(...): access chains up to a called member; with keyed, a subscript by a
    /// string literal is a member too: evt["id"].
    fn access(&self, id: Node<'t>, keyed: bool) -> String {
        let mut n = id;
        // Kotlin and Dart subscripts by a string stay plain element reads
        let by_key = |p: Node| {
            keyed
                && !matches!(self.lang, "kotlin" | "dart")
                && !is_access(p.kind())
                && nm(p).len() == 2
                && is_string_key(nm(p)[1].kind())
        };
        let mut p = n.parent();
        while let Some(x) = p {
            if !((is_access(x.kind()) || by_key(x))
                && sl::member_of(self.lang, x).is_some_and(|o| o.id() == n.id()))
            {
                break;
            }
            if let Some(gp) = x.parent()
                && sl::is_call(self.lang, gp)
            {
                let parts = sl::call_parts(self.lang, gp);
                if same(parts.callee, Some(x)) || same(parts.receiver, Some(x)) {
                    break;
                }
            }
            n = x;
            p = n.parent();
        }
        flat(&n.text(), 60)
    }

    fn key(k: Option<String>) -> Key {
        k.map_or(Key::Outside, Key::Local)
    }

    fn reference(&self, id: Node<'t>) -> Ref {
        let access = self.access(id, false);
        let keyed = self.access(id, true);
        let key = Self::key(self.scopes.key(id));
        Ref {
            key,
            name: id.text(),
            keyed: (keyed != access).then_some(keyed),
            access,
        }
    }

    fn reads(&self, node: Opt<'t>) -> Vec<Ref> {
        let mut out = Vec::new();
        if let Some(node) = node {
            self.visit_reads(node, node, &mut out);
        }
        out
    }

    fn visit_reads(&self, n: Node<'t>, top: Node<'t>, out: &mut Vec<Ref>) {
        if self.v.skips(n.kind()) && n.id() != top.id() {
            return;
        }
        if sl::is_id(self.lang, Some(n)) {
            if self.is_read(n) {
                out.push(self.reference(n));
            }
            return;
        }
        for (name, pos) in sl::implicit_reads(self.lang, n) {
            out.push(Ref {
                key: Self::key(self.scopes.key_at(&name, pos, n)),
                access: name.clone(),
                name,
                keyed: None,
            });
        }
        for c in nm(n) {
            self.visit_reads(c, top, out);
        }
    }

    fn write(
        &self,
        id: Node<'t>,
        kind: WriteKind,
        span: Span,
        at: usize,
        value: &[Opt<'t>],
    ) -> Write {
        let key = self
            .scopes
            .key(id)
            .unwrap_or_else(|| format!("^{}", id.text()));
        Write {
            start: span.start,
            end: span.end,
            key,
            name: id.text(),
            kind,
            at,
            reads: value.iter().flat_map(|x| self.reads(*x)).collect(),
            controls: None,
            weak: false,
        }
    }

    fn weak_if(mut w: Write, weak: bool) -> Write {
        w.weak = weak;
        w
    }

    /// The variables an assignment target writes: bound names, or the object of a member write.
    fn targets(&self, n: Opt<'t>) -> Vec<(Node<'t>, bool)> {
        let Some(n) = n else { return vec![] };
        if sl::is_id(self.lang, Some(n)) {
            return vec![(n, false)];
        }
        if is_pattern(n.kind()) {
            return nm(n)
                .into_iter()
                .flat_map(|c| self.targets(Some(c)))
                .collect();
        }
        if self.lang == "rust" {
            let names = sl::pattern_names(self.lang, Some(n));
            if !names.is_empty() {
                return names.into_iter().map(|x| (x, false)).collect();
            }
        }
        sl::root_name(self.lang, Some(n))
            .into_iter()
            .map(|x| (x, true))
            .collect()
    }

    fn closure(&self, f: Node<'t>, controls: &[Header]) -> Branch {
        let params = sl::parameter_nodes(self.lang, f)
            .into_iter()
            .map(|p| {
                with_controls(
                    self.write(
                        p.name,
                        WriteKind::Param,
                        sp(p.node.start(), p.node.end()),
                        p.node.start(),
                        &[p.value],
                    ),
                    controls,
                )
            })
            .collect();
        Branch {
            role: Role::Closure,
            stmts: self.body(f),
            label: None,
            params,
            controls: Some(controls.to_vec()),
        }
    }

    /// Statements of a function or lambda body; an expression body and a tail expression are its return.
    fn body(&self, f: Node<'t>) -> Vec<Stmt> {
        let Some(body) = sl::body_of(self.lang, f) else {
            return vec![];
        };
        if !sl::is_block(self.lang, body) {
            return vec![self.simple(StmtKind::Return, body, Some(body))];
        }
        let mut stmts = self.block(Some(body));
        let tail = sl::tail_value(self.lang, f, body);
        if let (Some(tail), Some(last)) = (tail, stmts.last_mut())
            && last.kind == StmtKind::Action
            && last.start <= tail.start()
            && tail.end() <= last.end
        {
            last.kind = StmtKind::Return;
        }
        stmts
    }

    fn collect(&self, node: Node<'t>, span: Span, out: &mut Out) {
        self.visit_collect(node, node, span, out, &[]);
        // Dart calls sit at their argument lists, so a chain's calls read in source order
        if self.lang == "dart" {
            out.calls.sort_by_key(|c| c.start);
        }
    }

    fn visit_collect(
        &self,
        n: Node<'t>,
        top: Node<'t>,
        span: Span,
        out: &mut Out,
        controls: &[Header],
    ) {
        let v = self.v;
        if n.id() != top.id() && (sl::is_function(self.lang, n) || v.is_lambda(n.kind())) {
            out.closures.push(self.closure(n, controls));
            // a Dart class statement also holds its methods' calls, reads and writes
            if !(self.lang == "dart" && sl::is_class(self.lang, top) && !v.is_lambda(n.kind())) {
                return;
            }
        }
        if v.skips(n.kind()) && n.id() != top.id() {
            return;
        }
        if let Some(assign) = sl::assigns(self.lang, n) {
            for left in assign.left {
                for (id, weak) in self.targets(Some(left)) {
                    let weak = weak || assign.augmented;
                    // a plain assignment of the whole variable reads only its value; the others read the target too
                    let value = if weak { Some(n) } else { assign.right };
                    let w = self.write(id, WriteKind::Assign, span, n.start(), &[value]);
                    out.writes
                        .push(with_controls(Self::weak_if(w, weak), controls));
                }
            }
        } else if let Some(target) = sl::updates(self.lang, n) {
            for (id, _) in self.targets(Some(target)) {
                let w = self.write(id, WriteKind::Assign, span, n.start(), &[Some(n)]);
                out.writes
                    .push(with_controls(Self::weak_if(w, true), controls));
            }
        }
        if sl::is_call(self.lang, n) {
            let parts = sl::call_parts(self.lang, n);
            if parts.receiver.is_some()
                && v.mutating.test(&parts.member)
                && let Some(root) = sl::root_name(self.lang, parts.receiver)
            {
                out.writes.push(with_controls(
                    Self::weak_if(
                        self.write(root, WriteKind::Assign, span, n.start(), &[Some(n)]),
                        true,
                    ),
                    controls,
                ));
            }
            // strcpy(dst, src), sprintf(buf, fmt, x): the first argument takes the others
            if v.out_first.is_some_and(|r| r.test(&parts.chain))
                && let Some(dst) = sl::root_name(self.lang, parts.positional.first().copied())
            {
                let rest: Vec<Opt> = parts.positional.iter().skip(1).map(|x| Some(*x)).collect();
                out.writes.push(with_controls(
                    Self::weak_if(
                        self.write(dst, WriteKind::Assign, span, n.start(), &rest),
                        true,
                    ),
                    controls,
                ));
            }
            // A Dart call sits at its argument list: the callee chain is no read of the call and gives it no start
            let at = match n.field("arguments") {
                Some(a) if self.lang == "dart" && n.kind() == "call_expression" => a,
                _ => n,
            };
            out.calls.push(Call {
                start: at.start(),
                end: n.end(),
                col: at.start_pos().column + 1,
                text: n.text(),
                callee: flat(&parts.display, 60),
                reads: {
                    let mut reads = self.reads(Some(at));
                    if self.lang == "elixir" {
                        reads.extend(self.reads(sl::elixir_piped(n)));
                    }
                    reads
                },
                controls: controls.to_vec(),
                binds: self.binds(&parts),
                args: self.args(n, &parts),
            });
        }
        if let Some((condition, branches)) = sl::conditionals(self.lang, n) {
            if let Some(c) = condition {
                self.visit_collect(c, top, span, out, controls);
            }
            let mut inner = controls.to_vec();
            inner.push(Header {
                start: n.start(),
                end: n.end(),
                reads: self.reads(condition),
            });
            for b in branches {
                self.visit_collect(b, top, span, out, &inner);
            }
            return;
        }
        for c in nm(n) {
            self.visit_collect(c, top, span, out, controls);
        }
    }

    /// The values bound to the statement a call passes: the items of a list or tuple after the statement text
    /// (cursor.execute(sql, (a, b))) or the arguments after it (db.Exec(sql, a, b)). None when the text is not a
    /// string literal, or a spread, dictionary or array object stands for the list.
    fn binds(&self, parts: &sl::CallParts<'t>) -> Option<Vec<Bind>> {
        let at = parts
            .positional
            .iter()
            .position(|a| re!("string|template|text_block").test(a.kind()))?;
        let rest = &parts.positional[at + 1..];
        let items: Vec<Node<'t>> = match rest {
            [one] if matches!(one.kind(), "list" | "tuple" | "array" | "list_literal") => nm(*one),
            [one] if re!("dictionary|hash|map|creation|initializer").test(one.kind()) => {
                return None;
            }
            _ => rest.to_vec(),
        };
        if items
            .iter()
            .any(|i| re!("splat|spread|unpack").test(i.kind()))
        {
            return None;
        }
        Some(
            items
                .into_iter()
                .map(|i| Bind {
                    text: i.text(),
                    reads: self.reads(Some(i)),
                })
                .collect(),
        )
    }

    /// The positional arguments of a call, each with the values it reads; None when a spread, a keyword or named
    /// argument or a piped value leaves the positions of the arguments unknown.
    fn args(&self, call: Node<'t>, parts: &sl::CallParts<'t>) -> Option<Vec<Bind>> {
        if !parts.keywords.is_empty()
            || parts.values.len() != parts.positional.len()
            || (self.lang == "elixir" && sl::elixir_piped(call).is_some())
            || parts
                .positional
                .iter()
                .any(|i| re!("splat|spread|unpack").test(i.kind()))
        {
            return None;
        }
        Some(
            parts
                .positional
                .iter()
                .map(|i| Bind {
                    text: i.text(),
                    reads: self.reads(Some(*i)),
                })
                .collect(),
        )
    }

    /// End of a header: the last non-space character before the body.
    fn before(&self, body: Opt<'t>, fallback: usize) -> usize {
        let Some(body) = body else { return fallback };
        let mut i = body.start();
        while i > 0 && char::from_u32(self.units[i - 1] as u32).is_some_and(js::is_js_whitespace) {
            i -= 1;
        }
        i
    }

    fn stmt(
        &self,
        kind: StmtKind,
        n: Node<'t>,
        header_end: usize,
        header: &[Opt<'t>],
        branches: Vec<Branch>,
        extra: Vec<Write>,
    ) -> Stmt {
        let span = sp(n.start(), header_end);
        let mut out = Out {
            writes: extra,
            ..Default::default()
        };
        let nodes: Vec<Node> = header.iter().flatten().copied().collect();
        for h in &nodes {
            self.collect(*h, span, &mut out);
        }
        let mut all = out.closures;
        all.extend(branches);
        Stmt {
            kind,
            start: n.start(),
            end: n.end(),
            is_if: false,
            header_end,
            control_end: None,
            reads: nodes.iter().flat_map(|h| self.reads(Some(*h))).collect(),
            writes: out.writes,
            calls: out.calls,
            branches: all,
            post_test: false,
            cases: Cases::Arms,
        }
    }

    fn simple(&self, kind: StmtKind, n: Node<'t>, read_from: Opt<'t>) -> Stmt {
        self.stmt(kind, n, n.end(), &[read_from], vec![], vec![])
    }

    fn hidden_stmt(&self, n: Node<'t>) -> Vec<Stmt> {
        vec![self.stmt(StmtKind::Hidden, n, n.end(), &[], vec![], vec![])]
    }

    /// Statements of a block, or of a single statement used as a body.
    fn block(&self, n: Opt<'t>) -> Vec<Stmt> {
        let Some(n) = n else { return vec![] };
        if !sl::is_block(self.lang, n) {
            return self.statement(n);
        }
        if self.lang == "ruby"
            && nm(n)
                .iter()
                .any(|c| c.kind() == "rescue" || c.kind() == "ensure")
        {
            return vec![self.ruby_try(n)];
        }
        if self.lang == "elixir"
            && nm(n)
                .iter()
                .any(|c| matches!(c.kind(), "rescue_block" | "catch_block" | "after_block"))
        {
            return vec![self.elixir_try(n, n)];
        }
        nm(n).into_iter().flat_map(|c| self.statement(c)).collect()
    }

    fn branch(&self, n: Opt<'t>, role: Role) -> Branch {
        Branch {
            role,
            stmts: self.block(n),
            label: None,
            params: vec![],
            controls: None,
        }
    }

    fn nested(st: Stmt) -> Branch {
        controlled(vec![st])
    }

    /// A call that never returns (sys.exit, panic!, raise, die), as a statement or in an expression statement.
    fn exits(&self, n: Node<'t>) -> bool {
        let inner = if n.kind() == "expression_statement" {
            nm(n)
        } else {
            vec![n]
        };
        if let Some(c) = inner
            .first()
            .copied()
            .filter(|c| sl::is_call(self.lang, *c))
        {
            return self.v.exits.test(&sl::call_parts(self.lang, c).chain);
        }
        // Ruby: raise and exit without arguments are bare identifiers
        self.lang == "ruby" && n.kind() == "identifier" && self.v.exits.test(&n.text())
    }

    fn action(&self, n: Node<'t>) -> Stmt {
        self.simple(
            if self.exits(n) {
                StmtKind::Throw
            } else {
                StmtKind::Action
            },
            n,
            Some(n),
        )
    }

    fn hidden(&self, n: Node<'t>, name: Opt<'t>, closure: Opt<'t>) -> Stmt {
        let span = sp(n.start(), n.end());
        let writes = match name {
            Some(x) if sl::is_id(self.lang, Some(x)) => {
                vec![self.write(x, WriteKind::Decl, span, n.start(), &[])]
            }
            _ => vec![],
        };
        match closure {
            Some(c) => self.stmt(
                StmtKind::Hidden,
                n,
                n.end(),
                &[],
                vec![self.closure(c, &[])],
                writes,
            ),
            None => self.stmt(StmtKind::Hidden, n, n.end(), &[Some(n)], vec![], writes),
        }
    }

    fn jump(&self, n: Node<'t>) -> Option<Vec<Stmt>> {
        let k = sl::exit_kind(n)?;
        Some(vec![if k == "jump" {
            self.simple(StmtKind::Jump, n, None)
        } else {
            self.simple(kind_of(k), n, Some(n))
        }])
    }

    fn default(&self, n: Node<'t>) -> Vec<Stmt> {
        self.jump(n).unwrap_or_else(|| vec![self.action(n)])
    }

    fn statement(&self, n: Node<'t>) -> Vec<Stmt> {
        if sl::is_block(self.lang, n) {
            return self.block(Some(n));
        }
        let mut out = match self.lang {
            "python" => self.python(n),
            "go" => self.go(n),
            "java" => self.java(n),
            "rust" => self.rust(n),
            "csharp" => self.csharp(n),
            "kotlin" => self.kotlin(n),
            "ruby" => self.ruby(n),
            "php" => self.php(n),
            "swift" => self.swift(n),
            "scala" => self.scala(n),
            "dart" => self.dart(n),
            "lua" => self.lua(n),
            "bash" => self.bash(n),
            "elixir" => self.elixir(n),
            _ => self.c(n),
        };
        // how the statement's own node runs: a post-tested loop, the kind of switch
        if let [st] = out.as_mut_slice()
            && st.start == n.start()
            && st.end == n.end()
        {
            match st.kind {
                StmtKind::Loop if Self::post_tested(n.kind()) => st.post_test = true,
                StmtKind::Decision => st.cases = self.cases_of(n),
                _ => {}
            }
        }
        out
    }

    fn post_tested(kind: &str) -> bool {
        matches!(
            kind,
            "do_statement"
                | "do_while_statement"
                | "do_while_expression"
                | "repeat_statement"
                | "repeat_while_statement"
        )
    }

    /// How the branches of a decision node are chosen: a switch that falls through, one that does not, or arms.
    fn cases_of(&self, n: Node<'t>) -> Cases {
        match (self.lang, n.kind()) {
            ("java", "switch_statement" | "switch_expression") => {
                let rules = named(n.field("body"))
                    .iter()
                    .any(|c| c.kind() == "switch_rule");
                if rules {
                    Cases::Switch
                } else {
                    Cases::Fallthrough
                }
            }
            ("c" | "cpp" | "php", "switch_statement") => Cases::Fallthrough,
            (
                "go" | "csharp" | "swift" | "dart" | "bash",
                "expression_switch_statement"
                | "type_switch_statement"
                | "select_statement"
                | "switch_statement"
                | "case_statement",
            ) => Cases::Switch,
            _ => Cases::Arms,
        }
    }

    fn loop_writes(&self, targets: Opt<'t>, value: Opt<'t>, span: Span) -> Vec<Write> {
        self.scopes
            .pattern_ids(targets)
            .into_iter()
            .map(|id| self.write(id, WriteKind::Loop, span, span.start, &[value]))
            .collect()
    }

    /// A switch case or match arm: its label from start to end (none for a default), and its statements.
    fn labeled(
        &self,
        start: usize,
        end: Option<usize>,
        labels: &[Node<'t>],
        stmts: Vec<Stmt>,
    ) -> Branch {
        let label = end.map(|end| Header {
            start,
            end,
            reads: labels.iter().flat_map(|l| self.reads(Some(*l))).collect(),
        });
        Branch {
            role: Role::Controlled,
            stmts,
            label,
            params: vec![],
            controls: None,
        }
    }

    /// catch (E e) and rescue => e: the handler with the exception it binds; the binding spans at.
    fn handler(&self, clause: Node<'t>, name: Opt<'t>, body: Opt<'t>, at_node: Opt<'t>) -> Branch {
        let span = match at_node {
            Some(a) => sp(a.start(), a.end()),
            None => sp(clause.start(), clause.start()),
        };
        let params = match name {
            Some(_) => self
                .scopes
                .pattern_ids(name)
                .into_iter()
                .map(|id| self.write(id, WriteKind::Decl, span, span.start, &[]))
                .collect(),
            None => vec![],
        };
        Branch {
            role: Role::Free,
            stmts: self.block(body),
            label: None,
            params,
            controls: None,
        }
    }

    fn index_of(&self, pat: &str, from: usize) -> i64 {
        index_of(self.units, pat, from)
    }
    fn last_index_of(&self, pat: &str, from: usize) -> i64 {
        last_index_of(self.units, pat, from)
    }

    fn python(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" | "elif_clause" => {
                let alts = if n.kind() == "if_statement" {
                    n.fields("alternative")
                } else {
                    vec![]
                };
                vec![self.py_if(n, f("consequence"), &alts)]
            }
            "for_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let writes = self.loop_writes(f("left"), f("right"), sp(n.start(), end));
                let mut branches = vec![self.branch(body, Role::Controlled)];
                if let Some(els) = f("alternative") {
                    branches.push(self.branch(els.field("body"), Role::Controlled));
                }
                vec![self.stmt(StmtKind::Loop, n, end, &[f("right")], branches, writes)]
            }
            "while_statement" => {
                let body = f("body");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                if let Some(els) = f("alternative") {
                    branches.push(self.branch(els.field("body"), Role::Controlled));
                }
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[f("condition")],
                    branches,
                    vec![],
                )]
            }
            "try_statement" => {
                let body = f("body");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                for c in nm(n) {
                    match c.kind() {
                        "except_clause" | "except_group_clause" => {
                            let name = c
                                .descendants_of_type(&["as_pattern_target"])
                                .into_iter()
                                .next();
                            branches.push(self.handler(
                                c,
                                name,
                                nm(c).into_iter().find(|x| x.kind() == "block"),
                                name,
                            ));
                        }
                        "else_clause" => branches.push(self.branch(c.field("body"), Role::Free)),
                        "finally_clause" => {
                            branches.push(self.branch(
                                nm(c).into_iter().find(|x| x.kind() == "block"),
                                Role::Free,
                            ))
                        }
                        _ => {}
                    }
                }
                vec![self.stmt(
                    StmtKind::Try,
                    n,
                    self.before(body, n.end()),
                    &[],
                    branches,
                    vec![],
                )]
            }
            "with_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let clause = nm(n).into_iter().find(|c| c.kind() == "with_clause");
                let mut writes = Vec::new();
                for p in clause
                    .map(|c| c.descendants_of_type(&["as_pattern"]))
                    .unwrap_or_default()
                {
                    for id in self.scopes.pattern_ids(p.field("alias")) {
                        writes.push(self.write(
                            id,
                            WriteKind::Decl,
                            sp(n.start(), end),
                            p.start(),
                            &[nm(p).into_iter().next()],
                        ));
                    }
                }
                vec![self.stmt(
                    StmtKind::Action,
                    n,
                    end,
                    &[clause],
                    vec![self.branch(body, Role::Free)],
                    writes,
                )]
            }
            "match_statement" => {
                let body = f("body");
                let branches = named(body)
                    .into_iter()
                    .filter(|c| c.kind() == "case_clause")
                    .map(|c| {
                        let consequence = c.field("consequence");
                        let labels: Vec<Node> =
                            nm(c).into_iter().filter(|x| x.kind() != "block").collect();
                        self.labeled(
                            c.start(),
                            Some(self.before(consequence, c.end())),
                            &labels,
                            self.block(consequence),
                        )
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(body, n.end()),
                    &[f("subject")],
                    branches,
                    vec![],
                )]
            }
            "raise_statement" => vec![self.simple(StmtKind::Throw, n, Some(n))],
            "function_definition" => vec![self.hidden(n, f("name"), Some(n))],
            "class_definition" => vec![self.hidden(n, f("name"), None)],
            "decorated_definition" => {
                let Some(def) = f("definition") else {
                    return vec![];
                };
                let mut st = self.hidden(
                    def,
                    def.field("name"),
                    if def.kind() == "function_definition" {
                        Some(def)
                    } else {
                        None
                    },
                );
                st.start = n.start();
                vec![st]
            }
            "pass_statement"
            | "import_statement"
            | "import_from_statement"
            | "future_import_statement"
            | "global_statement"
            | "nonlocal_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn py_if(&self, n: Node<'t>, consequence: Opt<'t>, alts: &[Node<'t>]) -> Stmt {
        let mut branches = vec![self.branch(consequence, Role::Controlled)];
        if let Some(first) = alts.first() {
            if first.kind() == "else_clause" {
                branches.push(self.branch(first.field("body"), Role::Controlled));
            } else if first.kind() == "elif_clause" {
                branches.push(Self::nested(self.py_if(
                    *first,
                    first.field("consequence"),
                    &alts[1..],
                )));
            }
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            self.before(consequence, n.end()),
            &[n.field("condition")],
            branches,
            vec![],
        ))
    }

    fn go(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" => {
                let consequence = f("consequence");
                let mut branches = vec![self.branch(consequence, Role::Controlled)];
                if let Some(alt) = f("alternative") {
                    branches.push(self.branch(Some(alt), Role::Controlled));
                }
                vec![if_stmt(self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(consequence, n.end()),
                    &[f("initializer"), f("condition")],
                    branches,
                    vec![],
                ))]
            }
            "for_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let head = nm(n).into_iter().find(|c| !same(Some(*c), body));
                if let Some(h) = head.filter(|h| h.kind() == "range_clause") {
                    let writes =
                        self.loop_writes(h.field("left"), h.field("right"), sp(n.start(), end));
                    return vec![self.stmt(
                        StmtKind::Loop,
                        n,
                        end,
                        &[h.field("right")],
                        vec![self.branch(body, Role::Controlled)],
                        writes,
                    )];
                }
                let header = match head {
                    Some(h) if h.kind() == "for_clause" => vec![
                        h.field("initializer"),
                        h.field("condition"),
                        h.field("update"),
                    ],
                    other => vec![other],
                };
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "expression_switch_statement" | "type_switch_statement" | "select_statement" => {
                let cases: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| c.kind().ends_with("_case"))
                    .collect();
                let header: Vec<Opt> = nm(n)
                    .into_iter()
                    .filter(|c| !c.kind().ends_with("_case"))
                    .map(Some)
                    .collect();
                let branches = cases
                    .iter()
                    .map(|c| {
                        let mut labels = c.fields("value");
                        labels.extend(c.fields("type"));
                        labels.extend(c.fields("communication"));
                        let stmts: Vec<Stmt> = nm(*c)
                            .into_iter()
                            .filter(|x| !labels.iter().any(|l| l.id() == x.id()))
                            .flat_map(|s| self.statement(s))
                            .collect();
                        let end = match labels.last() {
                            Some(l) => l.end() + 1,
                            None => at(c.start() as i64
                                + index_of(&c.text().encode_utf16().collect::<Vec<_>>(), ":", 0)
                                + 1),
                        };
                        self.labeled(
                            c.start(),
                            if c.kind() == "default_case" {
                                None
                            } else {
                                Some(end)
                            },
                            &labels,
                            stmts,
                        )
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(cases.first().copied(), n.end()),
                    &header,
                    branches,
                    vec![],
                )]
            }
            "goto_statement" | "fallthrough_statement" => {
                vec![self.simple(StmtKind::Jump, n, None)]
            }
            "labeled_statement" => nm(n)
                .into_iter()
                .rfind(|c| c.kind() != "label_name")
                .map(|i| self.statement(i))
                .unwrap_or_default(),
            "type_declaration" | "empty_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn java(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" => {
                let cond = f("condition");
                let mut branches = vec![self.branch(f("consequence"), Role::Controlled)];
                if let Some(alt) = f("alternative") {
                    branches.push(self.branch(Some(alt), Role::Controlled));
                }
                vec![if_stmt(self.stmt(
                    StmtKind::Decision,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    branches,
                    vec![],
                ))]
            }
            "for_statement" => {
                let body = f("body");
                let mut header: Vec<Opt> = n.fields("init").into_iter().map(Some).collect();
                header.push(f("condition"));
                header.extend(n.fields("update").into_iter().map(Some));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "enhanced_for_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let writes = f("name")
                    .map(|name| {
                        vec![self.write(
                            name,
                            WriteKind::Loop,
                            sp(n.start(), end),
                            n.start(),
                            &[f("value")],
                        )]
                    })
                    .unwrap_or_default();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[f("value")],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    vec![self.branch(f("body"), Role::Controlled)],
                    vec![],
                )]
            }
            "do_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 2,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "try_statement" | "try_with_resources_statement" => {
                let body = f("body");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                for c in nm(n) {
                    if c.kind() == "catch_clause" {
                        let p = nm(c)
                            .into_iter()
                            .find(|x| x.kind() == "catch_formal_parameter");
                        let name = p.and_then(|p| p.field("name"));
                        branches.push(self.handler(
                            c,
                            name,
                            c.field("body"),
                            if p.is_some() { p } else { name },
                        ));
                    } else if c.kind() == "finally_clause" {
                        branches.push(
                            self.branch(
                                nm(c).into_iter().find(|x| x.kind() == "block"),
                                Role::Free,
                            ),
                        );
                    }
                }
                vec![self.stmt(
                    StmtKind::Try,
                    n,
                    body.map_or(n.end(), |b| b.start() + 1),
                    &[f("resources")],
                    branches,
                    vec![],
                )]
            }
            "switch_expression" | "switch_statement" => {
                let body = f("body");
                let cond = f("condition");
                let branches = named(body)
                    .into_iter()
                    .map(|g| {
                        let labels: Vec<Node> = nm(g)
                            .into_iter()
                            .filter(|x| x.kind() == "switch_label")
                            .collect();
                        let rest: Vec<Stmt> = nm(g)
                            .into_iter()
                            .filter(|x| x.kind() != "switch_label")
                            .flat_map(|s| self.statement(s))
                            .collect();
                        let is_default = labels.len() == 1 && labels[0].text() == "default";
                        let end = match labels.last() {
                            Some(l) if !is_default => Some(l.end() + 1),
                            _ => None,
                        };
                        self.labeled(g.start(), end, &labels, rest)
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    branches,
                    vec![],
                )]
            }
            "expression_statement" => match nm(n).into_iter().next() {
                Some(inner) if inner.kind() == "switch_expression" => self.statement(inner),
                _ => vec![self.simple(StmtKind::Action, n, Some(n))],
            },
            "yield_statement" => vec![self.simple(StmtKind::Return, n, Some(n))],
            "labeled_statement" => nm(n)
                .into_iter()
                .rfind(|c| c.kind() != "identifier")
                .map(|i| self.statement(i))
                .unwrap_or_default(),
            "synchronized_statement" => {
                let body = f("body");
                let lock = nm(n)
                    .into_iter()
                    .find(|c| c.kind() == "parenthesized_expression");
                vec![self.stmt(
                    StmtKind::Action,
                    n,
                    self.before(body, n.end()),
                    &[lock],
                    vec![self.branch(body, Role::Free)],
                    vec![],
                )]
            }
            "local_class_declaration"
            | "class_declaration"
            | "record_declaration"
            | "interface_declaration"
            | "enum_declaration" => vec![self.hidden(n, None, None)],
            "empty_statement" | ";" => self.hidden_stmt(n),
            _ => self
                .jump(n)
                .unwrap_or_else(|| vec![self.simple(StmtKind::Action, n, Some(n))]),
        }
    }

    fn rust(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "expression_statement" => match nm(n).into_iter().next() {
                Some(inner) if is_rust_compound(inner.kind()) => self.statement(inner),
                _ => vec![self.action(n)],
            },
            "if_expression" => vec![self.rust_if(n)],
            "match_expression" => {
                let arms: Vec<Node> = named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "match_arm")
                    .collect();
                let branches = arms
                    .iter()
                    .map(|arm| {
                        let value = arm.field("value");
                        let pattern = arm.field("pattern");
                        let end = self.before(value, arm.end());
                        let is_wild = pattern.is_some_and(|p| p.text() == "_");
                        self.labeled(
                            arm.start(),
                            if is_wild { None } else { Some(end) },
                            &pattern.into_iter().collect::<Vec<_>>(),
                            if value.is_some() {
                                self.block(value)
                            } else {
                                vec![]
                            },
                        )
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(arms.first().copied(), n.end()),
                    &[f("value")],
                    branches,
                    vec![],
                )]
            }
            "for_expression" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let writes = self.loop_writes(f("pattern"), f("value"), sp(n.start(), end));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[f("value")],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_expression" => {
                let body = f("body");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[f("condition")],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "loop_expression" => {
                let body = f("body");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "unsafe_block" => self.block(nm(n).into_iter().find(|c| c.kind() == "block")),
            "function_item" => vec![self.hidden(n, f("name"), Some(n))],
            "struct_item"
            | "enum_item"
            | "trait_item"
            | "impl_item"
            | "union_item"
            | "use_declaration"
            | "mod_item"
            | "macro_definition"
            | "attribute_item"
            | "inner_attribute_item"
            | "type_item"
            | "empty_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn rust_if(&self, n: Node<'t>) -> Stmt {
        let consequence = n.field("consequence");
        let mut branches = vec![self.branch(consequence, Role::Controlled)];
        match named(n.field("alternative")).into_iter().next() {
            Some(alt) if alt.kind() == "if_expression" => {
                branches.push(Self::nested(self.rust_if(alt)))
            }
            Some(alt) => branches.push(self.branch(Some(alt), Role::Controlled)),
            None => {}
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            self.before(consequence, n.end()),
            &[n.field("condition")],
            branches,
            vec![],
        ))
    }

    fn csharp(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        let stmt_like = |t: &str| t.ends_with("_statement") || t == "block";
        match n.kind() {
            "if_statement" => {
                let consequence = f("consequence");
                let mut branches = vec![self.branch(consequence, Role::Controlled)];
                if let Some(alt) = f("alternative") {
                    branches.push(self.branch(Some(alt), Role::Controlled));
                }
                vec![if_stmt(self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(consequence, n.end()),
                    &[f("condition")],
                    branches,
                    vec![],
                ))]
            }
            "switch_statement" => {
                let sections: Vec<Node> = named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "switch_section")
                    .collect();
                let branches = sections
                    .iter()
                    .map(|s| {
                        let kids = nm(*s);
                        let labels: Vec<Node> = kids
                            .iter()
                            .copied()
                            .filter(|c| !stmt_like(c.kind()))
                            .collect();
                        let stmts: Vec<Stmt> = kids
                            .iter()
                            .copied()
                            .filter(|c| stmt_like(c.kind()))
                            .flat_map(|x| self.statement(x))
                            .collect();
                        let is_default =
                            s.children().first().is_some_and(|c| c.kind() == "default");
                        let end = match labels.last() {
                            Some(l) if !is_default => Some(at(self.index_of(":", l.end()) + 1)),
                            _ => None,
                        };
                        self.labeled(s.start(), end, &labels, stmts)
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(sections.first().copied(), n.end()),
                    &[f("value")],
                    branches,
                    vec![],
                )]
            }
            "for_statement" => {
                let body = f("body");
                let mut header: Vec<Opt> = n.fields("initializer").into_iter().map(Some).collect();
                header.push(f("condition"));
                header.extend(n.fields("update").into_iter().map(Some));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "foreach_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let writes = self.loop_writes(f("left"), f("right"), sp(n.start(), end));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[f("right")],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let body = f("body");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[f("condition")],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "do_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 2,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "try_statement" => {
                let body = f("body");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                for c in nm(n) {
                    if c.kind() == "catch_clause" {
                        let decl = nm(c).into_iter().find(|x| x.kind() == "catch_declaration");
                        let name = decl.and_then(|d| d.field("name"));
                        branches.push(self.handler(c, name, c.field("body"), name));
                    } else if c.kind() == "finally_clause" {
                        branches.push(
                            self.branch(
                                nm(c).into_iter().find(|x| x.kind() == "block"),
                                Role::Free,
                            ),
                        );
                    }
                }
                vec![self.stmt(
                    StmtKind::Try,
                    n,
                    body.map_or(n.end(), |b| b.start() + 1),
                    &[],
                    branches,
                    vec![],
                )]
            }
            "using_statement" | "lock_statement" | "fixed_statement" => {
                let body = f("body").or_else(|| nm(n).last().copied());
                let header: Vec<Opt> = nm(n)
                    .into_iter()
                    .filter(|c| !same(Some(*c), body))
                    .map(Some)
                    .collect();
                vec![self.stmt(
                    StmtKind::Action,
                    n,
                    self.before(body, n.end()),
                    &header,
                    vec![self.branch(body, Role::Free)],
                    vec![],
                )]
            }
            "checked_statement" | "unsafe_statement" => {
                self.block(nm(n).into_iter().find(|c| c.kind() == "block"))
            }
            "labeled_statement" => match nm(n).last().copied() {
                Some(inner) if inner.kind() != "identifier" => self.statement(inner),
                _ => vec![],
            },
            "local_function_statement" => vec![self.hidden(n, f("name"), Some(n))],
            "goto_statement" => vec![self.simple(StmtKind::Jump, n, None)],
            "yield_statement" => vec![self.simple(
                if re!(r"^yield\s+break\b").test(&n.text()) {
                    StmtKind::Jump
                } else {
                    StmtKind::Return
                },
                n,
                Some(n),
            )],
            "empty_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn kotlin(&self, n: Node<'t>) -> Vec<Stmt> {
        match n.kind() {
            "lambda_parameters" => vec![],
            "if_expression" => vec![self.kotlin_if(n)],
            "when_expression" => {
                let subject = nm(n).into_iter().find(|c| c.kind() == "when_subject");
                let entries: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| c.kind() == "when_entry")
                    .collect();
                let branches = entries
                    .iter()
                    .map(|e| {
                        let conds = e.fields("condition");
                        let body = nm(*e).into_iter().rfind(|c| !conds.contains(c));
                        let end = conds.last().map(|l| at(self.index_of("->", l.end()) + 2));
                        self.labeled(e.start(), end, &conds, self.block(body))
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(entries.first().copied(), n.end()),
                    &[subject],
                    branches,
                    vec![],
                )]
            }
            "for_statement" => {
                let kids = nm(n);
                let target = kids.iter().copied().find(|c| {
                    c.kind() == "variable_declaration" || c.kind() == "multi_variable_declaration"
                });
                let body = n.field("body").or_else(|| kids.last().copied());
                let iterated = kids.iter().copied().find(|c| {
                    !same(Some(*c), target) && !same(Some(*c), body) && c.kind() != "annotation"
                });
                let end = self.before(body, n.end());
                let writes = self.loop_writes(target, iterated, sp(n.start(), end));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[iterated],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let cond = n.field("condition");
                let body = nm(n).into_iter().rfind(|c| !same(Some(*c), cond));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[cond],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "do_while_statement" => {
                let cond = n.field("condition");
                let body = nm(n).into_iter().find(|c| !same(Some(*c), cond));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    n.start() + 2,
                    &[cond],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "try_expression" => {
                let body = nm(n).into_iter().find(|c| c.kind() == "block");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                for c in nm(n) {
                    if c.kind() == "catch_block" {
                        let name = nm(c).into_iter().find(|x| x.kind() == "identifier");
                        branches.push(self.handler(
                            c,
                            name,
                            nm(c).into_iter().find(|x| x.kind() == "block"),
                            name,
                        ));
                    } else if c.kind() == "finally_block" {
                        branches.push(
                            self.branch(
                                nm(c).into_iter().find(|x| x.kind() == "block"),
                                Role::Free,
                            ),
                        );
                    }
                }
                let brace = self.index_of("{", n.start());
                let end = if brace >= 0 && (brace as usize) < n.end() {
                    brace as usize + 1
                } else {
                    n.end()
                };
                vec![self.stmt(StmtKind::Try, n, end, &[], branches, vec![])]
            }
            "function_declaration" => vec![self.hidden(n, n.field("name"), Some(n))],
            "class_declaration" | "object_declaration" | "type_alias" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn kotlin_if(&self, n: Node<'t>) -> Stmt {
        let cond = n.field("condition");
        let bodies: Vec<Node> = nm(n)
            .into_iter()
            .filter(|c| !same(Some(*c), cond))
            .collect();
        let consequence = bodies.first().copied();
        let mut branches = vec![self.branch(consequence, Role::Controlled)];
        if let Some(alt) = bodies.get(1) {
            branches.push(match alt.kind() {
                "if_expression" => Self::nested(self.kotlin_if(*alt)),
                _ => self.branch(Some(*alt), Role::Controlled),
            });
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            self.before(consequence, n.end()),
            &[cond],
            branches,
            vec![],
        ))
    }

    fn ruby(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if" | "unless" | "elsif" => vec![self.ruby_if(n)],
            "if_modifier" | "unless_modifier" => vec![if_stmt(self.stmt(
                StmtKind::Decision,
                n,
                n.end(),
                &[f("condition")],
                vec![controlled(self.block(f("body")))],
                vec![],
            ))],
            "while" | "until" => {
                let body = f("body");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[f("condition")],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "while_modifier" | "until_modifier" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.end(),
                &[f("condition")],
                vec![controlled(self.block(f("body")))],
                vec![],
            )],
            "for" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let value = f("value");
                let writes = self.loop_writes(f("pattern"), value, sp(n.start(), end));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[value],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "case" | "case_match" => {
                let clauses: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| matches!(c.kind(), "when" | "in_clause" | "else"))
                    .collect();
                let branches = clauses
                    .iter()
                    .map(|c| {
                        if c.kind() == "else" {
                            return self.labeled(c.start(), None, &[], self.block(Some(*c)));
                        }
                        let body = c.field("body");
                        let labels: Vec<Node> = nm(*c)
                            .into_iter()
                            .filter(|x| !same(Some(*x), body))
                            .collect();
                        self.labeled(
                            c.start(),
                            Some(self.before(body, c.end())),
                            &labels,
                            self.block(body),
                        )
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(clauses.first().copied(), n.end()),
                    &[f("value")],
                    branches,
                    vec![],
                )]
            }
            "begin" => vec![self.ruby_try(n)],
            "method" | "singleton_method" => vec![self.hidden(n, None, Some(n))],
            "class" | "module" | "singleton_class" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn ruby_if(&self, n: Node<'t>) -> Stmt {
        let consequence = n.field("consequence");
        let mut branches = vec![self.branch(consequence, Role::Controlled)];
        match n.field("alternative") {
            Some(alt) if alt.kind() == "elsif" => branches.push(Self::nested(self.ruby_if(alt))),
            Some(alt) => branches.push(self.branch(Some(alt), Role::Controlled)),
            None => {}
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            self.before(consequence, n.end()),
            &[n.field("condition")],
            branches,
            vec![],
        ))
    }

    /// begin ... rescue ... else ... ensure ... end, or a method body with rescue clauses.
    fn lua(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" => vec![self.lua_if(n, &n.fields("alternative"))],
            "for_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let clause = f("clause");
                let span = sp(n.start(), end);
                let mut writes = Vec::new();
                if let Some(c) = clause {
                    let values: Vec<Opt> = if c.kind() == "for_numeric_clause" {
                        ["start", "end", "step"]
                            .iter()
                            .map(|k| c.field(k))
                            .collect()
                    } else {
                        nm(c)
                            .into_iter()
                            .filter(|x| x.kind() == "expression_list")
                            .map(Some)
                            .collect()
                    };
                    let names = if c.kind() == "for_numeric_clause" {
                        c.field("name").into_iter().collect()
                    } else {
                        nm(c)
                            .into_iter()
                            .find(|x| x.kind() == "variable_list")
                            .map(nm)
                            .unwrap_or_default()
                    };
                    for id in names {
                        writes.push(self.write(id, WriteKind::Loop, span, span.start, &values));
                    }
                }
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[clause],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let body = f("body");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[f("condition")],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "repeat_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 6,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "do_statement" => self.block(f("body")),
            "function_declaration" => {
                let name = f("name").filter(|x| x.kind() == "identifier");
                vec![self.hidden(n, name, Some(n))]
            }
            "goto_statement" => vec![self.simple(StmtKind::Jump, n, None)],
            "label_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn lua_if(&self, n: Node<'t>, alts: &[Node<'t>]) -> Stmt {
        let consequence = n.field("consequence");
        let mut branches = vec![self.branch(consequence, Role::Controlled)];
        if let Some(first) = alts.first() {
            if first.kind() == "else_statement" {
                branches.push(self.branch(first.field("body"), Role::Controlled));
            } else if first.kind() == "elseif_statement" {
                branches.push(Self::nested(self.lua_if(*first, &alts[1..])));
            }
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            self.before(consequence, n.end()),
            &[n.field("condition")],
            branches,
            vec![],
        ))
    }

    fn bash(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" => {
                let conds = n.fields("condition");
                let kids: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| !conds.iter().any(|x| x.id() == c.id()))
                    .collect();
                let (alts, body): (Vec<Node>, Vec<Node>) = kids
                    .into_iter()
                    .partition(|c| matches!(c.kind(), "elif_clause" | "else_clause"));
                vec![self.bash_if(n, &conds, &body, &alts)]
            }
            "for_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let values: Vec<Opt> = n.fields("value").into_iter().map(Some).collect();
                let writes = f("variable")
                    .map(|v| {
                        vec![self.write(v, WriteKind::Loop, sp(n.start(), end), n.start(), &values)]
                    })
                    .unwrap_or_default();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &values,
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "c_style_for_statement" => {
                let body = f("body");
                let header: Vec<Opt> = ["initializer", "condition", "update"]
                    .iter()
                    .map(|k| f(k))
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "while_statement" => {
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    vec![self.branch(f("body"), Role::Controlled)],
                    vec![],
                )]
            }
            "case_statement" => {
                let value = f("value");
                let branches = nm(n)
                    .into_iter()
                    .filter(|c| c.kind() == "case_item")
                    .map(|c| {
                        let patterns = c.fields("value");
                        let stmts: Vec<Stmt> = nm(c)
                            .into_iter()
                            .filter(|x| !patterns.iter().any(|p| p.id() == x.id()))
                            .flat_map(|s| self.statement(s))
                            .collect();
                        let wild = patterns.len() == 1 && patterns[0].text() == "*";
                        let end = patterns
                            .last()
                            .map(|v| at(self.index_of(")", v.end()) + 1))
                            .filter(|_| !wild);
                        self.labeled(c.start(), end, &patterns, stmts)
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    value.map_or(n.end(), |v| v.end()),
                    &[value],
                    branches,
                    vec![],
                )]
            }
            "function_definition" => vec![self.hidden(n, None, Some(n))],
            "redirected_statement" => match f("body") {
                Some(b)
                    if matches!(
                        b.kind(),
                        "while_statement"
                            | "for_statement"
                            | "c_style_for_statement"
                            | "if_statement"
                            | "case_statement"
                            | "subshell"
                            | "compound_statement"
                    ) =>
                {
                    self.statement(b)
                }
                _ => self.default(n),
            },
            "subshell" => nm(n).into_iter().flat_map(|c| self.statement(c)).collect(),
            "command" => {
                let name = f("name").map(|x| x.text()).unwrap_or_default();
                match name.as_str() {
                    "return" => vec![self.simple(StmtKind::Return, n, Some(n))],
                    "break" | "continue" => vec![self.simple(StmtKind::Jump, n, None)],
                    _ => self.default(n),
                }
            }
            _ => self.default(n),
        }
    }

    fn bash_if(
        &self,
        n: Node<'t>,
        conds: &[Node<'t>],
        body: &[Node<'t>],
        alts: &[Node<'t>],
    ) -> Stmt {
        let mut branches = vec![controlled(
            body.iter().flat_map(|c| self.statement(*c)).collect(),
        )];
        if let Some(first) = alts.first() {
            let kids = nm(*first);
            if first.kind() == "else_clause" {
                branches.push(controlled(
                    kids.into_iter().flat_map(|c| self.statement(c)).collect(),
                ));
            } else if let Some((cond, rest)) = kids.split_first() {
                branches.push(Self::nested(self.bash_if(
                    *first,
                    std::slice::from_ref(cond),
                    rest,
                    &alts[1..],
                )));
            }
        }
        let header: Vec<Opt> = conds.iter().map(|c| Some(*c)).collect();
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            conds.last().map_or(n.end(), |c| c.end()),
            &header,
            branches,
            vec![],
        ))
    }

    /// A clause of an Elixir case, receive, with, try or fn: pattern -> body. Patterns bind their variables for the
    /// body (from subject when it is known); with labelled, the pattern and guard are the branch's condition.
    fn elixir_clause(
        &self,
        clause: Node<'t>,
        subject: Opt<'t>,
        role: Role,
        labelled: bool,
        patterns: bool,
    ) -> Branch {
        let left = clause.field("left");
        let span = sp(clause.start(), left.map_or(clause.start(), |l| l.end()));
        let params = left
            .filter(|_| patterns)
            .map(sl::elixir_clause_names)
            .unwrap_or_default()
            .into_iter()
            .map(|id| self.write(id, WriteKind::Decl, span, span.start, &[subject]))
            .collect();
        Branch {
            role,
            stmts: self.block(clause.field("right")),
            label: left.filter(|_| labelled).map(|l| Header {
                start: clause.start(),
                end: l.end(),
                reads: self.reads(Some(l)),
            }),
            params,
            controls: None,
        }
    }

    fn elixir_clauses(&self, block: Opt<'t>) -> Vec<Node<'t>> {
        block
            .map(nm)
            .unwrap_or_default()
            .into_iter()
            .filter(|c| c.kind() == "stab_clause")
            .collect()
    }

    fn elixir_try(&self, n: Node<'t>, block: Node<'t>) -> Stmt {
        let kids = nm(block);
        let is_clause = |k: &str| {
            matches!(
                k,
                "rescue_block" | "catch_block" | "else_block" | "after_block"
            )
        };
        let mut branches = vec![controlled(
            kids.iter()
                .filter(|c| !is_clause(c.kind()))
                .flat_map(|c| self.statement(*c))
                .collect(),
        )];
        for c in kids.iter().filter(|c| is_clause(c.kind())) {
            if c.kind() == "after_block" {
                branches.push(Branch {
                    role: Role::Free,
                    stmts: nm(*c).into_iter().flat_map(|x| self.statement(x)).collect(),
                    label: None,
                    params: vec![],
                    controls: None,
                });
                continue;
            }
            for clause in self.elixir_clauses(Some(*c)) {
                branches.push(self.elixir_clause(clause, None, Role::Free, false, true));
            }
        }
        let end = if n.id() == block.id() {
            block.start() + 2
        } else {
            self.before(Some(block), n.end())
        };
        self.stmt(StmtKind::Try, n, end, &[], branches, vec![])
    }

    fn elixir(&self, n: Node<'t>) -> Vec<Stmt> {
        let Some(target) = sl::elixir_target(n) else {
            return self.default(n);
        };
        let args = sl::elixir_args(n);
        let first = args.first().copied().filter(|a| a.kind() != "keywords");
        let header: Vec<Opt> = args
            .iter()
            .filter(|a| a.kind() != "keywords")
            .map(|a| Some(*a))
            .collect();
        let do_block = nm(n).into_iter().find(|c| c.kind() == "do_block");
        let end = do_block.map_or_else(
            || args.last().map_or(n.end(), |a| a.end()),
            |b| self.before(Some(b), n.end()),
        );
        match target.as_str() {
            "def" | "defp" | "defmacro" | "defmacrop" if sl::is_function(self.lang, n) => {
                vec![self.hidden(n, None, Some(n))]
            }
            "defmodule" | "defprotocol" | "defimpl" | "alias" | "import" | "require" | "use"
            | "defstruct" | "defexception" | "defdelegate" | "defguard" | "defguardp"
            | "defoverridable" => self.hidden_stmt(n),
            "if" | "unless" => {
                let (yes, no) = match do_block {
                    Some(b) => {
                        let kids = nm(b);
                        let main = kids
                            .iter()
                            .filter(|c| c.kind() != "else_block")
                            .flat_map(|c| self.statement(*c))
                            .collect::<Vec<_>>();
                        let els = kids.iter().find(|c| c.kind() == "else_block").map(|e| {
                            nm(*e)
                                .into_iter()
                                .flat_map(|c| self.statement(c))
                                .collect::<Vec<_>>()
                        });
                        (main, els)
                    }
                    None => (
                        self.block(sl::elixir_keyword(n, "do")),
                        sl::elixir_keyword(n, "else").map(|e| self.block(Some(e))),
                    ),
                };
                let mut branches = vec![controlled(yes)];
                if let Some(no) = no {
                    branches.push(controlled(no));
                }
                vec![if_stmt(self.stmt(
                    StmtKind::Decision,
                    n,
                    end,
                    &[first],
                    branches,
                    vec![],
                ))]
            }
            "case" | "receive" | "cond" => {
                let subject = if target == "case" { first } else { None };
                let patterns = target != "cond";
                let mut branches: Vec<Branch> = self
                    .elixir_clauses(do_block)
                    .into_iter()
                    .map(|c| {
                        let wild = c.field("left").is_some_and(|l| {
                            matches!(l.text().as_str(), "_" | "true") && l.kind() == "arguments"
                                || l.kind() == "arguments" && l.text() == "_"
                        });
                        self.elixir_clause(c, subject, Role::Controlled, !wild, patterns)
                    })
                    .collect();
                if let Some(after) = do_block
                    .map(nm)
                    .and_then(|k| k.into_iter().find(|c| c.kind() == "after_block"))
                {
                    for c in self.elixir_clauses(Some(after)) {
                        branches.push(self.elixir_clause(c, None, Role::Controlled, true, false));
                    }
                }
                let header = if target == "case" {
                    vec![first]
                } else {
                    vec![]
                };
                vec![self.stmt(StmtKind::Decision, n, end, &header, branches, vec![])]
            }
            "with" | "for" => {
                let body = match do_block {
                    Some(b) => nm(b)
                        .into_iter()
                        .filter(|c| c.kind() != "else_block")
                        .flat_map(|c| self.statement(c))
                        .collect(),
                    None => self.block(sl::elixir_keyword(n, "do")),
                };
                let mut branches = vec![controlled(body)];
                if let Some(els) = do_block
                    .map(nm)
                    .and_then(|k| k.into_iter().find(|c| c.kind() == "else_block"))
                {
                    for c in self.elixir_clauses(Some(els)) {
                        branches.push(self.elixir_clause(c, None, Role::Controlled, true, true));
                    }
                }
                let kind = if target == "for" {
                    StmtKind::Loop
                } else {
                    StmtKind::Decision
                };
                vec![self.stmt(kind, n, end, &header, branches, vec![])]
            }
            "try" => match do_block {
                Some(b) => vec![self.elixir_try(n, b)],
                None => self.default(n),
            },
            _ => self.default(n),
        }
    }

    fn ruby_try(&self, n: Node<'t>) -> Stmt {
        let kids = nm(n);
        let body: Vec<Node> = kids
            .iter()
            .copied()
            .filter(|c| !is_ruby_clause(c.kind()))
            .collect();
        let mut branches = vec![controlled(
            body.iter().flat_map(|c| self.statement(*c)).collect(),
        )];
        for c in &kids {
            match c.kind() {
                "rescue" => {
                    let name = named(c.field("variable")).into_iter().next();
                    branches.push(self.handler(*c, name, c.field("body"), name));
                }
                "else" | "ensure" => branches.push(self.branch(Some(*c), Role::Free)),
                _ => {}
            }
        }
        let first = body.first().or(kids.first());
        let end = if n.kind() == "begin" {
            n.start() + 5
        } else {
            first.map_or(n.start(), |f| f.start())
        };
        self.stmt(StmtKind::Try, n, end, &[], branches, vec![])
    }

    fn swift(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        let statements = |x: Node<'t>| nm(x).into_iter().find(|c| c.kind() == "statements");
        match n.kind() {
            "if_statement" => vec![self.swift_if(n)],
            "guard_statement" => {
                // guard ... else { exit }: the else branch leaves, so the guard is an early return of the code after it
                let els = statements(n);
                let conds: Vec<Opt> = nm(n)
                    .into_iter()
                    .filter(|c| !same(Some(*c), els))
                    .map(Some)
                    .collect();
                let end = self.last_index_of("else", els.map_or(n.end(), |e| e.start()));
                let header_end = if end > n.start() as i64 {
                    end as usize
                } else {
                    n.end()
                };
                let binds = self.swift_binds(n, sp(n.start(), n.end()));
                vec![if_stmt(self.stmt(
                    StmtKind::Decision,
                    n,
                    header_end,
                    &conds,
                    vec![self.branch(els, Role::Controlled)],
                    binds,
                ))]
            }
            "for_statement" => {
                let body = statements(n);
                let end = self.before(body, n.end()).saturating_sub(1);
                let span = sp(n.start(), end);
                let collection = f("collection");
                let writes = sl::swift_names(f("item"))
                    .into_iter()
                    .map(|id| self.write(id, WriteKind::Loop, span, n.start(), &[collection]))
                    .collect();
                let wh = nm(n).into_iter().find(|c| c.kind() == "where_clause");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[collection, wh],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let body = statements(n);
                let conds: Vec<Opt> = nm(n)
                    .into_iter()
                    .filter(|c| !same(Some(*c), body))
                    .map(Some)
                    .collect();
                let end = self.before(body, n.end()).saturating_sub(1);
                let binds = self.swift_binds(n, sp(n.start(), end));
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &conds,
                    vec![self.branch(body, Role::Controlled)],
                    binds,
                )]
            }
            "repeat_while_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 6,
                &[f("condition")],
                vec![self.branch(statements(n), Role::Controlled)],
                vec![],
            )],
            "switch_statement" => {
                let entries: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| c.kind() == "switch_entry")
                    .collect();
                let branches = entries
                    .iter()
                    .map(|e| {
                        let labels: Vec<Node> = nm(*e)
                            .into_iter()
                            .filter(|c| {
                                matches!(
                                    c.kind(),
                                    "switch_pattern" | "where_keyword" | "where_clause"
                                )
                            })
                            .collect();
                        let stmts = statements(*e);
                        let is_default = nm(*e).iter().any(|c| c.kind() == "default_keyword");
                        let from = labels.last().map_or(e.start(), |l| l.end());
                        self.labeled(
                            e.start(),
                            if is_default {
                                None
                            } else {
                                Some(at(self.index_of(":", from) + 1))
                            },
                            &labels,
                            self.block(stmts),
                        )
                    })
                    .collect();
                vec![
                    self.stmt(
                        StmtKind::Decision,
                        n,
                        self.before(entries.first().copied(), n.end())
                            .saturating_sub(1),
                        &[f("expr")],
                        branches,
                        vec![],
                    ),
                ]
            }
            "do_statement" => {
                let mut branches = vec![self.branch(statements(n), Role::Controlled)];
                for c in nm(n).into_iter().filter(|x| x.kind() == "catch_block") {
                    let err = c.field("error");
                    branches.push(self.handler(
                        c,
                        err.and_then(|e| e.field("bound_identifier")),
                        statements(c),
                        err,
                    ));
                }
                vec![self.stmt(StmtKind::Try, n, n.start() + 2, &[], branches, vec![])]
            }
            "function_declaration" | "init_declaration" => vec![self.hidden(n, f("name"), Some(n))],
            "class_declaration"
            | "protocol_declaration"
            | "import_declaration"
            | "typealias_declaration" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    /// if let x = y, guard let x = y, while let x = y: the names the conditions bind, from the value after each.
    fn swift_binds(&self, n: Node<'t>, span: Span) -> Vec<Write> {
        n.fields("bound_identifier")
            .into_iter()
            .map(|b| {
                self.write(
                    b,
                    WriteKind::Decl,
                    span,
                    b.start(),
                    &[b.next_named_sibling()],
                )
            })
            .collect()
    }

    fn swift_if(&self, n: Node<'t>) -> Stmt {
        let parts = sl::swift_if_parts(n);
        let mut branches = vec![self.branch(parts.consequence, Role::Controlled)];
        match parts.alternative {
            Some(alt) if alt.kind() == "if_statement" => {
                branches.push(Self::nested(self.swift_if(alt)))
            }
            Some(alt) => branches.push(self.branch(Some(alt), Role::Controlled)),
            None => {}
        }
        let end = parts.conds.last().map_or(n.end(), |c| c.end());
        let conds: Vec<Opt> = parts.conds.iter().map(|c| Some(*c)).collect();
        let binds = self.swift_binds(n, sp(n.start(), end));
        if_stmt(self.stmt(StmtKind::Decision, n, end, &conds, branches, binds))
    }

    fn scala(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_expression" => vec![self.scala_if(n)],
            "match_expression" => {
                let clauses: Vec<Node> = named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "case_clause")
                    .collect();
                let branches = clauses
                    .iter()
                    .map(|c| {
                        let body = c.fields("body");
                        let labels: Vec<Node> = nm(*c)
                            .into_iter()
                            .filter(|x| !body.iter().any(|b| b.id() == x.id()))
                            .collect();
                        let arrow =
                            at(self.index_of("=>", labels.last().map_or(c.start(), |l| l.end())));
                        let span = sp(c.start(), arrow + 2);
                        let params = sl::scala_names(c.field("pattern"), true)
                            .into_iter()
                            .map(|id| {
                                self.write(id, WriteKind::Decl, span, id.start(), &[f("value")])
                            })
                            .collect();
                        let mut b = self.labeled(
                            c.start(),
                            Some(arrow + 2),
                            &labels,
                            body.iter().flat_map(|b| self.statement(*b)).collect(),
                        );
                        b.params = params;
                        b
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(f("body"), n.end()),
                    &[f("value")],
                    branches,
                    vec![],
                )]
            }
            "for_expression" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let span = sp(n.start(), end);
                let enums: Vec<Node> = named(f("enumerators"))
                    .into_iter()
                    .filter(|e| e.kind() == "enumerator")
                    .collect();
                let writes = enums
                    .iter()
                    .filter(|e| sl::is_generator(**e))
                    .flat_map(|e| {
                        sl::scala_names(nm(*e).into_iter().next(), false)
                            .into_iter()
                            .map(|id| {
                                self.write(
                                    id,
                                    WriteKind::Loop,
                                    span,
                                    e.start(),
                                    &[nm(*e).get(1).copied()],
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let header: Vec<Opt> = enums
                    .iter()
                    .flat_map(|e| nm(*e).into_iter().skip(1).map(Some))
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_expression" => {
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    vec![self.branch(f("body"), Role::Controlled)],
                    vec![],
                )]
            }
            "do_while_expression" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 2,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "try_expression" => {
                let mut branches = vec![self.branch(f("body"), Role::Controlled)];
                for c in nm(n) {
                    if c.kind() == "catch_clause" {
                        for k in named(nm(c).into_iter().find(|x| x.kind() == "case_block"))
                            .into_iter()
                            .filter(|x| x.kind() == "case_clause")
                        {
                            let pattern = k.field("pattern");
                            let name = sl::scala_names(pattern, true).into_iter().next();
                            let stmts = k
                                .fields("body")
                                .into_iter()
                                .flat_map(|b| self.statement(b))
                                .collect();
                            let span = pattern
                                .map_or(sp(k.start(), k.start()), |p| sp(p.start(), p.end()));
                            let params = name
                                .map(|x| {
                                    vec![self.write(x, WriteKind::Decl, span, span.start, &[])]
                                })
                                .unwrap_or_default();
                            branches.push(Branch {
                                role: Role::Free,
                                stmts,
                                label: None,
                                params,
                                controls: None,
                            });
                        }
                    } else if c.kind() == "finally_clause" {
                        branches.push(self.branch(nm(c).into_iter().next(), Role::Free));
                    }
                }
                vec![self.stmt(StmtKind::Try, n, n.start() + 3, &[], branches, vec![])]
            }
            "throw_expression" => vec![self.simple(StmtKind::Throw, n, Some(n))],
            "function_definition" => vec![self.hidden(n, f("name"), Some(n))],
            "class_definition" | "object_definition" | "trait_definition"
            | "import_declaration" | "package_clause" | "type_definition" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn scala_if(&self, n: Node<'t>) -> Stmt {
        let cond = n.field("condition");
        let mut branches = vec![self.branch(n.field("consequence"), Role::Controlled)];
        match n.field("alternative") {
            Some(alt) if alt.kind() == "if_expression" => {
                branches.push(Self::nested(self.scala_if(alt)))
            }
            Some(alt) => branches.push(self.branch(Some(alt), Role::Controlled)),
            None => {}
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            cond.map_or(n.end(), |c| c.end()),
            &[cond],
            branches,
            vec![],
        ))
    }

    fn dart(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" => vec![self.dart_if(n)],
            "for_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                if let Some(name) = f("name") {
                    let values: Vec<Opt> = n.fields("value").into_iter().map(Some).collect();
                    let w = self.write(
                        name,
                        WriteKind::Loop,
                        sp(n.start(), end),
                        n.start(),
                        &values,
                    );
                    return vec![self.stmt(
                        StmtKind::Loop,
                        n,
                        end,
                        &values,
                        vec![self.branch(body, Role::Controlled)],
                        vec![w],
                    )];
                }
                let header: Vec<Opt> = ["init", "condition", "update"]
                    .iter()
                    .flat_map(|x| n.fields(x))
                    .map(Some)
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "while_statement" => {
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    vec![self.branch(f("body"), Role::Controlled)],
                    vec![],
                )]
            }
            "do_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 2,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "switch_statement" => {
                let cases: Vec<Node> = named(f("body"))
                    .into_iter()
                    .filter(|c| {
                        c.kind() == "switch_statement_case"
                            || c.kind() == "switch_statement_default"
                    })
                    .collect();
                let branches = cases
                    .iter()
                    .map(|c| {
                        let kids: Vec<Node> = nm(*c)
                            .into_iter()
                            .filter(|x| x.kind() != "case_builtin")
                            .collect();
                        let labels: Vec<Node> = kids
                            .iter()
                            .copied()
                            .filter(|x| !sl::dart_statement(x.kind()))
                            .collect();
                        let stmts: Vec<Stmt> = kids
                            .iter()
                            .copied()
                            .filter(|x| sl::dart_statement(x.kind()))
                            .flat_map(|s| self.statement(s))
                            .collect();
                        let from = labels.last().map_or(c.start(), |l| l.end());
                        let end = if c.kind() == "switch_statement_default" {
                            None
                        } else {
                            Some(at(self.index_of(":", from) + 1))
                        };
                        self.labeled(c.start(), end, &labels, stmts)
                    })
                    .collect();
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    branches,
                    vec![],
                )]
            }
            "try_statement" => {
                let body = f("body");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                let mut clause: Opt = None;
                for c in nm(n) {
                    if same(Some(c), body) {
                        continue;
                    }
                    match c.kind() {
                        "catch_clause" => clause = Some(c),
                        "block" => {
                            let params = clause.and_then(|p| p.field("exception"));
                            branches.push(self.handler(c, params, Some(c), params));
                            clause = None;
                        }
                        "finally_clause" => {
                            branches.push(self.branch(nm(c).into_iter().next(), Role::Free))
                        }
                        _ => {}
                    }
                }
                vec![self.stmt(StmtKind::Try, n, n.start() + 3, &[], branches, vec![])]
            }
            "expression_statement" => match nm(n).into_iter().next() {
                Some(inner) if inner.kind() == "throw_expression" => {
                    vec![self.simple(StmtKind::Throw, n, Some(n))]
                }
                _ => vec![self.action(n)],
            },
            "rethrow_statement" => vec![self.simple(StmtKind::Throw, n, Some(n))],
            "function_declaration"
            | "method_declaration"
            | "getter_declaration"
            | "setter_declaration" => {
                let name = n
                    .field("signature")
                    .map(|sig| {
                        if sig.kind() == "method_signature" {
                            nm(sig).into_iter().next().unwrap_or(sig)
                        } else {
                            sig
                        }
                    })
                    .and_then(|sig| sig.field("name"));
                vec![self.hidden(n, name, Some(n))]
            }
            "local_function_declaration" => {
                let name = nm(n)
                    .into_iter()
                    .find(|c| c.kind() == "function_signature")
                    .and_then(|sig| sig.field("name"));
                vec![self.hidden(n, name, Some(n))]
            }
            "class_declaration"
            | "mixin_declaration"
            | "extension_declaration"
            | "enum_declaration"
            | "import_or_export"
            | "library_name"
            | "part_directive"
            | "part_of_directive" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn dart_if(&self, n: Node<'t>) -> Stmt {
        let consequence = n.field("consequence");
        let conds: Vec<Opt> = nm(n)
            .into_iter()
            .filter(|c| consequence.is_some_and(|q| c.end() <= q.start()))
            .map(Some)
            .collect();
        let mut branches = vec![self.branch(consequence, Role::Controlled)];
        match n.field("alternative") {
            Some(alt) if alt.kind() == "if_statement" => {
                branches.push(Self::nested(self.dart_if(alt)))
            }
            Some(alt) => branches.push(self.branch(Some(alt), Role::Controlled)),
            None => {}
        }
        let close = consequence.map_or(-1, |q| self.last_index_of(")", q.start()));
        let end = if close > n.start() as i64 {
            close as usize + 1
        } else {
            n.end()
        };
        if_stmt(self.stmt(StmtKind::Decision, n, end, &conds, branches, vec![]))
    }

    fn c(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" => vec![self.c_if(n)],
            "for_statement" => {
                let body = f("body");
                let header: Vec<Opt> = ["initializer", "condition", "update"]
                    .iter()
                    .flat_map(|x| n.fields(x))
                    .map(Some)
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "for_range_loop" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let right = f("right");
                let writes = sl::c_names(f("declarator"))
                    .into_iter()
                    .map(|id| {
                        self.write(id, WriteKind::Loop, sp(n.start(), end), n.start(), &[right])
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[right],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    vec![self.branch(f("body"), Role::Controlled)],
                    vec![],
                )]
            }
            "do_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 2,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "switch_statement" => {
                let branches = named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "case_statement")
                    .map(|c| {
                        let value = c.field("value");
                        let stmts: Vec<Stmt> = nm(c)
                            .into_iter()
                            .filter(|x| !same(Some(*x), value))
                            .flat_map(|s| self.statement(s))
                            .collect();
                        let end = value.map(|v| at(self.index_of(":", v.end()) + 1));
                        self.labeled(
                            c.start(),
                            end,
                            &value.into_iter().collect::<Vec<_>>(),
                            stmts,
                        )
                    })
                    .collect();
                let cond = f("condition");
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    cond.map_or(n.end(), |c| c.end()),
                    &[cond],
                    branches,
                    vec![],
                )]
            }
            "try_statement" => {
                let mut branches = vec![self.branch(f("body"), Role::Controlled)];
                for c in nm(n).into_iter().filter(|x| x.kind() == "catch_clause") {
                    let param = named(c.field("parameters")).into_iter().next();
                    branches.push(self.handler(
                        c,
                        sl::c_name(param.and_then(|p| p.field("declarator"))),
                        c.field("body"),
                        param,
                    ));
                }
                vec![self.stmt(StmtKind::Try, n, n.start() + 3, &[], branches, vec![])]
            }
            "labeled_statement" => nm(n)
                .into_iter()
                .rfind(|c| c.kind() != "statement_identifier")
                .map(|i| self.statement(i))
                .unwrap_or_default(),
            "goto_statement" => vec![self.simple(StmtKind::Jump, n, None)],
            "expression_statement" => match nm(n).into_iter().next() {
                Some(inner) if inner.kind() == "throw_expression" => {
                    vec![self.simple(StmtKind::Throw, n, Some(n))]
                }
                _ => vec![self.action(n)],
            },
            "function_definition" => vec![self.hidden(n, sl::c_name(f("declarator")), Some(n))],
            "class_specifier"
            | "struct_specifier"
            | "union_specifier"
            | "enum_specifier"
            | "namespace_definition"
            | "template_declaration"
            | "using_declaration"
            | "alias_declaration"
            | "type_definition"
            | "preproc_include"
            | "preproc_def"
            | "preproc_function_def"
            | "empty_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn c_if(&self, n: Node<'t>) -> Stmt {
        let cond = n.field("condition");
        let mut branches = vec![self.branch(n.field("consequence"), Role::Controlled)];
        match named(n.field("alternative")).into_iter().next() {
            Some(alt) if alt.kind() == "if_statement" => {
                branches.push(Self::nested(self.c_if(alt)))
            }
            Some(alt) => branches.push(self.branch(Some(alt), Role::Controlled)),
            None => {}
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            cond.map_or(n.end(), |c| c.end()),
            &[cond],
            branches,
            vec![],
        ))
    }

    fn php(&self, n: Node<'t>) -> Vec<Stmt> {
        let f = |name: &str| n.field(name);
        match n.kind() {
            "if_statement" | "else_if_clause" => {
                let alts = if n.kind() == "if_statement" {
                    n.fields("alternative")
                } else {
                    vec![]
                };
                vec![self.php_if(n, &alts)]
            }
            "switch_statement" => {
                let cases: Vec<Node> = named(f("body"))
                    .into_iter()
                    .filter(|c| c.kind() == "case_statement" || c.kind() == "default_statement")
                    .collect();
                let branches = cases
                    .iter()
                    .map(|c| {
                        let value = c.field("value");
                        let stmts: Vec<Stmt> = nm(*c)
                            .into_iter()
                            .filter(|x| !same(Some(*x), value))
                            .flat_map(|s| self.statement(s))
                            .collect();
                        let end = value.map(|v| at(self.index_of(":", v.end()) + 1));
                        self.labeled(
                            c.start(),
                            end,
                            &value.into_iter().collect::<Vec<_>>(),
                            stmts,
                        )
                    })
                    .collect();
                vec![self.stmt(
                    StmtKind::Decision,
                    n,
                    self.before(cases.first().copied(), n.end()),
                    &[f("condition")],
                    branches,
                    vec![],
                )]
            }
            "for_statement" => {
                let body = f("body");
                let header: Vec<Opt> = ["initialize", "condition", "update", "increment"]
                    .iter()
                    .flat_map(|x| n.fields(x))
                    .map(Some)
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &header,
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "foreach_statement" => {
                let body = f("body");
                let end = self.before(body, n.end());
                let rest: Vec<Node> = nm(n)
                    .into_iter()
                    .filter(|c| !same(Some(*c), body))
                    .collect();
                let iterated = rest.first().copied();
                let writes = rest
                    .iter()
                    .skip(1)
                    .flat_map(|t| self.loop_writes(Some(*t), iterated, sp(n.start(), end)))
                    .collect();
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    end,
                    &[iterated],
                    vec![self.branch(body, Role::Controlled)],
                    writes,
                )]
            }
            "while_statement" => {
                let body = f("body");
                vec![self.stmt(
                    StmtKind::Loop,
                    n,
                    self.before(body, n.end()),
                    &[f("condition")],
                    vec![self.branch(body, Role::Controlled)],
                    vec![],
                )]
            }
            "do_statement" => vec![self.stmt(
                StmtKind::Loop,
                n,
                n.start() + 2,
                &[f("condition")],
                vec![self.branch(f("body"), Role::Controlled)],
                vec![],
            )],
            "try_statement" => {
                let body = f("body");
                let mut branches = vec![self.branch(body, Role::Controlled)];
                for c in nm(n) {
                    if c.kind() == "catch_clause" {
                        let name = c.field("name");
                        branches.push(self.handler(c, name, c.field("body"), name));
                    } else if c.kind() == "finally_clause" {
                        branches.push(self.branch(c.field("body"), Role::Free));
                    }
                }
                vec![self.stmt(
                    StmtKind::Try,
                    n,
                    body.map_or(n.end(), |b| b.start() + 1),
                    &[],
                    branches,
                    vec![],
                )]
            }
            "expression_statement" => match nm(n).into_iter().next() {
                Some(inner) if inner.kind() == "throw_expression" => {
                    vec![self.simple(StmtKind::Throw, n, Some(n))]
                }
                _ => vec![self.action(n)],
            },
            "function_definition" => vec![self.hidden(n, None, Some(n))],
            "class_declaration"
            | "interface_declaration"
            | "trait_declaration"
            | "enum_declaration"
            | "namespace_definition"
            | "namespace_use_declaration"
            | "php_tag"
            | "text_interpolation"
            | "global_declaration"
            | "const_declaration"
            | "declare_statement"
            | "empty_statement" => self.hidden_stmt(n),
            _ => self.default(n),
        }
    }

    fn php_if(&self, n: Node<'t>, alts: &[Node<'t>]) -> Stmt {
        let body = n.field("body");
        let mut branches = vec![self.branch(body, Role::Controlled)];
        if let Some(first) = alts.first() {
            if first.kind() == "else_clause" {
                branches.push(self.branch(first.field("body"), Role::Controlled));
            } else if first.kind() == "else_if_clause" {
                branches.push(Self::nested(self.php_if(*first, &alts[1..])));
            }
        }
        if_stmt(self.stmt(
            StmtKind::Decision,
            n,
            self.before(body, n.end()),
            &[n.field("condition")],
            branches,
            vec![],
        ))
    }

    fn unit(&self) -> Unit {
        let n = self.root;
        let v = self.v;
        let text = String::from_utf16_lossy(self.units);
        if sl::is_function(self.lang, n) || v.is_lambda(n.kind()) {
            let params = sl::parameter_nodes(self.lang, n)
                .into_iter()
                .map(|p| {
                    self.write(
                        p.name,
                        WriteKind::Param,
                        sp(p.node.start(), p.node.end()),
                        p.node.start(),
                        &[p.value],
                    )
                })
                .collect();
            // the entry ends before the body's brace (a Kotlin function_body, a C# =>)
            let anchor = n
                .field("body")
                .or_else(|| {
                    nm(n)
                        .into_iter()
                        .find(|c| c.kind() == "function_body" || c.kind() == "statements")
                })
                .or_else(|| sl::body_of(self.lang, n));
            return Unit {
                text,
                entry: Some(sp(n.start(), self.before(anchor, n.end()))),
                params,
                body: self.body(n),
                receiver: Receiver::Absent,
                ecma_lines: false,
            };
        }
        if sl::is_class(self.lang, n)
            || v.is_field(n.kind())
            || (self.lang == "lua" && sl::lua_table_value(n).is_some())
        {
            return Unit {
                text,
                entry: None,
                params: vec![],
                body: vec![self.stmt(StmtKind::Action, n, n.end(), &[Some(n)], vec![], vec![])],
                receiver: Receiver::Absent,
                ecma_lines: false,
            };
        }
        Unit {
            text,
            entry: None,
            params: vec![],
            body: nm(n).into_iter().flat_map(|c| self.statement(c)).collect(),
            receiver: Receiver::Absent,
            ecma_lines: false,
        }
    }
}

/// The function, lambda or class node a symbol was extracted from (the outermost starting at its range), or the file
/// for module symbols; None for a function declared without a body. No such node at the symbol's start is an error.
pub fn definition_node<'t>(
    lang: &str,
    root: Node<'t>,
    symbol: &SymbolFact,
) -> Result<Option<Node<'t>>, String> {
    if symbol.kind == "module" {
        return Ok(Some(root));
    }
    let callable = symbol.kind == "function" || symbol.kind == "method";
    let v = vocab(lang);
    let lua_assigned = |n: Node<'t>| (lang == "lua").then(|| sl::lua_function_value(n)).flatten();
    let row = (symbol.range.start_line - 1) as usize;
    let column = (symbol.range.start_col - 1) as usize;
    // descend by hand: a zero-width token at the point (Scala's automatic semicolons) hides the definition
    let mut deepest = root;
    let at = Point { row, column };
    while let Some(next) = deepest.named_child_containing(at) {
        deepest = next;
    }
    let mut node: Option<Node<'t>> = None;
    let mut bodiless = false;
    let mut cur = Some(deepest);
    while let Some(n) = cur {
        if n.start_pos().row != row || n.start_pos().column != column {
            if node.is_some() || bodiless {
                break;
            }
        } else if callable && sl::is_bodiless(lang, n) {
            bodiless = true;
        } else if let Some(f) = lua_assigned(n) {
            node = Some(f);
        } else if sl::is_function(lang, n)
            || v.is_lambda(n.kind())
            || sl::is_class(lang, n)
            || (lang == "lua" && sl::lua_table_value(n).is_some())
            || (symbol.kind == "field" && v.is_field(n.kind()))
        {
            node = Some(n);
        }
        cur = n.parent();
    }
    if node.is_none() && !bodiless {
        return Err(format!(
            "no declaration for {} at {}:{}:{}; re-run skim index",
            symbol.id, symbol.file, symbol.range.start_line, symbol.range.start_col
        ));
    }
    Ok(node)
}

/// The statement unit of a symbol of a tree-sitter statement language; None for a function declared without a body.
pub fn syntax_unit(lang: &str, root: Node, symbol: &SymbolFact) -> Result<Option<Unit>, String> {
    let Some(node) = definition_node(lang, root, symbol)? else {
        return Ok(None);
    };
    let mut unit = Builder::new(lang, node).unit();
    unit.receiver = receiver_of(lang, node, symbol);
    Ok(Some(unit))
}

/// Whether the first parameter of the function is the object it is called on, which a call's arguments do not
/// include: a Go method's receiver, Rust's self, Python's self or cls. Lua's colon methods and Python methods a
/// decorator may rebind are unclear.
fn receiver_of(lang: &str, node: Node, symbol: &SymbolFact) -> Receiver {
    match lang {
        "go" if node.kind() == "method_declaration" => Receiver::First,
        "rust"
            if sl::parameter_nodes(lang, node)
                .first()
                .is_some_and(|p| p.node.kind() == "self_parameter") =>
        {
            Receiver::First
        }
        "python" if symbol.kind == "method" && symbol.decorators.is_empty() => Receiver::First,
        "python" if symbol.kind == "method" => Receiver::Unclear,
        "lua" => Receiver::Unclear,
        _ => Receiver::Absent,
    }
}
