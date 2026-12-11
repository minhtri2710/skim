import type { Node } from "@vscode/tree-sitter-wasm";
import type { SyntaxLanguage } from "./registry.ts";

/**
 * Declarative per-language tree-sitter queries. Capture names:
 * - definitions: @class or @function (the definition node), @name (its name); @container marks a node
 *   that qualifies nested names without being a symbol itself (a Rust impl block, a Swift extension);
 *   @body marks a body that is a sibling of the definition node (Dart), so the definition spans both.
 * - imports: @import (the import statement or call), read by the language's import reader.
 * - calls: @call (the call node), @callee (the called name), @new on constructor calls, @args (the argument
 *   list where the call node has no arguments field), @receiver (the receiver).
 * A language whose calls query uses @receiver takes receivers from that capture only; otherwise the receiver of
 * a member call is a receiver field of the callee's parent.
 */
export interface LanguageSpec {
  definitions: string;
  imports: string;
  calls: string;
  /** Receiver texts that mean "this object": calls through them resolve in the enclosing class first. */
  selfNames: readonly string[];
  /** Whether a definition is visible outside its file. */
  exported(def: Node, name: string): boolean;
  /** Field holding a definition's body, used to cut the signature. */
  bodyField: string;
  /** False for a captured call that is not a call site (an Elixir def head, a module attribute). */
  isCall?(call: Node): boolean;
}

const ELIXIR_DEFS = /^(def|defp|defmacro|defmacrop|defguard|defguardp|defdelegate)$/;
const ELIXIR_FORMS =
  "^(def|defp|defmacro|defmacrop|defguard|defguardp|defdelegate|defmodule|defprotocol|defimpl|defstruct|defexception|defoverridable|alias|import|require|use|quote|unquote|case|cond|if|unless|with|for|try|receive|fn|raise|reraise|throw)$";

/** True for the head of an Elixir definition (def f(x), def f(x) when ...) and calls inside module attributes. */
function elixirNonCall(call: Node): boolean {
  for (let a = call.parent; a; a = a.parent) if (a.type === "unary_operator" && a.children[0]?.type === "@") return true;
  let head = call;
  if (head.parent?.type === "binary_operator" && head.parent.childForFieldName("operator")?.text === "when") head = head.parent;
  const args = head.parent;
  if (args?.type !== "arguments" || args.namedChildren[0]?.startIndex !== head.startIndex) return false;
  const def = args.parent;
  return def?.type === "call" && ELIXIR_DEFS.test(def.childForFieldName("target")?.text ?? "");
}



const hasChildText = (n: Node, types: readonly string[], text: RegExp) =>
  n.children.some((c) => c !== null && types.includes(c.type) && text.test(c.text));
const notPrivate = (re: RegExp) => (def: Node) => !hasChildText(def, ["modifiers"], re);

const CPP: LanguageSpec = {
  definitions: `
    (function_definition declarator: (function_declarator declarator: (_) @name)) @function
    (function_definition declarator: (pointer_declarator declarator: (function_declarator declarator: (_) @name))) @function
    (function_definition declarator: (reference_declarator (function_declarator declarator: (_) @name))) @function
    (class_specifier name: (type_identifier) @name body: (field_declaration_list)) @class
    (struct_specifier name: (type_identifier) @name body: (field_declaration_list)) @class`,
  imports: `(preproc_include) @import`,
  calls: `
    (call_expression function: (identifier) @callee) @call
    (call_expression function: (field_expression field: (field_identifier) @callee)) @call
    (call_expression function: (qualified_identifier name: (identifier) @callee)) @call
    (new_expression type: (type_identifier) @callee) @call @new`,
  selfNames: ["this"],
  exported: (def) => !hasChildText(def, ["storage_class_specifier"], /^static$/),
  bodyField: "body",
};

export const SPECS: Record<SyntaxLanguage, LanguageSpec> = {
  python: {
    definitions: `
      (class_definition name: (identifier) @name) @class
      (function_definition name: (identifier) @name) @function`,
    imports: `
      (import_statement) @import
      (import_from_statement) @import`,
    calls: `
      (call function: (identifier) @callee) @call
      (call function: (attribute attribute: (identifier) @callee)) @call`,
    selfNames: ["self", "cls"],
    exported: (_def, name) => !name.startsWith("_") || /^__\w+__$/.test(name),
    bodyField: "body",
  },
  go: {
    definitions: `
      (function_declaration name: (identifier) @name) @function
      (method_declaration name: (field_identifier) @name) @function
      (method_elem name: (field_identifier) @name) @function
      (type_declaration (type_spec name: (type_identifier) @name type: [(struct_type) (interface_type)])) @class`,
    imports: `(import_spec) @import`,
    calls: `
      (call_expression function: (identifier) @callee) @call
      (call_expression function: (selector_expression field: (field_identifier) @callee)) @call`,
    selfNames: [],
    exported: (_def, name) => /^[A-Z]/.test(name),
    bodyField: "body",
  },
  java: {
    definitions: `
      (class_declaration name: (identifier) @name) @class
      (interface_declaration name: (identifier) @name) @class
      (enum_declaration name: (identifier) @name) @class
      (record_declaration name: (identifier) @name) @class
      (method_declaration name: (identifier) @name) @function
      (constructor_declaration name: (identifier) @name) @function`,
    imports: `(import_declaration) @import`,
    calls: `
      (method_invocation name: (identifier) @callee) @call
      (object_creation_expression type: (type_identifier) @callee) @call @new`,
    selfNames: ["this", "super"],
    exported: (def) => hasChildText(def, ["modifiers"], /\bpublic\b/) || def.parent?.parent?.type === "interface_declaration",
    bodyField: "body",
  },
  rust: {
    definitions: `
      (function_item name: (identifier) @name) @function
      (function_signature_item name: (identifier) @name) @function
      (struct_item name: (type_identifier) @name) @class
      (enum_item name: (type_identifier) @name) @class
      (trait_item name: (type_identifier) @name) @class
      (impl_item type: [(type_identifier) (generic_type type: (type_identifier))] @name) @container`,
    imports: `
      (use_declaration) @import
      (mod_item) @import`,
    calls: `
      (call_expression function: (identifier) @callee) @call
      (call_expression function: (field_expression field: (field_identifier) @callee)) @call
      (call_expression function: (scoped_identifier name: (identifier) @callee)) @call`,
    selfNames: ["self", "Self"],
    exported: (def) => def.children.some((c) => c?.type === "visibility_modifier"),
    bodyField: "body",
  },
  ruby: {
    definitions: `
      (class name: (_) @name) @class
      (module name: (_) @name) @class
      (method name: (_) @name) @function
      (singleton_method name: (_) @name) @function`,
    imports: `(call method: (identifier) arguments: (argument_list (string))) @import`,
    calls: `(call method: (identifier) @callee) @call`,
    selfNames: ["self"],
    exported: () => true,
    bodyField: "body",
  },
  php: {
    definitions: `
      (class_declaration name: (name) @name) @class
      (interface_declaration name: (name) @name) @class
      (trait_declaration name: (name) @name) @class
      (function_definition name: (name) @name) @function
      (method_declaration name: (name) @name) @function`,
    imports: `
      (namespace_use_declaration) @import
      (require_expression) @import
      (require_once_expression) @import
      (include_expression) @import
      (include_once_expression) @import`,
    calls: `
      (function_call_expression function: [(name) (qualified_name)] @callee) @call
      (member_call_expression name: (name) @callee) @call
      (scoped_call_expression name: (name) @callee) @call
      (object_creation_expression [(name) (qualified_name)] @callee) @call @new`,
    selfNames: ["$this", "self", "static", "parent"],
    exported: (def) => !hasChildText(def, ["visibility_modifier"], /^(private|protected)$/),
    bodyField: "body",
  },
  csharp: {
    definitions: `
      (class_declaration name: (identifier) @name) @class
      (interface_declaration name: (identifier) @name) @class
      (struct_declaration name: (identifier) @name) @class
      (record_declaration name: (identifier) @name) @class
      (method_declaration name: (identifier) @name) @function
      (constructor_declaration name: (identifier) @name) @function`,
    imports: `(using_directive) @import`,
    calls: `
      (invocation_expression function: (identifier) @callee) @call
      (invocation_expression function: (member_access_expression name: (identifier) @callee)) @call
      (object_creation_expression type: (identifier) @callee) @call @new`,
    selfNames: ["this", "base"],
    exported: (def) => hasChildText(def, ["modifier"], /^public$/),
    bodyField: "body",
  },
  cpp: CPP,
  c: CPP,
  bash: {
    definitions: `(function_definition name: (word) @name) @function`,
    imports: `(command name: (command_name (word)) argument: (_)) @import`,
    calls: `(command name: (command_name (word) @callee)) @call`,
    selfNames: [],
    exported: () => true,
    bodyField: "body",
  },
  kotlin: {
    definitions: `
      (class_declaration (type_identifier) @name) @class
      (object_declaration (type_identifier) @name) @class
      (function_declaration (simple_identifier) @name) @function`,
    imports: `(import_header) @import`,
    calls: `
      (call_expression . (simple_identifier) @callee (call_suffix) @args) @call
      (call_expression . (navigation_expression . (_) @receiver . (navigation_suffix (simple_identifier) @callee)) (call_suffix) @args) @call`,
    selfNames: ["this"],
    exported: notPrivate(/\bprivate\b/),
    bodyField: "body",
  },
  swift: {
    definitions: `
      (class_declaration declaration_kind: ["class" "struct" "enum" "actor"] name: (type_identifier) @name) @class
      (class_declaration declaration_kind: "extension" name: (user_type) @name) @container
      (protocol_declaration name: (type_identifier) @name) @class
      (function_declaration name: (simple_identifier) @name) @function
      (protocol_function_declaration name: (simple_identifier) @name) @function
      (init_declaration "init" @name) @function`,
    imports: `(import_declaration) @import`,
    calls: `
      (call_expression . (simple_identifier) @callee (call_suffix) @args) @call
      (call_expression . (navigation_expression target: (_) @receiver suffix: (navigation_suffix suffix: (simple_identifier) @callee)) (call_suffix) @args) @call`,
    selfNames: ["self"],
    exported: notPrivate(/\b(private|fileprivate)\b/),
    bodyField: "body",
  },
  scala: {
    definitions: `
      (class_definition name: (identifier) @name) @class
      (object_definition name: (identifier) @name) @class
      (trait_definition name: (identifier) @name) @class
      (function_definition name: (identifier) @name) @function
      (function_declaration name: (identifier) @name) @function`,
    imports: `(import_declaration) @import`,
    calls: `
      (call_expression function: (identifier) @callee) @call
      (call_expression function: (field_expression field: (identifier) @callee)) @call`,
    selfNames: ["this"],
    exported: notPrivate(/\bprivate\b/),
    bodyField: "body",
  },
  dart: {
    definitions: `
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
        (function_body) @body)`,
    imports: `(import_specification) @import`,
    // a call is a selector with arguments after the called name: the name is a primary or the last member selector
    calls: `
      (_ (identifier) @callee . (selector (argument_part (arguments) @args)) @call)
      (_ (_) @receiver . (selector [(unconditional_assignable_selector (identifier) @callee) (conditional_assignable_selector (identifier) @callee)]) . (selector (argument_part (arguments) @args)) @call)
      (_ (_) @receiver . (unconditional_assignable_selector (identifier) @callee) . (selector (argument_part (arguments) @args)) @call)`,
    selfNames: ["this"],
    exported: (_def, name) => !name.startsWith("_"),
    bodyField: "body",
  },
  elixir: {
    definitions: `
      (call target: (identifier) @kw (#eq? @kw "defmodule") (arguments . (alias) @name)) @class
      (call
        target: (identifier) @kw (#match? @kw "^(def|defp|defmacro|defmacrop)$")
        (arguments . [(call target: (identifier) @name) (binary_operator left: (call target: (identifier) @name)) (identifier) @name])) @function`,
    imports: `
      (call target: (identifier) @kw (#match? @kw "^(alias|import|require|use)$")) @import
      (call target: (dot left: [(alias) (atom)] @import))`,
    calls: `
      (call target: (identifier) @callee (#not-match? @callee "${ELIXIR_FORMS}")) @call
      (call target: (dot left: (_) @receiver right: (identifier) @callee)) @call`,
    selfNames: ["__MODULE__"],
    exported: (def) => !/p$/.test(def.childForFieldName("target")?.text ?? ""),
    bodyField: "body",
    isCall: (call) => !elixirNonCall(call),
  },
  lua: {
    // a module-level table (local M = {}) is the class its M.f and M:f functions are members of
    definitions: `
      (function_declaration name: [(identifier) (dot_index_expression) (method_index_expression)] @name) @function
      (assignment_statement (variable_list . name: [(dot_index_expression) (method_index_expression)] @name) (expression_list . value: (function_definition))) @function
      (chunk (variable_declaration (assignment_statement (variable_list . name: (identifier) @name) (expression_list . value: (table_constructor)))) @class)
      (chunk (assignment_statement (variable_list . name: (identifier) @name) (expression_list . value: (table_constructor))) @class)`,
    imports: `(function_call name: (identifier) @fn (#eq? @fn "require")) @import`,
    calls: `
      (function_call name: (identifier) @callee) @call
      (function_call name: (dot_index_expression table: (_) @receiver field: (identifier) @callee)) @call
      (function_call name: (method_index_expression table: (_) @receiver method: (identifier) @callee)) @call`,
    selfNames: ["self"],
    // local function f and local t = {} are file-private; a module table is what the file returns
    exported: (def) => def.type === "variable_declaration" || !def.children.some((c) => c?.type === "local"),
    bodyField: "body",
  },
};
