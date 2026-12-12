import type { Node } from "@vscode/tree-sitter-wasm";
import type { Language, SyntaxLanguage } from "../lang/registry.ts";

/**
 * The node vocabulary of the tree-sitter languages with statement-level analysis (slices, flow maps, taint):
 * which nodes call, access members, assign, declare functions, and which identifiers are not value reads.
 */

export type StatementLanguage = Extract<SyntaxLanguage, "python" | "go" | "java" | "rust" | "csharp" | "kotlin" | "ruby" | "php">;

export const STATEMENT_LANGUAGES: readonly StatementLanguage[] = ["csharp", "go", "java", "kotlin", "php", "python", "ruby", "rust"];
const STATEMENT_SET: ReadonlySet<Language> = new Set(STATEMENT_LANGUAGES);

export function isStatementLanguage(lang: Language | null): lang is StatementLanguage {
  return lang !== null && STATEMENT_SET.has(lang);
}

/** Children of a node in one role. */
type Children = (n: Node) => Node[];

/** An assignment: the targets, the value, and whether the value combines with the old one (+=, .=, ||=). */
export interface Assign {
  left: Node[];
  right: Node | null;
  augmented: boolean;
}

export interface Vocab {
  /** Variable references: identifier, simple_identifier (Kotlin), variable_name ($x), instance_variable (@x), self (Rust). */
  ids: ReadonlySet<string>;
  /** Named definitions with parameters and a body. */
  functions: ReadonlySet<string>;
  /** Anonymous functions inside expressions (Ruby blocks included). */
  lambdas: ReadonlySet<string>;
  classes: ReadonlySet<string>;
  /** Field and property declarations that are symbols of their own. */
  fields: ReadonlySet<string>;
  /** Call nodes (see callParts): calls, constructor calls, macros, and the output statements and shell literals sinks match. */
  calls: ReadonlySet<string>;
  /** Member access and element read node types: their object. */
  members: Readonly<Record<string, (n: Node) => Node | null>>;
  /** Assignment-like node types. */
  assigns: Readonly<Record<string, (n: Node) => Assign>>;
  /** Increments: the target, null when the node is no increment (Kotlin x!!). */
  updates: Readonly<Record<string, (n: Node) => Node | null>>;
  /** Conditional expressions: the condition and the alternatives. */
  conditionals: Readonly<Record<string, (n: Node) => { condition: Node | null; branches: Node[] }>>;
  /** Identifiers that are not value reads, by parent type. */
  notRead: Readonly<Record<string, Children>>;
  /** Binding targets that declare a variable in the nearest scope, by parent type (pattern containers are walked). */
  binds: Readonly<Record<string, Children>>;
  /** Nodes that open a variable scope. */
  scopes: RegExp;
  /** Variables belong to the enclosing function (Python, Ruby, PHP), not to the block that assigns them. */
  functionScoped: boolean;
  /** Statement lists. */
  blocks: ReadonlySet<string>;
  /** Calls that never return (an early exit like return or throw). */
  exits: RegExp;
  /** Subtrees without value reads (types, annotations, parameter lists of lambdas). */
  skip: ReadonlySet<string>;
  /** Comprehensions: names their for clauses bind are local to them. */
  comprehensions: ReadonlySet<string>;
  /** Methods that change their receiver (builders, collections). */
  mutating: RegExp;
}

export function named(n: Node | null | undefined): Node[] {
  return n ? n.namedChildren.filter((c): c is Node => c !== null && !/comment/.test(c.type)) : [];
}

function fieldNodes(n: Node, field: string): Node[] {
  return n.childrenForFieldName(field).filter((c): c is Node => c !== null);
}

const field = (name: string) => (n: Node) => n.childForFieldName(name);
const fieldsOf =
  (...names: string[]): Children =>
  (n) =>
    names.flatMap((f) => fieldNodes(n, f));
const firstNamed = (n: Node): Node | null => named(n)[0] ?? null;
const allNamed: Children = (n) => named(n);
const hasToken = (n: Node, token: string) => n.children.some((c) => c !== null && !c.isNamed && c.type === token);

/** The operator of an assignment ("=", "+=", ":="), null when it has none. */
function operatorOf(n: Node): string | null {
  const op = n.childForFieldName("operator");
  if (op) return op.text;
  for (const c of n.children) if (c && !c.isNamed && /=$/.test(c.type)) return c.type;
  return null;
}

/** The value after the "=" (or "+=") of a node without a value field. */
function valueAfterEq(n: Node): Node | null {
  let seen = false;
  for (const c of n.children) {
    if (!c) continue;
    if (!seen) seen = !c.isNamed && /=$/.test(c.type);
    else if (c.isNamed && !/comment/.test(c.type)) return c;
  }
  return null;
}

const assignBy =
  (left: string, right: string) =>
  (n: Node): Assign => {
    const op = operatorOf(n);
    return { left: fieldNodes(n, left), right: n.childForFieldName(right), augmented: op !== null && op !== "=" && op !== ":=" };
  };

/** x++ and --x: the operand; null for other unary operators. */
const increment = (n: Node): Node | null => (hasToken(n, "++") || hasToken(n, "--") ? (named(n)[0] ?? null) : null);

const ternary = (yes: string) => (n: Node) => {
  const condition = n.childForFieldName("condition");
  const consequence = n.childForFieldName(yes);
  // PHP a ?: b yields the condition itself when it holds
  const branches = [consequence ?? condition, n.childForFieldName("alternative")].filter((x): x is Node => x !== null);
  return { condition: consequence ? condition : null, branches };
};

export const VOCAB: Record<StatementLanguage, Vocab> = {
  python: {
    ids: new Set(["identifier"]),
    functions: new Set(["function_definition"]),
    lambdas: new Set(["lambda"]),
    classes: new Set(["class_definition"]),
    fields: new Set(),
    calls: new Set(["call"]),
    members: { attribute: field("object"), subscript: field("value") },
    assigns: {
      assignment: assignBy("left", "right"),
      augmented_assignment: assignBy("left", "right"),
      named_expression: assignBy("name", "value"),
    },
    updates: {},
    conditionals: {
      conditional_expression: (n) => {
        const [a, c, b] = named(n);
        return { condition: c ?? null, branches: [a, b].filter((x): x is Node => x !== undefined) };
      },
    },
    notRead: { attribute: fieldsOf("attribute"), keyword_argument: fieldsOf("name"), function_definition: fieldsOf("name"), class_definition: fieldsOf("name") },
    binds: {
      assignment: fieldsOf("left"),
      named_expression: fieldsOf("name"),
      for_statement: fieldsOf("left"),
      for_in_clause: fieldsOf("left"),
      as_pattern: fieldsOf("alias"),
      class_definition: fieldsOf("name"),
    },
    scopes: /^(function_definition|lambda|list_comprehension|set_comprehension|dictionary_comprehension|generator_expression|module)$/,
    functionScoped: true,
    blocks: new Set(["block"]),
    exits: /^(abort|sys\.exit)$/,
    skip: new Set(["type", "lambda_parameters", "parameters", "decorator", "import_statement", "import_from_statement", "global_statement", "nonlocal_statement"]),
    comprehensions: new Set(["list_comprehension", "set_comprehension", "dictionary_comprehension", "generator_expression"]),
    mutating: /^(append|extend|insert|update|add|setdefault|remove|discard|pop|clear|sort|reverse|write|writelines)$/,
  },
  go: {
    ids: new Set(["identifier"]),
    functions: new Set(["function_declaration", "method_declaration"]),
    lambdas: new Set(["func_literal"]),
    classes: new Set(["type_declaration"]),
    fields: new Set(["field_declaration"]),
    calls: new Set(["call_expression"]),
    members: { selector_expression: field("operand"), index_expression: field("operand"), slice_expression: field("operand") },
    assigns: {
      short_var_declaration: assignBy("left", "right"),
      assignment_statement: assignBy("left", "right"),
      var_spec: assignBy("name", "value"),
      const_spec: assignBy("name", "value"),
    },
    updates: { inc_statement: firstNamed, dec_statement: firstNamed },
    conditionals: {},
    notRead: {},
    binds: { short_var_declaration: fieldsOf("left"), var_spec: fieldsOf("name"), const_spec: fieldsOf("name"), range_clause: fieldsOf("left") },
    scopes: /^(block|if_statement|for_statement|expression_switch_statement|type_switch_statement|select_statement|expression_case|default_case|type_case|communication_case|func_literal|function_declaration|method_declaration|source_file)$/,
    functionScoped: false,
    blocks: new Set(["block", "statement_list"]),
    exits: /^(panic|os\.Exit|log\.(Fatal|Panic)\w*)$/,
    skip: new Set(["parameter_list", "type_declaration", "import_declaration", "package_clause"]),
    comprehensions: new Set(),
    mutating: /^(Write|WriteString|WriteByte|WriteRune|Set|Add|Del)$/,
  },
  java: {
    ids: new Set(["identifier"]),
    functions: new Set(["method_declaration", "constructor_declaration"]),
    lambdas: new Set(["lambda_expression"]),
    classes: new Set(["class_declaration", "interface_declaration", "enum_declaration", "record_declaration", "local_class_declaration"]),
    fields: new Set(["field_declaration"]),
    calls: new Set(["method_invocation", "object_creation_expression"]),
    members: { field_access: field("object"), array_access: field("array") },
    assigns: {
      variable_declarator: assignBy("name", "value"),
      assignment_expression: assignBy("left", "right"),
      resource: assignBy("name", "value"),
    },
    updates: { update_expression: firstNamed },
    conditionals: {
      ternary_expression: (n) => ({
        condition: n.childForFieldName("condition"),
        branches: [n.childForFieldName("consequence"), n.childForFieldName("alternative")].filter((x): x is Node => x !== null),
      }),
    },
    notRead: {
      method_invocation: fieldsOf("name"),
      field_access: fieldsOf("field"),
      variable_declarator: fieldsOf("name"),
      formal_parameter: fieldsOf("name"),
      catch_formal_parameter: fieldsOf("name"),
      enhanced_for_statement: fieldsOf("name"),
      resource: fieldsOf("name"),
      lambda_expression: fieldsOf("parameters"),
    },
    binds: { variable_declarator: fieldsOf("name"), enhanced_for_statement: fieldsOf("name"), catch_formal_parameter: fieldsOf("name"), resource: fieldsOf("name") },
    scopes: /^(block|for_statement|enhanced_for_statement|catch_clause|try_with_resources_statement|lambda_expression|method_declaration|constructor_declaration|switch_block|program|class_body)$/,
    functionScoped: false,
    blocks: new Set(["block", "constructor_body"]),
    exits: /(?!)/,
    skip: new Set(["modifiers", "marker_annotation", "annotation", "formal_parameters", "inferred_parameters", "break_statement", "continue_statement", "labeled_statement_label"]),
    comprehensions: new Set(),
    mutating: /^(add|addAll|put|putAll|append|insert|set|remove|clear|push|offer)$/,
  },
  rust: {
    ids: new Set(["identifier", "self"]),
    functions: new Set(["function_item"]),
    lambdas: new Set(["closure_expression"]),
    classes: new Set(["struct_item", "enum_item", "trait_item", "impl_item", "union_item"]),
    fields: new Set(["field_declaration"]),
    calls: new Set(["call_expression", "macro_invocation"]),
    members: { field_expression: field("value"), index_expression: firstNamed },
    assigns: {
      let_declaration: assignBy("pattern", "value"),
      let_condition: assignBy("pattern", "value"),
      assignment_expression: assignBy("left", "right"),
      compound_assignment_expr: assignBy("left", "right"),
    },
    updates: {},
    conditionals: {},
    notRead: { scoped_identifier: allNamed, macro_invocation: fieldsOf("macro"), tuple_struct_pattern: fieldsOf("type"), struct_expression: fieldsOf("name") },
    binds: { let_declaration: fieldsOf("pattern"), let_condition: fieldsOf("pattern"), for_expression: fieldsOf("pattern"), match_arm: fieldsOf("pattern") },
    scopes: /^(block|closure_expression|function_item|for_expression|if_expression|while_expression|match_arm|source_file)$/,
    functionScoped: false,
    blocks: new Set(["block"]),
    exits: /^((std\.)?process\.exit|panic|unreachable|todo|unimplemented)$/,
    skip: new Set([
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
    ]),
    comprehensions: new Set(),
    mutating: /^(push|push_str|insert|extend|append|clear|truncate|remove|retain|sort|write_str|write_all)$/,
  },
  csharp: {
    ids: new Set(["identifier"]),
    functions: new Set(["method_declaration", "constructor_declaration", "local_function_statement"]),
    lambdas: new Set(["lambda_expression", "anonymous_method_expression"]),
    classes: new Set(["class_declaration", "interface_declaration", "struct_declaration", "record_declaration", "enum_declaration"]),
    fields: new Set(["field_declaration", "property_declaration"]),
    calls: new Set(["invocation_expression", "object_creation_expression"]),
    members: { member_access_expression: field("expression"), element_access_expression: field("expression"), conditional_access_expression: field("condition") },
    assigns: {
      variable_declarator: (n) => ({
        left: [n.childForFieldName("name") ?? named(n).find((c) => c.type === "tuple_pattern") ?? null].filter((x): x is Node => x !== null),
        right: valueAfterEq(n),
        augmented: false,
      }),
      assignment_expression: assignBy("left", "right"),
    },
    updates: { postfix_unary_expression: increment, prefix_unary_expression: increment },
    conditionals: { conditional_expression: ternary("consequence") },
    notRead: {
      member_access_expression: fieldsOf("name"),
      member_binding_expression: fieldsOf("name"),
      variable_declaration: fieldsOf("type"),
      object_creation_expression: fieldsOf("type"),
      catch_declaration: fieldsOf("type", "name"),
      declaration_pattern: fieldsOf("type"),
      declaration_expression: fieldsOf("type"),
      cast_expression: fieldsOf("type"),
      foreach_statement: fieldsOf("type"),
      argument: fieldsOf("name"),
      local_function_statement: fieldsOf("name"),
      typeof_expression: allNamed,
    },
    binds: {
      variable_declarator: fieldsOf("name"),
      tuple_pattern: fieldsOf("name"),
      foreach_statement: fieldsOf("left"),
      catch_declaration: fieldsOf("name"),
      declaration_pattern: fieldsOf("name"),
      declaration_expression: fieldsOf("name"),
    },
    scopes:
      /^(block|method_declaration|constructor_declaration|local_function_statement|lambda_expression|anonymous_method_expression|for_statement|foreach_statement|catch_clause|using_statement|switch_section|accessor_declaration|compilation_unit|declaration_list)$/,
    functionScoped: false,
    blocks: new Set(["block"]),
    exits: /^Environment\.(Exit|FailFast)$/,
    skip: new Set([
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
    ]),
    comprehensions: new Set(),
    mutating: /^(Add|AddRange|Append|AppendLine|AppendFormat|Insert|Remove|Clear|Push|Enqueue|Write|WriteLine)$/,
  },
  kotlin: {
    ids: new Set(["simple_identifier", "interpolated_identifier"]),
    functions: new Set(["function_declaration"]),
    lambdas: new Set(["lambda_literal", "anonymous_function"]),
    classes: new Set(["class_declaration", "object_declaration"]),
    fields: new Set(["property_declaration", "class_parameter"]),
    calls: new Set(["call_expression"]),
    members: {
      navigation_expression: firstNamed,
      indexing_expression: firstNamed,
      directly_assignable_expression: (n) => (named(n).length > 1 ? firstNamed(n) : null),
    },
    assigns: {
      property_declaration: (n) => ({
        left: named(n)
          .filter((c) => c.type === "variable_declaration" || c.type === "multi_variable_declaration")
          .map((d) => (d.type === "variable_declaration" ? (named(d).find((c) => c.type === "simple_identifier") ?? d) : d)),
        right: valueAfterEq(n),
        augmented: false,
      }),
      assignment: (n) => {
        const target = named(n)[0];
        const inner = target && named(target).length === 1 ? named(target)[0]! : target;
        const op = operatorOf(n);
        return { left: inner ? [inner] : [], right: valueAfterEq(n), augmented: op !== null && op !== "=" };
      },
    },
    updates: { postfix_expression: increment, prefix_expression: increment },
    conditionals: {},
    notRead: {
      value_argument: (n) => (hasToken(n, "=") ? named(n).slice(0, 1) : []),
      function_declaration: (n) => named(n).filter((c) => c.type === "simple_identifier").slice(0, 1),
      catch_block: (n) => named(n).filter((c) => c.type === "simple_identifier").slice(0, 1),
    },
    binds: { variable_declaration: allNamed, catch_block: (n) => named(n).filter((c) => c.type === "simple_identifier").slice(0, 1) },
    scopes: /^(statements|function_body|control_structure_body|lambda_literal|anonymous_function|function_declaration|for_statement|catch_block|when_entry|class_body|source_file)$/,
    functionScoped: false,
    blocks: new Set(["statements", "control_structure_body", "function_body"]),
    exits: /^(error|TODO|exitProcess|System\.exit)$/,
    skip: new Set([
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
    ]),
    comprehensions: new Set(),
    mutating: /^(add|addAll|put|putAll|append|appendLine|insert|set|remove|clear|push|offer)$/,
  },
  ruby: {
    ids: new Set(["identifier", "instance_variable"]),
    functions: new Set(["method", "singleton_method"]),
    lambdas: new Set(["block", "do_block", "lambda"]),
    classes: new Set(["class", "module", "singleton_class"]),
    fields: new Set(),
    calls: new Set(["call", "subshell"]),
    members: { element_reference: field("object") },
    assigns: { assignment: assignBy("left", "right"), operator_assignment: assignBy("left", "right") },
    updates: {},
    conditionals: { conditional: ternary("consequence") },
    notRead: { call: fieldsOf("method"), method: fieldsOf("name"), singleton_method: fieldsOf("name") },
    binds: { assignment: fieldsOf("left"), for: fieldsOf("pattern"), exception_variable: allNamed },
    scopes: /^(method|singleton_method|block|do_block|lambda|class|module|singleton_class|program)$/,
    functionScoped: true,
    blocks: new Set(["body_statement", "then", "else", "do", "block_body", "ensure"]),
    exits: /^(raise|fail|exit|exit!|abort)$/,
    skip: new Set(["method_parameters", "block_parameters", "lambda_parameters", "break", "next", "redo", "retry"]),
    comprehensions: new Set(),
    mutating: /^(<<|push|append|concat|insert|unshift|prepend|store|merge!|update|delete|clear|replace|gsub!|sub!)$/,
  },
  php: {
    ids: new Set(["variable_name"]),
    functions: new Set(["function_definition", "method_declaration"]),
    lambdas: new Set(["anonymous_function", "arrow_function"]),
    classes: new Set(["class_declaration", "interface_declaration", "trait_declaration", "enum_declaration"]),
    fields: new Set(["property_declaration", "property_promotion_parameter"]),
    calls: new Set([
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
    ]),
    members: {
      member_access_expression: field("object"),
      nullsafe_member_access_expression: field("object"),
      scoped_property_access_expression: field("scope"),
      subscript_expression: firstNamed,
    },
    assigns: {
      assignment_expression: assignBy("left", "right"),
      augmented_assignment_expression: assignBy("left", "right"),
      reference_assignment_expression: assignBy("left", "right"),
      static_variable_declaration: assignBy("name", "value"),
    },
    updates: { update_expression: (n) => n.childForFieldName("argument") ?? firstNamed(n) },
    conditionals: { conditional_expression: ternary("body") },
    notRead: {},
    binds: {
      assignment_expression: fieldsOf("left"),
      reference_assignment_expression: fieldsOf("left"),
      catch_clause: fieldsOf("name"),
      static_variable_declaration: fieldsOf("name"),
      foreach_statement: (n) => named(n).filter((c, i) => i > 0 && c.id !== n.childForFieldName("body")?.id),
    },
    scopes: /^(function_definition|method_declaration|anonymous_function|arrow_function|program)$/,
    functionScoped: true,
    blocks: new Set(["compound_statement", "colon_block"]),
    exits: /^(exit|die)$/,
    skip: new Set([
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
    ]),
    comprehensions: new Set(),
    mutating: /^(append|push|add|set|offsetSet|write|fwrite|insert)$/,
  },
};

/** Named placeholders of a Rust format string: {name}, {name:>8}; not {{ or positional {}. */
const FORMAT_NAME = /(?<!\{)\{([A-Za-z_][A-Za-z0-9_]*)(?::[^}]*)?\}/g;

/** The variables a Rust format string literal inside a macro reads by name (format!("{name}")). */
export function formatNames(lang: StatementLanguage, n: Node): string[] {
  if (lang !== "rust" || (n.type !== "string_literal" && n.type !== "raw_string_literal") || n.parent?.type !== "token_tree") return [];
  return [...n.text.matchAll(FORMAT_NAME)].map((m) => m[1]!);
}

export function isId(lang: StatementLanguage, n: Node | null | undefined): boolean {
  return n !== null && n !== undefined && VOCAB[lang].ids.has(n.type);
}

export function isBlock(lang: StatementLanguage, n: Node): boolean {
  return VOCAB[lang].blocks.has(n.type);
}

/**
 * "request.args.get" for request.args.get("x"), "r.URL.Query.Get" for r.URL.Query().Get("id"): argument lists and
 * subscripts dropped, and every member separator (::, ->, ?., &., \\) read as a dot.
 */
export function syntaxChain(text: string): string {
  let out = "";
  let depth = 0;
  for (const ch of text) {
    if (ch === "(" || ch === "[") depth++;
    else if (ch === ")" || ch === "]") depth = Math.max(0, depth - 1);
    else if (depth === 0) out += ch;
  }
  return out
    .replace(/\s+/g, "")
    .replace(/!!/g, "")
    .replace(/::|\?->|->|\?\.|&\.|\\/g, ".")
    .replace(/^\./, "");
}

/**
 * A Java chain without its package and type arguments: "java.io.File" -> "File", "java.util.ArrayList<String>" ->
 * "ArrayList", "org.owasp.esapi.ESAPI.encoder.encodeForHTML" -> "ESAPI.encoder.encodeForHTML". A package is two or
 * more lowercase segments before a capitalized one; a single lowercase segment is a variable (request.getParameter).
 */
function javaChain(chain: string): string {
  const plain = chain.includes("<") ? chain.replace(/<[^<>]*(<[^<>]*>[^<>]*)*>/g, "") : chain;
  return plain.replace(/^([a-z_$][\w$]*\.){2,}(?=[A-Z])/, "");
}

export interface CallParts {
  /** Callee access chain: "cursor.execute", "jdbcTemplate.update", "StringBuilder", "$pdo.query", "echo". */
  chain: string;
  /** Last name of the callee. */
  member: string;
  /** The called expression, when the call has one (not for Java, Ruby and PHP method calls, which name the method apart). */
  callee: Node | null;
  /** The object the method is called on, if any. */
  receiver: Node | null;
  /** Callee text for flow maps: "pool.query", "new URL". */
  display: string;
  /** Positional arguments (keyword and named arguments excluded); a Ruby or Kotlin trailing block is the last. */
  positional: Node[];
  /** Keyword and named arguments by name. */
  keywords: Map<string, Node>;
  /** The values of every argument, in order. */
  values: Node[];
}

/** Output statements and shell literals read as calls, so sinks match them by name. */
const PSEUDO_CALLS: Readonly<Record<string, string>> = {
  echo_statement: "echo",
  print_intrinsic: "print",
  include_expression: "include",
  include_once_expression: "include_once",
  require_expression: "require",
  require_once_expression: "require_once",
  shell_command_expression: "`",
  subshell: "`",
};
/** Element reads: a call through one has no receiver. */
const ELEMENT = /^(subscript|index_expression|element_reference|element_access_expression|subscript_expression|indexing_expression)$/;

function sequence(n: Node): Node[] {
  return n.type === "sequence_expression" ? named(n).flatMap(sequence) : [n];
}

export function callParts(lang: StatementLanguage, call: Node): CallParts {
  const v = VOCAB[lang];
  let callee: Node | null = null;
  let receiver: Node | null = null;
  let name: string | null = null;
  let display: string | null = null;
  let args: Node[] = [];
  const argsOf = (n: Node | null | undefined) => named(n);
  switch (call.type) {
    case "method_invocation":
    case "member_call_expression":
    case "nullsafe_member_call_expression":
    case "scoped_call_expression":
      receiver = call.childForFieldName(call.type === "scoped_call_expression" ? "scope" : "object");
      name = call.childForFieldName("name")?.text ?? "";
      args = argsOf(call.childForFieldName("arguments"));
      break;
    case "object_creation_expression":
      callee = call.childForFieldName("type") ?? named(call).find((c) => c.type === "name" || c.type === "qualified_name") ?? null;
      args = argsOf(call.childForFieldName("arguments") ?? named(call).find((c) => c.type === "arguments"));
      display = `new ${callee?.text ?? ""}`;
      break;
    case "call":
      if (lang === "ruby") {
        receiver = call.childForFieldName("receiver");
        name = call.childForFieldName("method")?.text ?? "";
        args = argsOf(call.childForFieldName("arguments"));
        const block = call.childForFieldName("block");
        if (block) args.push(block);
      } else {
        callee = call.childForFieldName("function");
        args = argsOf(call.childForFieldName("arguments"));
      }
      break;
    case "call_expression":
      if (lang === "kotlin") {
        const [fn, suffix] = named(call);
        callee = fn ?? null;
        for (const s of named(suffix)) {
          if (s.type === "value_arguments") args.push(...named(s));
          else if (s.type === "annotated_lambda") args.push(...named(s).filter((c) => c.type === "lambda_literal"));
        }
      } else {
        callee = call.childForFieldName("function");
        if (callee?.type === "generic_function") callee = callee.childForFieldName("function");
        args = argsOf(call.childForFieldName("arguments"));
      }
      break;
    case "macro_invocation":
      callee = call.childForFieldName("macro");
      args = named(named(call).find((c) => c.type === "token_tree"));
      break;
    case "invocation_expression":
    case "function_call_expression":
      callee = call.childForFieldName("function");
      args = argsOf(call.childForFieldName("arguments"));
      break;
    default:
      name = PSEUDO_CALLS[call.type] ?? "";
      args = named(call).flatMap(sequence);
  }
  let chain: string;
  if (name !== null) {
    chain = syntaxChain(`${receiver ? `${receiver.text}.` : ""}${name}`);
    // the source text up to the method name: $repo->count, Foo::bar, a.b
    const nameNode = call.childForFieldName(call.type === "call" ? "method" : "name");
    display ??= receiver && nameNode ? call.text.slice(0, nameNode.endIndex - call.startIndex) : name;
  } else {
    chain = syntaxChain(callee?.text ?? "");
    const obj = callee ? v.members[callee.type]?.(callee) : null;
    if (obj && !ELEMENT.test(callee!.type)) receiver = obj;
    display ??= callee?.text ?? "";
  }
  if (lang === "java") chain = javaChain(chain);
  const positional: Node[] = [];
  const keywords = new Map<string, Node>();
  const values: Node[] = [];
  for (const a of args) {
    let key: string | null = null;
    let value = a;
    if (lang === "python" && a.type === "keyword_argument") {
      key = a.childForFieldName("name")?.text ?? null;
      value = a.childForFieldName("value") ?? a;
    } else if (a.type === "argument" || a.type === "value_argument") {
      // C#, PHP and Kotlin wrap each argument; a named one (name: x, name = x) carries its name
      const nameNode = a.type === "value_argument" ? (hasToken(a, "=") ? (named(a)[0] ?? null) : null) : a.childForFieldName("name");
      key = nameNode?.text ?? null;
      value = named(a).filter((c) => c.id !== nameNode?.id).at(-1) ?? a;
    } else if (lang === "ruby" && a.type === "pair") {
      key = a.childForFieldName("key")?.text.replace(/^:|:$/g, "") ?? null;
      value = a.childForFieldName("value") ?? a;
    }
    if (key !== null) keywords.set(key, value);
    else positional.push(value);
    values.push(value);
  }
  return { chain, member: chain.slice(chain.lastIndexOf(".") + 1), callee, receiver, display: display.replace(/\s+/g, " ").trim(), positional, keywords, values };
}

/** The variable at the root of an access chain or of a builder chain: sql for sql.append(a).append(b), x for x.y[0]. */
export function rootName(lang: StatementLanguage, n: Node | null): Node | null {
  const v = VOCAB[lang];
  let cur = n;
  while (cur) {
    if (isId(lang, cur)) return cur;
    if (cur.type === "parenthesized_expression") cur = named(cur)[0] ?? null;
    else if (v.members[cur.type]) cur = v.members[cur.type]!(cur);
    else if (v.calls.has(cur.type)) cur = callParts(lang, cur).receiver;
    else return null;
  }
  return null;
}

/** Parameter lists without a parameters field: Kotlin functions and lambdas. */
const PARAMETER_LISTS = new Set(["function_value_parameters", "lambda_parameters"]);

/** The variables a Rust pattern binds: identifiers, not the enum variants and struct names it matches (Some, None). */
export function patternNames(lang: StatementLanguage, n: Node | null): Node[] {
  if (!n) return [];
  if (isId(lang, n)) return lang === "rust" && /^[A-Z]/.test(n.text) ? [] : [n];
  if (lang !== "rust") return [];
  const type = n.childForFieldName("type");
  return named(n)
    .filter((c) => c.id !== type?.id)
    .flatMap((c) => patternNames(lang, c));
}

/** Parameter names of a function or lambda node, in order; self/cls included (Python), Rust's self too. */
export function parameterNodes(lang: StatementLanguage, fn: Node): { name: Node; node: Node; value: Node | null }[] {
  const lists: Node[] = [];
  if (lang === "go" && fn.type === "method_declaration") {
    const r = fn.childForFieldName("receiver");
    if (r) lists.push(r);
  }
  const p = fn.childForFieldName("parameters") ?? (lang === "kotlin" ? (named(fn).find((c) => PARAMETER_LISTS.has(c.type)) ?? null) : null);
  if (p) lists.push(p);
  const out: { name: Node; node: Node; value: Node | null }[] = [];
  for (const list of lists) {
    if (isId(lang, list) || list.type === "implicit_parameter") {
      out.push({ name: list, node: list, value: null });
      continue;
    }
    for (const param of named(list)) {
      if (isId(lang, param) || param.type === "implicit_parameter") {
        out.push({ name: param, node: param, value: null });
        continue;
      }
      if (param.type === "self_parameter") {
        const self = named(param).find((c) => c.type === "self");
        if (self) out.push({ name: self, node: param, value: null });
        continue;
      }
      let names = fieldNodes(param, "name");
      if (lang === "rust") names = patternNames(lang, param.childForFieldName("pattern"));
      else if (names.length === 0) {
        const decl = named(param).find((c) => c.type === "variable_declarator")?.childForFieldName("name");
        const id = decl ?? named(param).find((c) => isId(lang, c)) ?? null;
        if (id) names.push(id);
      }
      const value = param.childForFieldName("value") ?? param.childForFieldName("default_value");
      for (const name of names) if (isId(lang, name)) out.push({ name, node: param, value });
    }
  }
  return out;
}

/**
 * The body of a function or lambda: a block, or the expression of an expression body (lambdas, C# =>, Kotlin
 * fun f() = x). Null for declarations without one.
 */
export function bodyOf(lang: StatementLanguage, fn: Node): Node | null {
  const body = fn.childForFieldName("body");
  if (body) {
    if (body.type === "arrow_expression_clause") return named(body)[0] ?? null;
    // a Ruby lambda's body is a block node: its statements are the body
    if (lang === "ruby" && (body.type === "block" || body.type === "do_block")) return body.childForFieldName("body");
    return body;
  }
  if (lang !== "kotlin") return null;
  if (fn.type === "lambda_literal") return named(fn).find((c) => c.type === "statements") ?? null;
  const fb = named(fn).find((c) => c.type === "function_body");
  if (!fb) return null;
  if (hasToken(fb, "=")) return named(fb)[0] ?? null;
  return named(fb).find((c) => c.type === "statements") ?? fb;
}

/**
 * The value a body yields without a return: an expression body, Rust's tail expression, the last statement of a
 * Ruby body or a Kotlin lambda. Null when the body returns only through return statements.
 */
export function tailValue(lang: StatementLanguage, fn: Node, body: Node): Node | null {
  if (!isBlock(lang, body)) return body;
  const stmts = named(body);
  if (lang === "rust") {
    const last = stmts.at(-1);
    if (!last) return null;
    if (last.type === "expression_statement") return last.text.trimEnd().endsWith(";") ? null : (named(last)[0] ?? null);
    return /^(let_declaration|empty_statement|\w+_item|attribute_item|macro_definition)$/.test(last.type) ? null : last;
  }
  if (lang === "ruby" || (lang === "kotlin" && VOCAB.kotlin.lambdas.has(fn.type))) return stmts.filter((c) => !/^(rescue|else|ensure)$/.test(c.type)).at(-1) ?? null;
  return null;
}

/** How a statement leaves: return, throw (exit included) or jump (break, continue); null when it does not. */
export function exitKind(n: Node): "return" | "throw" | "jump" | null {
  switch (n.type) {
    case "return_statement":
    case "return_expression":
    case "return":
      return "return";
    case "throw_statement":
    case "raise_statement":
    case "throw_expression":
    case "exit_statement":
      return "throw";
    case "break_statement":
    case "continue_statement":
    case "break_expression":
    case "continue_expression":
    case "break":
    case "next":
    case "redo":
    case "retry":
      return "jump";
    case "jump_expression": {
      const t = n.children[0]?.type ?? "";
      return t.startsWith("return") ? "return" : t === "throw" ? "throw" : "jump";
    }
    default:
      return null;
  }
}
