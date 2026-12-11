import type { Node } from "@vscode/tree-sitter-wasm";
import type { Language, SyntaxLanguage } from "../lang/registry.ts";

/**
 * The node vocabulary of the tree-sitter languages with statement-level analysis (slices, flow maps, taint):
 * which nodes call, access members, assign, declare functions, and which identifiers are not value reads.
 */

export type StatementLanguage = Extract<SyntaxLanguage, "python" | "go" | "java">;

export const STATEMENT_LANGUAGES: readonly StatementLanguage[] = ["go", "java", "python"];

export function isStatementLanguage(lang: Language | null): lang is StatementLanguage {
  return lang === "python" || lang === "go" || lang === "java";
}

export interface Vocab {
  /** Named definitions with parameters and a body. */
  functions: ReadonlySet<string>;
  /** Anonymous functions inside expressions. */
  lambdas: ReadonlySet<string>;
  classes: ReadonlySet<string>;
  /** Call node types with their callee and argument-list fields (Java method_invocation: the name; object in "object"). */
  calls: Readonly<Record<string, { callee: string; args: string }>>;
  /** Member access node types with the field of the object. */
  members: Readonly<Record<string, string>>;
  /** Assignment-like node types: fields of the targets and of the values. */
  assigns: Readonly<Record<string, { left: string; right: string }>>;
  /** Increments: the target is the first named child. */
  updates: ReadonlySet<string>;
  /** Named arguments (Python keyword arguments): only their value flows, and they have no position. */
  keyword?: { type: string; name: string; value: string };
  /** Conditional expressions: the condition and the alternatives. */
  conditionals: Readonly<Record<string, (n: Node) => { condition: Node | null; branches: Node[] }>>;
  /** Identifiers that are not value reads: [parent type, field]. */
  notRead: readonly (readonly [string, string])[];
  /** Binding positions that declare a variable in the nearest scope: [parent type, field], after pattern containers. */
  binds: readonly (readonly [string, string])[];
  /** Nodes that open a variable scope. */
  scopes: RegExp;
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

export function fieldNodes(n: Node, field: string): Node[] {
  return n.childrenForFieldName(field).filter((c): c is Node => c !== null);
}

export const VOCAB: Record<StatementLanguage, Vocab> = {
  python: {
    functions: new Set(["function_definition"]),
    lambdas: new Set(["lambda"]),
    classes: new Set(["class_definition"]),
    calls: { call: { callee: "function", args: "arguments" } },
    members: { attribute: "object", subscript: "value" },
    assigns: {
      assignment: { left: "left", right: "right" },
      augmented_assignment: { left: "left", right: "right" },
      named_expression: { left: "name", right: "value" },
    },
    updates: new Set(),
    keyword: { type: "keyword_argument", name: "name", value: "value" },
    conditionals: {
      conditional_expression: (n) => {
        const [a, c, b] = named(n);
        return { condition: c ?? null, branches: [a, b].filter((x): x is Node => x !== undefined) };
      },
    },
    notRead: [["attribute", "attribute"], ["keyword_argument", "name"], ["function_definition", "name"], ["class_definition", "name"]],
    binds: [["assignment", "left"], ["named_expression", "name"], ["for_statement", "left"], ["for_in_clause", "left"], ["as_pattern", "alias"], ["class_definition", "name"]],
    scopes: /^(function_definition|lambda|list_comprehension|set_comprehension|dictionary_comprehension|generator_expression|module)$/,
    exits: /^(abort|sys\.exit)$/,
    skip: new Set(["type", "lambda_parameters", "parameters", "decorator", "import_statement", "import_from_statement", "global_statement", "nonlocal_statement"]),
    comprehensions: new Set(["list_comprehension", "set_comprehension", "dictionary_comprehension", "generator_expression"]),
    mutating: /^(append|extend|insert|update|add|setdefault|remove|discard|pop|clear|sort|reverse|write|writelines)$/,
  },
  go: {
    functions: new Set(["function_declaration", "method_declaration"]),
    lambdas: new Set(["func_literal"]),
    classes: new Set(["type_declaration"]),
    calls: { call_expression: { callee: "function", args: "arguments" } },
    members: { selector_expression: "operand", index_expression: "operand", slice_expression: "operand" },
    assigns: {
      short_var_declaration: { left: "left", right: "right" },
      assignment_statement: { left: "left", right: "right" },
      var_spec: { left: "name", right: "value" },
      const_spec: { left: "name", right: "value" },
    },
    updates: new Set(["inc_statement", "dec_statement"]),
    conditionals: {},
    notRead: [],
    binds: [["short_var_declaration", "left"], ["var_spec", "name"], ["const_spec", "name"], ["range_clause", "left"]],
    scopes: /^(block|if_statement|for_statement|expression_switch_statement|type_switch_statement|select_statement|expression_case|default_case|type_case|communication_case|func_literal|function_declaration|method_declaration|source_file)$/,
    exits: /^(panic|os\.Exit|log\.(Fatal|Panic)\w*)$/,
    skip: new Set(["parameter_list", "type_declaration", "import_declaration", "package_clause"]),
    comprehensions: new Set(),
    mutating: /^(Write|WriteString|WriteByte|WriteRune|Set|Add|Del)$/,
  },
  java: {
    functions: new Set(["method_declaration", "constructor_declaration"]),
    lambdas: new Set(["lambda_expression"]),
    classes: new Set(["class_declaration", "interface_declaration", "enum_declaration", "record_declaration", "local_class_declaration"]),
    calls: { method_invocation: { callee: "name", args: "arguments" }, object_creation_expression: { callee: "type", args: "arguments" } },
    members: { field_access: "object", array_access: "array" },
    assigns: {
      variable_declarator: { left: "name", right: "value" },
      assignment_expression: { left: "left", right: "right" },
      resource: { left: "name", right: "value" },
    },
    updates: new Set(["update_expression"]),
    conditionals: {
      ternary_expression: (n) => ({
        condition: n.childForFieldName("condition"),
        branches: [n.childForFieldName("consequence"), n.childForFieldName("alternative")].filter((x): x is Node => x !== null),
      }),
    },
    notRead: [
      ["method_invocation", "name"],
      ["field_access", "field"],
      ["variable_declarator", "name"],
      ["formal_parameter", "name"],
      ["catch_formal_parameter", "name"],
      ["enhanced_for_statement", "name"],
      ["resource", "name"],
      ["lambda_expression", "parameters"],
    ],
    binds: [["variable_declarator", "name"], ["enhanced_for_statement", "name"], ["catch_formal_parameter", "name"], ["resource", "name"]],
    scopes: /^(block|for_statement|enhanced_for_statement|catch_clause|try_with_resources_statement|lambda_expression|method_declaration|constructor_declaration|switch_block|program|class_body)$/,
    exits: /^$/,
    skip: new Set(["modifiers", "marker_annotation", "annotation", "formal_parameters", "inferred_parameters", "break_statement", "continue_statement", "labeled_statement_label"]),
    comprehensions: new Set(),
    mutating: /^(add|addAll|put|putAll|append|insert|set|remove|clear|push|offer)$/,
  },
};

/** "request.args.get" for request.args.get("x"), "r.URL.Query.Get" for r.URL.Query().Get("id"): argument lists and subscripts dropped. */
export function syntaxChain(text: string): string {
  let out = "";
  let depth = 0;
  for (const ch of text) {
    if (ch === "(" || ch === "[") depth++;
    else if (ch === ")" || ch === "]") depth = Math.max(0, depth - 1);
    else if (depth === 0) out += ch;
  }
  return out.replace(/\s+/g, "").replace(/\?\./g, ".");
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

interface CallParts {
  /** Callee access chain: "cursor.execute", "jdbcTemplate.update", "StringBuilder". */
  chain: string;
  /** Last name of the callee. */
  member: string;
  /** The object the method is called on, if any. */
  receiver: Node | null;
  /** Positional arguments (keyword arguments excluded). */
  positional: Node[];
  /** Keyword arguments by name. */
  keywords: Map<string, Node>;
  /** The values of every argument, in order. */
  values: Node[];
  isNew: boolean;
}

export function callParts(lang: StatementLanguage, call: Node): CallParts {
  const v = VOCAB[lang];
  const shape = v.calls[call.type]!;
  let chain: string;
  let receiver: Node | null = null;
  if (lang === "java" && call.type === "method_invocation") {
    receiver = call.childForFieldName("object");
    chain = javaChain(syntaxChain(`${receiver ? `${receiver.text}.` : ""}${call.childForFieldName("name")?.text ?? ""}`));
  } else {
    const callee = call.childForFieldName(shape.callee);
    chain = syntaxChain(callee?.text ?? "");
    if (lang === "java") chain = javaChain(chain);
    const objField = callee ? v.members[callee.type] : undefined;
    if (objField && callee!.type !== "subscript" && callee!.type !== "index_expression") receiver = callee!.childForFieldName(objField);
  }
  const list = named(call.childForFieldName(shape.args));
  const kw = v.keyword;
  const positional: Node[] = [];
  const keywords = new Map<string, Node>();
  const values: Node[] = [];
  for (const a of list) {
    if (kw && a.type === kw.type) {
      const value = a.childForFieldName(kw.value) ?? a;
      const name = a.childForFieldName(kw.name)?.text;
      if (name) keywords.set(name, value);
      values.push(value);
    } else {
      positional.push(a);
      values.push(a);
    }
  }
  return { chain, member: chain.slice(chain.lastIndexOf(".") + 1), receiver, positional, keywords, values, isNew: call.type === "object_creation_expression" };
}

/** The variable at the root of an access chain or of a builder chain: sql for sql.append(a).append(b), x for x.y[0]. */
export function rootName(lang: StatementLanguage, n: Node | null): Node | null {
  const v = VOCAB[lang];
  let cur = n;
  while (cur) {
    if (cur.type === "identifier") return cur;
    if (cur.type === "parenthesized_expression") cur = named(cur)[0] ?? null;
    else if (v.members[cur.type] !== undefined) cur = cur.childForFieldName(v.members[cur.type]!);
    else if (v.calls[cur.type]) cur = callParts(lang, cur).receiver;
    else return null;
  }
  return null;
}

/** Parameter names of a function or lambda node, in order; self/cls included. */
export function parameterNodes(lang: StatementLanguage, fn: Node): { name: Node; node: Node; value: Node | null }[] {
  const lists: Node[] = [];
  if (lang === "go" && fn.type === "method_declaration") {
    const r = fn.childForFieldName("receiver");
    if (r) lists.push(r);
  }
  const p = fn.childForFieldName("parameters");
  if (p) lists.push(p);
  const out: { name: Node; node: Node; value: Node | null }[] = [];
  for (const list of lists) {
    if (list.type === "identifier") {
      out.push({ name: list, node: list, value: null });
      continue;
    }
    for (const param of named(list)) {
      if (param.type === "identifier") {
        out.push({ name: param, node: param, value: null });
        continue;
      }
      const names = fieldNodes(param, "name");
      if (names.length === 0) {
        const decl = named(param).find((c) => c.type === "variable_declarator")?.childForFieldName("name");
        const id = decl ?? named(param).find((c) => c.type === "identifier") ?? null;
        if (id) names.push(id);
      }
      const value = param.childForFieldName("value");
      for (const name of names) if (name.type === "identifier") out.push({ name, node: param, value });
    }
  }
  return out;
}
