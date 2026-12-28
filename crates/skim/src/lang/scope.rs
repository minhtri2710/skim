//! Lexical scopes and declared types of one tree-sitter file (src/lang/scope.ts): bindings of parameters, locals,
//! fields and receivers with their declared type or initializer, class bases, and an expression IR small enough to
//! keep after the tree is freed. Resolution lives in syntax.rs.

use std::collections::HashMap;

use indexmap::IndexMap;

use super::tree::Node;
use skim_core::js;
use skim_core::re;

/// A type as written: its last name, the qualifier before it and its type arguments (None where one is not modeled).
#[derive(Clone, Debug, PartialEq)]
pub struct TypeRef {
    pub name: String,
    pub qualifier: Option<String>,
    pub args: Vec<Option<TypeRef>>,
}

/// Receiver and initializer expressions reduced to what typing needs; pos is the start index, for scope lookup.
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Name {
        name: String,
        pos: usize,
    },
    This {
        pos: usize,
    },
    Super {
        pos: usize,
    },
    Field {
        of: Box<Expr>,
        name: String,
        pos: usize,
    },
    /// recv is None for a plain call by name.
    /// args: one operand per argument (see operands); None where it is not modeled.
    Call {
        recv: Option<Box<Expr>>,
        name: String,
        pos: usize,
        args: Vec<Option<Expr>>,
    },
    New {
        ty: TypeRef,
        pos: usize,
    },
    Typed {
        ty: TypeRef,
        pos: usize,
    },
    /// A Java operator applied to its operands (scope::operands), typed by the operator's rules.
    Op {
        op: String,
        of: Vec<Option<Expr>>,
        pos: usize,
    },
}

impl Expr {
    pub fn pos(&self) -> usize {
        match self {
            Expr::Name { pos, .. }
            | Expr::This { pos }
            | Expr::Super { pos }
            | Expr::Field { pos, .. }
            | Expr::Call { pos, .. }
            | Expr::New { pos, .. }
            | Expr::Typed { pos, .. }
            | Expr::Op { pos, .. } => *pos,
        }
    }
}

/// A field: its declared type or the expression assigned to it (resolved in the declaring file).
#[derive(Clone, Debug, PartialEq)]
pub struct Slot {
    pub ty: Option<TypeRef>,
    pub init: Option<Expr>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClassInfo {
    pub bases: Vec<TypeRef>,
    /// Interface, trait, protocol or ABC: calls through it dispatch to implementations.
    pub iface: bool,
    /// Field name -> slots in preference order (declared types first).
    pub fields: IndexMap<String, Vec<Slot>>,
}

/// What scope analysis adds to a definition.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DefScope {
    pub returns: Option<TypeRef>,
    /// The types of all results of a Go function that lists them, in order.
    pub results: Vec<Option<TypeRef>>,
    /// Returned expressions, for functions without a declared return type.
    pub return_exprs: Vec<Expr>,
    pub is_abstract: bool,
    /// Declared parameter types in order (without self/cls; None when not written or not modeled), for picking
    /// among overloads.
    pub params: Vec<Option<TypeRef>>,
    /// The last parameter takes any number of arguments (a Java varargs parameter).
    pub variadic: bool,
    pub cls: Option<ClassInfo>,
    /// A Go type declared inside a function, or a method of one: LocalType says where its name means it.
    pub local: bool,
}

/// The part of a definition scope analysis reads.
pub trait DefView {
    fn qualified(&self) -> &str;
    fn kind(&self) -> &str;
    fn start(&self) -> usize;
    fn end(&self) -> usize;
    fn owner(&self) -> Option<&str>;
    fn decorator_names(&self) -> Vec<&str>;
    fn scope(&self) -> &DefScope;
    fn scope_mut(&mut self) -> &mut DefScope;
}

/// What is known of the value a local holds when it has neither a type nor an initializer to infer one from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Held {
    #[default]
    Unknown,
    /// Only function literals written where it is declared or assigned, or nothing yet.
    Closure,
    /// A value of a builtin type.
    Builtin,
}

/// What a Go or Python expression written as a literal holds.
pub fn held_by(lang: &str, n: Option<Node>) -> Held {
    match (lang, n.map(|n| n.kind()).unwrap_or_default()) {
        ("go", "func_literal") | ("python", "lambda") => Held::Closure,
        ("python", "parenthesized_expression") => held_by(lang, named(n).first().copied()),
        (
            "python",
            "string"
            | "concatenated_string"
            | "integer"
            | "float"
            | "list"
            | "dictionary"
            | "set"
            | "tuple"
            | "list_comprehension"
            | "dictionary_comprehension"
            | "set_comprehension",
        ) => Held::Builtin,
        _ => Held::Unknown,
    }
}

/// A binding visible from start (inclusive) to end (exclusive); without type and init it only shadows.
#[derive(Clone, Debug, PartialEq)]
pub struct Local {
    pub name: String,
    /// Start of the declaring node, for resolving its type.
    pub pos: usize,
    pub start: usize,
    pub end: usize,
    pub ty: Option<TypeRef>,
    pub init: Option<Expr>,
    /// Declared at module or package level: other files can import it.
    pub global: bool,
    pub held: Held,
    /// The Go call that gives it, and which of its results it is, when that is not the first.
    pub part: Option<(Expr, usize)>,
    /// A named result of a Go function, or a variable from where a := reuses it on.
    pub loose: bool,
    /// The value that := gives it.
    pub again: Option<Expr>,
}

/// A Rust "impl Trait for Type" block.
#[derive(Clone, Debug, PartialEq)]
pub struct TraitImpl {
    pub ty: String,
    pub trait_ref: TypeRef,
    pub start: usize,
    pub end: usize,
}

/// Where the name of a type declared inside a Go function, or of a type parameter, hides the one of the package.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalType {
    pub name: String,
    /// Start of the definition too, when the type has one.
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileScopes {
    pub locals: Vec<Local>,
    pub local_types: Vec<LocalType>,
    pub trait_impls: Vec<TraitImpl>,
}

fn function_scoped(lang: &str) -> bool {
    matches!(lang, "python" | "ruby" | "php")
}

/// Languages where a bare name inside a method can be a field or method of the enclosing class.
pub fn implicit_this(lang: &str) -> bool {
    matches!(
        lang,
        "java" | "csharp" | "cpp" | "c" | "ruby" | "kotlin" | "swift" | "scala" | "dart" | "elixir"
    )
}

fn is_block(t: &str) -> bool {
    matches!(
        t,
        "block"
            | "statement_list"
            | "constructor_body"
            | "compound_statement"
            | "declaration_list"
            | "source_file"
            | "program"
            | "translation_unit"
            | "compilation_unit"
            | "switch_block_statement_group"
            | "switch_section"
            | "class_body"
            | "enhanced_for_statement"
            | "foreach_statement"
            | "for_expression"
            | "for_statement"
            | "func_literal"
            | "closure_expression"
            | "lambda_expression"
            | "lambda"
            | "statements"
            | "function_body"
            | "lambda_literal"
            | "template_body"
            | "extension_body"
            | "do_block"
    )
}

/// The node whose block a Go declaration belongs to; parameters, results and the body of a function share one.
fn go_block<'t>(n: Node<'t>) -> Option<Node<'t>> {
    let mut a = n.parent();
    while let Some(p) = a {
        let up = p.parent();
        match p.kind() {
            "block" => {
                return up
                    .filter(|f| {
                        matches!(
                            f.kind(),
                            "function_declaration" | "method_declaration" | "func_literal"
                        )
                    })
                    .or(Some(p));
            }
            "if_statement"
            | "for_statement"
            | "expression_switch_statement"
            | "type_switch_statement"
            | "expression_case"
            | "type_case"
            | "default_case"
            | "communication_case"
            | "source_file" => return Some(p),
            _ => a = up,
        }
    }
    None
}

/// Whether a Go declaration stands inside a function.
fn go_in_function(n: Node) -> bool {
    go_block(n).is_some_and(|b| b.kind() != "source_file")
}

/// Where a Go type begins: at its declaration, which also starts its definition, unless it is a later one of a group.
fn go_type_start(spec: Node) -> usize {
    spec.parent()
        .filter(|d| named(Some(*d)).first().is_some_and(|f| f.id() == spec.id()))
        .map_or(spec.start(), |d| d.start())
}

/// The results of a Go function that lists them, with or without names.
fn go_results(n: Node) -> Option<Node> {
    n.field("result").filter(|r| r.kind() == "parameter_list")
}

/// Languages whose parameters are the "parameter" children of a list that also holds defaults and modifiers.
fn parameter_nodes(lang: &str) -> bool {
    matches!(lang, "kotlin" | "swift")
}

/// Type nodes of Kotlin and Swift declarations.
fn is_type_node(t: &str) -> bool {
    matches!(
        t,
        "user_type"
            | "nullable_type"
            | "optional_type"
            | "type_annotation"
            | "function_type"
            | "array_type"
            | "dictionary_type"
    )
}

fn is_wrapper(name: &str) -> bool {
    matches!(
        name,
        "Optional"
            | "Final"
            | "ClassVar"
            | "Annotated"
            | "Box"
            | "Arc"
            | "Rc"
            | "RefCell"
            | "Cell"
            | "Mutex"
            | "RwLock"
            | "unique_ptr"
            | "shared_ptr"
            | "weak_ptr"
    )
}

fn is_none(text: &str) -> bool {
    matches!(text, "None" | "null" | "nil" | "NoneType")
}

fn is_ident(t: &str) -> bool {
    matches!(t, "identifier" | "variable_name")
}

/// Named children without comments.
pub fn named<'t>(n: Option<Node<'t>>) -> Vec<Node<'t>> {
    match n {
        Some(n) => {
            let mut kids = n.named_children();
            kids.retain(|c| !c.kind().contains("comment"));
            kids
        }
        None => Vec::new(),
    }
}

pub fn field<'t>(n: Option<Node<'t>>, f: &str) -> Option<Node<'t>> {
    n.and_then(|n| n.field(f))
}

fn split_qualified(text: &str, sep: &skim_core::jsre::JsRegex) -> Option<TypeRef> {
    let segs: Vec<String> = sep
        .split(text)
        .into_iter()
        .map(|s| js::trim(&s.unwrap_or_default()).to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let (last, rest) = segs.split_last()?;
    Some(TypeRef {
        name: last.clone(),
        qualifier: if rest.is_empty() {
            None
        } else {
            Some(rest.join("."))
        },
        args: Vec::new(),
    })
}

fn one(refs: Vec<TypeRef>) -> Option<TypeRef> {
    if refs.len() == 1 {
        refs.into_iter().next()
    } else {
        None
    }
}

/// The type a receiver of this declared type dispatches on: wrappers and pointers stripped, collections unknown.
pub fn type_ref(n: Option<Node>) -> Option<TypeRef> {
    let n = n?;
    match n.kind() {
        "type" | "type_descriptor" | "pointer_type" | "optional_type" | "named_type"
        | "type_elem" | "catch_type" | "superclass" => {
            type_ref(n.field("type").or_else(|| named(Some(n)).first().copied()))
        }
        "type_annotation" | "type_projection" | "compound_type" => {
            type_ref(n.field("base").or_else(|| named(Some(n)).first().copied()))
        }
        "user_type" => {
            let ids: Vec<Node> = named(Some(n))
                .into_iter()
                .filter(|c| c.kind() == "type_identifier" || c.kind() == "identifier")
                .collect();
            let (last, rest) = ids.split_last()?;
            Some(TypeRef {
                name: last.text(),
                qualifier: if rest.is_empty() {
                    None
                } else {
                    Some(rest.iter().map(|c| c.text()).collect::<Vec<_>>().join("."))
                },
                args: Vec::new(),
            })
        }
        "stable_type_identifier" => split_qualified(&n.text(), re!(r"\.")),
        // Java primitive types: no class, but overload selection compares them
        "integral_type" | "floating_point_type" | "boolean_type" => Some(TypeRef {
            name: n.text(),
            qualifier: None,
            args: Vec::new(),
        }),
        "reference_type" | "nullable_type" | "dynamic_type" | "abstract_type" => type_ref(
            n.field("type")
                .or_else(|| n.field("trait"))
                .or_else(|| named(Some(n)).last().copied()),
        ),
        "identifier" | "type_identifier" | "constant" | "name" => {
            let t = n.text();
            if is_none(&t) {
                None
            } else {
                Some(TypeRef {
                    name: t,
                    qualifier: None,
                    args: Vec::new(),
                })
            }
        }
        "string" => {
            let inner = named(Some(n))
                .into_iter()
                .find(|c| c.kind() == "string_content")?;
            split_qualified(&inner.text(), re!(r"\."))
        }
        "attribute" => Some(TypeRef {
            name: n.field("attribute").map(|a| a.text()).unwrap_or_default(),
            qualifier: n.field("object").map(|o| o.text()),
            args: Vec::new(),
        }),
        "qualified_type" => Some(TypeRef {
            name: n.field("name").map(|a| a.text()).unwrap_or_default(),
            qualifier: n.field("package").map(|o| o.text()),
            args: Vec::new(),
        }),
        "scoped_type_identifier" | "scoped_identifier" | "qualified_name" | "scope_resolution" => {
            split_qualified(&re!("<[^>]*>").replace_all(&n.text(), ""), re!(r"::|\\|\."))
        }
        "struct_specifier" | "class_specifier" | "union_specifier" => {
            if n.field("body").is_some() {
                None
            } else {
                type_ref(n.field("name"))
            }
        }
        "qualified_identifier" => {
            let inner = type_ref(n.field("name"))?;
            Some(TypeRef {
                name: inner.name,
                qualifier: n.field("scope").map(|s| s.text()),
                args: Vec::new(),
            })
        }
        "generic_type" | "generic_name" | "template_type" => {
            let base = n
                .field("type")
                .or_else(|| n.field("name"))
                .or_else(|| named(Some(n)).first().copied());
            let list = n
                .field("type_arguments")
                .or_else(|| n.field("arguments"))
                .or_else(|| {
                    named(Some(n)).into_iter().find(|c| {
                        let t = c.kind();
                        t.ends_with("type_parameter")
                            || t.ends_with("type_arguments")
                            || t.ends_with("type_argument_list")
                            || t.contains("template_argument_list")
                    })
                });
            let args = named(list);
            let r = type_ref(base)?;
            let args = args.into_iter().map(|a| type_ref(Some(a)));
            if is_wrapper(&r.name) || r.name == "Union" {
                return one(args.flatten().collect());
            }
            Some(TypeRef {
                args: args.collect(),
                ..r
            })
        }
        "binary_operator" | "union_type" => {
            let parts: Vec<Option<Node>> = if n.kind() == "binary_operator" {
                vec![n.field("left"), n.field("right")]
            } else {
                named(Some(n)).into_iter().map(Some).collect()
            };
            one(parts.into_iter().filter_map(type_ref).collect())
        }
        _ => None,
    }
}

// ------------------------------------------------------------------ expressions

fn pass_through(t: &str) -> bool {
    matches!(
        t,
        "parenthesized_expression"
            | "await"
            | "await_expression"
            | "try_expression"
            | "reference_expression"
            | "non_null_expression"
            | "expression_statement"
    )
}

struct CallParts<'t> {
    recv: Option<Node<'t>>,
    name: String,
    args: Option<Node<'t>>,
}

/// Receiver node and called name of a call node, per grammar; None when the node is not a call.
fn call_parts<'t>(lang: &str, n: Node<'t>) -> Option<CallParts<'t>> {
    let args = n.field("arguments");
    if n.kind() == "call_expression" && (lang == "kotlin" || lang == "swift") {
        let kids = named(Some(n));
        let list = if lang == "kotlin" {
            kids.get(1)
                .copied()
                .filter(|c| matches!(c.kind(), "value_arguments" | "annotated_lambda"))
        } else {
            named(kids.get(1).copied())
                .into_iter()
                .find(|c| c.kind() == "value_arguments")
        };
        let f = *kids.first()?;
        if let Some((of, name)) = member_parts(lang, f) {
            return Some(CallParts {
                recv: Some(of),
                name,
                args: list,
            });
        }
        return if f.kind() == "simple_identifier" || (lang == "kotlin" && f.kind() == "identifier")
        {
            Some(CallParts {
                recv: None,
                name: f.text(),
                args: list,
            })
        } else {
            None
        };
    }
    if n.kind() == "function_call" && lang == "lua" {
        let f = n.field("name");
        if let Some((of, name)) = f.and_then(|f| member_parts(lang, f)) {
            return Some(CallParts {
                recv: Some(of),
                name,
                args,
            });
        }
        return f.filter(|f| f.kind() == "identifier").map(|f| CallParts {
            recv: None,
            name: f.text(),
            args,
        });
    }
    let kind = n.kind();
    if kind == "call" && lang == "ruby" {
        let m = n.field("method")?;
        return Some(CallParts {
            recv: n.field("receiver"),
            name: m.text(),
            args,
        });
    }
    if kind == "call" && lang == "elixir" {
        let target = n.field("target");
        let list = named(Some(n)).into_iter().find(|c| c.kind() == "arguments");
        if let Some(t) = target.filter(|t| t.kind() == "identifier") {
            return Some(CallParts {
                recv: None,
                name: t.text(),
                args: list,
            });
        }
        let right = target
            .filter(|t| t.kind() == "dot")
            .and_then(|t| t.field("right"))?;
        return Some(CallParts {
            recv: target.and_then(|t| t.field("left")),
            name: right.text(),
            args: list,
        });
    }
    match kind {
        "call" | "call_expression" | "invocation_expression" | "function_call_expression" => {
            let f = n.field("function")?;
            if let Some((of, name)) = member_parts(lang, f) {
                return Some(CallParts {
                    recv: Some(of),
                    name,
                    args,
                });
            }
            if matches!(
                f.kind(),
                "identifier" | "name" | "qualified_name" | "field_identifier"
            ) {
                let text = f.text();
                return Some(CallParts {
                    recv: None,
                    name: text.rsplit('\\').next().unwrap_or_default().to_string(),
                    args,
                });
            }
            None
        }
        "method_invocation" => n.field("name").map(|name| CallParts {
            recv: n.field("object"),
            name: name.text(),
            args,
        }),
        "member_call_expression" => n.field("name").map(|name| CallParts {
            recv: n.field("object"),
            name: name.text(),
            args,
        }),
        "scoped_call_expression" => n.field("name").map(|name| CallParts {
            recv: n.field("scope"),
            name: name.text(),
            args,
        }),
        _ => None,
    }
}

/// Object node and member name of a member access, per grammar.
fn member_parts<'t>(lang: &str, n: Node<'t>) -> Option<(Node<'t>, String)> {
    let (of, name) = match n.kind() {
        "attribute" => (n.field("object"), n.field("attribute")),
        "selector_expression" => (n.field("operand"), n.field("field")),
        "field_access" => (n.field("object"), n.field("field")),
        "member_access_expression" => (
            n.field(if lang == "php" {
                "object"
            } else {
                "expression"
            }),
            n.field("name"),
        ),
        "field_expression" => (
            n.field(if lang == "rust" || lang == "scala" {
                "value"
            } else {
                "argument"
            }),
            n.field("field"),
        ),
        "navigation_expression" if lang == "kotlin" => {
            let kids = named(Some(n));
            let name = kids
                .last()
                .filter(|c| kids.len() > 1 && c.kind() == "identifier");
            (kids.first().copied(), name.copied())
        }
        "navigation_expression" => {
            let kids = named(Some(n));
            let of = n.field("target").or_else(|| kids.first().copied());
            let suffix = n.field("suffix").or_else(|| kids.last().copied());
            let name = suffix
                .filter(|s| s.kind() == "navigation_suffix")
                .and_then(|s| {
                    named(Some(s))
                        .into_iter()
                        .find(|c| c.kind() == "simple_identifier")
                });
            (of, name)
        }
        "dot_index_expression" => (n.field("table"), n.field("field")),
        "method_index_expression" => (n.field("table"), n.field("method")),
        "dot" => {
            if lang != "elixir" {
                return None;
            }
            (n.field("left"), n.field("right"))
        }
        "scoped_identifier" => (n.field("path"), n.field("name")),
        "qualified_identifier" | "scope_resolution" => (n.field("scope"), n.field("name")),
        _ => return None,
    };
    Some((of?, name?.text()))
}

/// One operand per argument of a call. Java ones are typed for overload selection: a literal is a value of its type
/// (Expr::Typed; "null" for null), an operator its operands (Expr::Op), anything else the expression; other languages
/// keep only the count.
pub fn operands(lang: &str, args: Option<Node>, self_names: &[&str]) -> Vec<Option<Expr>> {
    let list = named(args);
    if lang != "java" {
        return vec![None; list.len()];
    }
    list.into_iter()
        .map(|a| java_operand(a, self_names))
        .collect()
}

fn java_operand(n: Node, self_names: &[&str]) -> Option<Expr> {
    let text = n.text();
    let ty = match n.kind() {
        "decimal_integer_literal"
        | "hex_integer_literal"
        | "octal_integer_literal"
        | "binary_integer_literal" => {
            if text.ends_with(['l', 'L']) {
                "long"
            } else {
                "int"
            }
        }
        "decimal_floating_point_literal" | "hex_floating_point_literal" => {
            if text.ends_with(['f', 'F']) {
                "float"
            } else {
                "double"
            }
        }
        "true" | "false" => "boolean",
        "character_literal" => "char",
        "string_literal" => "String",
        "null_literal" => "null",
        "parenthesized_expression" => return java_operand(*named(Some(n)).first()?, self_names),
        "binary_expression" | "unary_expression" => {
            let of = if n.kind() == "unary_expression" {
                vec![n.field("operand")]
            } else {
                vec![n.field("left"), n.field("right")]
            };
            return Some(Expr::Op {
                op: n.field("operator")?.text(),
                of: of
                    .into_iter()
                    .map(|o| o.and_then(|o| java_operand(o, self_names)))
                    .collect(),
                pos: n.start(),
            });
        }
        _ => return expr_of("java", Some(n), self_names),
    };
    Some(Expr::Typed {
        ty: TypeRef {
            name: ty.into(),
            qualifier: None,
            args: Vec::new(),
        },
        pos: n.start(),
    })
}

pub fn expr_of(lang: &str, n: Option<Node>, self_names: &[&str]) -> Option<Expr> {
    let n = n?;
    let pos = n.start();
    if pass_through(n.kind()) {
        return expr_of(
            lang,
            n.field("value").or_else(|| named(Some(n)).last().copied()),
            self_names,
        );
    }
    match n.kind() {
        "this" | "self" | "this_expression" | "self_expression" => return Some(Expr::This { pos }),
        "super" | "base" | "super_expression" => return Some(Expr::Super { pos }),
        "simple_identifier" | "alias" => {
            let t = n.text();
            return Some(if self_names.contains(&t.as_str()) {
                Expr::This { pos }
            } else {
                Expr::Name { name: t, pos }
            });
        }
        "atom" => {
            return Some(Expr::Name {
                name: n.text(),
                pos,
            });
        }
        "instance_expression" => {
            let inner = named(Some(n)).first().copied();
            let t = type_ref(if inner.is_some_and(|i| i.kind() == "call_expression") {
                inner.and_then(|i| i.field("function"))
            } else {
                inner
            });
            return t.map(|ty| Expr::New { ty, pos });
        }
        "relative_scope" => {
            return Some(if n.text() == "parent" {
                Expr::Super { pos }
            } else {
                Expr::This { pos }
            });
        }
        "identifier"
        | "constant"
        | "variable_name"
        | "type_identifier"
        | "namespace_identifier"
        | "package_identifier"
        | "name" => {
            let t = n.text();
            if self_names.contains(&t.as_str()) {
                return Some(Expr::This { pos });
            }
            if t == "super" || t == "parent" {
                return Some(Expr::Super { pos });
            }
            return Some(Expr::Name { name: t, pos });
        }
        "instance_variable" => {
            return Some(Expr::Field {
                of: Box::new(Expr::This { pos }),
                name: n.text(),
                pos,
            });
        }
        "object_creation_expression" | "new_expression" => {
            let t = type_ref(n.field("type").or_else(|| {
                named(Some(n)).into_iter().find(|c| {
                    matches!(
                        c.kind(),
                        "name"
                            | "qualified_name"
                            | "type_identifier"
                            | "identifier"
                            | "generic_type"
                            | "scoped_type_identifier"
                    )
                })
            }));
            return t.map(|ty| Expr::New { ty, pos });
        }
        "composite_literal" | "struct_expression" => {
            return type_ref(n.field("type").or_else(|| n.field("name")))
                .map(|ty| Expr::New { ty, pos });
        }
        "unary_expression" => {
            return if n.children().iter().any(|c| c.kind() == "&") {
                expr_of(lang, n.field("operand"), self_names)
            } else {
                None
            };
        }
        "cast_expression" | "type_assertion_expression" => {
            return type_ref(n.field("type")).map(|ty| Expr::Typed { ty, pos });
        }
        _ => {}
    }
    if let Some((of, name)) = member_parts(lang, n) {
        let of = expr_of(lang, Some(of), self_names)?;
        return Some(Expr::Field {
            of: Box::new(of),
            name,
            pos,
        });
    }
    let call = call_parts(lang, n)?;
    if lang == "python" && call.recv.is_none() && call.name == "super" {
        return Some(Expr::Super { pos });
    }
    if lang == "go" && call.recv.is_none() && call.name == "new" {
        return type_ref(named(call.args).first().copied()).map(|ty| Expr::New { ty, pos });
    }
    let recv = match call.recv {
        Some(r) => Some(Box::new(expr_of(lang, Some(r), self_names)?)),
        None => None,
    };
    Some(Expr::Call {
        recv,
        name: call.name,
        pos,
        args: operands(lang, call.args, self_names),
    })
}

// ------------------------------------------------------------------ declarations

fn return_field(lang: &str) -> Option<&'static str> {
    Some(match lang {
        "python" => "return_type",
        "go" => "result",
        "java" => "type",
        "csharp" => "returns",
        "rust" => "return_type",
        "php" => "return_type",
        "cpp" | "c" => "type",
        "scala" => "return_type",
        _ => return None,
    })
}

fn returns_of(lang: &str, node: Node) -> Option<TypeRef> {
    if lang == "kotlin" {
        let kids = named(Some(node));
        let a = kids
            .iter()
            .rposition(|c| c.kind() == "function_value_parameters")?;
        return type_ref(
            kids[a + 1..]
                .iter()
                .find(|c| is_type_node(c.kind()))
                .copied(),
        );
    }
    if lang == "swift" {
        let kids = named(Some(node));
        let a = kids
            .iter()
            .rposition(|c| c.kind() == "function_value_parameters" || c.kind() == "parameter")
            .map_or(-1, |i| i as i64);
        let b = kids
            .iter()
            .position(|c| c.kind() == "simple_identifier")
            .map_or(-1, |i| i as i64);
        let last = a.max(b);
        if last < 0 {
            return None;
        }
        return type_ref(
            kids[(last as usize + 1)..]
                .iter()
                .find(|c| is_type_node(c.kind()))
                .copied(),
        );
    }
    if lang == "dart" {
        let sig = node.field("signature").unwrap_or(node);
        let sig = if sig.kind() == "method_signature" {
            named(Some(sig)).first().copied()
        } else if sig.kind() == "declaration" {
            named(Some(sig))
                .into_iter()
                .find(|c| c.kind() == "function_signature")
        } else {
            Some(sig)
        };
        return type_ref(sig.and_then(|s| s.field("return_type")));
    }
    let f = return_field(lang)?;
    let r = node.field(f);
    if let Some(r) = r.filter(|r| r.kind() == "parameter_list") {
        return type_ref(field(named(Some(r)).first().copied(), "type"));
    }
    type_ref(r)
}

fn results_of(lang: &str, node: Node) -> Vec<Option<TypeRef>> {
    let list = go_results(node).filter(|_| lang == "go");
    let mut out = Vec::new();
    for r in named(list) {
        let ty = type_ref(r.field("type"));
        out.extend(vec![ty; r.fields("name").len().max(1)]);
    }
    out
}

fn parameters_of<'t>(lang: &str, node: Node<'t>) -> Option<Node<'t>> {
    match lang {
        "kotlin" => {
            return named(Some(node))
                .into_iter()
                .find(|c| c.kind() == "function_value_parameters");
        }
        "swift" => return Some(node),
        "dart" => {
            return node
                .descendants_of_type(&["formal_parameter_list"])
                .first()
                .copied();
        }
        "lua" => {
            return if node.kind() == "assignment_statement" {
                field(
                    node.descendants_of_type(&["function_definition"])
                        .first()
                        .copied(),
                    "parameters",
                )
            } else {
                node.field("parameters")
            };
        }
        "elixir" => {
            let mut head = named(
                named(Some(node))
                    .into_iter()
                    .find(|c| c.kind() == "arguments"),
            )
            .first()
            .copied();
            if head.is_some_and(|h| h.kind() == "binary_operator") {
                head = field(head, "left");
            }
            return head
                .filter(|h| h.kind() == "call")
                .and_then(|h| named(Some(h)).into_iter().find(|c| c.kind() == "arguments"));
        }
        _ => {}
    }
    if lang == "cpp" || lang == "c" {
        let mut d = node.field("declarator");
        while let Some(x) = d {
            if x.kind() == "function_declarator" {
                break;
            }
            d = x
                .field("declarator")
                .or_else(|| named(Some(x)).first().copied());
        }
        return field(d, "parameters");
    }
    node.field("parameters")
}

/// The identifier a C/C++ declarator declares, through pointer, reference and init declarators.
/// Type variables in scope at a Java declaration: its own and those of the classes around it.
fn java_type_variables(n: Node) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = Some(n);
    while let Some(x) = at {
        for p in named(x.field("type_parameters")) {
            if let Some(id) = named(Some(p))
                .into_iter()
                .find(|c| c.kind() == "type_identifier")
            {
                out.push(id.text());
            }
        }
        at = x.parent();
    }
    out
}

fn declarator_name(n: Option<Node>) -> Option<Node> {
    let mut d = n;
    while let Some(x) = d {
        if matches!(x.kind(), "identifier" | "field_identifier") {
            break;
        }
        d = x.field("declarator").or_else(|| {
            named(Some(x))
                .into_iter()
                .find(|c| c.kind().contains("declarator") || c.kind().contains("identifier"))
        });
    }
    d
}

fn class_info(lang: &str, node: Node) -> ClassInfo {
    let mut bases = Vec::new();
    let mut iface = false;
    let mut add = |n: Option<Node>| {
        if let Some(t) = type_ref(n) {
            bases.push(t);
        }
    };
    let kids = || named(Some(node));
    match lang {
        "python" => {
            for b in named(node.field("superclasses")) {
                if b.kind() == "keyword_argument" {
                    continue;
                }
                add(Some(b));
                if type_ref(Some(b)).is_some_and(|t| t.name == "Protocol") {
                    iface = true;
                }
            }
        }
        "java" => {
            iface = node.kind() == "interface_declaration";
            add(node.field("superclass"));
            for list in [
                node.field("interfaces"),
                kids()
                    .into_iter()
                    .find(|c| c.kind() == "extends_interfaces"),
            ] {
                for t in named(named(list).into_iter().find(|c| c.kind() == "type_list")) {
                    add(Some(t));
                }
            }
        }
        "csharp" => {
            iface = node.kind() == "interface_declaration";
            for b in named(kids().into_iter().find(|c| c.kind() == "base_list")) {
                add(Some(b));
            }
        }
        "go" => {
            let spec = kids().into_iter().find(|c| c.kind() == "type_spec");
            if let Some(t) = field(spec, "type").filter(|t| t.kind() == "interface_type") {
                iface = true;
                for e in named(Some(t)) {
                    if e.kind() == "type_elem" {
                        add(Some(e));
                    }
                }
            }
        }
        "rust" => iface = node.kind() == "trait_item",
        "php" => {
            iface = node.kind() == "interface_declaration";
            for clause in kids()
                .into_iter()
                .filter(|c| c.kind() == "base_clause" || c.kind() == "class_interface_clause")
            {
                for b in named(Some(clause)) {
                    add(Some(b));
                }
            }
        }
        "ruby" => add(node.field("superclass")),
        "cpp" | "c" => {
            for b in named(kids().into_iter().find(|c| c.kind() == "base_class_clause")) {
                if b.kind() != "access_specifier" {
                    add(Some(b));
                }
            }
        }
        "kotlin" => {
            iface = node.children().iter().any(|c| c.kind() == "interface");
            for d in named(
                kids()
                    .into_iter()
                    .find(|c| c.kind() == "delegation_specifiers"),
            )
            .into_iter()
            .filter(|c| c.kind() == "delegation_specifier")
            {
                let inv = named(Some(d)).first().copied();
                add(
                    if inv.is_some_and(|i| i.kind() == "constructor_invocation") {
                        named(inv).first().copied()
                    } else {
                        inv
                    },
                );
            }
        }
        "swift" => {
            iface = node.kind() == "protocol_declaration";
            for s in kids()
                .into_iter()
                .filter(|c| c.kind() == "inheritance_specifier")
            {
                add(s.field("inherits_from"));
            }
        }
        "scala" => {
            iface = node.kind() == "trait_definition";
            if let Some(ext) = node.field("extend") {
                for t in ext.fields("type") {
                    add(Some(t));
                }
            }
        }
        "dart" => {
            iface = node.children().iter().any(|c| c.kind() == "abstract");
            let sup = node.field("superclass");
            add(sup.and_then(|s| s.field("type")));
            for m in named(named(sup).into_iter().find(|c| c.kind() == "mixins")) {
                add(Some(m));
            }
            for t in named(Some(node)).into_iter().filter(|c| c.kind() == "type") {
                add(Some(t));
            }
            for i in named(node.field("interfaces")) {
                add(Some(i));
            }
        }
        _ => {}
    }
    ClassInfo {
        bases,
        iface,
        fields: IndexMap::new(),
    }
}

fn is_abstract<D: DefView>(lang: &str, node: Node, def: &D, owner_iface: bool) -> bool {
    if node.kind() == "function_signature_item" || node.kind() == "method_elem" {
        return true;
    }
    match lang {
        "python" => def
            .decorator_names()
            .iter()
            .any(|d| re!(r"(^|\.)abstractmethod$").test(d)),
        "java" | "csharp" | "php" => {
            def.kind() == "method" && (node.field("body").is_none() || owner_iface)
        }
        "kotlin" => {
            def.kind() == "method"
                && (!named(Some(node))
                    .iter()
                    .any(|c| c.kind() == "function_body")
                    || owner_iface)
        }
        "swift" => node.kind() == "protocol_function_declaration",
        "scala" => node.kind() == "function_declaration",
        "dart" => def.kind() == "method" && node.kind() == "declaration",
        _ => false,
    }
}

struct Analyzer<'a, D: DefView> {
    lang: &'a str,
    root_end: usize,
    defs: &'a mut [D],
    class_by_qualified: HashMap<String, usize>,
    self_names: &'a [&'a str],
    locals: Vec<Local>,
    local_types: Vec<LocalType>,
    trait_impls: Vec<TraitImpl>,
}

impl<D: DefView> Analyzer<'_, D> {
    fn innermost(&self, pos: usize, pred: impl Fn(&D) -> bool) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (i, d) in self.defs.iter().enumerate() {
            if d.start() <= pos
                && pos < d.end()
                && pred(d)
                && best.is_none_or(|b| {
                    d.end() - d.start() <= self.defs[b].end() - self.defs[b].start()
                })
            {
                best = Some(i);
            }
        }
        best
    }

    fn owner_class(&self, pos: usize) -> Option<usize> {
        let d = self.innermost(pos, |x| x.kind() == "class" || x.kind() == "method")?;
        if self.defs[d].kind() == "class" {
            return Some(d);
        }
        self.defs[d]
            .owner()
            .and_then(|o| self.class_by_qualified.get(o).copied())
    }

    fn scope_end(&self, n: Node) -> usize {
        if self.lang == "go" {
            return go_block(n).map_or(self.root_end, |b| b.end());
        }
        if function_scoped(self.lang) {
            return self
                .innermost(n.start(), |d| {
                    d.kind() == "function" || d.kind() == "method"
                })
                .map_or(self.root_end, |d| self.defs[d].end());
        }
        let mut a = n.parent();
        while let Some(p) = a {
            if is_block(p.kind()) {
                return p.end();
            }
            a = p.parent();
        }
        self.root_end
    }

    fn local(
        &mut self,
        name: String,
        pos: usize,
        start: usize,
        end: usize,
        ty: Option<TypeRef>,
        init: Option<Expr>,
        global: bool,
    ) {
        self.locals.push(Local {
            name,
            pos,
            start,
            end,
            ty,
            init,
            global,
            held: Held::Unknown,
            part: None,
            loose: false,
            again: None,
        });
    }

    /// Records what the binding just declared holds.
    fn holds(&mut self, held: Held) {
        if let Some(l) = self.locals.last_mut() {
            l.held = held;
        }
    }

    /// Records which result of a Go call the binding just declared is.
    fn is_part(&mut self, k: usize, values: &[Node]) {
        if let [call] = values
            && k > 0
            && let Some(call @ Expr::Call { .. }) = self.expr(Some(*call))
            && let Some(l) = self.locals.last_mut()
        {
            l.part = Some((call, k));
        }
    }

    /// Declares the named results of a Go function.
    fn go_named_results(&mut self, n: Node, end: usize) {
        let first = self.locals.len();
        self.params(n, go_results(n), None, end);
        for l in &mut self.locals[first..] {
            l.loose = true;
        }
    }

    /// Whether the block of a Go short declaration declares name before it. The declaration then only assigns value to
    /// that variable, which keeps its type.
    fn go_reuses(&mut self, n: Node, name: &str, value: Option<Node>) -> bool {
        let Some(block) = go_block(n) else {
            return false;
        };
        let declared =
            |l: &&Local| l.end == block.end() && l.start >= block.start() && l.name == name;
        if !self.locals.iter().any(|l| declared(&l)) {
            return false;
        }
        self.go_assigns(name, n.start(), value);
        let again = self.expr(value);
        let last = self.locals.iter().filter(declared).max_by_key(|l| l.start);
        if let Some(mut l) = last.cloned() {
            l.start = n.end();
            l.loose = true;
            l.again = again;
            self.locals.push(l);
        }
        true
    }

    /// Records that the Go variable a statement at pos assigns to holds value.
    fn go_assigns(&mut self, name: &str, pos: usize, value: Option<Node>) {
        if held_by(self.lang, value) == Held::Closure {
            return;
        }
        let end = self
            .locals
            .iter()
            .filter(|l| l.name == name && l.start <= pos && pos < l.end)
            .max_by_key(|l| l.start)
            .map(|l| l.end);
        for l in &mut self.locals {
            if l.name == name && Some(l.end) == end {
                l.held = Held::Unknown;
            }
        }
    }

    fn field(
        &mut self,
        owner: Option<usize>,
        name: String,
        ty: Option<TypeRef>,
        init: Option<Expr>,
    ) {
        let Some(owner) = owner else { return };
        let Some(cls) = self.defs[owner].scope_mut().cls.as_mut() else {
            return;
        };
        let typed = ty.is_some();
        let slot = Slot { ty, init };
        match cls.fields.get_mut(&name) {
            None => {
                cls.fields.insert(name, vec![slot]);
            }
            Some(slots) if typed => slots.insert(0, slot),
            Some(slots) => slots.push(slot),
        }
    }

    fn params(
        &mut self,
        fn_node: Node,
        list: Option<Node>,
        owner: Option<usize>,
        end: usize,
    ) -> (Vec<Option<TypeRef>>, bool) {
        let lang = self.lang;
        let self_names = self.self_names;
        let mut types: Vec<Option<TypeRef>> = Vec::new();
        let mut variadic = false;
        let generic = if lang == "java" {
            java_type_variables(fn_node)
        } else {
            Vec::new()
        };
        // the element type of a Java varargs parameter: what each of its arguments is checked against
        let mut element: Option<TypeRef> = None;
        let start = fn_node.start();
        let mut items = named(list);
        if lang == "dart" {
            items = items
                .into_iter()
                .flat_map(|p| {
                    if p.kind() == "optional_formal_parameters" {
                        named(Some(p))
                    } else {
                        vec![p]
                    }
                })
                .collect();
        }
        for p in items {
            if parameter_nodes(lang) && p.kind() != "parameter" {
                continue;
            }
            let name: Option<Node>;
            let mut ty: Option<TypeRef> = None;
            let mut init: Option<Expr> = None;
            match p.kind() {
                "identifier" => name = Some(p),
                "typed_parameter" => {
                    name = named(Some(p))
                        .into_iter()
                        .find(|x| x.kind() == "identifier");
                    ty = type_ref(p.field("type"));
                }
                "default_parameter" | "optional_parameter" | "keyword_parameter" => {
                    name = p.field("name");
                    init = expr_of(lang, p.field("value"), self_names);
                }
                "typed_default_parameter" => {
                    name = p.field("name");
                    ty = type_ref(p.field("type"));
                }
                "parameter_declaration" => {
                    if lang == "go" {
                        let t = type_ref(p.field("type"));
                        for nm in p.fields("name") {
                            self.local(nm.text(), nm.start(), start, end, t.clone(), None, false);
                            types.push(t.clone());
                        }
                        continue;
                    }
                    name = declarator_name(p.field("declarator"));
                    ty = type_ref(p.field("type"));
                }
                "optional_parameter_declaration" => {
                    name = declarator_name(p.field("declarator"));
                    ty = type_ref(p.field("type"));
                }
                "formal_parameter"
                | "parameter"
                | "simple_parameter"
                | "catch_formal_parameter" => {
                    if lang == "dart" {
                        name = p
                            .field("name")
                            .or_else(|| p.descendants_of_type(&["identifier"]).first().copied());
                        ty = type_ref(named(Some(p)).into_iter().find(|c| c.kind() == "type"));
                    } else if lang == "kotlin" || lang == "swift" {
                        name = p.field("name").or_else(|| {
                            named(Some(p)).into_iter().find(|c| {
                                c.kind() == "simple_identifier" || c.kind() == "identifier"
                            })
                        });
                        ty = type_ref(
                            named(Some(p))
                                .into_iter()
                                .find(|c| is_type_node(c.kind()) || c.kind() == "type_identifier"),
                        );
                    } else {
                        name = p.field("name").or_else(|| p.field("pattern"));
                        ty = type_ref(p.field("type"));
                    }
                }
                "property_promotion_parameter" => {
                    name = p.field("name");
                    ty = type_ref(p.field("type"));
                    if let Some(nm) = name {
                        let t = re!(r"^\$").replace_first(&nm.text(), "");
                        self.field(owner, t, ty.clone(), None);
                    }
                }
                "self_parameter" => continue,
                "receiver_parameter" if lang == "java" => continue,
                // String... rest: its element type, taken by each argument from its position on
                "spread_parameter" if lang == "java" => {
                    variadic = true;
                    let kids = named(Some(p));
                    element = type_ref(
                        kids.iter()
                            .find(|c| {
                                !matches!(
                                    c.kind(),
                                    "modifiers" | "annotation" | "marker_annotation"
                                ) && c.kind() != "variable_declarator"
                            })
                            .copied(),
                    );
                    name = kids
                        .iter()
                        .find(|c| c.kind() == "variable_declarator")
                        .and_then(|d| d.field("name"));
                }
                _ => name = p.descendants_of_type(&["identifier"]).first().copied(),
            }
            let declared = if variadic { element.take() } else { ty.clone() };
            // a type variable stands for a type the declaration does not name
            types.push(declared.filter(|t| t.qualifier.is_some() || !generic.contains(&t.name)));
            if let Some(nm) = name
                && (nm.kind().contains("identifier") || nm.kind().contains("variable_name"))
            {
                self.local(nm.text(), nm.start(), start, end, ty, init, false);
            }
        }
        if lang == "python"
            && owner.is_some()
            && !types.is_empty()
            && let Some(first) = named(list).first()
            && first.kind() == "identifier"
            && self_names.contains(&first.text().as_str())
        {
            types.remove(0);
        }
        (types, variadic)
    }

    fn is_self(&self, n: Option<Node>) -> bool {
        n.is_some_and(|n| {
            n.kind() == "this" || n.kind() == "self" || self.self_names.contains(&n.text().as_str())
        })
    }

    /// A binding at module or package level is visible in every function of the file, including earlier ones.
    fn declare(
        &mut self,
        name_node: Option<Node>,
        at: Node,
        ty: Option<TypeRef>,
        init: Option<Expr>,
    ) {
        let Some(nm) = name_node else { return };
        let global = self
            .innermost(at.start(), |d| d.kind() != "class")
            .is_none();
        let (start, end) = if global {
            (0, self.root_end)
        } else {
            (at.end(), self.scope_end(at))
        };
        self.local(nm.text(), at.start(), start, end, ty, init, global);
    }

    fn in_class_body(&self, pos: usize) -> bool {
        self.innermost(pos, |_| true)
            .is_some_and(|d| self.defs[d].kind() == "class")
    }

    /// A declaration directly in a class body is a field of the class; elsewhere a local or module-level binding.
    fn member(
        &mut self,
        at: Node,
        name_node: Option<Node>,
        ty: Option<TypeRef>,
        init: Option<Expr>,
    ) {
        let Some(nm) = name_node else { return };
        if self.in_class_body(at.start()) {
            let owner = self.owner_class(at.start());
            self.field(owner, nm.text(), ty, init);
        } else {
            self.declare(Some(nm), at, ty, init);
        }
    }

    /// Bindings of a loop or pattern: shadow outer names with an unknown type.
    fn shadow(&mut self, pattern: Option<Node>, at: Node, start: usize, end: Option<usize>) {
        let Some(pattern) = pattern else { return };
        let end = end.unwrap_or_else(|| self.scope_end(at));
        let ids = if is_ident(pattern.kind()) {
            vec![pattern]
        } else {
            pattern.descendants_of_type(&[if self.lang == "php" {
                "variable_name"
            } else {
                "identifier"
            }])
        };
        for id in ids {
            self.local(id.text(), at.start(), start, end, None, None, false);
        }
    }

    fn returned(&mut self, n: Node) {
        let f = self.innermost(n.start(), |d| {
            d.kind() == "function" || d.kind() == "method"
        });
        let mut v = n
            .field("result")
            .or_else(|| named(Some(n)).first().copied());
        if v.is_some_and(|v| v.kind() == "expression_list") {
            v = named(v).first().copied();
        }
        let e = expr_of(self.lang, v, self.self_names);
        if let (Some(f), Some(e)) = (f, e) {
            self.defs[f].scope_mut().return_exprs.push(e);
        }
    }

    fn expr(&self, n: Option<Node>) -> Option<Expr> {
        expr_of(self.lang, n, self.self_names)
    }

    /// Python, Ruby and PHP declare by assignment: a class-body assignment is a field, one through self is a field of the owner.
    fn assign(&mut self, left: Option<Node>, right: Option<Node>, ty: Option<TypeRef>, stmt: Node) {
        let Some(left) = left else { return };
        let in_class_body = self.in_class_body(stmt.start());
        if is_ident(left.kind()) {
            if in_class_body {
                let owner = self.owner_class(stmt.start());
                let init = self.expr(right);
                self.field(owner, re!(r"^\$").replace_first(&left.text(), ""), ty, init);
            } else {
                let init = self.expr(right);
                self.declare(Some(left), stmt, ty, init);
                self.holds(held_by(self.lang, right));
            }
            return;
        }
        if left.kind() == "instance_variable" {
            let owner = self.owner_class(stmt.start());
            let init = self.expr(right);
            self.field(owner, left.text(), ty, init);
            return;
        }
        let m = match left.kind() {
            "attribute" => Some((left.field("object"), left.field("attribute"))),
            "member_access_expression" => Some((left.field("object"), left.field("name"))),
            _ => None,
        };
        if let Some((of, Some(name))) = m
            && self.is_self(of)
        {
            let owner = self.owner_class(stmt.start());
            let init = self.expr(right);
            self.field(owner, name.text(), ty, init);
            return;
        }
        let lt = left.kind();
        if lt.contains("pattern_list")
            || lt.contains("tuple_pattern")
            || lt.contains("list_pattern")
        {
            let targets = named(Some(left));
            let values = match right {
                Some(r) if r.kind().contains("expression_list") || r.kind().contains("tuple") => {
                    named(Some(r))
                }
                _ => Vec::new(),
            };
            for (k, t) in targets.iter().enumerate() {
                if is_ident(t.kind()) {
                    let init = if values.len() == targets.len() {
                        self.expr(values.get(k).copied())
                    } else {
                        None
                    };
                    self.declare(Some(*t), stmt, None, init);
                } else {
                    self.shadow(Some(*t), stmt, stmt.end(), None);
                }
            }
        }
    }

    fn visit<'t>(&mut self, n: Node<'t>) {
        fn named_of(x: Node<'_>) -> Vec<Node<'_>> {
            named(Some(x))
        }
        let lang = self.lang;
        match n.kind() {
            "assignment" => {
                if lang == "python" || lang == "ruby" {
                    let ty = if lang == "python" {
                        type_ref(n.field("type"))
                    } else {
                        None
                    };
                    self.assign(n.field("left"), n.field("right"), ty, n);
                }
            }
            "assignment_expression" => {
                if lang == "php" {
                    self.assign(n.field("left"), n.field("right"), None, n);
                }
            }
            "named_expression" => {
                let init = self.expr(n.field("value"));
                self.declare(n.field("name"), n, None, init);
            }
            "with_item" => {
                if let Some(v) = n.field("value").filter(|v| v.kind() == "as_pattern") {
                    let holder = v.field("alias").or_else(|| {
                        named_of(v)
                            .into_iter()
                            .find(|c| c.kind() == "as_pattern_target")
                    });
                    if let Some(target) =
                        named(holder).into_iter().find(|c| c.kind() == "identifier")
                    {
                        let end = self.scope_end(n);
                        let init = self.expr(named_of(v).first().copied());
                        self.local(target.text(), n.start(), n.end(), end, None, init, false);
                    }
                }
            }
            "for_statement" | "for_in_clause" => {
                if lang == "python" {
                    self.shadow(n.field("left"), n, n.start(), None);
                }
            }
            "func_literal" if lang == "go" => {
                self.params(n, n.field("parameters"), None, n.end());
                self.go_named_results(n, n.end());
            }
            "type_spec" | "type_alias" if lang == "go" && go_in_function(n) => {
                if let (Some(name), Some(block)) = (n.field("name"), go_block(n)) {
                    self.local_types.push(LocalType {
                        name: name.text(),
                        start: go_type_start(n),
                        end: block.end(),
                    });
                }
            }
            "type_parameter_declaration" if lang == "go" => {
                if let Some(of) = n.parent().and_then(|list| list.parent()) {
                    let start = match of.kind() {
                        "type_spec" | "type_alias" => go_type_start(of),
                        _ => of.start(),
                    };
                    for name in n.fields("name") {
                        self.local_types.push(LocalType {
                            name: name.text(),
                            start,
                            end: of.end(),
                        });
                    }
                }
            }
            // the receiver of a method names the type parameters of its type
            "method_declaration" if lang == "go" => {
                let args = n
                    .field("receiver")
                    .map(|r| r.descendants_of_type(&["type_arguments"]))
                    .unwrap_or_default();
                for name in args
                    .iter()
                    .flat_map(|a| a.descendants_of_type(&["type_identifier"]))
                {
                    self.local_types.push(LocalType {
                        name: name.text(),
                        start: n.start(),
                        end: n.end(),
                    });
                }
            }
            // each case of a type switch declares the variable anew
            "type_case" | "default_case" => {
                self.shadow(field(n.parent(), "alias"), n, n.start(), Some(n.end()));
            }
            "receive_statement" => {
                let end = n.parent().map_or(n.end(), |p| p.end());
                self.shadow(n.field("left"), n, n.end(), Some(end));
            }
            "assignment_statement" => {
                if lang == "go" {
                    let values = named(n.field("right"));
                    for (k, l) in named(n.field("left")).iter().enumerate() {
                        self.go_assigns(&l.text(), l.start(), values.get(k).copied());
                    }
                }
                if lang == "lua" {
                    let list = named_of(n)
                        .into_iter()
                        .find(|c| c.kind() == "variable_list");
                    let exprs = named_of(n)
                        .into_iter()
                        .find(|c| c.kind() == "expression_list");
                    let names = list.map(|l| l.fields("name")).unwrap_or_default();
                    let values = exprs.map(|e| e.fields("value")).unwrap_or_default();
                    for (k, nm) in names.iter().enumerate() {
                        let v = values.get(k).copied();
                        if nm.kind() != "identifier"
                            || v.is_some_and(|v| {
                                v.kind() == "function_call"
                                    && v.field("name").map(|f| f.text()).as_deref()
                                        == Some("require")
                            })
                        {
                            continue;
                        }
                        let stmt = match n.parent() {
                            Some(p) if p.kind() == "variable_declaration" => p,
                            _ => n,
                        };
                        let table = v.is_some_and(|v| v.kind() == "table_constructor")
                            && stmt.parent().is_some_and(|p| p.kind() == "chunk");
                        let init = if table { None } else { self.expr(v) };
                        self.declare(
                            Some(*nm),
                            stmt,
                            if table {
                                Some(TypeRef {
                                    name: nm.text(),
                                    qualifier: None,
                                    args: Vec::new(),
                                })
                            } else {
                                None
                            },
                            init,
                        );
                    }
                }
            }
            "return_statement" | "return_expression" | "control_transfer_statement" => {
                self.returned(n)
            }
            "jump_expression" => {
                if n.children().first().is_some_and(|c| c.kind() == "return") {
                    self.returned(n);
                }
            }
            "property_declaration" => {
                if lang == "kotlin" {
                    let v = named_of(n)
                        .into_iter()
                        .find(|c| c.kind() == "variable_declaration");
                    let nm = named(v).into_iter().find(|c| c.kind() == "identifier");
                    let t = type_ref(named(v).into_iter().find(|c| is_type_node(c.kind())));
                    let init = named_of(n).into_iter().find(|c| {
                        !matches!(
                            c.kind(),
                            "modifiers"
                                | "binding_pattern_kind"
                                | "variable_declaration"
                                | "multi_variable_declaration"
                                | "property_delegate"
                                | "getter"
                                | "setter"
                        )
                    });
                    let init = if t.is_none() { self.expr(init) } else { None };
                    self.member(n, nm, t, init);
                } else if lang == "swift" {
                    let nm = named(n.field("name"))
                        .into_iter()
                        .find(|c| c.kind() == "simple_identifier");
                    let t = type_ref(
                        named_of(n)
                            .into_iter()
                            .find(|c| c.kind() == "type_annotation"),
                    );
                    let init = if t.is_none() {
                        self.expr(n.field("value"))
                    } else {
                        None
                    };
                    self.member(n, nm, t, init);
                } else if lang == "php" {
                    let t = type_ref(n.field("type"));
                    for el in named_of(n)
                        .into_iter()
                        .filter(|c| c.kind() == "property_element")
                    {
                        if let Some(v) = el.field("name").or_else(|| named_of(el).first().copied())
                        {
                            let owner = self.owner_class(n.start());
                            self.field(
                                owner,
                                re!(r"^\$").replace_first(&v.text(), ""),
                                t.clone(),
                                None,
                            );
                        }
                    }
                } else if lang == "csharp"
                    && let Some(nm) = n.field("name")
                {
                    let owner = self.owner_class(n.start());
                    self.field(owner, nm.text(), type_ref(n.field("type")), None);
                }
            }
            "class_parameter" => {
                let nm = n.field("name").or_else(|| {
                    named_of(n)
                        .into_iter()
                        .find(|c| c.kind() == "identifier" || c.kind() == "simple_identifier")
                });
                let declared = lang == "scala"
                    || n.children()
                        .iter()
                        .any(|c| c.kind() == "val" || c.kind() == "var");
                if let (Some(nm), true) = (nm, declared) {
                    let owner = self.owner_class(n.start());
                    let t = type_ref(
                        n.field("type")
                            .or_else(|| named_of(n).into_iter().find(|c| is_type_node(c.kind()))),
                    );
                    self.field(owner, nm.text(), t, None);
                }
            }
            "val_definition" | "var_definition" => {
                let pat = n.field("pattern");
                let t = type_ref(n.field("type"));
                if pat.is_some_and(|p| p.kind() == "identifier") {
                    let init = if t.is_none() {
                        self.expr(n.field("value"))
                    } else {
                        None
                    };
                    self.member(n, pat, t, init);
                } else {
                    self.shadow(pat, n, n.end(), None);
                }
            }
            "initialized_variable_declaration" => {
                let t = type_ref(named_of(n).into_iter().find(|c| c.kind() == "type"));
                let init = if t.is_none() {
                    self.expr(n.field("value"))
                } else {
                    None
                };
                self.declare(n.field("name"), n, t, init);
            }
            "short_var_declaration" => {
                let left = named(n.field("left"));
                let right = named(n.field("right"));
                for (k, l) in left.iter().enumerate() {
                    let init = if right.len() == left.len() {
                        right.get(k).copied()
                    } else if k == 0 && right.len() == 1 {
                        right.first().copied()
                    } else {
                        None
                    };
                    if self.go_reuses(n, &l.text(), init) {
                        continue;
                    }
                    let held = held_by(lang, init);
                    let init = self.expr(init);
                    self.declare(Some(*l), n, None, init);
                    self.holds(held);
                    self.is_part(k, &right);
                }
            }
            "var_spec" => {
                let t = type_ref(n.field("type"));
                let names = n.fields("name");
                let values = named(n.field("value"));
                for (k, nm) in names.iter().enumerate() {
                    let init = if t.is_none() {
                        let v = if values.len() == names.len() {
                            values.get(k).copied()
                        } else if k == 0 {
                            values.first().copied()
                        } else {
                            None
                        };
                        self.expr(v)
                    } else {
                        None
                    };
                    self.declare(Some(*nm), n, t.clone(), init);
                    self.holds(match values.get(k) {
                        None if values.is_empty() => Held::Closure,
                        v => held_by(lang, v.copied()),
                    });
                    if t.is_none() {
                        self.is_part(k, &values);
                    }
                }
            }
            "range_clause" => {
                let end = n.parent().map_or(n.end(), |p| p.end());
                self.shadow(n.field("left"), n, n.start(), Some(end));
            }
            "field_declaration" => {
                if lang == "go" || lang == "rust" {
                    let t = type_ref(n.field("type"));
                    let names = n.fields("name");
                    let owner = self.innermost(n.start(), |d| d.kind() == "class");
                    for nm in &names {
                        self.field(owner, nm.text(), t.clone(), None);
                    }
                    if lang == "go"
                        && names.is_empty()
                        && let (Some(o), Some(t)) = (owner, t)
                        && let Some(cls) = self.defs[o].scope_mut().cls.as_mut()
                    {
                        cls.bases.push(t);
                    }
                } else if lang == "java" {
                    let t = type_ref(n.field("type"));
                    for d in n.fields("declarator") {
                        if let Some(nm) = d.field("name") {
                            let owner = self.owner_class(n.start());
                            let init = self.expr(d.field("value"));
                            self.field(owner, nm.text(), t.clone(), init);
                        }
                    }
                } else if lang == "csharp" {
                    let vd = named_of(n)
                        .into_iter()
                        .find(|c| c.kind() == "variable_declaration");
                    let t = type_ref(field(vd, "type"));
                    for d in named(vd)
                        .into_iter()
                        .filter(|c| c.kind() == "variable_declarator")
                    {
                        if let Some(nm) = d.field("name") {
                            let owner = self.owner_class(n.start());
                            self.field(owner, nm.text(), t.clone(), None);
                        }
                    }
                } else if lang == "cpp" || lang == "c" {
                    let t = type_ref(n.field("type"));
                    for d in n.fields("declarator") {
                        if d.kind() == "function_declarator" {
                            continue;
                        }
                        if let Some(nm) = declarator_name(Some(d)) {
                            let owner = self.owner_class(n.start());
                            self.field(owner, nm.text(), t.clone(), None);
                        }
                    }
                }
            }
            "local_variable_declaration" => {
                let t = type_ref(n.field("type"));
                let typed = t.as_ref().is_some_and(|t| t.name != "var");
                for d in n.fields("declarator") {
                    let init = if typed {
                        None
                    } else {
                        self.expr(d.field("value"))
                    };
                    self.declare(
                        d.field("name"),
                        n,
                        if typed { t.clone() } else { None },
                        init,
                    );
                }
            }
            "resource" => {
                let init = self.expr(n.field("value"));
                self.declare(n.field("name"), n, type_ref(n.field("type")), init);
            }
            "enhanced_for_statement" => {
                if let Some(nm) = n.field("name") {
                    self.local(
                        nm.text(),
                        n.start(),
                        n.start(),
                        n.end(),
                        type_ref(n.field("type")),
                        None,
                        false,
                    );
                }
            }
            "catch_formal_parameter" => {
                if let Some(nm) = n.field("name") {
                    let end = n.parent().unwrap_or(n).end();
                    self.local(
                        nm.text(),
                        n.start(),
                        n.start(),
                        end,
                        type_ref(named_of(n).into_iter().find(|c| c.kind() == "catch_type")),
                        None,
                        false,
                    );
                }
            }
            "local_declaration_statement" => {
                let vd = named_of(n)
                    .into_iter()
                    .find(|c| c.kind() == "variable_declaration");
                let t = type_ref(field(vd, "type"));
                for d in named(vd)
                    .into_iter()
                    .filter(|c| c.kind() == "variable_declarator")
                {
                    let name_start = d.field("name").map(|x| x.start());
                    let value = named_of(d).into_iter().find(|c| {
                        Some(c.start()) != name_start
                            && !c.kind().contains("argument_list")
                            && !c.kind().contains("bracketed")
                    });
                    let init = if t.is_none() { self.expr(value) } else { None };
                    self.declare(d.field("name"), n, t.clone(), init);
                }
            }
            "foreach_statement" => {
                if let Some(nm) = n
                    .field("left")
                    .filter(|x| lang == "csharp" && x.kind() == "identifier")
                {
                    self.local(
                        nm.text(),
                        n.start(),
                        n.start(),
                        n.end(),
                        type_ref(n.field("type")),
                        None,
                        false,
                    );
                }
            }
            "catch_declaration" => {
                if let Some(nm) = n.field("name") {
                    let end = n.parent().unwrap_or(n).end();
                    self.local(
                        nm.text(),
                        n.start(),
                        n.start(),
                        end,
                        type_ref(n.field("type")),
                        None,
                        false,
                    );
                }
            }
            "let_declaration" => {
                let pat = n.field("pattern");
                let id = match pat {
                    Some(p) if p.kind() == "identifier" => Some(p),
                    Some(p) if p.kind() == "mut_pattern" => {
                        named_of(p).into_iter().find(|c| c.kind() == "identifier")
                    }
                    _ => None,
                };
                if id.is_some() {
                    let init = self.expr(n.field("value"));
                    self.declare(id, n, type_ref(n.field("type")), init);
                } else {
                    self.shadow(pat, n, n.end(), None);
                }
            }
            "for_expression" => self.shadow(n.field("pattern"), n, n.start(), Some(n.end())),
            "impl_item" => {
                if let (Some(trait_ref), Some(ty)) =
                    (type_ref(n.field("trait")), type_ref(n.field("type")))
                {
                    self.trait_impls.push(TraitImpl {
                        ty: ty.name,
                        trait_ref,
                        start: n.start(),
                        end: n.end(),
                    });
                }
            }
            "declaration" => {
                if lang == "dart" && self.in_class_body(n.start()) {
                    let t = type_ref(named_of(n).into_iter().find(|c| c.kind() == "type"));
                    for list in named_of(n).into_iter().filter(|c| {
                        re!("^initialized_identifier_list|static_final_declaration_list$")
                            .test(c.kind())
                    }) {
                        for item in named_of(list) {
                            if let Some(nm) = item.field("name") {
                                let owner = self.owner_class(n.start());
                                let init = if t.is_none() {
                                    self.expr(item.field("value"))
                                } else {
                                    None
                                };
                                self.field(owner, nm.text(), t.clone(), init);
                            }
                        }
                    }
                }
                if lang == "cpp" || lang == "c" {
                    let t = type_ref(n.field("type"));
                    let auto = n
                        .field("type")
                        .is_some_and(|x| x.kind() == "placeholder_type_specifier");
                    for d in n.fields("declarator") {
                        if d.kind() == "function_declarator" {
                            continue;
                        }
                        let nm = declarator_name(Some(d));
                        let value = if d.kind() == "init_declarator" {
                            d.field("value")
                        } else {
                            None
                        };
                        let init = if auto { self.expr(value) } else { None };
                        self.declare(nm, n, if auto { None } else { t.clone() }, init);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Fills returns, abstract, params and cls of every definition (defs[i] was parsed from nodes[i]) and collects the
/// bindings of the file.
pub fn analyze_scopes<D: DefView>(
    lang: &str,
    root: Node,
    defs: &mut [D],
    nodes: &[Node],
    self_names: &[&str],
) -> FileScopes {
    let mut class_by_qualified = HashMap::new();
    for (i, d) in defs.iter_mut().enumerate() {
        if d.kind() == "class" {
            d.scope_mut().cls = Some(class_info(lang, nodes[i]));
            d.scope_mut().local = lang == "go" && go_in_function(nodes[i]);
            class_by_qualified.insert(d.qualified().to_string(), i);
        }
    }
    let mut a = Analyzer {
        lang,
        root_end: root.end(),
        defs,
        class_by_qualified,
        self_names,
        locals: Vec::new(),
        local_types: Vec::new(),
        trait_impls: Vec::new(),
    };
    for i in 0..a.defs.len() {
        if a.defs[i].kind() == "class" {
            continue;
        }
        let node = nodes[i];
        let owner = a.defs[i]
            .owner()
            .and_then(|o| a.class_by_qualified.get(o).copied());
        let owner_iface = owner
            .and_then(|o| a.defs[o].scope().cls.as_ref())
            .is_some_and(|c| c.iface);
        let within_local = a
            .defs
            .iter()
            .any(|d| d.scope().local && d.start() <= node.start() && node.end() <= d.end());
        a.defs[i].scope_mut().local = within_local;
        let returns = returns_of(lang, node);
        let abs = is_abstract(lang, node, &a.defs[i], owner_iface);
        a.defs[i].scope_mut().returns = returns;
        a.defs[i].scope_mut().results = results_of(lang, node);
        a.defs[i].scope_mut().is_abstract = abs;
        let end = a.defs[i].end();
        let (params, variadic) = a.params(node, parameters_of(lang, node), owner, end);
        a.defs[i].scope_mut().params = params;
        a.defs[i].scope_mut().variadic = variadic;
        if lang == "go" && node.kind() == "method_declaration" {
            a.params(node, node.field("receiver"), owner, node.end());
        }
        if lang == "go" {
            a.go_named_results(node, node.end());
        }
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        a.visit(n);
        let kids = n.named_children();
        stack.extend(kids.into_iter().rev());
    }
    FileScopes {
        locals: a.locals,
        local_types: a.local_types,
        trait_impls: a.trait_impls,
    }
}
