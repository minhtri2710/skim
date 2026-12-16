//! The node vocabulary of the tree-sitter languages with statement-level analysis (src/slice/syntax-lang.ts): which
//! nodes call, access members, assign, declare functions, and which identifiers are not value reads.

use std::collections::HashMap;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::js;
use crate::jsre::JsRegex;
use crate::lang::tree::Node;
use crate::re;

pub const STATEMENT_LANGUAGES: &[&str] = &[
    "bash", "c", "cpp", "csharp", "dart", "elixir", "go", "java", "kotlin", "lua", "php", "python",
    "ruby", "rust", "scala", "swift",
];

pub fn is_statement_language(lang: Option<&str>) -> bool {
    lang.is_some_and(|l| STATEMENT_LANGUAGES.contains(&l))
}

const ELIXIR_DEFS: &[&str] = &["def", "defp", "defmacro", "defmacrop"];
const ELIXIR_MODULES: &[&str] = &["defmodule", "defprotocol", "defimpl"];
/// Elixir forms written as calls that are definitions, directives or control flow, not calls of a function.
const ELIXIR_SPECIAL: &[&str] = &[
    "def",
    "defp",
    "defmacro",
    "defmacrop",
    "defmodule",
    "defprotocol",
    "defimpl",
    "defstruct",
    "defexception",
    "defguard",
    "defguardp",
    "defdelegate",
    "defoverridable",
    "alias",
    "import",
    "require",
    "use",
    "quote",
    "unquote",
    "case",
    "cond",
    "if",
    "unless",
    "with",
    "for",
    "try",
    "receive",
    "fn",
];

/// The name an Elixir call is made through when its target is a plain name (def, if, helper); None for Mod.fun.
pub fn elixir_target(n: Node) -> Option<String> {
    if n.kind() != "call" {
        return None;
    }
    n.field("target")
        .filter(|t| t.kind() == "identifier")
        .map(|t| t.text())
}

fn elixir_arguments<'t>(n: Node<'t>) -> Option<Node<'t>> {
    nm(n).into_iter().find(|c| c.kind() == "arguments")
}

/// The arguments of an Elixir call, a trailing keyword list included as one node.
pub fn elixir_args<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    elixir_arguments(n).map(nm).unwrap_or_default()
}

/// The value a pipe passes to an Elixir call: a in a |> f(b).
pub fn elixir_piped<'t>(call: Node<'t>) -> Option<Node<'t>> {
    let p = call.parent()?;
    (p.kind() == "binary_operator"
        && elixir_op(p).as_deref() == Some("|>")
        && same(p.field("right"), Some(call)))
    .then(|| p.field("left"))
    .flatten()
}

/// The operator of an Elixir binary operator (=, <-, |>, when).
pub fn elixir_op(n: Node) -> Option<String> {
    n.children()
        .into_iter()
        .find(|c| !c.is_named())
        .map(|c| c.kind().to_string())
}

/// The value of a keyword argument (do:, else:) of an Elixir call.
pub fn elixir_keyword<'t>(n: Node<'t>, key: &str) -> Option<Node<'t>> {
    elixir_args(n)
        .into_iter()
        .filter(|a| a.kind() == "keywords")
        .flat_map(nm)
        .find(|p| {
            p.kind() == "pair"
                && p.field("key")
                    .is_some_and(|k| k.text().trim_end_matches([':', ' ']) == key)
        })
        .and_then(|p| p.field("value"))
}

fn elixir_head<'t>(f: Node<'t>) -> Option<Node<'t>> {
    elixir_args(f).into_iter().next()
}

/// The variables an Elixir pattern binds; pinned values (^x) and underscored names bind nothing.
pub fn elixir_pattern_names<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    match n.kind() {
        "identifier" => {
            if n.text().starts_with('_') {
                vec![]
            } else {
                vec![n]
            }
        }
        "unary_operator" | "call" | "dot" => vec![],
        "binary_operator" if elixir_op(n).as_deref() == Some("\\\\") => n
            .field("left")
            .map(elixir_pattern_names)
            .unwrap_or_default(),
        _ => nm(n).into_iter().flat_map(elixir_pattern_names).collect(),
    }
}

/// The patterns before the arrow of a clause: its arguments, without the guard of "pattern when guard".
pub fn elixir_clause_patterns<'t>(left: Node<'t>) -> Vec<Node<'t>> {
    if left.kind() == "binary_operator" && elixir_op(left).as_deref() == Some("when") {
        return left.field("left").map(nm).unwrap_or_default();
    }
    nm(left)
}

/// The names bound by the patterns of a clause.
pub fn elixir_clause_names<'t>(left: Node<'t>) -> Vec<Node<'t>> {
    elixir_clause_patterns(left)
        .into_iter()
        .flat_map(elixir_pattern_names)
        .collect()
}

fn elixir_params<'t>(f: Node<'t>) -> Vec<Param<'t>> {
    let mut args: Vec<Node<'t>> = Vec::new();
    if f.kind() == "anonymous_function" {
        for clause in nm(f).into_iter().filter(|c| c.kind() == "stab_clause") {
            args.extend(
                clause
                    .field("left")
                    .map(elixir_clause_patterns)
                    .unwrap_or_default(),
            );
        }
    } else if let Some(head) = elixir_head(f) {
        let call = if head.kind() == "binary_operator" && elixir_op(head).as_deref() == Some("when")
        {
            head.field("left")
        } else {
            Some(head)
        };
        if let Some(c) = call.filter(|c| c.kind() == "call") {
            args.extend(elixir_args(c));
        }
    }
    let mut out = Vec::new();
    for arg in args {
        let default = arg.kind() == "binary_operator" && elixir_op(arg).as_deref() == Some("\\\\");
        let value = if default { arg.field("right") } else { None };
        for name in elixir_pattern_names(arg) {
            out.push(Param {
                name,
                node: arg,
                value,
            });
        }
    }
    out
}

/// Node-level test of a function: a vocabulary kind, or an Elixir def written as a call.
pub fn is_function(lang: &str, n: Node) -> bool {
    vocab(lang).is_function(n.kind())
        || (lang == "elixir"
            && elixir_target(n).is_some_and(|t| ELIXIR_DEFS.contains(&t.as_str()))
            && elixir_head(n).is_some())
}

/// Node-level test of a class: a vocabulary kind or an Elixir module.
pub fn is_class(lang: &str, n: Node) -> bool {
    vocab(lang).is_class(n.kind())
        || (lang == "elixir"
            && elixir_target(n).is_some_and(|t| ELIXIR_MODULES.contains(&t.as_str())))
}

/// The table constructor a top-level Lua declaration or assignment sets to a plain name.
pub fn lua_table_value<'t>(n: Node<'t>) -> Option<Node<'t>> {
    let assign = match n.kind() {
        "variable_declaration" => nm(n)
            .into_iter()
            .find(|c| c.kind() == "assignment_statement")?,
        "assignment_statement" => n,
        _ => return None,
    };
    let top = n.parent().is_some_and(|p| p.kind() == "chunk");
    let names = nm(assign)
        .into_iter()
        .find(|c| c.kind() == "variable_list")?;
    let values = nm(assign)
        .into_iter()
        .find(|c| c.kind() == "expression_list")?;
    let name = nm(names).into_iter().next()?;
    let value = nm(values).into_iter().next()?;
    (top && name.kind() == "identifier" && value.kind() == "table_constructor").then_some(value)
}

/// The function a Lua assignment sets to a dotted name: M.f = function() end.
pub fn lua_function_value<'t>(n: Node<'t>) -> Option<Node<'t>> {
    if n.kind() != "assignment_statement" {
        return None;
    }
    let values = nm(n).into_iter().find(|c| c.kind() == "expression_list")?;
    nm(values)
        .into_iter()
        .next()
        .filter(|v| v.kind() == "function_definition")
}

/// An assignment: the targets, the value, and whether the value combines with the old one (+=, .=, ||=).
pub struct Assign<'t> {
    pub left: Vec<Node<'t>>,
    pub right: Option<Node<'t>>,
    pub augmented: bool,
}

pub struct Vocab {
    /// Variable references.
    pub ids: &'static [&'static str],
    /// Named definitions with parameters and a body.
    pub functions: &'static [&'static str],
    /// Anonymous functions inside expressions (Ruby blocks included).
    pub lambdas: &'static [&'static str],
    pub classes: &'static [&'static str],
    /// Field and property declarations that are symbols of their own.
    pub fields: &'static [&'static str],
    /// Call nodes (see call_parts).
    pub calls: &'static [&'static str],
    /// Nodes that open a variable scope.
    pub scopes: &'static JsRegex,
    /// Variables belong to the enclosing function (Python, Ruby, PHP), not to the block that assigns them.
    pub function_scoped: bool,
    /// Statement lists.
    pub blocks: &'static [&'static str],
    /// Calls that never return.
    pub exits: &'static JsRegex,
    /// Subtrees without value reads.
    pub skip: &'static [&'static str],
    /// Comprehensions: names their for clauses bind are local to them.
    pub comprehensions: &'static [&'static str],
    /// Methods that change their receiver.
    pub mutating: &'static JsRegex,
    /// C functions that write their other arguments into the first (strcpy, sprintf).
    pub out_first: Option<&'static JsRegex>,
}

impl Vocab {
    pub fn is_function(&self, t: &str) -> bool {
        self.functions.contains(&t)
    }
    pub fn is_lambda(&self, t: &str) -> bool {
        self.lambdas.contains(&t)
    }
    pub fn is_class(&self, t: &str) -> bool {
        self.classes.contains(&t)
    }
    pub fn is_field(&self, t: &str) -> bool {
        self.fields.contains(&t)
    }
    pub fn skips(&self, t: &str) -> bool {
        self.skip.contains(&t)
    }
}

static C_SKIP: &[&str] = &[
    "primitive_type",
    "type_identifier",
    "sized_type_specifier",
    "type_qualifier",
    "storage_class_specifier",
    "template_argument_list",
    "template_parameter_list",
    "parameter_list",
    "type_descriptor",
    "preproc_include",
    "using_declaration",
    "alias_declaration",
    "namespace_identifier",
    "access_specifier",
    "attribute_specifier",
    "base_class_clause",
    "break_statement",
    "continue_statement",
];

static VOCABS: LazyLock<HashMap<&'static str, Vocab>> = LazyLock::new(|| {
    let c = || Vocab {
        ids: &["identifier"],
        functions: &["function_definition"],
        lambdas: &["lambda_expression"],
        classes: &["class_specifier", "struct_specifier", "union_specifier"],
        fields: &["field_declaration"],
        calls: &["call_expression", "new_expression", "argument_list"],
        scopes: re!(
            r"^(compound_statement|function_definition|lambda_expression|for_statement|for_range_loop|if_statement|while_statement|switch_statement|catch_clause|translation_unit|field_declaration_list|declaration_list)$"
        ),
        function_scoped: false,
        blocks: &["compound_statement"],
        exits: re!(r"^((std\.)?(exit|_Exit|quick_exit|abort|terminate)|_exit)$"),
        skip: C_SKIP,
        comprehensions: &[],
        mutating: re!(
            r"^(push_back|emplace_back|push_front|emplace_front|append|insert|emplace|push|assign|replace)$"
        ),
        out_first: Some(re!(
            r"^(strcpy|strncpy|strcat|strncat|sprintf|snprintf|vsprintf|vsnprintf|memcpy|memmove|wcscpy|wcsncpy|wcscat|wcsncat|swprintf)$"
        )),
    };
    let mut m = HashMap::new();
    m.insert("c", c());
    m.insert("cpp", c());
    m.insert(
        "python",
        Vocab {
            ids: &["identifier"],
            functions: &["function_definition"],
            lambdas: &["lambda"],
            classes: &["class_definition"],
            fields: &[],
            calls: &["call"],
            scopes: re!(r"^(function_definition|lambda|list_comprehension|set_comprehension|dictionary_comprehension|generator_expression|module)$"),
            function_scoped: true,
            blocks: &["block"],
            exits: re!(r"^(abort|sys\.exit)$"),
            skip: &["type", "lambda_parameters", "parameters", "decorator", "import_statement", "import_from_statement", "global_statement", "nonlocal_statement"],
            comprehensions: &["list_comprehension", "set_comprehension", "dictionary_comprehension", "generator_expression"],
            mutating: re!(r"^(append|extend|insert|update|add|setdefault|remove|discard|pop|clear|sort|reverse|write|writelines)$"),
            out_first: None,
        },
    );
    m.insert(
        "go",
        Vocab {
            ids: &["identifier"],
            functions: &["function_declaration", "method_declaration"],
            lambdas: &["func_literal"],
            classes: &["type_declaration"],
            fields: &["field_declaration"],
            calls: &["call_expression"],
            scopes: re!(r"^(block|if_statement|for_statement|expression_switch_statement|type_switch_statement|select_statement|expression_case|default_case|type_case|communication_case|func_literal|function_declaration|method_declaration|source_file)$"),
            function_scoped: false,
            blocks: &["block", "statement_list"],
            exits: re!(r"^(panic|os\.Exit|log\.(Fatal|Panic)\w*)$"),
            skip: &["parameter_list", "type_declaration", "import_declaration", "package_clause"],
            comprehensions: &[],
            mutating: re!(r"^(Write|WriteString|WriteByte|WriteRune|Set|Add|Del)$"),
            out_first: None,
        },
    );
    m.insert(
        "java",
        Vocab {
            ids: &["identifier"],
            functions: &["method_declaration", "constructor_declaration"],
            lambdas: &["lambda_expression"],
            classes: &["class_declaration", "interface_declaration", "enum_declaration", "record_declaration", "local_class_declaration"],
            fields: &["field_declaration"],
            calls: &["method_invocation", "object_creation_expression"],
            scopes: re!(r"^(block|for_statement|enhanced_for_statement|catch_clause|try_with_resources_statement|lambda_expression|method_declaration|constructor_declaration|switch_block|program|class_body)$"),
            function_scoped: false,
            blocks: &["block", "constructor_body"],
            exits: re!(r"(?!)"),
            skip: &["modifiers", "marker_annotation", "annotation", "formal_parameters", "inferred_parameters", "break_statement", "continue_statement", "labeled_statement_label"],
            comprehensions: &[],
            mutating: re!(r"^(add|addAll|put|putAll|append|insert|set|remove|clear|push|offer)$"),
            out_first: None,
        },
    );
    m.insert(
        "rust",
        Vocab {
            ids: &["identifier", "self"],
            functions: &["function_item"],
            lambdas: &["closure_expression"],
            classes: &["struct_item", "enum_item", "trait_item", "impl_item", "union_item"],
            fields: &["field_declaration"],
            calls: &["call_expression", "macro_invocation"],
            scopes: re!(r"^(block|closure_expression|function_item|for_expression|if_expression|while_expression|match_arm|source_file)$"),
            function_scoped: false,
            blocks: &["block"],
            exits: re!(r"^((std\.)?process\.exit|panic|unreachable|todo|unimplemented)$"),
            skip: &[
                "parameters",
                "closure_parameters",
                "type_arguments",
                "generic_type",
                "scoped_type_identifier",
                "reference_type",
                "attribute_item",
                "use_declaration",
                "lifetime",
                "break_expression",
                "continue_expression",
            ],
            comprehensions: &[],
            mutating: re!(r"^(push|push_str|insert|extend|append|clear|truncate|remove|retain|sort|write_str|write_all)$"),
            out_first: None,
        },
    );
    m.insert(
        "csharp",
        Vocab {
            ids: &["identifier"],
            functions: &["method_declaration", "constructor_declaration", "local_function_statement"],
            lambdas: &["lambda_expression", "anonymous_method_expression"],
            classes: &["class_declaration", "interface_declaration", "struct_declaration", "record_declaration", "enum_declaration"],
            fields: &["field_declaration", "property_declaration"],
            calls: &["invocation_expression", "object_creation_expression"],
            scopes: re!(r"^(block|method_declaration|constructor_declaration|local_function_statement|lambda_expression|anonymous_method_expression|for_statement|foreach_statement|catch_clause|using_statement|switch_section|accessor_declaration|compilation_unit|declaration_list)$"),
            function_scoped: false,
            blocks: &["block"],
            exits: re!(r"^Environment\.(Exit|FailFast)$"),
            skip: &[
                "parameter_list",
                "attribute_list",
                "type_argument_list",
                "type_parameter_list",
                "type_parameter_constraints_clause",
                "predefined_type",
                "implicit_type",
                "generic_name",
                "qualified_name",
                "array_type",
                "nullable_type",
                "tuple_type",
                "base_list",
                "using_directive",
                "break_statement",
                "continue_statement",
            ],
            comprehensions: &[],
            mutating: re!(r"^(Add|AddRange|Append|AppendLine|AppendFormat|Insert|Remove|Clear|Push|Enqueue|Write|WriteLine)$"),
            out_first: None,
        },
    );
    m.insert(
        "kotlin",
        Vocab {
            ids: &["simple_identifier", "interpolated_identifier"],
            functions: &["function_declaration"],
            lambdas: &["lambda_literal", "anonymous_function"],
            classes: &["class_declaration", "object_declaration"],
            fields: &["property_declaration", "class_parameter"],
            calls: &["call_expression"],
            scopes: re!(r"^(statements|function_body|control_structure_body|lambda_literal|anonymous_function|function_declaration|for_statement|catch_block|when_entry|class_body|source_file)$"),
            function_scoped: false,
            blocks: &["statements", "control_structure_body", "function_body"],
            exits: re!(r"^(error|TODO|exitProcess|System\.exit)$"),
            skip: &[
                "user_type",
                "nullable_type",
                "function_type",
                "type_arguments",
                "annotation",
                "modifiers",
                "parameter_modifiers",
                "function_value_parameters",
                "lambda_parameters",
                "navigation_suffix",
                "type_constraints",
                "import_list",
                "package_header",
                "label",
            ],
            comprehensions: &[],
            mutating: re!(r"^(add|addAll|put|putAll|append|appendLine|insert|set|remove|clear|push|offer)$"),
            out_first: None,
        },
    );
    m.insert(
        "ruby",
        Vocab {
            ids: &["identifier", "instance_variable"],
            functions: &["method", "singleton_method"],
            lambdas: &["block", "do_block", "lambda"],
            classes: &["class", "module", "singleton_class"],
            fields: &[],
            calls: &["call", "subshell"],
            scopes: re!(r"^(method|singleton_method|block|do_block|lambda|class|module|singleton_class|program)$"),
            function_scoped: true,
            blocks: &["body_statement", "then", "else", "do", "block_body", "ensure"],
            exits: re!(r"^(raise|fail|exit|exit!|abort)$"),
            skip: &["method_parameters", "block_parameters", "lambda_parameters", "break", "next", "redo", "retry"],
            comprehensions: &[],
            mutating: re!(r"^(<<|push|append|concat|insert|unshift|prepend|store|merge!|update|delete|clear|replace|gsub!|sub!)$"),
            out_first: None,
        },
    );
    m.insert(
        "php",
        Vocab {
            ids: &["variable_name"],
            functions: &["function_definition", "method_declaration"],
            lambdas: &["anonymous_function", "arrow_function"],
            classes: &["class_declaration", "interface_declaration", "trait_declaration", "enum_declaration"],
            fields: &["property_declaration", "property_promotion_parameter"],
            calls: &[
                "function_call_expression",
                "member_call_expression",
                "nullsafe_member_call_expression",
                "scoped_call_expression",
                "object_creation_expression",
                "echo_statement",
                "print_intrinsic",
                "include_expression",
                "include_once_expression",
                "require_expression",
                "require_once_expression",
                "shell_command_expression",
            ],
            scopes: re!(r"^(function_definition|method_declaration|anonymous_function|arrow_function|program)$"),
            function_scoped: true,
            blocks: &["compound_statement", "colon_block"],
            exits: re!(r"^(exit|die)$"),
            skip: &[
                "formal_parameters",
                "attribute_list",
                "named_type",
                "optional_type",
                "union_type",
                "primitive_type",
                "cast_type",
                "namespace_use_declaration",
                "namespace_name",
                "break_statement",
                "continue_statement",
            ],
            comprehensions: &[],
            mutating: re!(r"^(append|push|add|set|offsetSet|write|fwrite|insert)$"),
            out_first: None,
        },
    );
    m.insert(
        "swift",
        Vocab {
            ids: &["simple_identifier"],
            functions: &["function_declaration", "init_declaration"],
            lambdas: &["lambda_literal"],
            classes: &["class_declaration", "protocol_declaration"],
            fields: &["property_declaration"],
            calls: &["call_expression"],
            scopes: re!(r"^(statements|function_body|function_declaration|init_declaration|lambda_literal|if_statement|for_statement|while_statement|catch_block|switch_entry|class_body|source_file)$"),
            function_scoped: false,
            blocks: &["statements", "function_body"],
            exits: re!(r"^(fatalError|preconditionFailure|exit|abort)$"),
            skip: &[
                "user_type",
                "type_annotation",
                "optional_type",
                "array_type",
                "dictionary_type",
                "tuple_type",
                "function_type",
                "attribute",
                "modifiers",
                "type_arguments",
                "type_parameters",
                "type_constraints",
                "navigation_suffix",
                "value_argument_label",
                "lambda_function_type",
                "import_declaration",
                "inheritance_specifier",
            ],
            comprehensions: &[],
            mutating: re!(r"^(append|insert|merge|write)$"),
            out_first: None,
        },
    );
    m.insert(
        "scala",
        Vocab {
            ids: &["identifier"],
            functions: &["function_definition"],
            lambdas: &["lambda_expression"],
            classes: &["class_definition", "object_definition", "trait_definition"],
            fields: &["val_definition", "var_definition", "class_parameter"],
            calls: &["call_expression", "instance_expression", "field_expression"],
            scopes: re!(r"^(block|indented_block|template_body|function_definition|lambda_expression|for_expression|case_clause|compilation_unit)$"),
            function_scoped: false,
            blocks: &["block", "indented_block"],
            exits: re!(r"^(sys\.exit|System\.exit)$"),
            skip: &[
                "annotation",
                "modifiers",
                "access_modifier",
                "type_parameters",
                "parameters",
                "class_parameters",
                "extends_clause",
                "import_declaration",
                "package_clause",
                "generic_type",
                "compound_type",
                "function_type",
                "tuple_type",
                "bindings",
            ],
            comprehensions: &[],
            mutating: re!(r"^(append|appendAll|addOne|addAll|insert|put|update|clear|remove|prepend)$"),
            out_first: None,
        },
    );
    m.insert(
        "dart",
        Vocab {
            ids: &["identifier", "identifier_dollar_escaped"],
            functions: &["method_signature", "function_signature"],
            lambdas: &["function_expression", "lambda_expression"],
            classes: &["class_definition", "mixin_declaration", "extension_declaration", "enum_declaration"],
            fields: &["declaration"],
            calls: &["selector", "cascade_section", "new_expression", "const_object_expression"],
            scopes: re!(r"^(block|function_body|function_expression|lambda_expression|method_signature|function_signature|for_statement|switch_statement_case|class_body|program)$"),
            function_scoped: false,
            blocks: &["block"],
            exits: re!(r"^exit$"),
            skip: &[
                "formal_parameter_list",
                "annotation",
                "marker_annotation",
                "import_or_export",
                "library_name",
                "part_directive",
                "part_of_directive",
                "type_arguments",
                "type_parameters",
                "superclass",
                "interfaces",
                "mixins",
                "break_statement",
                "continue_statement",
            ],
            comprehensions: &[],
            mutating: re!(r"^(add|addAll|insert|insertAll|write|writeln|writeAll|writeCharCode|putIfAbsent|addEntries|clear|remove)$"),
            out_first: None,
        },
    );
    m.insert(
        "lua",
        Vocab {
            ids: &["identifier"],
            functions: &["function_declaration"],
            lambdas: &["function_definition"],
            classes: &[],
            fields: &[],
            calls: &["function_call"],
            scopes: re!(r"^(chunk|block|function_declaration|function_definition|for_statement)$"),
            function_scoped: false,
            blocks: &["block"],
            exits: re!(r"^(error|os\.exit)$"),
            skip: &["parameters", "label_statement", "goto_statement"],
            comprehensions: &[],
            mutating: re!(r"^(write|append|add|push|set)$"),
            out_first: Some(re!(r"^table\.(insert|sort|remove|move)$")),
        },
    );
    m.insert(
        "bash",
        Vocab {
            ids: &["variable_name"],
            functions: &["function_definition"],
            lambdas: &[],
            classes: &[],
            fields: &[],
            calls: &["command"],
            scopes: re!(r"^(program|function_definition|subshell)$"),
            function_scoped: true,
            blocks: &["compound_statement", "do_group"],
            exits: re!(r"^exit$"),
            skip: &[],
            comprehensions: &[],
            mutating: re!(r"^$"),
            out_first: None,
        },
    );
    m.insert(
        "elixir",
        Vocab {
            ids: &["identifier"],
            functions: &[],
            lambdas: &["anonymous_function"],
            classes: &[],
            fields: &[],
            calls: &["call"],
            scopes: re!(r"^(source|do_block|stab_clause|anonymous_function)$"),
            function_scoped: false,
            blocks: &["do_block", "body"],
            exits: re!(r"^(raise|reraise|throw|exit)$"),
            skip: &[],
            comprehensions: &[],
            mutating: re!(r"^$"),
            out_first: None,
        },
    );
    m
});

pub fn vocab(lang: &str) -> &'static Vocab {
    &VOCABS[lang]
}

/// Named children without comments.
pub fn named<'t>(n: Option<Node<'t>>) -> Vec<Node<'t>> {
    crate::lang::scope::named(n)
}

fn nm<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    named(Some(n))
}

fn fnodes<'t>(n: Node<'t>, f: &str) -> Vec<Node<'t>> {
    n.fields(f)
}

fn first_named<'t>(n: Node<'t>) -> Option<Node<'t>> {
    nm(n).into_iter().next()
}

fn has_token(n: Node, token: &str) -> bool {
    n.children()
        .iter()
        .any(|c| !c.is_named() && c.kind() == token)
}

fn same(a: Option<Node>, b: Option<Node>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a.id() == b.id())
}

/// The operator of an assignment ("=", "+=", ":="), None when it has none.
fn operator_of(n: Node) -> Option<String> {
    if let Some(op) = n.field("operator") {
        return Some(op.text());
    }
    n.children()
        .into_iter()
        .find(|c| !c.is_named() && c.kind().ends_with('='))
        .map(|c| c.kind().to_string())
}

/// The value after the "=" (or "+=") of a node without a value field.
fn value_after_eq<'t>(n: Node<'t>) -> Option<Node<'t>> {
    let mut seen = false;
    for c in n.children() {
        if !seen {
            seen = !c.is_named() && c.kind().ends_with('=');
        } else if c.is_named() && !c.kind().contains("comment") {
            return Some(c);
        }
    }
    None
}

fn assign_by<'t>(n: Node<'t>, left: &str, right: &str) -> Assign<'t> {
    let op = operator_of(n);
    Assign {
        left: fnodes(n, left),
        right: n.field(right),
        augmented: op.is_some_and(|o| o != "=" && o != ":="),
    }
}

/// x++ and --x: the operand; None for other unary operators.
fn increment<'t>(n: Node<'t>) -> Option<Node<'t>> {
    if has_token(n, "++") || has_token(n, "--") {
        first_named(n)
    } else {
        None
    }
}

type Cond<'t> = (Option<Node<'t>>, Vec<Node<'t>>);

fn ternary<'t>(n: Node<'t>, yes: &str) -> Cond<'t> {
    let condition = n.field("condition");
    let consequence = n.field(yes);
    // PHP a ?: b yields the condition itself when it holds
    let branches = [consequence.or(condition), n.field("alternative")]
        .into_iter()
        .flatten()
        .collect();
    (
        if consequence.is_some() {
            condition
        } else {
            None
        },
        branches,
    )
}

fn some_pair<'t>(a: Option<Node<'t>>, b: Option<Node<'t>>) -> Vec<Node<'t>> {
    [a, b].into_iter().flatten().collect()
}

/// Dart statements in a switch case (the rest are its labels).
pub fn dart_statement(t: &str) -> bool {
    re!(r"(_statement|^block|^local_variable_declaration|^local_function_declaration)$").test(t)
}

fn dart_chain_type(t: &str) -> bool {
    matches!(
        t,
        "selector"
            | "unconditional_assignable_selector"
            | "conditional_assignable_selector"
            | "cascade_section"
            | "type_arguments"
    )
}

/// Swift subscripts parse as calls with brackets: a[i] reads an element.
fn swift_subscript(n: Node) -> bool {
    if n.kind() != "call_expression" {
        return false;
    }
    let suffix = nm(n).into_iter().find(|c| c.kind() == "call_suffix");
    let args = named(suffix)
        .into_iter()
        .find(|c| c.kind() == "value_arguments");
    args.and_then(|a| a.children().into_iter().next())
        .is_some_and(|c| c.kind() == "[")
}

/// Names a Swift pattern binds: let x, let (a, b), catch let e.
pub fn swift_names<'t>(n: Option<Node<'t>>) -> Vec<Node<'t>> {
    let Some(n) = n else { return vec![] };
    if n.kind() == "simple_identifier" {
        return vec![n];
    }
    if n.kind().ends_with("pattern") {
        nm(n)
            .into_iter()
            .flat_map(|c| swift_names(Some(c)))
            .collect()
    } else {
        vec![]
    }
}

/// Names a Scala pattern binds; in a case pattern a capitalized name is a constant it matches (None, Max).
pub fn scala_names<'t>(n: Option<Node<'t>>, in_case: bool) -> Vec<Node<'t>> {
    let Some(n) = n else { return vec![] };
    match n.kind() {
        "identifier" => {
            if in_case && n.text().starts_with(|c: char| c.is_ascii_uppercase()) {
                vec![]
            } else {
                vec![n]
            }
        }
        "typed_pattern" => scala_names(n.field("pattern"), in_case),
        "case_class_pattern" => fnodes(n, "pattern")
            .into_iter()
            .flat_map(|c| scala_names(Some(c), true))
            .collect(),
        t if t.ends_with("pattern") || t == "binding" || t == "bindings" => nm(n)
            .into_iter()
            .flat_map(|c| scala_names(Some(c), true))
            .collect(),
        _ => vec![],
    }
}

/// A Scala for enumerator that binds: x <- xs or y = f(x) (not a guard).
pub fn is_generator(n: Node) -> bool {
    n.children()
        .iter()
        .any(|c| c.kind() == "<-" || c.kind() == "=")
}

/// A Dart name called by the argument selector after it: f in f(x).
pub fn dart_callee(n: Node) -> bool {
    let mut next = n.next_named_sibling();
    while let Some(x) = next.filter(|x| x.kind().contains("comment")) {
        next = x.next_named_sibling();
    }
    next.is_some_and(|x| {
        x.kind() == "selector" && nm(x).iter().any(|c| c.kind() == "argument_part")
    })
}

/// The expression a Dart selector applies to: the primary or the selector before it.
fn dart_prev<'t>(n: Node<'t>) -> Option<Node<'t>> {
    let mut p = n.prev_named_sibling();
    while let Some(x) = p.filter(|x| x.kind().contains("comment")) {
        p = x.prev_named_sibling();
    }
    p
}

/// The identifier a C declarator declares: x for x, *x, &x, x[8], x = 1, x(args).
pub fn c_name<'t>(d: Option<Node<'t>>) -> Option<Node<'t>> {
    let mut cur = d;
    while let Some(c) = cur {
        if c.kind() == "identifier" || c.kind() == "field_identifier" {
            return Some(c);
        }
        cur = c.field("declarator").or_else(|| {
            nm(c)
                .into_iter()
                .find(|x| x.kind().ends_with("declarator") || x.kind() == "identifier")
        });
    }
    None
}

/// Names a C declarator binds: one, or several for a structured binding (auto [a, b] = p).
pub fn c_names<'t>(d: Option<Node<'t>>) -> Vec<Node<'t>> {
    let Some(d) = d else { return vec![] };
    if d.kind() == "structured_binding_declarator" {
        return nm(d)
            .into_iter()
            .filter(|c| c.kind() == "identifier")
            .collect();
    }
    c_name(Some(d))
        .filter(|n| n.kind() == "identifier")
        .into_iter()
        .collect()
}

/// The function declarator of a C definition, through pointer and reference declarators.
fn function_declarator(d: Option<Node>) -> Option<Node> {
    let mut cur = d;
    while let Some(c) = cur {
        if c.kind() == "function_declarator" {
            return Some(c);
        }
        cur = c
            .field("declarator")
            .or_else(|| nm(c).into_iter().find(|x| x.kind().ends_with("declarator")));
    }
    None
}

/// Member access and element read node types: their object (outer None: not a member node type of the language).
fn members<'t>(lang: &str, n: Node<'t>) -> Option<Option<Node<'t>>> {
    let t = n.kind();
    Some(match (lang, t) {
        ("c" | "cpp", "field_expression" | "subscript_expression") => n.field("argument"),
        ("python", "attribute") => n.field("object"),
        ("python", "subscript") => n.field("value"),
        ("go", "selector_expression" | "index_expression" | "slice_expression") => {
            n.field("operand")
        }
        ("java", "field_access") => n.field("object"),
        ("java", "array_access") => n.field("array"),
        ("rust", "field_expression") => n.field("value"),
        ("rust", "index_expression") => first_named(n),
        ("csharp", "member_access_expression" | "element_access_expression") => {
            n.field("expression")
        }
        ("csharp", "conditional_access_expression") => n.field("condition"),
        ("kotlin", "navigation_expression" | "indexing_expression") => first_named(n),
        ("kotlin", "directly_assignable_expression") => {
            if nm(n).len() > 1 {
                first_named(n)
            } else {
                None
            }
        }
        ("ruby", "element_reference") => n.field("object"),
        (
            "lua",
            "dot_index_expression" | "bracket_index_expression" | "method_index_expression",
        ) => n.field("table"),
        ("bash", "subscript") => n.field("name"),
        ("elixir", "dot") => n.field("left"),
        ("php", "member_access_expression" | "nullsafe_member_access_expression") => {
            n.field("object")
        }
        ("php", "scoped_property_access_expression") => n.field("scope"),
        ("php", "subscript_expression") => first_named(n),
        ("swift", "navigation_expression") => n.field("target"),
        ("swift", "call_expression") => first_named(n),
        ("scala", "field_expression") => n.field("value"),
        (
            "dart",
            "selector" | "unconditional_assignable_selector" | "conditional_assignable_selector",
        ) => dart_prev(n),
        _ => return None,
    })
}

/// The member function of a node: its object when the node type is a member access of the language.
pub fn member_of<'t>(lang: &str, n: Node<'t>) -> Option<Node<'t>> {
    members(lang, n).flatten()
}

/// Assignment-like node types: Some when the node assigns (a Scala infix operator other than += assigns nothing).
pub fn assigns<'t>(lang: &str, n: Node<'t>) -> Option<Assign<'t>> {
    let t = n.kind();
    match (lang, t) {
        ("c" | "cpp", "init_declarator") => Some(Assign {
            left: c_name(n.field("declarator")).into_iter().collect(),
            right: n.field("value"),
            augmented: false,
        }),
        ("c" | "cpp", "assignment_expression") => Some(assign_by(n, "left", "right")),
        ("python", "assignment" | "augmented_assignment") => Some(assign_by(n, "left", "right")),
        ("python", "named_expression") => Some(assign_by(n, "name", "value")),
        ("go", "short_var_declaration" | "assignment_statement") => {
            Some(assign_by(n, "left", "right"))
        }
        ("go", "var_spec" | "const_spec") => Some(assign_by(n, "name", "value")),
        ("java", "variable_declarator" | "resource") => Some(assign_by(n, "name", "value")),
        ("java", "assignment_expression") => Some(assign_by(n, "left", "right")),
        ("rust", "let_declaration" | "let_condition") => Some(assign_by(n, "pattern", "value")),
        ("rust", "assignment_expression" | "compound_assignment_expr") => {
            Some(assign_by(n, "left", "right"))
        }
        ("csharp", "variable_declarator") => Some(Assign {
            left: n
                .field("name")
                .or_else(|| nm(n).into_iter().find(|c| c.kind() == "tuple_pattern"))
                .into_iter()
                .collect(),
            right: value_after_eq(n),
            augmented: false,
        }),
        ("csharp", "assignment_expression") => Some(assign_by(n, "left", "right")),
        ("kotlin", "property_declaration") => Some(Assign {
            left: nm(n)
                .into_iter()
                .filter(|c| {
                    c.kind() == "variable_declaration" || c.kind() == "multi_variable_declaration"
                })
                .map(|d| {
                    if d.kind() == "variable_declaration" {
                        nm(d)
                            .into_iter()
                            .find(|c| c.kind() == "simple_identifier")
                            .unwrap_or(d)
                    } else {
                        d
                    }
                })
                .collect(),
            right: value_after_eq(n),
            augmented: false,
        }),
        ("kotlin", "assignment") => {
            let target = nm(n).into_iter().next();
            let inner = match target {
                Some(t) if nm(t).len() == 1 => Some(nm(t)[0]),
                other => other,
            };
            let op = operator_of(n);
            Some(Assign {
                left: inner.into_iter().collect(),
                right: value_after_eq(n),
                augmented: op.is_some_and(|o| o != "="),
            })
        }
        ("ruby", "assignment" | "operator_assignment") => Some(assign_by(n, "left", "right")),
        ("lua", "assignment_statement") => Some(Assign {
            left: nm(n)
                .into_iter()
                .find(|c| c.kind() == "variable_list")
                .map(nm)
                .unwrap_or_default(),
            right: nm(n).into_iter().find(|c| c.kind() == "expression_list"),
            augmented: false,
        }),
        ("bash", "variable_assignment") => Some(assign_by(n, "name", "value")),
        ("elixir", "binary_operator") => match elixir_op(n).as_deref() {
            Some("=" | "<-") => Some(Assign {
                left: n
                    .field("left")
                    .map(elixir_pattern_names)
                    .unwrap_or_default(),
                right: n.field("right"),
                augmented: false,
            }),
            _ => None,
        },
        (
            "php",
            "assignment_expression"
            | "augmented_assignment_expression"
            | "reference_assignment_expression",
        ) => Some(assign_by(n, "left", "right")),
        ("php", "static_variable_declaration") => Some(assign_by(n, "name", "value")),
        ("swift", "property_declaration") => Some(Assign {
            left: fnodes(n, "name")
                .into_iter()
                .flat_map(|c| swift_names(Some(c)))
                .collect(),
            right: n.field("value"),
            augmented: false,
        }),
        ("swift", "assignment") => {
            let target = n.field("target");
            let inner = match target {
                Some(t) if nm(t).len() == 1 => Some(nm(t)[0]),
                other => other,
            };
            let op = operator_of(n);
            Some(Assign {
                left: inner.into_iter().collect(),
                right: n.field("result"),
                augmented: op.is_some_and(|o| o != "="),
            })
        }
        ("scala", "val_definition" | "var_definition") => Some(assign_by(n, "pattern", "value")),
        // a named argument f(x = 1) assigns nothing
        ("scala", "assignment_expression") => {
            if n.parent().is_some_and(|p| p.kind() == "arguments") {
                None
            } else {
                Some(assign_by(n, "left", "right"))
            }
        }
        ("scala", "infix_expression") => {
            let op = n.field("operator").map(|o| o.text()).unwrap_or_default();
            re!(r"^(\+|-|\*|\/|%|&|\||\^|<<|>>|\+\+|--|:::?)=$")
                .test(&op)
                .then(|| Assign {
                    left: fnodes(n, "left"),
                    right: n.field("right"),
                    augmented: true,
                })
        }
        ("dart", "initialized_variable_definition") => Some(Assign {
            left: fnodes(n, "name"),
            right: fnodes(n, "value").last().copied(),
            augmented: false,
        }),
        ("dart", "assignment_expression") => {
            let left = n.field("left");
            let right = fnodes(n, "right");
            let target = match left {
                Some(l) if l.kind() == "assignable_expression" => nm(l).last().copied(),
                other => other,
            };
            let op = match (left, right.first()) {
                (Some(l), Some(r)) => js::trim(&n.source_slice(l.end(), r.start())).to_string(),
                _ => "=".to_string(),
            };
            Some(Assign {
                left: target.into_iter().collect(),
                right: right.last().copied(),
                augmented: op != "=",
            })
        }
        _ => None,
    }
}

/// Increments: the target (None when the node is no increment).
pub fn updates<'t>(lang: &str, n: Node<'t>) -> Option<Node<'t>> {
    match (lang, n.kind()) {
        ("c" | "cpp", "update_expression") => n.field("argument"),
        ("go", "inc_statement" | "dec_statement") => first_named(n),
        ("java", "update_expression") => first_named(n),
        ("csharp", "postfix_unary_expression" | "prefix_unary_expression") => increment(n),
        ("kotlin", "postfix_expression" | "prefix_expression") => increment(n),
        ("php", "update_expression") => n.field("argument").or_else(|| first_named(n)),
        ("dart", "postfix_expression") => {
            if nm(n).iter().any(|c| c.kind() == "postfix_operator") {
                named(nm(n).first().copied()).last().copied()
            } else {
                None
            }
        }
        ("dart", "unary_expression") => {
            if nm(n).iter().any(|c| c.kind() == "increment_operator") {
                named(nm(n).last().copied()).last().copied()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Conditional expressions: the condition and the alternatives.
pub fn conditionals<'t>(lang: &str, n: Node<'t>) -> Option<Cond<'t>> {
    Some(match (lang, n.kind()) {
        ("c" | "cpp" | "csharp", "conditional_expression") => ternary(n, "consequence"),
        ("python", "conditional_expression") => {
            let k = nm(n);
            (
                k.get(1).copied(),
                some_pair(k.first().copied(), k.get(2).copied()),
            )
        }
        ("java", "ternary_expression") => (
            n.field("condition"),
            some_pair(n.field("consequence"), n.field("alternative")),
        ),
        ("ruby", "conditional") => ternary(n, "consequence"),
        ("php", "conditional_expression") => ternary(n, "body"),
        ("swift", "ternary_expression") => (
            n.field("condition"),
            some_pair(n.field("if_true"), n.field("if_false")),
        ),
        ("dart", "conditional_expression") => {
            let consequence = n.field("consequence");
            (
                consequence.and_then(|c| c.prev_named_sibling()),
                some_pair(consequence, n.field("alternative")),
            )
        }
        _ => return None,
    })
}

/// Identifiers that are not value reads, by parent type.
pub fn not_read<'t>(lang: &str, p: Node<'t>) -> Vec<Node<'t>> {
    let f = |names: &[&str]| names.iter().flat_map(|x| fnodes(p, x)).collect::<Vec<_>>();
    match (lang, p.kind()) {
        ("c" | "cpp", "call_expression") => p
            .field("function")
            .filter(|f| f.kind() == "identifier")
            .into_iter()
            .collect(),
        ("c" | "cpp", "qualified_identifier") => f(&["name"]),
        ("python", "attribute") => f(&["attribute"]),
        ("python", "keyword_argument" | "function_definition" | "class_definition") => f(&["name"]),
        (
            "java",
            "method_invocation"
            | "variable_declarator"
            | "formal_parameter"
            | "catch_formal_parameter"
            | "enhanced_for_statement"
            | "resource",
        ) => f(&["name"]),
        ("java", "field_access") => f(&["field"]),
        ("java", "lambda_expression") => f(&["parameters"]),
        ("rust", "scoped_identifier") => nm(p),
        ("rust", "macro_invocation") => f(&["macro"]),
        ("rust", "tuple_struct_pattern") => f(&["type"]),
        ("rust", "struct_expression") => f(&["name"]),
        (
            "csharp",
            "member_access_expression"
            | "member_binding_expression"
            | "argument"
            | "local_function_statement",
        ) => f(&["name"]),
        (
            "csharp",
            "variable_declaration"
            | "object_creation_expression"
            | "declaration_pattern"
            | "declaration_expression"
            | "cast_expression"
            | "foreach_statement",
        ) => f(&["type"]),
        ("csharp", "catch_declaration") => f(&["type", "name"]),
        ("csharp", "typeof_expression") => nm(p),
        ("kotlin", "value_argument") => {
            if has_token(p, "=") {
                nm(p).into_iter().take(1).collect()
            } else {
                vec![]
            }
        }
        ("kotlin", "function_declaration" | "catch_block") => nm(p)
            .into_iter()
            .filter(|c| c.kind() == "simple_identifier")
            .take(1)
            .collect(),
        ("ruby", "call") => f(&["method"]),
        ("ruby", "method" | "singleton_method") => f(&["name"]),
        ("lua", "function_call") => f(&["name"])
            .into_iter()
            .filter(|c| c.kind() == "identifier")
            .collect(),
        ("lua", "dot_index_expression") => f(&["field"]),
        ("lua", "method_index_expression") => f(&["method"]),
        ("lua", "function_declaration") => f(&["name"]),
        ("lua", "field") => {
            if has_token(p, "[") {
                vec![]
            } else {
                f(&["name"])
            }
        }
        ("elixir", "call") => f(&["target"])
            .into_iter()
            .filter(|c| c.kind() == "identifier")
            .collect(),
        ("elixir", "dot") => f(&["right"]),
        ("swift", "function_declaration") => f(&["name"]),
        ("swift", "call_expression") => {
            if swift_subscript(p) {
                vec![]
            } else {
                nm(p)
                    .into_iter()
                    .take(1)
                    .filter(|c| c.kind() == "simple_identifier")
                    .collect()
            }
        }
        ("scala", "field_expression") => f(&["field"]),
        ("scala", "function_definition") => f(&["name"]),
        ("scala", "interpolated_string_expression") => f(&["interpolator"]),
        ("scala", "assignment_expression") => {
            if p.parent().is_some_and(|x| x.kind() == "arguments") {
                f(&["left"])
            } else {
                vec![]
            }
        }
        ("scala", "call_expression") => f(&["function"])
            .into_iter()
            .filter(|c| c.kind() == "identifier")
            .collect(),
        ("scala", "instance_expression") => nm(p)
            .into_iter()
            .take(1)
            .filter(|c| c.kind() == "identifier")
            .collect(),
        (
            "dart",
            "unconditional_assignable_selector"
            | "conditional_assignable_selector"
            | "cascade_selector"
            | "label",
        ) => nm(p),
        ("dart", "function_signature" | "constructor_signature") => f(&["name"]),
        _ => vec![],
    }
}

/// Binding targets that declare a variable in the nearest scope, by parent type (None: the type binds nothing).
pub fn binds<'t>(lang: &str, n: Node<'t>) -> Option<Vec<Node<'t>>> {
    let f = |names: &[&str]| names.iter().flat_map(|x| fnodes(n, x)).collect::<Vec<_>>();
    Some(match (lang, n.kind()) {
        ("c" | "cpp", "declaration") => fnodes(n, "declarator")
            .into_iter()
            .flat_map(|d| c_names(Some(d)))
            .collect(),
        ("c" | "cpp", "for_range_loop") => c_names(n.field("declarator")),
        ("python", "assignment" | "for_statement" | "for_in_clause") => f(&["left"]),
        ("python", "named_expression" | "class_definition") => f(&["name"]),
        ("python", "as_pattern") => f(&["alias"]),
        ("go", "short_var_declaration" | "range_clause") => f(&["left"]),
        ("go", "var_spec" | "const_spec") => f(&["name"]),
        (
            "java",
            "variable_declarator"
            | "enhanced_for_statement"
            | "catch_formal_parameter"
            | "resource",
        ) => f(&["name"]),
        ("rust", "let_declaration" | "let_condition" | "for_expression" | "match_arm") => {
            f(&["pattern"])
        }
        (
            "csharp",
            "variable_declarator"
            | "tuple_pattern"
            | "catch_declaration"
            | "declaration_pattern"
            | "declaration_expression",
        ) => f(&["name"]),
        ("csharp", "foreach_statement") => f(&["left"]),
        ("kotlin", "variable_declaration") => nm(n),
        ("kotlin", "catch_block") => nm(n)
            .into_iter()
            .filter(|c| c.kind() == "simple_identifier")
            .take(1)
            .collect(),
        ("ruby", "assignment") => f(&["left"]),
        ("lua", "variable_declaration") => nm(n)
            .into_iter()
            .flat_map(|c| match c.kind() {
                "assignment_statement" => nm(c)
                    .into_iter()
                    .find(|x| x.kind() == "variable_list")
                    .map(nm)
                    .unwrap_or_default(),
                "variable_list" => nm(c),
                _ => vec![],
            })
            .collect(),
        ("lua", "for_generic_clause") => nm(n)
            .into_iter()
            .find(|c| c.kind() == "variable_list")
            .map(nm)
            .unwrap_or_default(),
        ("lua", "for_numeric_clause") => f(&["name"]),
        ("bash", "variable_assignment") => f(&["name"]),
        ("bash", "for_statement") => f(&["variable"]),
        ("bash", "declaration_command") => nm(n)
            .into_iter()
            .filter(|c| c.kind() == "variable_name")
            .collect(),
        ("elixir", "binary_operator") => match elixir_op(n).as_deref() {
            Some("=" | "<-") => n
                .field("left")
                .map(elixir_pattern_names)
                .unwrap_or_default(),
            _ => return None,
        },
        ("elixir", "stab_clause") => {
            let owner = n
                .parent()
                .filter(|p| p.kind() == "do_block")
                .and_then(|b| b.parent());
            match owner {
                Some(o) if elixir_target(o).as_deref() == Some("cond") => vec![],
                Some(o) if o.kind() == "anonymous_function" => return None,
                _ => n.field("left").map(elixir_clause_names).unwrap_or_default(),
            }
        }
        ("ruby", "for") => f(&["pattern"]),
        ("ruby", "exception_variable") => nm(n),
        ("php", "assignment_expression" | "reference_assignment_expression") => f(&["left"]),
        ("php", "catch_clause" | "static_variable_declaration") => f(&["name"]),
        ("php", "foreach_statement") => {
            let body = n.field("body");
            nm(n)
                .into_iter()
                .enumerate()
                .filter(|(i, c)| *i > 0 && !same(Some(*c), body))
                .map(|(_, c)| c)
                .collect()
        }
        ("swift", "property_declaration") => fnodes(n, "name")
            .into_iter()
            .flat_map(|c| swift_names(Some(c)))
            .collect(),
        ("swift", "if_statement" | "guard_statement" | "while_statement") => {
            f(&["bound_identifier"])
        }
        ("swift", "for_statement") => swift_names(n.field("item")),
        ("swift", "catch_block") => swift_names(n.field("error")),
        ("scala", "val_definition" | "var_definition") => scala_names(n.field("pattern"), false),
        ("scala", "case_clause") => scala_names(n.field("pattern"), true),
        ("scala", "enumerator") => {
            if is_generator(n) {
                scala_names(nm(n).into_iter().next(), false)
            } else {
                vec![]
            }
        }
        ("dart", "initialized_variable_definition" | "for_loop_parts") => f(&["name"]),
        ("dart", "catch_parameters") => nm(n),
        _ => return None,
    })
}

/// A call node of a language: Swift subscripts, Scala field reads and Dart member selectors share call node types.
pub fn is_call(lang: &str, n: Node) -> bool {
    if !vocab(lang).calls.contains(&n.kind()) {
        return false;
    }
    match lang {
        "swift" => !swift_subscript(n),
        "scala" => {
            n.kind() != "field_expression"
                || n.field("field")
                    .is_some_and(|f| re!(r"^!!?$").test(&f.text()))
        }
        "dart" => n.kind() != "selector" || nm(n).iter().any(|c| c.kind() == "argument_part"),
        "elixir" => {
            elixir_arguments(n).is_some()
                && !elixir_target(n).is_some_and(|t| ELIXIR_SPECIAL.contains(&t.as_str()))
        }
        "c" | "cpp" => n.kind() != "argument_list" || constructed_type(n).is_some(),
        _ => true,
    }
}

/// The type a C++ declaration constructs with an argument list: std::ifstream for std::ifstream in(path).
fn constructed_type<'t>(args: Node<'t>) -> Option<Node<'t>> {
    let decl = args.parent()?;
    if decl.kind() != "init_declarator" || !same(decl.field("value"), Some(args)) {
        return None;
    }
    let d = decl.parent()?;
    if d.kind() == "declaration" {
        d.field("type")
    } else {
        None
    }
}

/// The object of a member access or element read; outer None when n is neither (a call, another node).
pub fn object_of<'t>(lang: &str, n: Node<'t>) -> Option<Option<Node<'t>>> {
    let of = members(lang, n)?;
    if is_call(lang, n) {
        return None;
    }
    Some(of)
}

fn element_type(t: &str) -> bool {
    matches!(
        t,
        "subscript"
            | "bracket_index_expression"
            | "index_expression"
            | "element_reference"
            | "element_access_expression"
            | "subscript_expression"
            | "indexing_expression"
    )
}

/// An element read: a[i], a[i] in Swift (a subscript call), a Dart index selector.
pub fn is_element(lang: &str, n: Node) -> bool {
    if element_type(n.kind()) {
        return lang != "swift" || swift_subscript(n);
    }
    if lang == "swift" {
        return swift_subscript(n);
    }
    if lang != "dart" || object_of(lang, n).is_none() {
        return false;
    }
    let sel = if n.kind() == "selector" {
        nm(n).into_iter().next()
    } else {
        Some(n)
    };
    sel.is_some_and(|s| nm(s).iter().any(|c| c.kind() == "index_selector"))
}

/// Dart writes a.b.c(x) as sibling nodes; the expressions of a list of siblings are each a primary and the selectors
/// after it, represented by the last. Other languages: the nodes.
pub fn expressions<'t>(lang: &str, nodes: &[Node<'t>]) -> Vec<Node<'t>> {
    if lang != "dart" {
        return nodes.to_vec();
    }
    let mut out: Vec<Node<'t>> = Vec::new();
    for &n in nodes {
        if dart_chain_type(n.kind()) && !out.is_empty() {
            *out.last_mut().unwrap() = n;
        } else {
            out.push(n);
        }
    }
    out
}

/// Source text of an expression; a Dart selector's runs from the start of its chain (request.url for .url).
pub fn chain_text(lang: &str, n: Node) -> String {
    if lang != "dart" || !dart_chain_type(n.kind()) {
        return n.text();
    }
    let Some(parent) = n.parent() else {
        return n.text();
    };
    let mut first = n;
    let mut p = dart_prev(n);
    while let Some(x) = p {
        first = x;
        if !dart_chain_type(x.kind()) {
            break;
        }
        p = dart_prev(x);
    }
    let _ = parent;
    n.source_slice(first.start(), n.end())
}

/// The function_body after a Dart method or function signature: the body lies outside the function node.
pub fn detached_body<'t>(lang: &str, f: Node<'t>) -> Option<Node<'t>> {
    if lang != "dart" || (f.kind() != "method_signature" && f.kind() != "function_signature") {
        return None;
    }
    f.next_named_sibling()
        .filter(|x| x.kind() == "function_body")
}

/// A Dart function_body analyzed with the signature before it.
pub fn is_detached_body(lang: &str, n: Node) -> bool {
    let prev = if n.kind() == "function_body" {
        n.prev_named_sibling()
    } else {
        None
    };
    prev.is_some_and(|p| same(detached_body(lang, p), Some(n)))
}

/// The statements of a Dart function body: its block, or the body itself for an expression body (=> x).
fn dart_body(fb: Option<Node>) -> Option<Node> {
    let fb = fb?;
    let kids = nm(fb);
    if kids.len() == 1 && kids[0].kind() == "block" {
        Some(kids[0])
    } else {
        Some(fb)
    }
}

pub struct SwiftIf<'t> {
    pub conds: Vec<Node<'t>>,
    pub consequence: Option<Node<'t>>,
    pub alternative: Option<Node<'t>>,
}

/// Swift if: the conditions before the brace, the statements of the consequence, and the else statements or else-if.
pub fn swift_if_parts(n: Node) -> SwiftIf {
    let kids = n.children();
    let brace = kids.iter().find(|c| c.kind() == "{");
    let els = kids.iter().find(|c| c.kind() == "else");
    let open = brace.map_or(n.end(), |b| b.start());
    SwiftIf {
        conds: nm(n).into_iter().filter(|c| c.end() <= open).collect(),
        consequence: nm(n).into_iter().find(|c| {
            c.kind() == "statements" && c.start() > open && els.is_none_or(|e| c.end() <= e.start())
        }),
        alternative: els.and_then(|e| nm(n).into_iter().find(|c| c.start() >= e.end())),
    }
}

/// The variables a Rust format string literal inside a macro reads by name (format!("{name}")).
pub fn format_names(lang: &str, n: Node) -> Vec<String> {
    if lang != "rust"
        || (n.kind() != "string_literal" && n.kind() != "raw_string_literal")
        || !n.parent().is_some_and(|p| p.kind() == "token_tree")
    {
        return vec![];
    }
    let text = n.text();
    let r = re!(r"(?<!\{)\{([A-Za-z_][A-Za-z0-9_]*)(?::[^}]*)?\}");
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(m) = r.exec_at(&text, at) {
        out.push(m.get(1).unwrap());
        at = if m.end() == m.start() {
            m.end() + 1
        } else {
            m.end()
        };
    }
    out
}

/// "a.b.c" for a chain's source text: separators read as dots, arguments dropped, Swift/Dart ! and ? unwraps dropped.
pub fn expr_chain(lang: &str, text: &str) -> String {
    if lang == "bash" {
        return text.to_string();
    }
    let chain = syntax_chain(text);
    if lang == "lua" {
        return chain.replace(':', ".");
    }
    if lang == "swift" || lang == "dart" {
        re!(r"[!?]+(?=\.|$)").replace_all(&chain, "")
    } else {
        chain
    }
}

pub fn is_id(lang: &str, n: Option<Node>) -> bool {
    n.is_some_and(|n| vocab(lang).ids.contains(&n.kind()))
}

pub fn is_block(lang: &str, n: Node) -> bool {
    vocab(lang).blocks.contains(&n.kind())
}

/// "request.args.get" for request.args.get("x"): argument lists and subscripts dropped, and every member separator
/// (::, ->, ?., &., \) read as a dot.
pub fn syntax_chain(text: &str) -> String {
    let mut out = String::new();
    let mut depth: i64 = 0;
    for ch in text.chars() {
        if ch == '(' || ch == '[' {
            depth += 1;
        } else if ch == ')' || ch == ']' {
            depth = (depth - 1).max(0);
        } else if depth == 0 {
            out.push(ch);
        }
    }
    let out = js::strip_ws(&out).replace("!!", "");
    let out = member_separators_to_dots(&out);
    out.strip_prefix('.').map(str::to_string).unwrap_or(out)
}

/// Every ::, ?->, ->, ?., &. and \ replaced by a dot, scanning left to right.
fn member_separators_to_dots(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let skip = ["::", "?->", "->", "?.", "&."]
            .iter()
            .find(|t| rest.starts_with(**t))
            .map(|t| t.len())
            .or((c == '\\').then_some(1));
        match skip {
            Some(n) => {
                out.push('.');
                rest = &rest[n..];
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// A Java chain without its package and type arguments: "java.io.File" -> "File".
fn java_chain(chain: &str) -> String {
    let plain = if chain.contains('<') {
        re!(r"<[^<>]*(<[^<>]*>[^<>]*)*>").replace_all(chain, "")
    } else {
        chain.to_string()
    };
    re!(r"^([a-z_$][\w$]*\.){2,}(?=[A-Z])").replace_first(&plain, "")
}

pub struct CallParts<'t> {
    /// Callee access chain: "cursor.execute", "jdbcTemplate.update", "StringBuilder", "$pdo.query", "echo".
    pub chain: String,
    /// Last name of the callee.
    pub member: String,
    /// The called expression, when the call has one.
    pub callee: Option<Node<'t>>,
    /// The object the method is called on, if any.
    pub receiver: Option<Node<'t>>,
    /// Callee text for flow maps: "pool.query", "new URL".
    pub display: String,
    /// Positional arguments (keyword and named arguments excluded); a Ruby or Kotlin trailing block is the last.
    pub positional: Vec<Node<'t>>,
    /// Keyword and named arguments by name.
    pub keywords: IndexMap<String, Node<'t>>,
    /// The values of every argument, in order.
    pub values: Vec<Node<'t>>,
}

fn pseudo_call(t: &str) -> &'static str {
    match t {
        "echo_statement" => "echo",
        "print_intrinsic" => "print",
        "include_expression" => "include",
        "include_once_expression" => "include_once",
        "require_expression" => "require",
        "require_once_expression" => "require_once",
        "shell_command_expression" | "subshell" => "`",
        _ => "",
    }
}

fn sequence(n: Node) -> Vec<Node> {
    if n.kind() == "sequence_expression" {
        nm(n).into_iter().flat_map(sequence).collect()
    } else {
        vec![n]
    }
}

pub fn call_parts<'t>(lang: &str, call: Node<'t>) -> CallParts<'t> {
    let mut callee: Option<Node<'t>> = None;
    let mut receiver: Option<Node<'t>> = None;
    let mut name: Option<String> = None;
    let mut display: Option<String> = None;
    let mut args: Vec<Node<'t>> = Vec::new();
    match call.kind() {
        "method_invocation"
        | "member_call_expression"
        | "nullsafe_member_call_expression"
        | "scoped_call_expression" => {
            receiver = call.field(if call.kind() == "scoped_call_expression" {
                "scope"
            } else {
                "object"
            });
            name = Some(call.field("name").map(|n| n.text()).unwrap_or_default());
            args = named(call.field("arguments"));
        }
        "argument_list" => {
            callee = constructed_type(call);
            args = nm(call);
            display = Some(callee.map(|c| c.text()).unwrap_or_default());
        }
        "object_creation_expression"
        | "instance_expression"
        | "new_expression"
        | "const_object_expression" => {
            let list = call
                .field("arguments")
                .or_else(|| nm(call).into_iter().find(|c| c.kind() == "arguments"));
            callee = call
                .field("type")
                .or_else(|| {
                    nm(call)
                        .into_iter()
                        .find(|c| c.kind() == "name" || c.kind() == "qualified_name")
                })
                .or_else(|| nm(call).into_iter().find(|c| !same(Some(*c), list)));
            args = named(list);
            display = Some(format!(
                "new {}",
                callee.map(|c| c.text()).unwrap_or_default()
            ));
        }
        "field_expression" => {
            // Scala cmd.! and cmd.!!: the receiver is the command
            receiver = call.field("value");
            name = Some(call.field("field").map(|n| n.text()).unwrap_or_default());
            args = receiver.into_iter().collect();
        }
        "selector" | "cascade_section" => {
            // Dart: the argument selector after a name (f(x)), a member (a.f(x)) or a cascade selector (a..f(x))
            args = named(
                named(nm(call).into_iter().find(|c| c.kind() == "argument_part"))
                    .into_iter()
                    .find(|c| c.kind() == "arguments"),
            );
            if call.kind() == "cascade_section" {
                name = Some(
                    named(
                        nm(call)
                            .into_iter()
                            .find(|c| c.kind() == "cascade_selector"),
                    )
                    .into_iter()
                    .find(|c| c.kind() == "identifier")
                    .map(|n| n.text())
                    .unwrap_or_default(),
                );
                let mut target = dart_prev(call);
                while let Some(t) = target.filter(|t| t.kind() == "cascade_section") {
                    target = dart_prev(t);
                }
                receiver = target;
            } else {
                let prev = dart_prev(call);
                let member = match prev {
                    Some(p) if p.kind() == "selector" => nm(p).into_iter().next(),
                    other => other,
                };
                let id = member
                    .filter(|m| m.kind().ends_with("assignable_selector"))
                    .and_then(|m| nm(m).into_iter().find(|c| c.kind() == "identifier"));
                match (prev, id) {
                    (Some(p), Some(id)) => {
                        name = Some(id.text());
                        receiver = dart_prev(p);
                        callee = Some(p);
                        display = Some(chain_text(lang, p));
                    }
                    _ => callee = prev,
                }
            }
        }
        "function_call" => {
            callee = call.field("name");
            args = match call.field("arguments") {
                Some(a) if a.kind() == "arguments" => nm(a),
                Some(a) => vec![a],
                None => vec![],
            };
        }
        "command" => {
            callee = call.field("name");
            args = call.fields("argument");
        }
        "call" if lang == "elixir" => {
            callee = call.field("target");
            args = elixir_args(call)
                .into_iter()
                .flat_map(|a| {
                    if a.kind() == "keywords" {
                        nm(a)
                    } else {
                        vec![a]
                    }
                })
                .collect();
            if let Some(piped) = elixir_piped(call) {
                args.insert(0, piped);
            }
        }
        "call" if lang == "ruby" => {
            receiver = call.field("receiver");
            name = Some(call.field("method").map(|n| n.text()).unwrap_or_default());
            args = named(call.field("arguments"));
            if let Some(b) = call.field("block") {
                args.push(b);
            }
        }
        "call" => {
            callee = call.field("function");
            args = named(call.field("arguments"));
        }
        "call_expression" if lang == "kotlin" || lang == "swift" => {
            let k = nm(call);
            callee = k.first().copied();
            for s in named(k.get(1).copied()) {
                match s.kind() {
                    "value_arguments" => args.extend(nm(s)),
                    "annotated_lambda" => {
                        args.extend(nm(s).into_iter().filter(|c| c.kind() == "lambda_literal"))
                    }
                    // a Swift trailing closure
                    "lambda_literal" => args.push(s),
                    _ => {}
                }
            }
        }
        "call_expression" => {
            callee = call.field("function");
            if let Some(c) = callee.filter(|c| c.kind() == "generic_function") {
                callee = c.field("function");
            }
            args = named(call.field("arguments"));
        }
        "macro_invocation" => {
            callee = call.field("macro");
            args = named(nm(call).into_iter().find(|c| c.kind() == "token_tree"));
        }
        "invocation_expression" | "function_call_expression" => {
            callee = call.field("function");
            args = named(call.field("arguments"));
        }
        t => {
            name = Some(pseudo_call(t).to_string());
            args = nm(call).into_iter().flat_map(sequence).collect();
        }
    }
    let mut chain: String;
    if lang == "scala" && call.kind() == "field_expression" {
        // the receiver may be any expression (a string, Seq(...)): the operator names the call
        chain = name.clone().unwrap();
        display = Some(chain.clone());
    } else if let Some(name) = &name {
        chain = expr_chain(
            lang,
            &format!(
                "{}{}",
                receiver
                    .map(|r| format!("{}.", chain_text(lang, r)))
                    .unwrap_or_default(),
                name
            ),
        );
        // the source text up to the method name: $repo->count, Foo::bar, a.b
        let name_node = call.field(if call.kind() == "call" {
            "method"
        } else {
            "name"
        });
        if display.is_none() {
            display = Some(match (receiver, name_node) {
                (Some(_), Some(nn)) => call.source_slice(call.start(), nn.end()),
                (Some(r), None) => format!("{}.{name}", chain_text(lang, r)),
                _ => name.clone(),
            });
        }
    } else {
        chain = expr_chain(
            lang,
            &callee.map(|c| chain_text(lang, c)).unwrap_or_default(),
        );
        let obj = callee.and_then(|c| object_of(lang, c));
        if let Some(Some(o)) = obj
            && !is_element(lang, callee.unwrap())
        {
            receiver = Some(o);
        }
        if display.is_none() {
            display = Some(callee.map(|c| chain_text(lang, c)).unwrap_or_default());
        }
    }
    if lang == "java" {
        chain = java_chain(&chain);
    }
    let mut positional = Vec::new();
    let mut keywords: IndexMap<String, Node<'t>> = IndexMap::new();
    let mut values = Vec::new();
    for a in args {
        let mut key: Option<String> = None;
        let mut value = a;
        if lang == "python" && a.kind() == "keyword_argument" {
            key = a.field("name").map(|n| n.text());
            value = a.field("value").unwrap_or(a);
        } else if matches!(a.kind(), "argument" | "value_argument" | "named_argument") {
            // C#, PHP, Kotlin, Swift and Dart wrap each argument; a named one (name: x, name = x) carries its name
            let name_node = match a.kind() {
                "named_argument" => named(nm(a).into_iter().next())
                    .into_iter()
                    .find(|c| c.kind() == "identifier"),
                "value_argument" => a.field("name").or_else(|| {
                    if has_token(a, "=") {
                        nm(a).into_iter().next()
                    } else {
                        None
                    }
                }),
                _ => a.field("name"),
            };
            key = name_node.map(|n| n.text());
            let name_parent = name_node.and_then(|n| n.parent());
            value = (if a.kind() == "value_argument" {
                a.field("value")
            } else {
                None
            })
            .or_else(|| {
                nm(a)
                    .into_iter()
                    .rfind(|c| !same(Some(*c), name_node) && !same(Some(*c), name_parent))
            })
            .unwrap_or(a);
        } else if lang == "scala" && a.kind() == "assignment_expression" {
            key = a.field("left").map(|n| n.text());
            value = a.field("right").unwrap_or(a);
        } else if lang == "elixir" && a.kind() == "pair" {
            key = a
                .field("key")
                .map(|k| k.text().trim_end_matches([':', ' ']).to_string());
            value = a.field("value").unwrap_or(a);
        } else if lang == "ruby" && a.kind() == "pair" {
            key = a
                .field("key")
                .map(|k| re!(r"^:|:$", "g").replace_all(&k.text(), ""));
            value = a.field("value").unwrap_or(a);
        }
        let positional_too = key.is_none() || lang == "swift";
        if let Some(k) = key {
            keywords.insert(k, value);
        }
        // a Swift argument label is part of the function's name: labeled arguments are positional too
        if positional_too {
            positional.push(value);
        }
        values.push(value);
    }
    let member = chain
        .rfind('.')
        .map_or(chain.clone(), |i| chain[i + 1..].to_string());
    CallParts {
        chain,
        member,
        callee,
        receiver,
        display: js::collapse_ws(&display.unwrap_or_default()),
        positional,
        keywords,
        values,
    }
}

/// The variable at the root of an access chain or of a builder chain: sql for sql.append(a).append(b), x for x.y[0].
pub fn root_name<'t>(lang: &str, n: Option<Node<'t>>) -> Option<Node<'t>> {
    let mut cur = n;
    while let Some(c) = cur {
        if is_id(lang, Some(c)) {
            return Some(c);
        }
        if matches!(
            c.kind(),
            "parenthesized_expression" | "pointer_expression" | "assignable_expression"
        ) {
            cur = nm(c).last().copied();
        } else if is_call(lang, c) {
            cur = call_parts(lang, c).receiver;
        } else {
            let o = object_of(lang, c)?;
            cur = o;
        }
    }
    None
}

/// The variables a Rust pattern binds: identifiers, not the enum variants and struct names it matches (Some, None).
pub fn pattern_names<'t>(lang: &str, n: Option<Node<'t>>) -> Vec<Node<'t>> {
    let Some(n) = n else { return vec![] };
    if is_id(lang, Some(n)) {
        return if lang == "rust" && n.text().starts_with(|c: char| c.is_ascii_uppercase()) {
            vec![]
        } else {
            vec![n]
        };
    }
    if lang != "rust" {
        return vec![];
    }
    let ty = n.field("type");
    nm(n)
        .into_iter()
        .filter(|c| !same(Some(*c), ty))
        .flat_map(|c| pattern_names(lang, Some(c)))
        .collect()
}

pub struct Param<'t> {
    pub name: Node<'t>,
    pub node: Node<'t>,
    pub value: Option<Node<'t>>,
}

/// Parameter names of a function or lambda node, in order; self/cls included (Python), Rust's self too.
pub fn parameter_nodes<'t>(lang: &str, f: Node<'t>) -> Vec<Param<'t>> {
    if lang == "elixir" {
        return elixir_params(f);
    }
    let mut lists: Vec<Node<'t>> = Vec::new();
    if lang == "go"
        && f.kind() == "method_declaration"
        && let Some(r) = f.field("receiver")
    {
        lists.push(r);
    }
    match lang {
        "kotlin" => lists.extend(f.field("parameters").or_else(|| {
            nm(f).into_iter().find(|c| {
                c.kind() == "function_value_parameters" || c.kind() == "lambda_parameters"
            })
        })),
        // curried and implicit parameter lists: def f(a: A)(implicit b: B)
        "scala" => lists.extend(fnodes(f, "parameters")),
        "swift" => {
            // a function's parameters are its children; a closure's are in its type (or $0, $1)
            if f.kind() == "lambda_literal" {
                lists.extend(named(
                    named(f.field("type"))
                        .into_iter()
                        .find(|c| c.kind() == "lambda_function_type_parameters"),
                ));
            } else {
                lists.push(f);
            }
        }
        "dart" => {
            // a method's signature, a local function's (lambda_expression parameters: function_signature), a closure's list
            let mut sig = if f.kind() == "method_signature" {
                nm(f).into_iter().next().unwrap_or(f)
            } else {
                f
            };
            if let Some(p) = sig
                .field("parameters")
                .filter(|p| p.kind() == "function_signature")
            {
                sig = p;
            }
            if let Some(list) = sig.field("parameters").or_else(|| {
                nm(sig)
                    .into_iter()
                    .find(|c| c.kind() == "formal_parameter_list")
            }) {
                lists.push(list);
                lists.extend(
                    nm(list)
                        .into_iter()
                        .filter(|c| c.kind() == "optional_formal_parameters"),
                );
            }
        }
        "c" | "cpp" => {
            let decl = if f.kind() == "lambda_expression" {
                f.field("declarator")
            } else {
                function_declarator(f.field("declarator"))
            };
            if let Some(list) = decl.and_then(|d| d.field("parameters")) {
                lists.push(list);
            }
        }
        _ => lists.extend(f.field("parameters")),
    }
    let mut out = Vec::new();
    for list in lists {
        if is_id(lang, Some(list)) || list.kind() == "implicit_parameter" {
            out.push(Param {
                name: list,
                node: list,
                value: None,
            });
            continue;
        }
        for param in nm(list) {
            if lang == "swift" && param.kind() != "parameter" && param.kind() != "lambda_parameter"
            {
                continue;
            }
            if param.kind() == "optional_formal_parameters" {
                continue;
            }
            if lang == "c" || lang == "cpp" {
                if let Some(name) =
                    c_name(param.field("declarator")).filter(|n| n.kind() == "identifier")
                {
                    out.push(Param {
                        name,
                        node: param,
                        value: param.field("default_value"),
                    });
                }
                continue;
            }
            if lang == "scala" && param.kind() == "binding" {
                if let Some(name) = param.field("name") {
                    out.push(Param {
                        name,
                        node: param,
                        value: None,
                    });
                }
                continue;
            }
            if is_id(lang, Some(param)) || param.kind() == "implicit_parameter" {
                out.push(Param {
                    name: param,
                    node: param,
                    value: None,
                });
                continue;
            }
            if param.kind() == "self_parameter" {
                if let Some(s) = nm(param).into_iter().find(|c| c.kind() == "self") {
                    out.push(Param {
                        name: s,
                        node: param,
                        value: None,
                    });
                }
                continue;
            }
            let mut names = fnodes(param, "name");
            if lang == "rust" {
                names = pattern_names(lang, param.field("pattern"));
            } else if names.is_empty() {
                let decl = nm(param)
                    .into_iter()
                    .find(|c| c.kind() == "variable_declarator")
                    .and_then(|d| d.field("name"));
                if let Some(id) =
                    decl.or_else(|| nm(param).into_iter().find(|c| is_id(lang, Some(*c))))
                {
                    names.push(id);
                }
            }
            let mut value = param
                .field("value")
                .or_else(|| param.field("default_value"));
            // Swift writes the default after the parameter, Dart inside an optional parameter list: {String b = 'x'}
            let swift_default =
                lang == "swift" && param.next_sibling().is_some_and(|s| s.kind() == "=");
            let dart_default = lang == "dart"
                && list.kind() == "optional_formal_parameters"
                && param
                    .next_named_sibling()
                    .is_some_and(|s| s.kind() != "formal_parameter");
            if swift_default || dart_default {
                value = param.next_named_sibling();
            }
            for name in names {
                if is_id(lang, Some(name)) {
                    out.push(Param {
                        name,
                        node: param,
                        value,
                    });
                }
            }
        }
    }
    out
}

/// The body of a function or lambda: a block, or the expression of an expression body. None without one.
pub fn body_of<'t>(lang: &str, f: Node<'t>) -> Option<Node<'t>> {
    if lang == "elixir" {
        if f.kind() == "anonymous_function" {
            return nm(f)
                .into_iter()
                .find(|c| c.kind() == "stab_clause")
                .and_then(|c| c.field("right"));
        }
        return nm(f)
            .into_iter()
            .find(|c| c.kind() == "do_block")
            .or_else(|| elixir_keyword(f, "do"));
    }
    if let Some(d) = detached_body(lang, f) {
        return dart_body(Some(d));
    }
    if lang == "swift" && f.kind() == "lambda_literal" {
        return nm(f).into_iter().find(|c| c.kind() == "statements");
    }
    // a Scala lambda's body is the expression after its parameters
    if lang == "scala" && f.kind() == "lambda_expression" {
        let params = f.field("parameters");
        return nm(f).into_iter().rfind(|c| !same(Some(*c), params));
    }
    if let Some(body) = f.field("body") {
        if body.kind() == "arrow_expression_clause" {
            return nm(body).into_iter().next();
        }
        if lang == "dart"
            && (body.kind() == "function_expression_body" || body.kind() == "function_body")
        {
            return dart_body(Some(body));
        }
        if lang == "swift" && body.kind() == "function_body" {
            return Some(
                nm(body)
                    .into_iter()
                    .find(|c| c.kind() == "statements")
                    .unwrap_or(body),
            );
        }
        // a Ruby lambda's body is a block node: its statements are the body
        if lang == "ruby" && (body.kind() == "block" || body.kind() == "do_block") {
            return body.field("body");
        }
        return Some(body);
    }
    if lang != "kotlin" {
        return None;
    }
    if f.kind() == "lambda_literal" {
        return nm(f).into_iter().find(|c| c.kind() == "statements");
    }
    let fb = nm(f).into_iter().find(|c| c.kind() == "function_body")?;
    if has_token(fb, "=") {
        return nm(fb).into_iter().next();
    }
    Some(
        nm(fb)
            .into_iter()
            .find(|c| c.kind() == "statements")
            .unwrap_or(fb),
    )
}

/// The value a body yields without a return: an expression body, Rust's tail expression, the last statement of a
/// Ruby body or a Kotlin lambda. None when the body returns only through return statements.
pub fn tail_value<'t>(lang: &str, f: Node<'t>, body: Node<'t>) -> Option<Node<'t>> {
    if !is_block(lang, body) {
        return Some(body);
    }
    let stmts = nm(body);
    if lang == "rust" {
        let last = *stmts.last()?;
        if last.kind() == "expression_statement" {
            return if js::trim(&last.text()).ends_with(';') {
                None
            } else {
                nm(last).into_iter().next()
            };
        }
        return if re!(
            r"^(let_declaration|empty_statement|\w+_item|attribute_item|macro_definition)$"
        )
        .test(last.kind())
        {
            None
        } else {
            Some(last)
        };
    }
    if lang == "ruby"
        || lang == "elixir"
        || (lang == "kotlin" && vocab("kotlin").is_lambda(f.kind()))
    {
        return stmts.into_iter().rfind(|c| {
            !matches!(
                c.kind(),
                "rescue"
                    | "else"
                    | "ensure"
                    | "else_block"
                    | "rescue_block"
                    | "catch_block"
                    | "after_block"
            )
        });
    }
    // a Scala block yields its last expression; a one-expression Swift body or closure yields it
    if lang == "scala" {
        return stmts.into_iter().rfind(|c| {
            !matches!(
                c.kind(),
                "val_definition" | "var_definition" | "function_definition" | "import_declaration"
            )
        });
    }
    if lang == "swift"
        && stmts.len() == 1
        && !re!(r"(_statement|_declaration|^assignment)$").test(stmts[0].kind())
    {
        return Some(stmts[0]);
    }
    None
}

/// How a statement leaves: return, throw (exit included) or jump (break, continue); None when it does not.
pub fn exit_kind(n: Node) -> Option<&'static str> {
    match n.kind() {
        "return_statement" | "return_expression" | "return" => Some("return"),
        "throw_statement" | "raise_statement" | "throw_expression" | "exit_statement" => {
            Some("throw")
        }
        "break_statement"
        | "continue_statement"
        | "break_expression"
        | "continue_expression"
        | "break"
        | "next"
        | "redo"
        | "retry" => Some("jump"),
        "jump_expression" | "control_transfer_statement" => {
            // Kotlin return@label; Swift return, throw, break, continue, fallthrough
            let t = n.children().first().map(|c| c.kind()).unwrap_or("");
            Some(if t.starts_with("return") {
                "return"
            } else if t == "throw" {
                "throw"
            } else {
                "jump"
            })
        }
        _ => None,
    }
}
