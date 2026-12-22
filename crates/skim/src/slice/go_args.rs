//! What a Go call passes, from the syntax of its function: the shape of each argument, and for a local list or struct
//! the value it holds at the call when the function builds it in straight-line code before the call: a literal
//! declaration followed by unconditional appends or field writes in the same block, with nothing else touching it.
//! Names are matched by binding (stmt_syntax::Bindings), never by text, so a shadowing local is another value.

use std::collections::BTreeSet;

use super::stmt_syntax::Bindings;
use crate::lang::tree::Node;

/// Why an argument's options are not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Gap {
    /// A parameter or a value bound outside the function.
    Received,
    /// Built by a call, a pointer, a field read or another expression, or rebuilt after its declaration.
    Computed,
    /// Declared in a condition, written under a branch, a loop or a closure, or reaching the call through one.
    Conditional,
    /// Its name is declared again between the value and the call.
    Shadowed,
    /// Used elsewhere before the call (passed, aliased, read, a method called on it).
    Escapes,
    /// A struct literal without field names.
    Positional,
    /// An option whose name resolves to no single function, or to a local.
    Unresolved,
    /// The callee is called more than once on the line.
    SameLine,
    /// A value where a peer writes a literal of a type from outside the project, whose fields are not known.
    Unlike,
    /// An option function whose body is not seen to build one option.
    Opaque,
    /// Several calls of the callee, of which only some pass the option.
    Mixed,
    /// Neither a literal, an option call nor a local list or struct.
    Other,
}

impl Gap {
    pub fn describe(self) -> &'static str {
        match self {
            Gap::Received => "a value from outside the function",
            Gap::Computed => "a value built by a call or another expression",
            Gap::Conditional => "a value built under a branch, a loop or a closure",
            Gap::Shadowed => "a name declared again before the call",
            Gap::Escapes => "a value used elsewhere before the call",
            Gap::Positional => "a struct literal without field names",
            Gap::Unresolved => "an option that resolves to no single function",
            Gap::SameLine => "two calls of the callee on one line",
            Gap::Unlike => "a value where a peer writes a literal",
            Gap::Opaque => "an option function not seen to build its option",
            Gap::Mixed => "several calls, only some with the option",
            Gap::Other => "an argument that is not a literal or an option call",
        }
    }
}

/// A functional option called in the call or in a statement that builds its list.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionCall {
    /// The name called, without its package.
    pub name: String,
    pub line: usize,
    /// A bare name the function binds itself: a local function value, not the package's option.
    pub local: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// The fields a keyed struct literal and later field writes set.
    Fields(BTreeSet<String>),
    /// The option calls of a list literal and later appends, in order.
    Options(Vec<OptionCall>),
}

/// A local's value at the call and the statements that built it: (line, text joined by single spaces).
#[derive(Clone, Debug, PartialEq)]
pub struct Built {
    pub value: Value,
    pub lines: Vec<(usize, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    /// A keyed struct literal written at the call (&T{...} included): its field names.
    Literal(Result<BTreeSet<String>, Gap>),
    /// A call written at the call.
    Call(OptionCall),
    /// x... or []T{...}...
    Spread(Result<Built, Gap>),
    /// A name, or its address.
    Name(Result<Built, Gap>),
    Other,
}

/// What a parameter's type is, from the function's syntax.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    /// A named type (through a pointer, a package or type arguments): where its name is, 1-based, for the index's type
    /// reference there; predeclared for Go's own types (string, int, any).
    Named {
        line: usize,
        col: usize,
        predeclared: bool,
    },
    /// A slice, array, map, channel, interface or struct type: data.
    Data,
    /// A func type.
    Func,
}

/// One parameter slot (one per name: a, b int is two): its type and whether it is variadic (...T).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Param {
    pub ty: Type,
    pub variadic: bool,
}

pub const PREDECLARED: &[&str] = &[
    "any",
    "bool",
    "byte",
    "comparable",
    "complex64",
    "complex128",
    "error",
    "float32",
    "float64",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "rune",
    "string",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
];

fn type_of(t: Node) -> Option<Type> {
    match t.kind() {
        "pointer_type" | "parenthesized_type" => type_of(named(t).into_iter().next()?),
        "generic_type" => type_of(t.field("type")?),
        "qualified_type" => type_of(t.field("name")?),
        "type_identifier" => Some(Type::Named {
            line: t.start_pos().row + 1,
            col: t.start_pos().column + 1,
            predeclared: PREDECLARED.contains(&t.text().as_str()),
        }),
        "function_type" => Some(Type::Func),
        "slice_type" | "array_type" | "map_type" | "channel_type" | "interface_type"
        | "struct_type" => Some(Type::Data),
        _ => None,
    }
}

/// The parameter slots of a Go function or method node, its receiver excluded; None when a type is not one of the
/// shapes Type knows.
pub fn params(f: Node) -> Option<Vec<Param>> {
    let mut out = Vec::new();
    for d in f.field("parameters").map(named).unwrap_or_default() {
        let variadic = d.kind() == "variadic_parameter_declaration";
        let ty = type_of(d.field("type")?)?;
        let names = d.fields("name").len().max(1);
        out.extend(std::iter::repeat_n(Param { ty, variadic }, names));
    }
    Some(out)
}

/// The name of a function's one result type, without its package; None for no result or several.
pub fn result_name(f: Node) -> Option<String> {
    let r = f.field("result")?;
    let t = if r.kind() == "parameter_list" {
        match named(r).as_slice() {
            [one] => one.field("type")?,
            _ => return None,
        }
    } else {
        r
    };
    type_name(t)
}

fn type_name(t: Node) -> Option<String> {
    match t.kind() {
        "pointer_type" | "parenthesized_type" => type_name(named(t).into_iter().next()?),
        "generic_type" => type_name(t.field("type")?),
        "qualified_type" => type_name(t.field("name")?),
        "type_identifier" => Some(t.text()),
        _ => None,
    }
}

/// How an option can come in through a value of a type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reach {
    No,
    /// Only by converting it: another named func or interface type.
    Converts,
    /// It may be any function or value: it is no option while it is given to no call.
    Any,
    /// It is the option type, holds it, or was not read.
    Holds,
}

/// Whether a Go function is seen to build the one option it returns: every return gives a function literal, a struct
/// literal, a conversion of one of these (is_type tells a type of the package) or nil, made of nothing but literals,
/// the function's parameters, locals built from those, and predeclared functions and conversions; no parameter can
/// bring an option in (reaches). Any other name or call may bring one in.
pub fn builds_option(
    f: Node,
    is_type: &dyn Fn(&str) -> bool,
    reaches: &dyn Fn(Node) -> Reach,
) -> bool {
    let (Some(given), Some(body)) = (f.field("result"), f.field("body")) else {
        return false;
    };
    // a func type written out has no name
    let result = match result_name(f) {
        Some(n) => n,
        None if given.kind() == "function_type" => String::new(),
        None => return false,
    };
    let mut functions: BTreeSet<String> = BTreeSet::new();
    let mut convertible: BTreeSet<String> = BTreeSet::new();
    for p in f
        .field("parameters")
        .into_iter()
        .chain(f.field("receiver"))
        .flat_map(named)
    {
        let Some(ty) = p.field("type") else {
            return false;
        };
        let names = p.fields("name").into_iter().map(|n| n.text());
        match reaches(ty) {
            Reach::Holds => return false,
            Reach::Any => functions.extend(names),
            Reach::Converts => convertible.extend(names),
            Reach::No => {}
        }
    }
    // an option may be what a value of any type is asserted to be
    let asserted = body
        .descendants_of_type(&["type_assertion_expression", "type_case"])
        .into_iter()
        .flat_map(|a| a.fields("type"))
        .any(|t| reaches(t) == Reach::Holds);
    if asserted {
        return false;
    }
    for held in [&mut functions, &mut convertible] {
        spread(body, held);
    }
    let b = Builder {
        result: &result,
        is_type,
        names: Bindings::new("go", f),
        body,
        functions,
        convertible,
    };
    let returns: Vec<Node> = body
        .descendants_of_type(&["return_statement"])
        .into_iter()
        .filter(|r| {
            let mut up = r.parent();
            while let Some(p) = up {
                if p.kind() == "func_literal" {
                    return false;
                }
                if p == f {
                    break;
                }
                up = p.parent();
            }
            true
        })
        .collect();
    !returns.is_empty()
        && returns.into_iter().all(|r| {
            let values: Vec<Node> = named(r).into_iter().flat_map(named).collect();
            matches!(values.as_slice(), [one] if b.option(*one))
        })
}

/// Go's predeclared functions.
const BUILTINS: &[&str] = &[
    "append", "cap", "clear", "close", "complex", "copy", "delete", "imag", "len", "make", "max",
    "min", "new", "panic", "print", "println", "real", "recover",
];

fn names_in(n: Node) -> Vec<String> {
    n.descendants_of_type(&["identifier"])
        .iter()
        .filter(|i| !is_field_key(**i))
        .map(|i| i.text())
        .collect()
}

/// Adds the locals given a value that names one of held.
fn spread(body: Node, held: &mut BTreeSet<String>) {
    let writes = body.descendants_of_type(&[
        "short_var_declaration",
        "assignment_statement",
        "range_clause",
        "var_spec",
    ]);
    loop {
        let before = held.len();
        for w in &writes {
            let value = w.field("right").or(w.field("value"));
            if value.is_some_and(|v| names_in(v).iter().any(|n| held.contains(n))) {
                let to = w
                    .field("left")
                    .map(named)
                    .unwrap_or_else(|| w.fields("name"));
                held.extend(
                    to.iter()
                        .filter(|t| t.kind() == "identifier")
                        .map(|t| t.text()),
                );
            }
        }
        if held.len() == before {
            break;
        }
    }
}

struct Builder<'a, 't> {
    result: &'a str,
    is_type: &'a dyn Fn(&str) -> bool,
    names: Bindings<'t>,
    body: Node<'t>,
    /// The function's parameters, and locals built from them, that may hold any function, and those a conversion makes
    /// an option.
    functions: BTreeSet<String>,
    convertible: BTreeSet<String>,
}

impl<'t> Builder<'_, 't> {
    fn option(&self, e: Node<'t>) -> bool {
        match e.kind() {
            "nil" => true,
            "parenthesized_expression" => named(e).first().is_some_and(|i| self.option(*i)),
            "func_literal" => self.closed(e),
            "composite_literal" => named_literal(e).is_some() && self.closed(e),
            "unary_expression" => address_of(e).is_some_and(|i| self.option(i)),
            "call_expression" => self.converted(e).is_some_and(|v| {
                self.option(v)
                    || (!names_in(v)
                        .iter()
                        .any(|n| self.functions.contains(n) || self.convertible.contains(n))
                        && self.closed(v))
            }),
            _ => false,
        }
    }

    /// The value a conversion to a type converts.
    fn converted(&self, call: Node<'t>) -> Option<Node<'t>> {
        let f = call.field("function")?;
        match named(call.field("arguments")?).as_slice() {
            [one] if self.known(f, false) => Some(*one),
            _ => None,
        }
    }

    /// Whether a callee is a type or, with functions, a predeclared function, and no local of that name.
    fn known(&self, f: Node<'t>, functions: bool) -> bool {
        let name = f.text();
        f.kind() == "identifier"
            && self.names.key(f).is_none()
            && (name == self.result
                || PREDECLARED.contains(&name.as_str())
                || (functions && BUILTINS.contains(&name.as_str()))
                || (self.is_type)(&name))
    }

    /// Whether an expression, with the statements that build the function's locals it uses, holds nothing from outside
    /// the function.
    fn closed(&self, e: Node<'t>) -> bool {
        let outer = |i: &Node<'t>| {
            let start = self
                .names
                .key(*i)
                .and_then(|k| k.rsplit_once('@').and_then(|(_, s)| s.parse().ok()));
            start.is_some_and(|s: usize| {
                s >= self.body.start() && s < self.body.end() && !(e.start() <= s && s < e.end())
            })
        };
        let used = e
            .descendants_of_type(&["identifier"])
            .iter()
            .any(|i| !is_field_key(*i) && outer(i));
        self.known_names(e) && (!used || self.known_names(self.body))
    }

    /// Whether every name in a node is the function's own and every call is of a predeclared function or a type. A
    /// parameter that may hold a function is given to no call: append would keep it as another option.
    fn known_names(&self, e: Node<'t>) -> bool {
        // given to a call, or with option to a conversion to the option type
        let given = |i: &Node<'t>, option: bool| {
            let mut up = i.parent();
            while let Some(p) = up.filter(|p| p.start() >= e.start() && p.end() <= e.end()) {
                if p.kind() == "call_expression"
                    && (!option
                        || p.field("function")
                            .is_some_and(|f| type_name(f).unwrap_or(f.text()) == self.result))
                {
                    return true;
                }
                up = p.parent();
            }
            false
        };
        e.descendants_of_type(&["call_expression"])
            .iter()
            .all(|c| c.field("function").is_some_and(|f| self.known(f, true)))
            && e.descendants_of_type(&["identifier"]).iter().all(|i| {
                let name = i.text();
                let callee = i.parent().is_some_and(|p| {
                    p.kind() == "call_expression" && p.field("function") == Some(*i)
                });
                callee
                    || is_field_key(*i)
                    || matches!(name.as_str(), "_" | "true" | "false")
                    || (self.names.key(*i).is_some()
                        && !(self.functions.contains(&name) && given(i, false))
                        && !(self.convertible.contains(&name) && given(i, true)))
            })
    }
}

/// The arguments of the call of each (line, callee name) in a Go function or method node: the one call starting on
/// the line whose callee is the name or selects it; Err(SameLine) when several do, Err(Other) when none does.
pub fn calls(f: Node, wanted: &[(usize, &str)]) -> Vec<Result<Vec<Arg>, Gap>> {
    let cx = Cx {
        b: Bindings::new("go", f),
        ids: f.descendants_of_type(&["identifier"]),
        goto: !f.descendants_of_type(&["goto_statement"]).is_empty(),
        f,
    };
    let all = f.descendants_of_type(&["call_expression"]);
    wanted
        .iter()
        .map(|(line, name)| {
            let mut found = all.iter().filter(|c| {
                c.start_pos().row + 1 == *line && called(**c).as_deref() == Some(*name)
            });
            match (found.next(), found.next()) {
                (Some(c), None) => Ok(cx.args(*c)),
                (Some(_), Some(_)) => Err(Gap::SameLine),
                _ => Err(Gap::Other),
            }
        })
        .collect()
}

/// The name a call's callee ends with: f, pkg.f, x.f.
fn called(call: Node) -> Option<String> {
    let f = call.field("function")?;
    match f.kind() {
        "identifier" => Some(f.text()),
        "selector_expression" => Some(f.field("field")?.text()),
        _ => None,
    }
}

fn named(n: Node) -> Vec<Node> {
    crate::lang::scope::named(Some(n))
}

fn one_line(n: Node) -> (usize, String) {
    (
        n.start_pos().row + 1,
        n.text().split_whitespace().collect::<Vec<_>>().join(" "),
    )
}

fn address_of(n: Node) -> Option<Node> {
    (n.kind() == "unary_expression" && n.field("operator").is_some_and(|o| o.text() == "&"))
        .then(|| n.field("operand"))
        .flatten()
}

/// A composite literal of a named type (T, &T, pkg.T, T[X]), not a slice or map.
fn named_literal(n: Node) -> Option<Node> {
    let lit = address_of(n).unwrap_or(n);
    (lit.kind() == "composite_literal"
        && lit.field("type").is_some_and(|t| {
            matches!(
                t.kind(),
                "type_identifier" | "qualified_type" | "generic_type"
            )
        }))
    .then_some(lit)
}

/// The field names of a keyed struct literal; Err(Positional) when an element has no field name.
fn fields(lit: Node) -> Result<BTreeSet<String>, Gap> {
    let mut out = BTreeSet::new();
    for e in lit.field("body").map(named).unwrap_or_default() {
        let key = (e.kind() == "keyed_element")
            .then(|| named(e).into_iter().next())
            .flatten()
            .and_then(|k| named(k).into_iter().next())
            .filter(|k| k.kind() == "identifier" || k.kind() == "field_identifier")
            .ok_or(Gap::Positional)?;
        out.insert(key.text());
    }
    Ok(out)
}

/// The value a declaration starts with: a keyed struct literal, a list literal of option calls, or the zero value of a
/// slice or a named type (var x T); a pointer, a call or anything else is computed.
fn initial<'t>(
    value: Option<Node<'t>>,
    ty: Option<Node<'t>>,
    list: impl Fn(Node<'t>) -> Result<Vec<OptionCall>, Gap>,
) -> Result<Value, Gap> {
    Ok(match (value, ty) {
        (Some(v), _) => match named_literal(v) {
            Some(lit) => Value::Fields(fields(lit)?),
            None if v.kind() == "composite_literal" => Value::Options(list(v)?),
            None => return Err(Gap::Computed),
        },
        (None, Some(t)) if t.kind() == "slice_type" => Value::Options(vec![]),
        (None, Some(t))
            if matches!(
                t.kind(),
                "type_identifier" | "qualified_type" | "generic_type"
            ) =>
        {
            Value::Fields(BTreeSet::new())
        }
        _ => return Err(Gap::Computed),
    })
}

/// A key of a keyed element names a field, not a variable.
fn is_field_key(id: Node) -> bool {
    id.parent().is_some_and(|p| {
        p.kind() == "literal_element"
            && p.parent().is_some_and(|k| {
                k.kind() == "keyed_element" && named(k).first().is_some_and(|f| *f == p)
            })
    })
}

struct Cx<'t> {
    f: Node<'t>,
    b: Bindings<'t>,
    ids: Vec<Node<'t>>,
    goto: bool,
}

impl<'t> Cx<'t> {
    fn args(&self, call: Node<'t>) -> Vec<Arg> {
        let list = call.field("arguments").map(named).unwrap_or_default();
        list.into_iter().map(|a| self.arg(a, call)).collect()
    }

    fn arg(&self, a: Node<'t>, call: Node<'t>) -> Arg {
        if a.kind() == "variadic_argument" {
            let Some(inner) = named(a).into_iter().next() else {
                return Arg::Other;
            };
            return Arg::Spread(match inner.kind() {
                "identifier" => self.trace(inner, call),
                "composite_literal" => self.list(inner).map(|o| Built {
                    value: Value::Options(o),
                    lines: vec![],
                }),
                _ => Err(Gap::Computed),
            });
        }
        if let Some(lit) = named_literal(a) {
            return Arg::Literal(fields(lit));
        }
        if a.kind() == "call_expression" {
            return self.option_call(a).map_or(Arg::Other, Arg::Call);
        }
        match address_of(a).unwrap_or(a) {
            id if id.kind() == "identifier" => Arg::Name(self.trace(id, call)),
            _ => Arg::Other,
        }
    }

    fn local(&self, id: Node<'t>) -> bool {
        self.b.key(id).is_some()
    }

    fn option_call(&self, c: Node<'t>) -> Option<OptionCall> {
        let f = c.field("function")?;
        let (name, local) = match f.kind() {
            "identifier" => (f.text(), self.local(f)),
            "selector_expression" => (f.field("field")?.text(), false),
            _ => return None,
        };
        Some(OptionCall {
            name,
            line: c.start_pos().row + 1,
            local,
        })
    }

    /// The option calls of a []T{...} literal; Err(Computed) when an item is not a call.
    fn list(&self, lit: Node<'t>) -> Result<Vec<OptionCall>, Gap> {
        if lit.field("type").is_none_or(|t| t.kind() != "slice_type") {
            return Err(Gap::Computed);
        }
        let mut out = Vec::new();
        for e in lit.field("body").map(named).unwrap_or_default() {
            let item = (e.kind() == "literal_element")
                .then(|| named(e).into_iter().next())
                .flatten()
                .filter(|i| i.kind() == "call_expression")
                .and_then(|i| self.option_call(i))
                .ok_or(Gap::Computed)?;
            out.push(item);
        }
        Ok(out)
    }

    /// The value a name passed to a call holds there, when the function builds it in straight-line code before it.
    fn trace(&self, id: Node<'t>, call: Node<'t>) -> Result<Built, Gap> {
        let key = self.b.key(id).ok_or(Gap::Received)?;
        let name = id.text();
        let start: usize = key
            .rsplit_once('@')
            .and_then(|(_, s)| s.parse().ok())
            .ok_or(Gap::Computed)?;
        let decl = self
            .ids
            .iter()
            .copied()
            .find(|i| i.start() == start && i.text() == name)
            .ok_or(Gap::Received)?;
        let (stmt, value, ty) = self.declared(decl)?;
        let block = stmt
            .parent()
            .filter(|l| l.kind() == "statement_list")
            .ok_or(Gap::Conditional)?;
        let mut value = initial(value, ty, |l| self.list(l))?;
        // the statement of the block that holds the call, and whether a loop between them runs it again
        let mut holder = call;
        let mut looped = false;
        loop {
            let p = holder.parent().ok_or(Gap::Conditional)?;
            if p == block {
                break;
            }
            match p.kind() {
                // a closure runs later; a deferred or started call sees writes made after it through a pointer
                "func_literal" | "defer_statement" | "go_statement" => {
                    return Err(Gap::Conditional);
                }
                "for_statement" => looped = true,
                _ => {}
            }
            if p == self.f {
                return Err(Gap::Conditional);
            }
            holder = p;
        }
        if self.goto || holder.start() < stmt.end() {
            return Err(Gap::Conditional);
        }
        let shadowed = self.ids.iter().any(|i| {
            i.text() == name
                && i.start() > stmt.start()
                && i.start() < call.start()
                && self.b.declares(*i)
                && self.b.key(*i).as_deref() != Some(key.as_str())
        });
        if shadowed {
            return Err(Gap::Shadowed);
        }
        let mut writes: Vec<Node<'t>> = Vec::new();
        for r in &self.ids {
            if *r == decl || *r == id || r.text() != name || is_field_key(*r) {
                continue;
            }
            if self.b.key(*r).as_deref() != Some(key.as_str()) {
                continue;
            }
            if r.start() >= call.end() {
                if !looped || r.start() >= holder.end() {
                    continue;
                }
                return Err(Gap::Conditional);
            }
            // the statement holding the use must be one of the block after the declaration; a use in the call's own
            // statement is no write apply knows, as that statement reads the name in the call too
            let mut s = *r;
            while let Some(p) = s.parent() {
                if p.kind() == "statement_list" || p == self.f {
                    break;
                }
                s = p;
            }
            if s.parent() != Some(block) || s.start() < stmt.end() {
                return Err(Gap::Conditional);
            }
            if !writes.contains(&s) {
                writes.push(s);
            }
        }
        let mut lines = vec![one_line(stmt)];
        writes.sort_by_key(|w| w.start());
        for w in writes {
            self.apply(w, &key, &mut value)?;
            lines.push(one_line(w));
        }
        Ok(Built { value, lines })
    }

    /// The statement declaring an identifier, with its value and type nodes.
    #[allow(clippy::type_complexity)]
    fn declared(
        &self,
        decl: Node<'t>,
    ) -> Result<(Node<'t>, Option<Node<'t>>, Option<Node<'t>>), Gap> {
        let p = decl.parent().ok_or(Gap::Computed)?;
        match p.kind() {
            "parameter_declaration" | "variadic_parameter_declaration" => Err(Gap::Received),
            "expression_list"
                if p.parent().is_some_and(|s| {
                    s.kind() == "short_var_declaration" && s.field("left") == Some(p)
                }) =>
            {
                let s = p.parent().ok_or(Gap::Computed)?;
                let left = named(p);
                let right = s.field("right").map(named).unwrap_or_default();
                let i = left.iter().position(|x| *x == decl).ok_or(Gap::Computed)?;
                if left.len() != right.len() {
                    return Err(Gap::Computed);
                }
                Ok((s, Some(right[i]), None))
            }
            "var_spec" => {
                let names = p.fields("name");
                let values = p.field("value").map(named);
                let i = names.iter().position(|x| *x == decl).ok_or(Gap::Computed)?;
                let value = match values {
                    Some(v) if v.len() == names.len() => Some(v[i]),
                    Some(_) => return Err(Gap::Computed),
                    None => None,
                };
                let mut s = p;
                while s.kind() != "var_declaration" {
                    s = s.parent().ok_or(Gap::Computed)?;
                }
                Ok((s, value, p.field("type")))
            }
            _ => Err(Gap::Computed),
        }
    }

    /// Applies one straight-line write to the value: x = append(x, opts...) to a list, x.F = v (or x.F++) to a struct.
    fn apply(&self, w: Node<'t>, key: &str, value: &mut Value) -> Result<(), Gap> {
        let is_x = |n: Option<Node<'t>>| {
            n.is_some_and(|n| n.kind() == "identifier" && self.b.key(n).as_deref() == Some(key))
        };
        let uses = |n: Node<'t>| {
            self.ids
                .iter()
                .filter(|i| {
                    i.start() >= n.start()
                        && i.end() <= n.end()
                        && is_x(Some(**i))
                        && !is_field_key(**i)
                })
                .count()
        };
        match (w.kind(), value) {
            ("assignment_statement", Value::Options(items)) => {
                let left = w.field("left").map(named).unwrap_or_default();
                let right = w.field("right").map(named).unwrap_or_default();
                let op = w.field("operator").map(|o| o.text());
                let ([l], [r], Some("=")) = (left.as_slice(), right.as_slice(), op.as_deref())
                else {
                    return Err(Gap::Computed);
                };
                let append = r.kind() == "call_expression"
                    && r.field("function").is_some_and(|f| {
                        f.kind() == "identifier" && f.text() == "append" && !self.local(f)
                    });
                let args = r.field("arguments").map(named).unwrap_or_default();
                if !is_x(Some(*l)) || !append || !is_x(args.first().copied()) || uses(w) != 2 {
                    return Err(Gap::Computed);
                }
                for a in &args[1..] {
                    let c = (a.kind() == "call_expression")
                        .then(|| self.option_call(*a))
                        .flatten()
                        .ok_or(Gap::Computed)?;
                    items.push(c);
                }
                Ok(())
            }
            ("assignment_statement" | "inc_statement" | "dec_statement", Value::Fields(set)) => {
                let targets = match w.kind() {
                    "assignment_statement" => w.field("left").map(named).unwrap_or_default(),
                    _ => named(w),
                };
                let mut found = Vec::new();
                for t in &targets {
                    if is_x(Some(*t)) {
                        return Err(Gap::Computed);
                    }
                    if t.kind() == "selector_expression" && is_x(t.field("operand")) {
                        found.push(t.field("field").map(|f| f.text()).unwrap_or_default());
                    }
                }
                if found.is_empty() || found.len() != uses(w) {
                    return Err(Gap::Escapes);
                }
                set.extend(found);
                Ok(())
            }
            _ => Err(Gap::Escapes),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::tree;

    fn run(body: &str, line: usize, name: &str) -> Result<Vec<Arg>, Gap> {
        let text = format!("package p\n\nfunc f(p Config, in []Option) {{\n{body}\n}}\n");
        let t = tree::parse("go", &text).unwrap();
        let f = t.root().descendants_of_type(&["function_declaration"])[0];
        calls(f, &[(line + 3, name)]).remove(0)
    }

    fn built(r: Result<Vec<Arg>, Gap>, i: usize) -> Result<Built, Gap> {
        match r.unwrap().remove(i) {
            Arg::Spread(b) | Arg::Name(b) => b,
            a => panic!("{a:?}"),
        }
    }

    fn names(b: Result<Built, Gap>) -> Result<Vec<String>, Gap> {
        b.map(|b| match b.value {
            Value::Options(o) => o.into_iter().map(|o| o.name).collect(),
            v => panic!("{v:?}"),
        })
    }

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn gap(body: &str, line: usize, i: usize) -> Gap {
        built(run(body, line, "Call"), i).map(|_| ()).unwrap_err()
    }

    #[test]
    fn parameter_slots_name_their_types_where_the_index_refers_to_them() {
        let text = "package p

func (s *S) f(a, b *pkg.T, n int, m map[string]T, g G[int], cb func(), opts ...Option) {}
";
        let t = tree::parse("go", text).unwrap();
        let f = t.root().descendants_of_type(&["method_declaration"])[0];
        let named = |col: usize, predeclared: bool| Type::Named {
            line: 3,
            col,
            predeclared,
        };
        let slot = |ty: Type| Param {
            ty,
            variadic: false,
        };
        assert_eq!(
            params(f).unwrap(),
            [
                slot(named(25, false)),
                slot(named(25, false)),
                slot(named(30, true)),
                slot(Type::Data),
                slot(named(53, false)),
                slot(Type::Func),
                Param {
                    ty: named(80, false),
                    variadic: true
                },
            ]
        );
    }

    #[test]
    fn locals_built_in_straight_line_before_the_call_are_read() {
        let b = built(
            run(
                "\topts := []Option{WithA(1), pkg.WithB()}\n\topts = append(opts, WithC())\n\tCall(x, opts...)",
                3,
                "Call",
            ),
            1,
        );
        assert_eq!(
            names(b.clone()),
            Ok(vec!["WithA".into(), "WithB".into(), "WithC".into()])
        );
        assert_eq!(
            b.unwrap().lines,
            [
                (4, "opts := []Option{WithA(1), pkg.WithB()}".to_string()),
                (5, "opts = append(opts, WithC())".into())
            ]
        );
        assert_eq!(
            names(built(
                run("\tvar opts []Option\n\tCall(x, opts...)", 2, "Call"),
                1
            )),
            Ok(vec![])
        );
        let b = built(
            run(
                "\tcfg := Config{A: 1}\n\tcfg.B = 2\n\tcfg.N++\n\tCall(&cfg)",
                4,
                "Call",
            ),
            0,
        );
        assert_eq!(b.unwrap().value, Value::Fields(set(&["A", "B", "N"])));
        let b = built(
            run(
                "\tcfg := &pkg.Config{A: 1}\n\tif err := Call(cfg); err != nil {\n\t}",
                2,
                "Call",
            ),
            0,
        );
        assert_eq!(b.unwrap().value, Value::Fields(set(&["A"])));
        // a call in a branch after the build sees it; what follows the call does not matter
        let b = built(
            run(
                "\tcfg := Config{A: 1}\n\tif ok {\n\t\tCall(cfg)\n\t}\n\tcfg.B = 2\n\tuse(cfg)",
                3,
                "Call",
            ),
            0,
        );
        assert_eq!(b.unwrap().value, Value::Fields(set(&["A"])));
        assert_eq!(
            run("\tCall(x, []Option{WithA()}...)", 1, "Call").unwrap()[1],
            Arg::Spread(Ok(Built {
                value: Value::Options(vec![OptionCall {
                    name: "WithA".into(),
                    line: 4,
                    local: false
                }]),
                lines: vec![]
            }))
        );
    }

    #[test]
    fn every_other_build_is_a_gap_with_its_reason() {
        assert_eq!(gap("\tCall(x, in...)", 1, 1), Gap::Received);
        assert_eq!(gap("\tCall(p)", 1, 0), Gap::Received);
        assert_eq!(gap("\tCall(x, global...)", 1, 1), Gap::Received);
        assert_eq!(
            gap("\topts := defaults()\n\tCall(x, opts...)", 2, 1),
            Gap::Computed
        );
        assert_eq!(gap("\tcfg := load()\n\tCall(cfg)", 2, 0), Gap::Computed);
        assert_eq!(
            gap("\topts := []Option{a}\n\tCall(x, opts...)", 2, 1),
            Gap::Computed
        );
        assert_eq!(
            gap(
                "\topts := []Option{}\n\topts = more()\n\tCall(x, opts...)",
                3,
                1
            ),
            Gap::Computed
        );
        assert_eq!(gap("\tvar cfg *Config\n\tCall(cfg)", 2, 0), Gap::Computed);
        assert_eq!(
            gap(
                "\topts := []Option{}\n\tif ok {\n\t\topts = append(opts, WithA())\n\t}\n\tCall(x, opts...)",
                5,
                1
            ),
            Gap::Conditional
        );
        assert_eq!(
            gap(
                "\topts := []Option{}\n\tfor range xs {\n\t\topts = append(opts, WithA())\n\t}\n\tCall(x, opts...)",
                5,
                1
            ),
            Gap::Conditional
        );
        assert_eq!(
            gap(
                "\topts := []Option{}\n\tswitch v {\n\tcase 1:\n\t\topts = append(opts, WithA())\n\t}\n\tCall(x, opts...)",
                6,
                1
            ),
            Gap::Conditional
        );
        assert_eq!(
            gap(
                "\tcfg := Config{}\n\tgo func() { cfg.A = 1 }()\n\tCall(cfg)",
                3,
                0
            ),
            Gap::Conditional
        );
        assert_eq!(
            gap("\tcfg := Config{}\n\tdefer Call(&cfg)\n\tcfg.A = 1", 2, 0),
            Gap::Conditional
        );
        assert_eq!(
            gap("\tif cfg := (Config{}); ok {\n\t\tCall(cfg)\n\t}", 2, 0),
            Gap::Conditional
        );
        assert_eq!(
            gap(
                "\tcfg := Config{}\n\tfn := func() { Call(cfg) }\n\tfn()",
                2,
                0
            ),
            Gap::Conditional
        );
        assert_eq!(
            gap(
                "\tcfg := Config{}\n\tfor range xs {\n\t\tCall(cfg)\n\t\tcfg.A = 1\n\t}",
                3,
                0
            ),
            Gap::Conditional
        );
        assert_eq!(
            gap("\tcfg := Config{}\n\tgoto end\nend:\n\tCall(cfg)", 4, 0),
            Gap::Conditional
        );
        assert_eq!(
            gap(
                "\topts := []Option{}\n\tkeep(opts)\n\tCall(x, opts...)",
                3,
                1
            ),
            Gap::Escapes
        );
        assert_eq!(
            gap(
                "\tcfg := Config{}\n\tp := &cfg\n\tp.A = 1\n\tCall(cfg)",
                4,
                0
            ),
            Gap::Escapes
        );
        assert_eq!(
            gap("\tcfg := Config{}\n\tcfg.Fill()\n\tCall(cfg)", 3, 0),
            Gap::Escapes
        );
        // a field written by the call's own statement is set after the call reads the struct
        assert_eq!(
            gap("\tcfg := Config{}\n\tcfg.A = Call(&cfg)", 2, 0),
            Gap::Escapes
        );
        assert_eq!(
            gap(
                "\topts := []Option{}\n\topts = append(opts, Wrap(opts))\n\tCall(x, opts...)",
                3,
                1
            ),
            Gap::Computed
        );
        assert_eq!(
            gap("\tcfg := Config{}\n\tcfg.A = cfg.B\n\tCall(cfg)", 3, 0),
            Gap::Escapes
        );
        assert_eq!(
            gap(
                "\tcfg := Config{}\n\tif cfg.A > 0 {\n\t\tCall(cfg)\n\t}",
                3,
                0
            ),
            Gap::Escapes
        );
        assert_eq!(
            gap(
                "\topts := []Option{WithA()}\n\tif ok {\n\t\topts := append(opts, WithB())\n\t\tCall(x, opts...)\n\t}",
                4,
                1
            ),
            Gap::Computed
        );
        assert_eq!(
            gap(
                "\topts := []Option{WithA()}\n\tif ok {\n\t\topts := []Option{WithB()}\n\t\t_ = opts\n\t}\n\tCall(x, opts...)",
                6,
                1
            ),
            Gap::Shadowed
        );
        assert_eq!(run("\tCall(a); Call(b)", 1, "Call"), Err(Gap::SameLine));
        assert_eq!(run("\tOther(a)", 1, "Call"), Err(Gap::Other));
        assert_eq!(
            run("\tCall(Config{1, 2})", 1, "Call").unwrap(),
            [Arg::Literal(Err(Gap::Positional))]
        );
        assert_eq!(
            run("\tWithA := mk\n\tCall(x, WithA(1), o.WithB())", 2, "Call").unwrap()[1..],
            [
                Arg::Call(OptionCall {
                    name: "WithA".into(),
                    line: 5,
                    local: true
                }),
                Arg::Call(OptionCall {
                    name: "WithB".into(),
                    line: 5,
                    local: false
                }),
            ]
        );
    }
}
