//! Commands a TS/JS file binds statically: Commander's .command(name)...action(handler) on an instance of the
//! commander package, yargs' .command(name, description, builder, handler) and .command({ command, handler }) on the
//! yargs package, and a const object literal of handlers the file indexes by its command-line input and calls. An
//! instance is known by what the file imports or requires and declares once, never by a name alone: a local named
//! program or yargs the package does not bind, or a name bound twice (a shadowing parameter, a reassigned variable),
//! binds nothing. A Commander command is also what .addCommand is given when this file builds it: a chain on
//! new Command(name) or createCommand(name), written there or held by a local.

use std::collections::{HashMap, HashSet};

use tsrs_ast::{self as ast, Kind, Node, NodeFlags, SourceFile};
use tsrs_core::P;

use crate::extract::util::{
    children, end, expression, initializer, line_of, parent, range_of, start,
};
use crate::rules::config_ast::{
    declared_names, is_assigned, is_wrapper, property_name, required_module, unwrap,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lib {
    Commander,
    Yargs,
}

impl Lib {
    fn of(module: &str) -> Option<Lib> {
        match module {
            "commander" => Some(Lib::Commander),
            "yargs" | "yargs/yargs" => Some(Lib::Yargs),
            _ => None,
        }
    }
}

/// What a command's handler is in the text: an expression naming it, by where its name starts (1-based line and
/// UTF-16 column, read through the index's references), an inline function by where its symbol would start, or
/// anything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Handler {
    Named(i64, i64),
    Inline(i64, i64),
    Other,
}

#[derive(Debug)]
pub(super) struct Binding {
    pub command: String,
    pub handler: Handler,
}

/// The commands one mechanism binds in a file.
#[derive(Debug)]
pub(super) struct Commands {
    pub via: String,
    pub line: i64,
    pub bindings: Vec<Binding>,
    /// An object map: it is a command table only when every value is a project function.
    pub table: bool,
    /// The name of the object map.
    pub map: Option<String>,
}

#[derive(Debug, Default)]
pub(super) struct Facts {
    pub sets: Vec<Commands>,
    /// Commands registered with no handler in their chain (an executable subcommand, a yargs builder only).
    pub without_handler: usize,
    /// Commands whose name or form is not static (a computed name, a yargs module object).
    pub dynamic: usize,
    /// Commands given to .addCommand that this file does not build with one static name and one handler.
    pub added: usize,
    /// Object maps indexed by the command line with a use that is no proven read, and its line.
    pub mutated: Vec<(String, i64)>,
    /// Locals indexed by the command line and called that are not one const object literal, and their line.
    pub unread: Vec<(String, i64)>,
}

struct File {
    sf: P<SourceFile>,
    nodes: Vec<P<Node>>,
    declared: HashMap<String, usize>,
    /// Locals bound to a Commander instance, the yargs function or a yargs instance.
    instance: HashMap<String, Lib>,
    /// Locals of commander's Command and createCommand.
    ctor: HashSet<String>,
    /// Locals of the commander namespace (import * as commander, require("commander")).
    namespace: HashSet<String>,
    /// Locals holding the command line (process.argv, a slice or element of it, a parsed yargs argv).
    argv: HashSet<String>,
    /// Names called as functions.
    called: HashSet<String>,
    /// The initializer of each local.
    inits: HashMap<String, P<Node>>,
    /// The .action(...) and .name(...) calls made on the command a local holds.
    actions: HashMap<String, Vec<P<Node>>>,
    names: HashMap<String, Vec<P<Node>>>,
    /// Locals holding a command with subcommands of its own.
    parents: HashSet<String>,
    /// Every use of each name (its declarations too).
    uses: HashMap<String, Vec<P<Node>>>,
    /// The parameters of the functions declared once, by name.
    functions: HashMap<String, &'static [P<Node>]>,
}

/// A Commander command an expression builds.
struct Built {
    name: Option<String>,
    handler: Option<Handler>,
    /// It has subcommands.
    parent: bool,
}

fn literal_word(n: P<Node>) -> Option<String> {
    let x = unwrap(n);
    if ast::is_string_literal_like(x) {
        return x.text().split_whitespace().next().map(str::to_string);
    }
    if x.kind() == Kind::ArrayLiteralExpression {
        return x.elements().first().and_then(|e| literal_word(*e));
    }
    None
}

impl File {
    fn unique(&self, n: P<Node>) -> Option<&'static str> {
        (n.kind() == Kind::Identifier && self.declared.get(n.text()) == Some(&1)).then(|| n.text())
    }

    fn pos(&self, n: P<Node>) -> (i64, i64) {
        let r = range_of(self.sf, start(n), end(n));
        (r.start_line, r.start_col)
    }

    /// Binds a local to what a package import gives it; imported is None for a default or namespace binding.
    fn bind(&mut self, local: P<Node>, imported: Option<&str>, lib: Lib) {
        let Some(name) = self.unique(local) else {
            return;
        };
        match (lib, imported) {
            (Lib::Commander, None) => {
                self.namespace.insert(name.to_string());
            }
            (Lib::Commander, Some("program")) => {
                self.instance.insert(name.to_string(), Lib::Commander);
            }
            (Lib::Commander, Some("Command" | "createCommand")) => {
                self.ctor.insert(name.to_string());
            }
            (Lib::Yargs, None | Some("default")) => {
                self.instance.insert(name.to_string(), Lib::Yargs);
            }
            _ => {}
        }
    }

    fn is_namespace(&self, e: P<Node>) -> bool {
        let x = unwrap(e);
        self.unique(x).is_some_and(|n| self.namespace.contains(n))
            || required_module(x).as_deref() == Some("commander")
    }

    /// The package whose instance an expression is: an instance local, new Command(), createCommand(), commander's
    /// program, the yargs function called, or a method chain on one of these (a Commander subcommand is a Command).
    fn root(&self, e: P<Node>) -> Option<Lib> {
        let x = unwrap(e);
        match x.kind() {
            Kind::Identifier => self.unique(x).and_then(|n| self.instance.get(n).copied()),
            Kind::CallExpression => {
                let callee = unwrap(expression(x)?);
                match callee.kind() {
                    Kind::Identifier => {
                        let n = self.unique(callee)?;
                        if self.ctor.contains(n) {
                            Some(Lib::Commander)
                        } else {
                            (self.instance.get(n) == Some(&Lib::Yargs)).then_some(Lib::Yargs)
                        }
                    }
                    Kind::PropertyAccessExpression => {
                        let pa = callee.as_property_access_expression();
                        match pa.name.text() {
                            "createCommand" if self.is_namespace(pa.expression) => {
                                Some(Lib::Commander)
                            }
                            // yargs' parse gives the parsed arguments, not the instance
                            "parse" | "parseSync" | "parseAsync" => None,
                            _ => self.root(pa.expression),
                        }
                    }
                    _ => None,
                }
            }
            Kind::NewExpression => {
                let callee = unwrap(expression(x)?);
                match callee.kind() {
                    Kind::Identifier => self
                        .unique(callee)
                        .filter(|n| self.ctor.contains(*n))
                        .map(|_| Lib::Commander),
                    Kind::PropertyAccessExpression => {
                        let pa = callee.as_property_access_expression();
                        (pa.name.text() == "Command" && self.is_namespace(pa.expression))
                            .then_some(Lib::Commander)
                    }
                    _ => None,
                }
            }
            Kind::PropertyAccessExpression => {
                let pa = x.as_property_access_expression();
                (pa.name.text() == "program" && self.is_namespace(pa.expression))
                    .then_some(Lib::Commander)
            }
            _ => None,
        }
    }

    /// Whether an expression holds the command line: process.argv (process not declared in the file), a parsed yargs
    /// argv, a Commander instance's args, or a slice, element, property or ?? / || default of one.
    fn cli(&self, e: P<Node>) -> bool {
        let x = unwrap(e);
        match x.kind() {
            Kind::Identifier => self.unique(x).is_some_and(|n| self.argv.contains(n)),
            Kind::PropertyAccessExpression => {
                let pa = x.as_property_access_expression();
                let obj = unwrap(pa.expression);
                match pa.name.text() {
                    "argv"
                        if obj.kind() == Kind::Identifier
                            && obj.text() == "process"
                            && !self.declared.contains_key("process") =>
                    {
                        true
                    }
                    "argv" if self.root(obj) == Some(Lib::Yargs) => true,
                    "args" if self.root(obj) == Some(Lib::Commander) => true,
                    _ => self.cli(obj),
                }
            }
            Kind::ElementAccessExpression => self.cli(x.as_element_access_expression().expression),
            Kind::CallExpression => {
                let Some(callee) = expression(x).map(unwrap) else {
                    return false;
                };
                match callee.kind() {
                    Kind::PropertyAccessExpression => {
                        let pa = callee.as_property_access_expression();
                        match pa.name.text() {
                            "slice" | "at" => self.cli(pa.expression),
                            "parse" | "parseSync" | "parseAsync" => {
                                self.root(pa.expression) == Some(Lib::Yargs)
                            }
                            _ => false,
                        }
                    }
                    // yargs' hideBin(process.argv)
                    Kind::Identifier if callee.text() == "hideBin" => {
                        x.arguments().first().is_some_and(|a| self.cli(*a))
                    }
                    _ => false,
                }
            }
            Kind::AwaitExpression => expression(x).is_some_and(|i| self.cli(i)),
            Kind::BinaryExpression => {
                let b = x.as_binary_expression();
                matches!(
                    b.operator_token.kind(),
                    Kind::QuestionQuestionToken | Kind::BarBarToken
                ) && self.cli(b.left())
            }
            _ => false,
        }
    }

    /// The locals a binding pattern (or a name) declares once.
    fn bound(&self, name: P<Node>, out: &mut Vec<String>) {
        match name.kind() {
            Kind::Identifier => {
                if let Some(n) = self.unique(name) {
                    out.push(n.to_string());
                }
            }
            Kind::ObjectBindingPattern | Kind::ArrayBindingPattern => {
                for el in name.elements() {
                    if el.kind() == Kind::BindingElement
                        && let Some(n) = el.name()
                    {
                        self.bound(n, out);
                    }
                }
            }
            _ => {}
        }
    }

    fn handler(&self, value: P<Node>, inline_at: P<Node>) -> Handler {
        let x = unwrap(value);
        match x.kind() {
            Kind::Identifier => {
                let (l, c) = self.pos(x);
                Handler::Named(l, c)
            }
            Kind::PropertyAccessExpression => {
                let (l, c) = self.pos(x.as_property_access_expression().name);
                Handler::Named(l, c)
            }
            Kind::ArrowFunction | Kind::FunctionExpression => {
                let (l, c) = self.pos(inline_at);
                Handler::Inline(l, c)
            }
            _ => Handler::Other,
        }
    }

    /// The local whose command a method call acts on: down the chain of methods that return the command itself.
    fn acts_on(&self, receiver: P<Node>) -> Option<&'static str> {
        let mut x = unwrap(receiver);
        while x.kind() == Kind::CallExpression {
            let callee = unwrap(expression(x)?);
            if callee.kind() != Kind::PropertyAccessExpression {
                return None;
            }
            let pa = callee.as_property_access_expression();
            // .command(name) gives the subcommand, .command(name, description) the command itself
            if pa.name.text() == "createCommand"
                || (pa.name.text() == "command" && x.arguments().len() < 2)
            {
                return None;
            }
            x = unwrap(pa.expression);
        }
        self.unique(x)
    }

    /// The handler an .action(...) call gives.
    fn action(&self, call: P<Node>) -> Handler {
        call.arguments()
            .first()
            .map_or(Handler::Other, |a| self.handler(*a, *a))
    }

    /// The command an expression builds in this file; None for one it does not show.
    fn built(&self, e: P<Node>, depth: usize) -> Option<Built> {
        let x = unwrap(e);
        let new = |call: P<Node>| Built {
            name: call.arguments().first().and_then(|a| literal_word(*a)),
            handler: None,
            parent: false,
        };
        match x.kind() {
            Kind::NewExpression => (self.root(x) == Some(Lib::Commander)).then(|| new(x)),
            Kind::Identifier => {
                let local = self.unique(x)?;
                if depth > 8 {
                    return None;
                }
                let mut b = self.built(*self.inits.get(local)?, depth + 1)?;
                b.parent |= self.parents.contains(local);
                match self.actions.get(local).map(Vec::as_slice) {
                    None => {}
                    Some([one]) if b.handler.is_none() => b.handler = Some(self.action(*one)),
                    Some(_) => return None,
                }
                match self.names.get(local).map(Vec::as_slice) {
                    None => {}
                    Some([one]) => b.name = new(*one).name,
                    Some(_) => return None,
                }
                Some(b)
            }
            Kind::CallExpression => {
                let callee = unwrap(expression(x)?);
                if callee.kind() == Kind::Identifier {
                    return (self.root(x) == Some(Lib::Commander)).then(|| new(x));
                }
                if callee.kind() != Kind::PropertyAccessExpression {
                    return None;
                }
                let pa = callee.as_property_access_expression();
                match pa.name.text() {
                    "createCommand" => (self.root(x) == Some(Lib::Commander)).then(|| new(x)),
                    "command" | "parse" | "parseSync" | "parseAsync" => None,
                    method => {
                        let mut b = self.built(pa.expression, depth + 1)?;
                        match method {
                            "action" => b.handler = Some(self.action(x)),
                            "name" => b.name = new(x).name,
                            "addCommand" => b.parent = true,
                            _ => {}
                        }
                        Some(b)
                    }
                }
            }
            _ => None,
        }
    }

    /// The first use of an object that is not proven to leave it as it is. Proven are: reading or calling a member (of
    /// the methods an object inherits only hasOwnProperty), key in object, for (key in object), Object.keys, values,
    /// entries, hasOwn and freeze, its type, an export by name, and handing it to a function of the file whose
    /// parameter is used in these ways alone.
    fn unproven_use(
        &self,
        name: &str,
        keys: &HashSet<String>,
        seen: &mut HashSet<String>,
    ) -> Option<P<Node>> {
        if !seen.insert(name.to_string()) {
            return None;
        }
        self.uses
            .get(name)?
            .iter()
            .copied()
            .find(|n| !self.proven_read(*n, keys, seen))
    }

    /// The method of the global Object a callee names.
    fn object_method(&self, callee: P<Node>) -> Option<&'static str> {
        if callee.kind() != Kind::PropertyAccessExpression {
            return None;
        }
        let pa = callee.as_property_access_expression();
        let object = unwrap(pa.expression);
        (object.kind() == Kind::Identifier
            && object.text() == "Object"
            && !self.declared.contains_key("Object"))
        .then(|| pa.name.text())
    }

    /// The object literal a declaration holds, written there or given to Object.freeze.
    fn literal_object(&self, init: P<Node>) -> Option<P<Node>> {
        let x = unwrap(init);
        let x = match (x.kind(), x) {
            (Kind::CallExpression, c)
                if expression(c).and_then(|f| self.object_method(unwrap(f))) == Some("freeze") =>
            {
                unwrap(*c.arguments().first()?)
            }
            (_, x) => x,
        };
        (x.kind() == Kind::ObjectLiteralExpression).then_some(x)
    }

    fn proven_read(&self, id: P<Node>, keys: &HashSet<String>, seen: &mut HashSet<String>) -> bool {
        // through parentheses and casts
        let outer = |n: P<Node>| {
            let mut x = n;
            while let Some(p) = parent(x).filter(|p| is_wrapper(p.kind())) {
                x = p;
            }
            x
        };
        let x = outer(id);
        let Some(p) = parent(x) else { return false };
        match p.kind() {
            Kind::VariableDeclaration | Kind::Parameter => p.name() == Some(id),
            Kind::TypeQuery | Kind::ExportSpecifier => true,
            // another object's property of the same name
            Kind::PropertyAssignment => p.name() == Some(id),
            Kind::PropertyAccessExpression if p.as_property_access_expression().name == id => true,
            Kind::PropertyAccessExpression | Kind::ElementAccessExpression => {
                if p.kind() == Kind::ElementAccessExpression
                    && p.as_element_access_expression().expression != x
                {
                    return false;
                }
                let whole = outer(p);
                let Some(above) = parent(whole) else {
                    return false;
                };
                let inherited = p.kind() == Kind::PropertyAccessExpression && {
                    let m = p.as_property_access_expression().name.text();
                    !keys.contains(m) && m != "hasOwnProperty"
                };
                !is_assigned(p) && above.kind() != Kind::DeleteExpression && !inherited
            }
            Kind::BinaryExpression => {
                let b = p.as_binary_expression();
                b.operator_token.kind() == Kind::InKeyword && b.right() == x
            }
            Kind::ForInStatement => expression(p) == Some(x),
            Kind::CallExpression => {
                let Some(i) = p.arguments().iter().position(|a| *a == x) else {
                    return false;
                };
                if p.arguments()[..i]
                    .iter()
                    .any(|a| a.kind() == Kind::SpreadElement)
                {
                    return false;
                }
                let Some(callee) = expression(p).map(unwrap) else {
                    return false;
                };
                if callee.kind() == Kind::PropertyAccessExpression {
                    return self.object_method(callee).is_some_and(|m| {
                        matches!(m, "keys" | "values" | "entries" | "hasOwn" | "freeze")
                    });
                }
                let Some(param) = self
                    .unique(callee)
                    .and_then(|n| self.functions.get(n))
                    .and_then(|ps| ps.get(i))
                else {
                    return false;
                };
                param
                    .as_parameter_declaration()
                    .dot_dot_dot_token()
                    .is_none()
                    && param
                        .name()
                        .and_then(|n| self.unique(n))
                        .is_some_and(|n| self.unproven_use(n, keys, seen).is_none())
            }
            _ => false,
        }
    }

    /// Whether a value read from the map is called: directly (table[cmd](...)) or through a const it initializes.
    fn called(&self, e: P<Node>) -> bool {
        let mut cur = e;
        while let Some(p) = parent(cur) {
            match p.kind() {
                Kind::ParenthesizedExpression
                | Kind::NonNullExpression
                | Kind::AsExpression
                | Kind::SatisfiesExpression => cur = p,
                Kind::CallExpression => return p.as_call_expression().expression == cur,
                Kind::VariableDeclaration => {
                    return p
                        .name()
                        .and_then(|n| self.unique(n))
                        .is_some_and(|n| self.called.contains(n));
                }
                _ => return false,
            }
        }
        false
    }
}

/// The commands of one parsed TS/JS file.
pub(super) fn facts(sf: P<SourceFile>) -> Facts {
    let root = sf.as_node();
    let mut nodes = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        nodes.push(n);
        let mut c = children(n);
        c.reverse();
        stack.extend(c);
    }
    let mut f = File {
        sf,
        declared: declared_names(root),
        nodes,
        instance: HashMap::new(),
        ctor: HashSet::new(),
        namespace: HashSet::new(),
        argv: HashSet::new(),
        called: HashSet::new(),
        inits: HashMap::new(),
        actions: HashMap::new(),
        names: HashMap::new(),
        parents: HashSet::new(),
        uses: HashMap::new(),
        functions: HashMap::new(),
    };
    let nodes = f.nodes.clone();
    for &n in &nodes {
        match n.kind() {
            Kind::ImportDeclaration => {
                let d = n.as_import_declaration();
                let Some(lib) = ast::is_string_literal_like(d.module_specifier)
                    .then(|| Lib::of(d.module_specifier.text()))
                    .flatten()
                else {
                    continue;
                };
                let Some(clause) = d.import_clause.filter(|c| !c.is_type_only()) else {
                    continue;
                };
                let c = clause.as_import_clause();
                if let Some(name) = c.name() {
                    f.bind(name, None, lib);
                }
                match c.named_bindings() {
                    Some(b) if b.kind() == Kind::NamespaceImport => {
                        f.bind(b.as_namespace_import().name(), None, lib);
                    }
                    Some(b) if b.kind() == Kind::NamedImports => {
                        for &e in b.elements() {
                            let s = e.as_import_specifier();
                            if s.is_type_only {
                                continue;
                            }
                            let imported = s.property_name().unwrap_or_else(|| s.name());
                            if let Some(i) = property_name(imported) {
                                f.bind(s.name(), Some(&i), lib);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Kind::VariableDeclaration => {
                let (Some(init), Some(name)) = (initializer(n), n.name()) else {
                    continue;
                };
                let Some(lib) = required_module(init).as_deref().and_then(Lib::of) else {
                    continue;
                };
                if name.kind() == Kind::ObjectBindingPattern {
                    for el in name.elements() {
                        let Some(local) = el.name() else { continue };
                        let imported = el.property_name().unwrap_or(local);
                        if let Some(i) = property_name(imported) {
                            f.bind(local, Some(&i), lib);
                        }
                    }
                } else {
                    f.bind(name, None, lib);
                }
            }
            Kind::CallExpression => {
                if let Some(callee) = expression(n).map(unwrap)
                    && callee.kind() == Kind::Identifier
                {
                    f.called.insert(callee.text().to_string());
                }
            }
            _ => {}
        }
    }
    // instances and the command line through consts, destructuring and the parameters of functions only ever called
    // with the command line, to a fixed point
    let functions: Vec<(String, &'static [P<Node>])> = nodes
        .iter()
        .filter_map(|&n| {
            let (name, fun) = match n.kind() {
                Kind::FunctionDeclaration => (n.name()?, n),
                Kind::VariableDeclaration => {
                    let init = initializer(n)?;
                    if !matches!(init.kind(), Kind::ArrowFunction | Kind::FunctionExpression) {
                        return None;
                    }
                    (n.name()?, init)
                }
                _ => return None,
            };
            Some((f.unique(name)?.to_string(), fun.parameters()))
        })
        .collect();
    let calls: Vec<(String, &'static [P<Node>])> = nodes
        .iter()
        .filter(|n| n.kind() == Kind::CallExpression)
        .filter_map(|&n| {
            let callee = unwrap(expression(n)?);
            (callee.kind() == Kind::Identifier).then(|| (callee.text().to_string(), n.arguments()))
        })
        .collect();
    let declarations: Vec<(P<Node>, P<Node>, P<Node>)> = nodes
        .iter()
        .filter(|n| n.kind() == Kind::VariableDeclaration)
        .filter_map(|&n| Some((n, initializer(n)?, n.name()?)))
        .collect();
    // element reads by the name of the object read: table[cmd]
    let mut reads: HashMap<&'static str, Vec<P<Node>>> = HashMap::new();
    for &n in &nodes {
        if n.kind() == Kind::ElementAccessExpression {
            let target = unwrap(n.as_element_access_expression().expression);
            if target.kind() == Kind::Identifier {
                reads.entry(target.text()).or_default().push(n);
            }
        }
    }
    loop {
        let before = (f.instance.len(), f.argv.len());
        for &(_, init, name) in &declarations {
            if let Some(local) = f.unique(name)
                && !f.instance.contains_key(local)
                && let Some(lib) = f.root(init)
            {
                f.instance.insert(local.to_string(), lib);
            }
            if f.cli(init) {
                let mut out = Vec::new();
                f.bound(name, &mut out);
                f.argv.extend(out);
            }
        }
        for (name, params) in &functions {
            let mine: Vec<&&'static [P<Node>]> = calls
                .iter()
                .filter(|(c, _)| c == name)
                .map(|(_, a)| a)
                .collect();
            if mine.is_empty() {
                continue;
            }
            for (i, p) in params.iter().enumerate() {
                if mine.iter().all(|a| a.get(i).is_some_and(|x| f.cli(*x)))
                    && let Some(n) = p.name()
                {
                    let mut out = Vec::new();
                    f.bound(n, &mut out);
                    f.argv.extend(out);
                }
            }
        }
        if (f.instance.len(), f.argv.len()) == before {
            break;
        }
    }
    f.functions = functions.into_iter().collect();
    for &(_, init, name) in &declarations {
        if let Some(local) = f.unique(name) {
            f.inits.insert(local.to_string(), init);
        }
    }
    for &n in &nodes {
        if n.kind() == Kind::Identifier {
            f.uses.entry(n.text().to_string()).or_default().push(n);
        }
        let Some(callee) = (n.kind() == Kind::CallExpression)
            .then(|| expression(n).map(unwrap))
            .flatten()
            .filter(|c| c.kind() == Kind::PropertyAccessExpression)
        else {
            continue;
        };
        let pa = callee.as_property_access_expression();
        let Some(local) = f.acts_on(pa.expression).map(str::to_string) else {
            continue;
        };
        match pa.name.text() {
            "action" => f.actions.entry(local).or_default().push(n),
            "name" if !n.arguments().is_empty() => f.names.entry(local).or_default().push(n),
            "command" | "addCommand" => {
                f.parents.insert(local);
            }
            _ => {}
        }
    }
    let mut out = Facts::default();
    let mut commander = Commands {
        via: "commander".into(),
        line: i64::MAX,
        bindings: vec![],
        table: false,
        map: None,
    };
    let mut yargs = Commands {
        via: "yargs".into(),
        line: i64::MAX,
        bindings: vec![],
        table: false,
        map: None,
    };
    for &n in &nodes {
        match n.kind() {
            Kind::CallExpression => {
                let callee = n.as_call_expression().expression;
                if callee.kind() != Kind::PropertyAccessExpression {
                    continue;
                }
                let pa = callee.as_property_access_expression();
                let added = pa.name.text() == "addCommand";
                if !added && pa.name.text() != "command" {
                    continue;
                }
                let Some(lib) = f.root(pa.expression) else {
                    continue;
                };
                let line = line_of(sf, start(n));
                let args = n.arguments();
                if added {
                    if lib != Lib::Commander {
                        continue;
                    }
                    match args.first().and_then(|a| f.built(*a, 0)) {
                        Some(Built {
                            name: Some(command),
                            handler: Some(handler),
                            ..
                        }) => {
                            commander.line = commander.line.min(line);
                            commander.bindings.push(Binding { command, handler });
                        }
                        // a parent of other commands, which are registered on it
                        Some(Built {
                            name: Some(_),
                            parent: true,
                            ..
                        }) => {}
                        _ => out.added += 1,
                    }
                    continue;
                }
                match lib {
                    Lib::Commander => {
                        let Some(name) = args.first().and_then(|a| literal_word(*a)) else {
                            out.dynamic += 1;
                            continue;
                        };
                        // up the chain to this command's .action(handler), before any next .command
                        let (mut cur, mut handler, mut parent_of) = (n, None, false);
                        while let Some(p) = parent(cur) {
                            if p.kind() == Kind::PropertyAccessExpression
                                && p.as_property_access_expression().expression == cur
                                && let Some(c) = parent(p).filter(|c| {
                                    c.kind() == Kind::CallExpression
                                        && c.as_call_expression().expression == p
                                })
                            {
                                match p.as_property_access_expression().name.text() {
                                    "action" => {
                                        handler = Some(f.action(c));
                                        break;
                                    }
                                    "command" | "addCommand" => {
                                        parent_of = true;
                                        break;
                                    }
                                    _ => cur = c,
                                }
                            } else {
                                // held by a local: what the file does with the local
                                let local = (p.kind() == Kind::VariableDeclaration)
                                    .then(|| p.name().and_then(|x| f.unique(x)))
                                    .flatten();
                                if let Some(local) = local {
                                    parent_of = f.parents.contains(local);
                                    handler = f.actions.get(local).map(|a| match a.as_slice() {
                                        [one] => f.action(*one),
                                        _ => Handler::Other,
                                    });
                                }
                                break;
                            }
                        }
                        match handler {
                            Some(handler) => {
                                commander.line = commander.line.min(line);
                                commander.bindings.push(Binding {
                                    command: name,
                                    handler,
                                });
                            }
                            None if parent_of => {}
                            None => out.without_handler += 1,
                        }
                    }
                    Lib::Yargs => {
                        let (name, handler) = match args.len() {
                            1 if unwrap(args[0]).kind() == Kind::ObjectLiteralExpression => {
                                let mut name = None;
                                let mut handler = None;
                                let mut known = true;
                                for p in unwrap(args[0]).properties() {
                                    let key = (p.kind() == Kind::PropertyAssignment)
                                        .then(|| p.name().and_then(property_name))
                                        .flatten();
                                    match (key.as_deref(), p.initializer()) {
                                        (Some("command"), Some(v)) => name = literal_word(v),
                                        (Some("handler"), Some(v)) => {
                                            handler = Some(f.handler(v, v))
                                        }
                                        (Some(_), _) => {}
                                        _ if p.kind() == Kind::MethodDeclaration
                                            && p.name().and_then(property_name).as_deref()
                                                == Some("handler") =>
                                        {
                                            let (l, c) = f.pos(*p);
                                            handler = Some(Handler::Inline(l, c));
                                        }
                                        _ if p.kind() == Kind::ShorthandPropertyAssignment
                                            && p.name().map(|x| x.text()) == Some("handler") =>
                                        {
                                            handler = p.name().map(|x| f.handler(x, x));
                                        }
                                        _ => known = false,
                                    }
                                }
                                match (name, handler, known) {
                                    (Some(name), Some(h), true) => (name, h),
                                    (Some(_), None, true) => {
                                        out.without_handler += 1;
                                        continue;
                                    }
                                    _ => {
                                        out.dynamic += 1;
                                        continue;
                                    }
                                }
                            }
                            2 | 3 => {
                                out.without_handler += 1;
                                continue;
                            }
                            4 | 5 => match literal_word(args[0]) {
                                Some(name) => (name, f.handler(args[3], args[3])),
                                None => {
                                    out.dynamic += 1;
                                    continue;
                                }
                            },
                            _ => {
                                out.dynamic += 1;
                                continue;
                            }
                        };
                        yargs.line = yargs.line.min(line);
                        yargs.bindings.push(Binding {
                            command: name,
                            handler,
                        });
                    }
                }
            }
            Kind::VariableDeclaration => {
                let (Some(init), Some(name)) = (initializer(n), n.name()) else {
                    continue;
                };
                let Some(map) = f.unique(name) else { continue };
                let Some(read) = reads.get(map) else { continue };
                let dispatched = read.iter().any(|&e| {
                    f.cli(e.as_element_access_expression().argument_expression) && f.called(e)
                });
                if !dispatched {
                    continue;
                }
                let constant = ast::get_combined_node_flags(n).intersects(NodeFlags::Const);
                let Some(obj) = f.literal_object(init).filter(|_| constant) else {
                    out.unread.push((map.to_string(), line_of(sf, start(n))));
                    continue;
                };
                let keys: HashSet<String> = obj
                    .properties()
                    .iter()
                    .filter_map(|p| p.name().and_then(property_name))
                    .collect();
                if let Some(at) = f.unproven_use(map, &keys, &mut HashSet::new()) {
                    out.mutated.push((map.to_string(), line_of(sf, start(at))));
                    continue;
                }
                let bindings = obj
                    .properties()
                    .iter()
                    .map(|&p| {
                        let key = match p.kind() {
                            Kind::PropertyAssignment
                            | Kind::ShorthandPropertyAssignment
                            | Kind::MethodDeclaration => p.name().and_then(property_name),
                            _ => None,
                        };
                        let Some(command) = key else {
                            return Binding {
                                command: String::new(),
                                handler: Handler::Other,
                            };
                        };
                        let handler = match p.kind() {
                            Kind::PropertyAssignment => {
                                p.initializer().map_or(Handler::Other, |v| f.handler(v, p))
                            }
                            Kind::ShorthandPropertyAssignment => {
                                p.name().map_or(Handler::Other, |x| f.handler(x, x))
                            }
                            _ => {
                                let (l, c) = f.pos(p);
                                Handler::Inline(l, c)
                            }
                        };
                        Binding { command, handler }
                    })
                    .collect();
                out.sets.push(Commands {
                    via: format!("object map {map}"),
                    line: line_of(sf, start(n)),
                    bindings,
                    table: true,
                    map: Some(map.to_string()),
                });
            }
            _ => {}
        }
    }
    for set in [commander, yargs] {
        if !set.bindings.is_empty() {
            out.sets.push(set);
        }
    }
    out
}
