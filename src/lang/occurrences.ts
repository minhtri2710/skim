import type { Node } from "@vscode/tree-sitter-wasm";
import type { Range } from "../model.ts";
import type { SyntaxLanguage } from "./registry.ts";
import { exprOf, typeRef, type Expr, type TypeRef } from "./scope.ts";

/**
 * Name occurrences of a tree-sitter file kept after the tree is freed, for reference facts: bare names, member
 * accesses, type names and imported names. Calls are not occurrences (the call resolver covers them), and
 * neither are the names a declaration introduces.
 */
export type Occurrence =
  | { k: "name"; name: string; pos: number; range: Range; write: boolean }
  | { k: "member"; recv: Expr; name: string; pos: number; range: Range; write: boolean }
  | { k: "type"; type: TypeRef; pos: number; range: Range }
  | { k: "import"; local: string; pos: number; range: Range };

/** Languages with reference facts beyond calls. */
export const REF_LANGUAGES: ReadonlySet<SyntaxLanguage> = new Set(["python", "go", "java", "rust", "csharp", "kotlin", "ruby", "php"]);

/** A field declaration: its name and the node that declares it. */
interface FieldDecl {
  name: Node;
  decl: Node;
}

function rangeOf(n: Node): Range {
  return { startLine: n.startPosition.row + 1, startCol: n.startPosition.column + 1, endLine: n.endPosition.row + 1, endCol: n.endPosition.column + 1 };
}

const named = (n: Node | null | undefined): Node[] => (n ? n.namedChildren.filter((c): c is Node => c !== null && !/comment/.test(c.type)) : []);
const is = (a: Node | null | undefined, b: Node) => a !== null && a !== undefined && a.startIndex === b.startIndex && a.endIndex === b.endIndex && a.type === b.type;
const field = (n: Node | null | undefined, f: string): Node | null => n?.childForFieldName(f) ?? null;

/** Nodes of a bare name per language (PHP names are types and calls; its variables are the names). */
const IDS: Record<string, ReadonlySet<string>> = {
  python: new Set(["identifier"]),
  go: new Set(["identifier"]),
  java: new Set(["identifier"]),
  rust: new Set(["identifier"]),
  csharp: new Set(["identifier"]),
  kotlin: new Set(["simple_identifier", "interpolated_identifier"]),
  ruby: new Set(["identifier", "constant"]),
  php: new Set(["variable_name"]),
};

/** The object and the member name of a member access, or null for other nodes. */
export function memberOf(lang: SyntaxLanguage, n: Node): { of: Node | null; name: Node; text: string } | null {
  let of: Node | null = null;
  let name: Node | null = null;
  switch (`${lang}:${n.type}`) {
    case "python:attribute":
      [of, name] = [field(n, "object"), field(n, "attribute")];
      break;
    case "go:selector_expression":
      [of, name] = [field(n, "operand"), field(n, "field")];
      break;
    case "java:field_access":
      [of, name] = [field(n, "object"), field(n, "field")];
      break;
    case "rust:field_expression":
      [of, name] = [field(n, "value"), field(n, "field")];
      break;
    case "rust:scoped_identifier":
    case "ruby:scope_resolution":
      [of, name] = [field(n, lang === "rust" ? "path" : "scope"), field(n, "name")];
      break;
    case "csharp:member_access_expression":
      // this.x has an anonymous this child
      [of, name] = [field(n, "expression") ?? n.children.find((c) => c?.type === "this" || c?.type === "base") ?? null, field(n, "name")];
      break;
    case "kotlin:navigation_expression":
    case "kotlin:directly_assignable_expression": {
      const suffix = named(n).find((c) => c.type === "navigation_suffix");
      [of, name] = [named(n)[0] ?? null, named(suffix).find((c) => c.type === "simple_identifier") ?? null];
      break;
    }
    case "php:member_access_expression":
    case "php:nullsafe_member_access_expression":
      [of, name] = [field(n, "object"), field(n, "name")];
      break;
    case "php:scoped_property_access_expression":
      [of, name] = [field(n, "scope"), field(n, "name")];
      break;
    case "php:class_constant_access_expression":
      [of, name] = [named(n)[0] ?? null, named(n)[1] ?? null];
      break;
    case "ruby:instance_variable":
      return { of: null, name: n, text: n.text.slice(1) };
    default:
      return null;
  }
  return name && of ? { of, name, text: name.text.replace(/^\$/, "") } : null;
}

/** The receiver expression of a member access: this, self, a name or a chain. */
function receiver(lang: SyntaxLanguage, n: Node, of: Node | null, selfNames: readonly string[]): Expr | null {
  if (lang === "ruby" && n.type === "instance_variable") return { k: "self", pos: n.startIndex };
  return exprOf(lang, of, selfNames);
}

/** The called name of a call node: its identifier is a call site, not an occurrence. */
function calleeName(lang: SyntaxLanguage, n: Node): Node | null {
  let fn: Node | null = null;
  switch (`${lang}:${n.type}`) {
    case "java:method_invocation":
    case "php:member_call_expression":
    case "php:nullsafe_member_call_expression":
    case "php:scoped_call_expression":
      return field(n, "name");
    case "java:object_creation_expression":
    case "csharp:object_creation_expression":
      return field(n, "type");
    case "php:object_creation_expression":
      return named(n).find((c) => c.type === "name" || c.type === "qualified_name") ?? null;
    case "ruby:call":
      return field(n, "method");
    case "rust:macro_invocation":
      return field(n, "macro");
    case "kotlin:call_expression":
      fn = named(n)[0] ?? null;
      break;
    case "python:call":
    case "go:call_expression":
    case "rust:call_expression":
    case "csharp:invocation_expression":
    case "php:function_call_expression":
      fn = field(n, "function");
      break;
    default:
      return null;
  }
  if (!fn) return null;
  return memberOf(lang, fn)?.name ?? fn;
}

const ASSIGN_LEFT: Record<string, string> = {
  assignment: "left",
  augmented_assignment: "left",
  assignment_statement: "left",
  assignment_expression: "left",
  operator_assignment: "left",
  compound_assignment_expr: "left",
  augmented_assignment_expression: "left",
};
const UPDATES = new Set(["update_expression", "inc_statement", "dec_statement"]);
const STEPS = /^(postfix_unary_expression|prefix_unary_expression|postfix_expression|prefix_expression)$/;

function isWrite(n: Node): boolean {
  let c = n;
  let p = n.parent;
  while (p && /^(expression_list|pattern_list|tuple_pattern|list_pattern|parenthesized_expression|left_assignment_list|list_literal|tuple_expression|directly_assignable_expression)$/.test(p.type)) {
    c = p;
    p = p.parent;
  }
  if (!p) return false;
  const left = ASSIGN_LEFT[p.type];
  // Kotlin assignments have no fields: the target comes first
  if (left) return is(p.childForFieldName(left) ?? (p.type === "assignment" ? named(p)[0] : null), c);
  if (STEPS.test(p.type)) return p.children.some((t) => t?.type === "++" || t?.type === "--");
  return UPDATES.has(p.type);
}

/** Kotlin declarations have no name field: the names among their children are declared. */
const KOTLIN_DECLARING = /^(class_declaration|object_declaration|type_alias|function_declaration|parameter|class_parameter|variable_declaration|lambda_parameters|import_alias|enum_entry|type_parameter)$/;

/** True for a name a declaration introduces (the name field of its parent), parameters and keyword names. */
function declares(lang: SyntaxLanguage, n: Node): boolean {
  const p = n.parent;
  if (!p) return false;
  if (is(p.childForFieldName("name"), n)) return true;
  if (lang === "kotlin") return KOTLIN_DECLARING.test(p.type);
  if (lang === "rust" && p.type === "struct_expression") return false;
  if (lang === "rust" && ((p.type === "impl_item" && is(p.childForFieldName("type"), n)) || is(p.childForFieldName("pattern"), n))) return true;
  if (/^(parameters|lambda_parameters|global_statement|nonlocal_statement|typed_parameter|list_splat_pattern|dictionary_splat_pattern|method_parameters|block_parameters|closure_parameters)$/.test(p.type)) return true;
  return false;
}

const TYPE_NODES = new Set(["type_identifier", "scoped_type_identifier", "qualified_type", "user_type"]);
/** Nodes whose children name types: base lists and type arguments. */
const TYPE_LISTS = /^(base_list|base_clause|class_interface_clause|type_argument_list|type_arguments|delegation_specifier|named_type|superclass)$/;
/** Subtrees without references: package and namespace headers. */
const SKIP = /^(import_statement|package_clause|package_declaration|using_directive|namespace_definition|package_header|mod_item|extern_crate_declaration|attribute_list)$/;

/** A type position: the type of a declaration, cast or pattern, a base list or a type argument; PHP Foo:: scopes. */
function typePosition(lang: SyntaxLanguage, n: Node): boolean {
  const p = n.parent;
  if (!p) return false;
  if (TYPE_LISTS.test(p.type)) return true;
  if (lang === "csharp" || lang === "php" || lang === "rust") {
    if (is(p.childForFieldName("type"), n) || is(p.childForFieldName("returns"), n) || is(p.childForFieldName("return_type"), n)) return true;
  }
  if (lang === "php") {
    const scope = is(p.childForFieldName("scope"), n) || (p.type === "class_constant_access_expression" && is(named(p)[0], n));
    return (n.type === "name" || n.type === "qualified_name") && (scope || (p.type === "binary_expression" && is(p.childForFieldName("right"), n)));
  }
  return false;
}

/** Local names a Rust use declaration binds, at the node naming each. */
function rustUses(n: Node | null, out: Occurrence[]): void {
  if (!n) return;
  switch (n.type) {
    case "identifier":
      out.push({ k: "import", local: n.text, pos: n.startIndex, range: rangeOf(n) });
      return;
    case "scoped_identifier":
      rustUses(field(n, "name"), out);
      return;
    case "use_as_clause": {
      const path = field(n, "path");
      const last = path?.type === "scoped_identifier" ? field(path, "name") : path;
      const alias = field(n, "alias");
      if (last && alias) out.push({ k: "import", local: alias.text, pos: last.startIndex, range: rangeOf(last) });
      return;
    }
    case "scoped_use_list":
      rustUses(field(n, "list"), out);
      return;
    case "use_list":
      for (const c of named(n)) rustUses(c, out);
      return;
    default:
      return;
  }
}

/** Import occurrences of an import node, or null when the node is no import of the language. */
function imports(lang: SyntaxLanguage, n: Node): Occurrence[] | null {
  const out: Occurrence[] = [];
  const push = (name: Node | null | undefined, local: string | undefined) => {
    if (name && local) out.push({ k: "import", local, pos: name.startIndex, range: rangeOf(name) });
  };
  switch (`${lang}:${n.type}`) {
    case "java:import_declaration": {
      const path = named(n).find((c) => c.type === "scoped_identifier" || c.type === "identifier");
      const last = path?.type === "scoped_identifier" ? path.childForFieldName("name") : path;
      if (!n.children.some((c) => c?.type === "asterisk")) push(last, last?.text);
      return out;
    }
    case "python:import_from_statement":
      for (const item of n.childrenForFieldName("name")) {
        if (!item) continue;
        const name = item.type === "aliased_import" ? item.childForFieldName("name") : item;
        push(name, item.type === "aliased_import" ? item.childForFieldName("alias")?.text : item.text);
      }
      return out;
    case "rust:use_declaration":
      rustUses(field(n, "argument"), out);
      return out;
    case "kotlin:import_list":
      for (const h of named(n)) {
        if (h.type !== "import_header" || /\.\*\s*$/.test(h.text)) continue;
        const last = named(named(h).find((c) => c.type === "identifier")).at(-1);
        push(last, named(named(h).find((c) => c.type === "import_alias"))[0]?.text ?? last?.text);
      }
      return out;
    case "php:namespace_use_declaration":
      for (const clause of n.descendantsOfType("namespace_use_clause")) {
        if (!clause) continue;
        const target = named(clause).find((c) => c.type === "qualified_name" || c.type === "name");
        const last = target?.type === "qualified_name" ? named(target).at(-1) : target;
        push(last, field(clause, "alias")?.text ?? last?.text);
      }
      return out;
    case "python:import_statement":
    case "go:import_declaration":
      return out;
    default:
      return null;
  }
}

export function collectOccurrences(lang: SyntaxLanguage, root: Node, selfNames: readonly string[]): Occurrence[] {
  if (!REF_LANGUAGES.has(lang)) return [];
  const out: Occurrence[] = [];
  const ids = IDS[lang]!;
  const visit = (n: Node, inType: boolean): void => {
    if (/comment/.test(n.type) || SKIP.test(n.type)) return;
    const imported = imports(lang, n);
    if (imported) {
      out.push(...imported);
      return;
    }
    if (!inType && typePosition(lang, n)) inType = true;
    if ((TYPE_NODES.has(n.type) || (inType && n.type === "qualified_name")) && !declares(lang, n)) {
      const t = typeRef(n);
      const name = n.type === "type_identifier" ? n : (n.childForFieldName("name") ?? n);
      if (t) out.push({ k: "type", type: t, pos: n.startIndex, range: rangeOf(name) });
      return;
    }
    if (lang === "python" && n.type === "type") {
      for (const c of named(n)) visit(c, true);
      return;
    }
    const callee = calleeName(lang, n);
    const m = memberOf(lang, n);
    if (m) {
      const recv = receiver(lang, n, m.of, selfNames);
      if (recv) {
        if (inType) {
          const t = typeRef(n);
          if (t) out.push({ k: "type", type: t, pos: n.startIndex, range: rangeOf(m.name) });
        } else out.push({ k: "member", recv, name: m.text, pos: n.startIndex, range: rangeOf(m.name), write: isWrite(n) });
      }
      if (m.of) visit(m.of, inType || (lang === "php" && (m.of.type === "name" || m.of.type === "qualified_name")));
      return;
    }
    if ((ids.has(n.type) || (inType && lang === "php" && n.type === "name")) && !declares(lang, n) && !selfNames.includes(n.text)) {
      if (inType) out.push({ k: "type", type: { name: n.text, qualifier: null }, pos: n.startIndex, range: rangeOf(n) });
      else out.push({ k: "name", name: n.text, pos: n.startIndex, range: rangeOf(n), write: isWrite(n) });
      return;
    }
    for (const c of named(n)) {
      if (callee && is(callee, c)) continue;
      const cm = callee ? memberOf(lang, c) : null;
      if (cm && is(cm.name, callee!)) {
        // a member call: the receiver is an occurrence, the called name is not
        if (cm.of) visit(cm.of, inType || (lang === "php" && (cm.of.type === "name" || cm.of.type === "qualified_name")));
        continue;
      }
      visit(c, inType);
    }
  };
  visit(root, false);
  return out;
}

/** Fields of a class body: Java, C#, Kotlin and PHP members, Go and Rust struct fields, Ruby instance variables. */
export function fieldDecls(lang: SyntaxLanguage, root: Node): FieldDecl[] {
  const out: FieldDecl[] = [];
  const rubySeen = new Set<string>();
  const visit = (n: Node, cls: Node | null): void => {
    const p = n.parent;
    switch (`${lang}:${n.type}`) {
      case "java:field_declaration":
        if (p?.type === "class_body") for (const d of n.childrenForFieldName("declarator")) {
          const name = d?.childForFieldName("name");
          if (name) out.push({ name, decl: n });
        }
        break;
      case "go:field_declaration":
        if (p?.parent?.type === "struct_type") for (const name of n.childrenForFieldName("name")) if (name) out.push({ name, decl: n });
        break;
      case "rust:field_declaration":
        if (p?.type === "field_declaration_list" && field(n, "name")) out.push({ name: field(n, "name")!, decl: n });
        break;
      case "csharp:field_declaration":
        for (const d of named(named(n).find((c) => c.type === "variable_declaration")).filter((c) => c.type === "variable_declarator")) {
          const name = field(d, "name");
          if (name) out.push({ name, decl: n });
        }
        break;
      case "csharp:property_declaration":
        if (field(n, "name")) out.push({ name: field(n, "name")!, decl: n });
        break;
      case "kotlin:property_declaration":
        if (p?.type === "class_body") {
          const name = named(named(n).find((c) => c.type === "variable_declaration")).find((c) => c.type === "simple_identifier");
          if (name) out.push({ name, decl: n });
        }
        break;
      case "kotlin:class_parameter":
        if (named(n).some((c) => c.type === "binding_pattern_kind")) {
          const name = named(n).find((c) => c.type === "simple_identifier");
          if (name) out.push({ name, decl: n });
        }
        break;
      case "php:property_declaration":
        for (const el of named(n).filter((c) => c.type === "property_element")) {
          const name = named(field(el, "name") ?? named(el)[0])[0];
          if (name) out.push({ name, decl: n });
        }
        break;
      case "php:property_promotion_parameter": {
        const name = named(field(n, "name"))[0];
        if (name) out.push({ name, decl: n });
        break;
      }
      case "ruby:assignment":
      case "ruby:operator_assignment": {
        // the first assignment of an instance variable in a class declares it, named without the @
        const left = field(n, "left");
        if (cls && left?.type === "instance_variable" && !rubySeen.has(`${cls.startIndex}:${left.text}`)) {
          rubySeen.add(`${cls.startIndex}:${left.text}`);
          out.push({ name: left, decl: n });
        }
        break;
      }
    }
    const inner = lang === "ruby" && (n.type === "class" || n.type === "module") ? n : cls;
    for (const c of named(n)) visit(c, inner);
  };
  visit(root, null);
  return out;
}
