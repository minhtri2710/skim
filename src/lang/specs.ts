import type { Node } from "@vscode/tree-sitter-wasm";
import type { SyntaxLanguage } from "./registry.ts";

/**
 * Declarative per-language tree-sitter queries. Capture names:
 * - definitions: @class or @function (the definition node), @name (its name); @container marks a node
 *   that qualifies nested names without being a symbol itself (a Rust impl block).
 * - imports: @import (the import statement or call), read by the language's import reader.
 * - calls: @call (the call node), @callee (the called name), @new on constructor calls.
 * Receivers are not captured: the receiver of a member call is the first named child of the callee's parent.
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
}

const hasChildText = (n: Node, types: readonly string[], text: RegExp) =>
  n.children.some((c) => c !== null && types.includes(c.type) && text.test(c.text));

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
};
