//! Declarative per-language tree-sitter queries (src/lang/specs.ts). Capture names:
//! - definitions: @class or @function (the definition node), @name (its name); @container marks a node that
//!   qualifies nested names without being a symbol itself; @body marks a body that is a sibling of the definition.
//! - imports: @import, read by the language's import reader.
//! - calls: @call, @callee, @new on constructor calls, @args (the argument list where the call node has no
//!   arguments field), @receiver.

use super::tree::Node;
use crate::re;

pub struct LanguageSpec {
    pub definitions: &'static str,
    pub imports: &'static str,
    pub calls: &'static str,
    /// Receiver texts that mean "this object".
    pub self_names: &'static [&'static str],
    /// Whether a definition is visible outside its file.
    pub exported: fn(&Node, &str) -> bool,
    /// Field holding a definition's body, used to cut the signature.
    pub body_field: &'static str,
    /// False for a captured call that is not a call site.
    pub is_call: Option<fn(&Node) -> bool>,
}

/// True for the head of an Elixir definition and calls inside module attributes.
fn elixir_non_call(call: &Node) -> bool {
    let mut a = call.parent();
    while let Some(p) = a {
        if p.kind() == "unary_operator" && p.children().first().is_some_and(|c| c.kind() == "@") {
            return true;
        }
        a = p.parent();
    }
    let mut head = *call;
    if let Some(p) = head.parent()
        && p.kind() == "binary_operator"
        && p.field("operator").map(|o| o.text()).as_deref() == Some("when")
    {
        head = p;
    }
    let Some(args) = head.parent() else {
        return false;
    };
    if args.kind() != "arguments"
        || args.named_children().first().map(|c| c.start()) != Some(head.start())
    {
        return false;
    }
    let Some(def) = args.parent() else {
        return false;
    };
    def.kind() == "call"
        && re!("^(def|defp|defmacro|defmacrop|defguard|defguardp|defdelegate)$")
            .test(&def.field("target").map(|t| t.text()).unwrap_or_default())
}

fn has_child_text(n: &Node, types: &[&str], text: &crate::jsre::JsRegex) -> bool {
    n.children()
        .iter()
        .any(|c| types.contains(&c.kind()) && text.test(&c.text()))
}

fn cpp_exported(def: &Node, _: &str) -> bool {
    !has_child_text(def, &["storage_class_specifier"], re!("^static$"))
}

fn always(_: &Node, _: &str) -> bool {
    true
}

const CPP: LanguageSpec = LanguageSpec {
    definitions: r##"
    (function_definition declarator: (function_declarator declarator: (_) @name)) @function
    (function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (_) @name))) @function
    (function_definition declarator: (reference_declarator (function_declarator declarator: (_) @name))) @function
    (class_specifier name: (type_identifier) @name body: (field_declaration_list)) @class
    (struct_specifier name: (type_identifier) @name body: (field_declaration_list)) @class"##,
    imports: r##"(preproc_include) @import"##,
    calls: r##"
    (call_expression function: (identifier) @callee) @call
    (call_expression function: (field_expression field: (field_identifier) @callee)) @call
    (call_expression function: (qualified_identifier name: (identifier) @callee)) @call
    (new_expression type: (type_identifier) @callee) @call @new"##,
    self_names: &["this"],
    exported: cpp_exported,
    body_field: "body",
    is_call: None,
};

const PYTHON: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_definition name: (identifier) @name) @class
      (function_definition name: (identifier) @name) @function"##,
    imports: r##"
      (import_statement) @import
      (import_from_statement) @import"##,
    calls: r##"
      (call function: (identifier) @callee) @call
      (call function: (attribute attribute: (identifier) @callee)) @call"##,
    self_names: &["self", "cls"],
    exported: |_, name| !name.starts_with('_') || re!(r"^__\w+__$").test(name),
    body_field: "body",
    is_call: None,
};

const GO: LanguageSpec = LanguageSpec {
    definitions: r##"
      (function_declaration name: (identifier) @name) @function
      (method_declaration name: (field_identifier) @name) @function
      (method_elem name: (field_identifier) @name) @function
      (type_declaration (type_spec name: (type_identifier) @name type: [(struct_type) (interface_type)])) @class"##,
    imports: r##"(import_spec) @import"##,
    calls: r##"
      (call_expression function: (identifier) @callee) @call
      (call_expression function: (selector_expression field: (field_identifier) @callee)) @call"##,
    self_names: &[],
    exported: |_, name| re!("^[A-Z]").test(name),
    body_field: "body",
    is_call: None,
};

const JAVA: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_declaration name: (identifier) @name) @class
      (interface_declaration name: (identifier) @name) @class
      (enum_declaration name: (identifier) @name) @class
      (record_declaration name: (identifier) @name) @class
      (method_declaration name: (identifier) @name) @function
      (constructor_declaration name: (identifier) @name) @function"##,
    imports: r##"(import_declaration) @import"##,
    calls: r##"
      (method_invocation name: (identifier) @callee) @call
      (object_creation_expression type: (type_identifier) @callee) @call @new"##,
    self_names: &["this", "super"],
    exported: |def, _| {
        has_child_text(def, &["modifiers"], re!(r"\bpublic\b"))
            || def
                .parent()
                .and_then(|p| p.parent())
                .is_some_and(|g| g.kind() == "interface_declaration")
    },
    body_field: "body",
    is_call: None,
};

const RUST: LanguageSpec = LanguageSpec {
    definitions: r##"
      (function_item name: (identifier) @name) @function
      (function_signature_item name: (identifier) @name) @function
      (struct_item name: (type_identifier) @name) @class
      (enum_item name: (type_identifier) @name) @class
      (trait_item name: (type_identifier) @name) @class
      (impl_item type: [(type_identifier) (generic_type type: (type_identifier))] @name) @container"##,
    imports: r##"
      (use_declaration) @import
      (mod_item) @import"##,
    calls: r##"
      (call_expression function: (identifier) @callee) @call
      (call_expression function: (field_expression field: (field_identifier) @callee)) @call
      (call_expression function: (scoped_identifier name: (identifier) @callee)) @call"##,
    self_names: &["self", "Self"],
    exported: |def, _| {
        def.children()
            .iter()
            .any(|c| c.kind() == "visibility_modifier")
    },
    body_field: "body",
    is_call: None,
};

const RUBY: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class name: (_) @name) @class
      (module name: (_) @name) @class
      (method name: (_) @name) @function
      (singleton_method name: (_) @name) @function"##,
    imports: r##"(call method: (identifier) arguments: (argument_list (string))) @import"##,
    calls: r##"(call method: (identifier) @callee) @call"##,
    self_names: &["self"],
    exported: always,
    body_field: "body",
    is_call: None,
};

const PHP: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_declaration name: (name) @name) @class
      (interface_declaration name: (name) @name) @class
      (trait_declaration name: (name) @name) @class
      (function_definition name: (name) @name) @function
      (method_declaration name: (name) @name) @function"##,
    imports: r##"
      (namespace_use_declaration) @import
      (require_expression) @import
      (require_once_expression) @import
      (include_expression) @import
      (include_once_expression) @import"##,
    calls: r##"
      (function_call_expression function: [(name) (qualified_name)] @callee) @call
      (member_call_expression name: (name) @callee) @call
      (scoped_call_expression name: (name) @callee) @call
      (object_creation_expression [(name) (qualified_name)] @callee) @call @new"##,
    self_names: &["$this", "self", "static", "parent"],
    exported: |def, _| !has_child_text(def, &["visibility_modifier"], re!("^(private|protected)$")),
    body_field: "body",
    is_call: None,
};

const CSHARP: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_declaration name: (identifier) @name) @class
      (interface_declaration name: (identifier) @name) @class
      (struct_declaration name: (identifier) @name) @class
      (record_declaration name: (identifier) @name) @class
      (method_declaration name: (identifier) @name) @function
      (constructor_declaration name: (identifier) @name) @function"##,
    imports: r##"(using_directive) @import"##,
    calls: r##"
      (invocation_expression function: (identifier) @callee) @call
      (invocation_expression function: (member_access_expression name: (identifier) @callee)) @call
      (object_creation_expression type: (identifier) @callee) @call @new"##,
    self_names: &["this", "base"],
    exported: |def, _| has_child_text(def, &["modifier"], re!("^public$")),
    body_field: "body",
    is_call: None,
};

const BASH: LanguageSpec = LanguageSpec {
    definitions: r##"(function_definition name: (word) @name) @function"##,
    imports: r##"(command name: (command_name (word)) argument: (_)) @import"##,
    calls: r##"(command name: (command_name (word) @callee)) @call"##,
    self_names: &[],
    exported: always,
    body_field: "body",
    is_call: None,
};

const KOTLIN: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_declaration (type_identifier) @name) @class
      (object_declaration (type_identifier) @name) @class
      (function_declaration (simple_identifier) @name) @function"##,
    imports: r##"(import_header) @import"##,
    calls: r##"
      (call_expression . (simple_identifier) @callee (call_suffix) @args) @call
      (call_expression . (navigation_expression . (_) @receiver . (navigation_suffix (simple_identifier) @callee)) (call_suffix) @args) @call"##,
    self_names: &["this"],
    exported: |def, _| !has_child_text(def, &["modifiers"], re!(r"\bprivate\b")),
    body_field: "body",
    is_call: None,
};

const SWIFT: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_declaration declaration_kind: ["class" "struct" "enum" "actor"] name: (type_identifier) @name) @class
      (class_declaration declaration_kind: "extension" name: (user_type) @name) @container
      (protocol_declaration name: (type_identifier) @name) @class
      (function_declaration name: (simple_identifier) @name) @function
      (protocol_function_declaration name: (simple_identifier) @name) @function
      (init_declaration "init" @name) @function"##,
    imports: r##"(import_declaration) @import"##,
    calls: r##"
      (call_expression . (simple_identifier) @callee (call_suffix) @args) @call
      (call_expression . (navigation_expression target: (_) @receiver suffix: (navigation_suffix suffix: (simple_identifier) @callee)) (call_suffix) @args) @call"##,
    self_names: &["self"],
    exported: |def, _| !has_child_text(def, &["modifiers"], re!(r"\b(private|fileprivate)\b")),
    body_field: "body",
    is_call: None,
};

const SCALA: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_definition name: (identifier) @name) @class
      (object_definition name: (identifier) @name) @class
      (trait_definition name: (identifier) @name) @class
      (function_definition name: (identifier) @name) @function
      (function_declaration name: (identifier) @name) @function"##,
    imports: r##"(import_declaration) @import"##,
    calls: r##"
      (call_expression function: (identifier) @callee) @call
      (call_expression function: (field_expression field: (identifier) @callee)) @call"##,
    self_names: &["this"],
    exported: |def, _| !has_child_text(def, &["modifiers"], re!(r"\bprivate\b")),
    body_field: "body",
    is_call: None,
};

const DART: LanguageSpec = LanguageSpec {
    definitions: r##"
      (class_definition name: (identifier) @name) @class
      (mixin_declaration (identifier) @name) @class
      (extension_declaration name: (identifier) @name) @class
      (enum_declaration name: (identifier) @name) @class
      (class_body
        (method_signature [(function_signature name: (identifier) @name) (getter_signature name: (identifier) @name) (setter_signature name: (identifier) @name)]) @function
        .
        (function_body) @body)
      (extension_body
        (method_signature [(function_signature name: (identifier) @name) (getter_signature name: (identifier) @name) (setter_signature name: (identifier) @name)]) @function
        .
        (function_body) @body)
      (class_body (declaration (function_signature name: (identifier) @name)) @function)
      (program
        [(function_signature name: (identifier) @name) (getter_signature name: (identifier) @name) (setter_signature name: (identifier) @name)] @function
        .
        (function_body) @body)"##,
    imports: r##"(import_specification) @import"##,
    calls: r##"
      (_ (identifier) @callee . (selector (argument_part (arguments) @args)) @call)
      (_ (_) @receiver . (selector [(unconditional_assignable_selector (identifier) @callee) (conditional_assignable_selector (identifier) @callee)]) . (selector (argument_part (arguments) @args)) @call)
      (_ (_) @receiver . (unconditional_assignable_selector (identifier) @callee) . (selector (argument_part (arguments) @args)) @call)"##,
    self_names: &["this"],
    exported: |_, name| !name.starts_with('_'),
    body_field: "body",
    is_call: None,
};

const ELIXIR: LanguageSpec = LanguageSpec {
    definitions: r##"
      (call target: (identifier) @kw (#eq? @kw "defmodule") (arguments . (alias) @name)) @class
      (call
        target: (identifier) @kw (#match? @kw "^(def|defp|defmacro|defmacrop)$")
        (arguments . [(call target: (identifier) @name) (binary_operator left: (call target: (identifier) @name)) (identifier) @name])) @function"##,
    imports: r##"
      (call target: (identifier) @kw (#match? @kw "^(alias|import|require|use)$")) @import
      (call target: (dot left: [(alias) (atom)] @import))"##,
    calls: r##"
      (call target: (identifier) @callee (#not-match? @callee "^(def|defp|defmacro|defmacrop|defguard|defguardp|defdelegate|defmodule|defprotocol|defimpl|defstruct|defexception|defoverridable|alias|import|require|use|quote|unquote|case|cond|if|unless|with|for|try|receive|fn|raise|reraise|throw)$")) @call
      (call target: (dot left: (_) @receiver right: (identifier) @callee)) @call"##,
    self_names: &["__MODULE__"],
    exported: |def, _| !re!("p$").test(&def.field("target").map(|t| t.text()).unwrap_or_default()),
    body_field: "body",
    is_call: Some(|call| !elixir_non_call(call)),
};

const LUA: LanguageSpec = LanguageSpec {
    definitions: r##"
      (function_declaration name: [(identifier) (dot_index_expression) (method_index_expression)] @name) @function
      (assignment_statement (variable_list . name: [(dot_index_expression) (method_index_expression)] @name) (expression_list . value: (function_definition))) @function
      (chunk (variable_declaration (assignment_statement (variable_list . name: (identifier) @name) (expression_list . value: (table_constructor)))) @class)
      (chunk (assignment_statement (variable_list . name: (identifier) @name) (expression_list . value: (table_constructor))) @class)"##,
    imports: r##"(function_call name: (identifier) @fn (#eq? @fn "require")) @import"##,
    calls: r##"
      (function_call name: (identifier) @callee) @call
      (function_call name: (dot_index_expression table: (_) @receiver field: (identifier) @callee)) @call
      (function_call name: (method_index_expression table: (_) @receiver method: (identifier) @callee)) @call"##,
    self_names: &["self"],
    exported: |def, _| {
        def.kind() == "variable_declaration" || !def.children().iter().any(|c| c.kind() == "local")
    },
    body_field: "body",
    is_call: None,
};

/// The spec of a syntax language.
pub fn spec(lang: &str) -> &'static LanguageSpec {
    try_spec(lang).unwrap_or_else(|| panic!("no spec for {lang}"))
}

/// The spec of a language, None for languages without one (SPECS[lang] === undefined).
pub fn try_spec(lang: &str) -> Option<&'static LanguageSpec> {
    Some(match lang {
        "python" => &PYTHON,
        "go" => &GO,
        "java" => &JAVA,
        "rust" => &RUST,
        "ruby" => &RUBY,
        "php" => &PHP,
        "csharp" => &CSHARP,
        "bash" => &BASH,
        "kotlin" => &KOTLIN,
        "swift" => &SWIFT,
        "scala" => &SCALA,
        "dart" => &DART,
        "elixir" => &ELIXIR,
        "lua" => &LUA,
        "cpp" | "c" => &CPP,
        _ => return None,
    })
}
