import type { Node } from "@vscode/tree-sitter-wasm";
import type { SymbolKind } from "../model.ts";
import type { SyntaxLanguage } from "./registry.ts";

/**
 * Lexical scopes and declared types of one tree-sitter file (the stack-graphs idea over the existing parse):
 * bindings of parameters, locals, fields and receivers with their declared type or initializer, class bases,
 * and an expression IR small enough to keep after the tree is freed. Resolution lives in syntax.ts.
 */

/** A type as written: its last name and the qualifier before it ("models" in models.Repo, "sql" in *sql.DB). */
export interface TypeRef {
  name: string;
  qualifier: string | null;
}

/** Receiver and initializer expressions reduced to what typing needs; pos is the start index, for scope lookup. */
export type Expr =
  | { k: "name"; name: string; pos: number }
  | { k: "self"; pos: number }
  | { k: "super"; pos: number }
  | { k: "field"; of: Expr; name: string; pos: number }
  | CallExpr
  | { k: "new"; type: TypeRef; pos: number }
  | { k: "typed"; type: TypeRef; pos: number };

export interface CallExpr {
  k: "call";
  /** Null for a plain call by name. */
  recv: Expr | null;
  name: string;
  pos: number;
  args: number;
}

/** A field: its declared type or the expression assigned to it (resolved in the declaring file). */
export interface Slot {
  type: TypeRef | null;
  init: Expr | null;
}

export interface ClassInfo {
  bases: TypeRef[];
  /** Interface, trait, protocol or ABC: calls through it dispatch to implementations. */
  iface: boolean;
  /** Field name -> slots in preference order (declared types first). */
  fields: Map<string, Slot[]>;
}

/** What scope analysis adds to a definition. */
export interface DefScope {
  returns: TypeRef | null;
  /** Returned expressions, for functions without a declared return type. */
  returnExprs: Expr[];
  abstract: boolean;
  /** Declared parameter count (without self/cls), for picking among overloads. */
  params: number;
  cls: ClassInfo | null;
}

/** The part of a definition scope analysis reads. */
interface DefView extends DefScope {
  qualified: string;
  kind: SymbolKind;
  start: number;
  end: number;
  owner: string | null;
  decorators: readonly { name: string }[];
}

/** A binding visible from start (inclusive) to end (exclusive); without type and init it only shadows. */
export interface Local {
  name: string;
  /** Start of the declaring node, for resolving its type. */
  pos: number;
  start: number;
  end: number;
  type: TypeRef | null;
  init: Expr | null;
  /** Declared at module or package level: other files can import it. */
  global: boolean;
}

/** A Rust "impl Trait for Type" block. */
export interface TraitImpl {
  type: string;
  trait: TypeRef;
  start: number;
  end: number;
}

export interface FileScopes {
  locals: Local[];
  traitImpls: TraitImpl[];
}

export const FUNCTION_SCOPED: ReadonlySet<SyntaxLanguage> = new Set(["python", "ruby", "php"]);
/** Languages where a bare name inside a method can be a field or method of the enclosing class. */
export const IMPLICIT_THIS: ReadonlySet<SyntaxLanguage> = new Set(["java", "csharp", "cpp", "c", "ruby"]);
const BLOCK =
  /^(block|statement_list|constructor_body|compound_statement|declaration_list|source_file|program|translation_unit|compilation_unit|switch_block_statement_group|switch_section|class_body|enhanced_for_statement|foreach_statement|for_expression|for_statement|func_literal|closure_expression|lambda_expression|lambda)$/;
const WRAPPERS = /^(Optional|Final|ClassVar|Annotated|Box|Arc|Rc|RefCell|Cell|Mutex|RwLock|unique_ptr|shared_ptr|weak_ptr)$/;
const NONE = /^(None|null|nil|NoneType)$/;

const named = (n: Node | null | undefined): Node[] => (n ? n.namedChildren.filter((c): c is Node => c !== null && !/comment/.test(c.type)) : []);
const field = (n: Node | null | undefined, f: string): Node | null => n?.childForFieldName(f) ?? null;
const fields = (n: Node, f: string): Node[] => n.childrenForFieldName(f).filter((c): c is Node => c !== null);

function splitQualified(text: string, sep: RegExp): TypeRef | null {
  const segs = text.split(sep).map((s) => s.trim()).filter((s) => s !== "");
  if (segs.length === 0) return null;
  return { name: segs[segs.length - 1]!, qualifier: segs.length > 1 ? segs.slice(0, -1).join(".") : null };
}

/** The type a receiver of this declared type dispatches on: wrappers and pointers stripped, collections unknown. */
export function typeRef(n: Node | null | undefined): TypeRef | null {
  if (!n) return null;
  switch (n.type) {
    case "type":
    case "type_descriptor":
    case "pointer_type":
    case "optional_type":
    case "named_type":
    case "type_elem":
    case "catch_type":
    case "superclass":
      return typeRef(field(n, "type") ?? named(n)[0]);
    case "reference_type":
    case "nullable_type":
    case "dynamic_type":
    case "abstract_type":
      return typeRef(field(n, "type") ?? field(n, "trait") ?? named(n).at(-1));
    case "identifier":
    case "type_identifier":
    case "constant":
    case "name":
      return NONE.test(n.text) ? null : { name: n.text, qualifier: null };
    case "string": {
      const inner = named(n).find((c) => c.type === "string_content");
      return inner ? splitQualified(inner.text, /\./) : null;
    }
    case "attribute":
      return { name: field(n, "attribute")?.text ?? "", qualifier: field(n, "object")?.text ?? null };
    case "qualified_type":
      return { name: field(n, "name")?.text ?? "", qualifier: field(n, "package")?.text ?? null };
    case "scoped_type_identifier":
    case "scoped_identifier":
    case "qualified_name":
    case "scope_resolution":
      return splitQualified(n.text.replace(/<[^>]*>/g, ""), /::|\\|\./);
    case "qualified_identifier": {
      const inner = typeRef(field(n, "name"));
      return inner ? { name: inner.name, qualifier: field(n, "scope")?.text ?? null } : null;
    }
    case "generic_type":
    case "generic_name":
    case "template_type": {
      const base = field(n, "type") ?? field(n, "name") ?? named(n)[0];
      const args = named(field(n, "type_arguments") ?? field(n, "arguments") ?? named(n).find((c) => /type_(parameter|arguments|argument_list)$|template_argument_list/.test(c.type)));
      const ref = typeRef(base);
      if (ref && WRAPPERS.test(ref.name)) {
        const inner = args.map((a) => typeRef(a)).filter((t): t is TypeRef => t !== null);
        return inner.length === 1 ? inner[0]! : null;
      }
      if (ref && ref.name === "Union") {
        const inner = args.map((a) => typeRef(a)).filter((t): t is TypeRef => t !== null);
        return inner.length === 1 ? inner[0]! : null;
      }
      return ref;
    }
    case "binary_operator":
    case "union_type": {
      const parts = (n.type === "binary_operator" ? [field(n, "left"), field(n, "right")] : named(n)).map((c) => typeRef(c)).filter((t): t is TypeRef => t !== null);
      return parts.length === 1 ? parts[0]! : null;
    }
    default:
      return null;
  }
}

// ------------------------------------------------------------------ expressions

const PASS_THROUGH = new Set(["parenthesized_expression", "await", "await_expression", "try_expression", "reference_expression", "non_null_expression", "expression_statement"]);

/** Receiver node and called name of a call node, per grammar; null when the node is not a call. */
function callParts(lang: SyntaxLanguage, n: Node): { recv: Node | null; name: string; args: Node | null } | null {
  const args = field(n, "arguments");
  switch (n.type) {
    case "call":
      if (lang === "ruby") {
        const m = field(n, "method");
        return m ? { recv: field(n, "receiver"), name: m.text, args } : null;
      }
    // python
    // falls through
    case "call_expression":
    case "invocation_expression":
    case "function_call_expression": {
      const fn = field(n, "function");
      if (!fn) return null;
      const member = memberParts(lang, fn);
      if (member) return { recv: member.of, name: member.name, args };
      if (/^(identifier|name|qualified_name|field_identifier)$/.test(fn.type)) return { recv: null, name: fn.text.split("\\").pop()!, args };
      return null;
    }
    case "method_invocation": {
      const name = field(n, "name");
      return name ? { recv: field(n, "object"), name: name.text, args } : null;
    }
    case "member_call_expression": {
      const name = field(n, "name");
      return name ? { recv: field(n, "object"), name: name.text, args } : null;
    }
    case "scoped_call_expression": {
      const name = field(n, "name");
      return name ? { recv: field(n, "scope"), name: name.text, args } : null;
    }
    default:
      return null;
  }
}

/** Object node and member name of a member access, per grammar. */
function memberParts(lang: SyntaxLanguage, n: Node): { of: Node; name: string } | null {
  let of: Node | null = null;
  let name: Node | null = null;
  switch (n.type) {
    case "attribute":
      of = field(n, "object");
      name = field(n, "attribute");
      break;
    case "selector_expression":
      of = field(n, "operand");
      name = field(n, "field");
      break;
    case "field_access":
      of = field(n, "object");
      name = field(n, "field");
      break;
    case "member_access_expression":
      of = field(n, lang === "php" ? "object" : "expression");
      name = field(n, "name");
      break;
    case "field_expression":
      of = field(n, lang === "rust" ? "value" : "argument");
      name = field(n, "field");
      break;
    case "scoped_identifier":
      of = field(n, "path");
      name = field(n, "name");
      break;
    case "qualified_identifier":
      of = field(n, "scope");
      name = field(n, "name");
      break;
    case "scope_resolution":
      of = field(n, "scope");
      name = field(n, "name");
      break;
    default:
      return null;
  }
  return of && name ? { of, name: name.text } : null;
}

/** Number of arguments of an argument list. */
export function argCount(args: Node | null): number {
  return named(args).length;
}

export function exprOf(lang: SyntaxLanguage, n: Node | null | undefined, selfNames: readonly string[]): Expr | null {
  if (!n) return null;
  const pos = n.startIndex;
  if (PASS_THROUGH.has(n.type)) return exprOf(lang, field(n, "value") ?? named(n).at(-1), selfNames);
  switch (n.type) {
    case "this":
    case "self":
      return { k: "self", pos };
    case "super":
    case "base":
      return { k: "super", pos };
    case "relative_scope":
      return n.text === "parent" ? { k: "super", pos } : { k: "self", pos };
    case "identifier":
    case "constant":
    case "variable_name":
    case "type_identifier":
    case "namespace_identifier":
    case "package_identifier":
    case "name":
      if (selfNames.includes(n.text)) return { k: "self", pos };
      if (n.text === "super" || n.text === "parent") return { k: "super", pos };
      return { k: "name", name: n.text, pos };
    case "instance_variable":
      return { k: "field", of: { k: "self", pos }, name: n.text, pos };
    case "object_creation_expression":
    case "new_expression": {
      const t = typeRef(field(n, "type") ?? named(n).find((c) => /^(name|qualified_name|type_identifier|identifier|generic_type|scoped_type_identifier)$/.test(c.type)));
      return t ? { k: "new", type: t, pos } : null;
    }
    case "composite_literal":
    case "struct_expression": {
      const t = typeRef(field(n, "type") ?? field(n, "name"));
      return t ? { k: "new", type: t, pos } : null;
    }
    case "unary_expression":
      return n.children.some((c) => c?.type === "&") ? exprOf(lang, field(n, "operand"), selfNames) : null;
    case "cast_expression":
    case "type_assertion_expression": {
      const t = typeRef(field(n, "type"));
      return t ? { k: "typed", type: t, pos } : null;
    }
    default:
      break;
  }
  const member = memberParts(lang, n);
  if (member) {
    const of = exprOf(lang, member.of, selfNames);
    return of ? { k: "field", of, name: member.name, pos } : null;
  }
  const call = callParts(lang, n);
  if (call) {
    if (lang === "python" && call.recv === null && call.name === "super") return { k: "super", pos };
    if (lang === "go" && call.recv === null && call.name === "new") {
      const t = typeRef(named(call.args)[0]);
      return t ? { k: "new", type: t, pos } : null;
    }
    const recv = call.recv ? exprOf(lang, call.recv, selfNames) : null;
    if (call.recv && !recv) return null;
    return { k: "call", recv, name: call.name, pos, args: argCount(call.args) };
  }
  return null;
}

// ------------------------------------------------------------------ declarations

const RETURN_FIELD: Partial<Record<SyntaxLanguage, string>> = { python: "return_type", go: "result", java: "type", csharp: "returns", rust: "return_type", php: "return_type", cpp: "type", c: "type" };

function returnsOf(lang: SyntaxLanguage, node: Node): TypeRef | null {
  const f = RETURN_FIELD[lang];
  if (!f) return null;
  const r = field(node, f);
  if (r?.type === "parameter_list") return typeRef(field(named(r)[0], "type"));
  return typeRef(r);
}

function parametersOf(lang: SyntaxLanguage, node: Node): Node | null {
  if (lang === "cpp" || lang === "c") {
    let d = field(node, "declarator");
    while (d && d.type !== "function_declarator") d = field(d, "declarator") ?? named(d)[0] ?? null;
    return field(d, "parameters");
  }
  return field(node, "parameters");
}

/** The identifier a C/C++ declarator declares, through pointer, reference and init declarators. */
function declaratorName(n: Node | null): Node | null {
  let d = n;
  while (d && !/^(identifier|field_identifier)$/.test(d.type)) d = field(d, "declarator") ?? named(d).find((c) => /declarator|identifier/.test(c.type)) ?? null;
  return d;
}

interface Collector {
  local(name: string, pos: number, start: number, end: number, type: TypeRef | null, init: Expr | null, global?: boolean): void;
  field(owner: DefView | null, name: string, type: TypeRef | null, init: Expr | null): void;
}

function params(lang: SyntaxLanguage, fn: Node, list: Node | null, self: readonly string[], c: Collector, owner: DefView | null): number {
  let count = 0;
  const start = fn.startIndex;
  for (const p of named(list)) {
    let name: Node | null = null;
    let type: TypeRef | null = null;
    let init: Expr | null = null;
    switch (p.type) {
      case "identifier":
        name = p;
        break;
      case "typed_parameter":
        name = named(p).find((x) => x.type === "identifier") ?? null;
        type = typeRef(field(p, "type"));
        break;
      case "default_parameter":
      case "optional_parameter":
      case "keyword_parameter":
        name = field(p, "name");
        init = exprOf(lang, field(p, "value"), self);
        break;
      case "typed_default_parameter":
        name = field(p, "name");
        type = typeRef(field(p, "type"));
        break;
      case "parameter_declaration":
        if (lang === "go") {
          const t = typeRef(field(p, "type"));
          for (const nm of fields(p, "name")) {
            c.local(nm.text, nm.startIndex, start, fn.endIndex, t, null);
            count++;
          }
          continue;
        }
        name = declaratorName(field(p, "declarator"));
        type = typeRef(field(p, "type"));
        break;
      case "optional_parameter_declaration":
        name = declaratorName(field(p, "declarator"));
        type = typeRef(field(p, "type"));
        break;
      case "formal_parameter":
      case "parameter":
      case "simple_parameter":
      case "catch_formal_parameter":
        name = field(p, "name") ?? field(p, "pattern");
        type = typeRef(field(p, "type"));
        break;
      case "property_promotion_parameter": {
        name = field(p, "name");
        type = typeRef(field(p, "type"));
        if (name) c.field(owner, name.text.replace(/^\$/, ""), type, null);
        break;
      }
      case "self_parameter":
        continue;
      default:
        name = p.descendantsOfType("identifier")[0] ?? null;
    }
    count++;
    if (name && /identifier|variable_name/.test(name.type)) c.local(name.text, name.startIndex, start, fn.endIndex, type, init);
  }
  if (lang === "python" && owner !== null && count > 0) {
    const first = named(list)[0];
    if (first?.type === "identifier" && self.includes(first.text)) count--;
  }
  return count;
}

function classInfo(lang: SyntaxLanguage, node: Node): ClassInfo {
  const bases: TypeRef[] = [];
  let iface = false;
  const add = (n: Node | null | undefined) => {
    const t = typeRef(n);
    if (t) bases.push(t);
  };
  switch (lang) {
    case "python":
      for (const b of named(field(node, "superclasses"))) {
        if (b.type === "keyword_argument") continue;
        add(b);
        if (typeRef(b)?.name === "Protocol") iface = true;
      }
      break;
    case "java":
      iface = node.type === "interface_declaration";
      add(field(node, "superclass"));
      for (const list of [field(node, "interfaces"), named(node).find((c) => c.type === "extends_interfaces") ?? null]) {
        for (const t of named(named(list).find((c) => c.type === "type_list"))) add(t);
      }
      break;
    case "csharp":
      iface = node.type === "interface_declaration";
      for (const b of named(named(node).find((c) => c.type === "base_list"))) add(b);
      break;
    case "go": {
      const spec = named(node).find((c) => c.type === "type_spec");
      const t = field(spec, "type");
      if (t?.type === "interface_type") {
        iface = true;
        for (const e of named(t)) if (e.type === "type_elem") add(e);
      }
      break;
    }
    case "rust":
      iface = node.type === "trait_item";
      break;
    case "php":
      iface = node.type === "interface_declaration";
      for (const clause of named(node).filter((c) => c.type === "base_clause" || c.type === "class_interface_clause")) for (const b of named(clause)) add(b);
      break;
    case "ruby":
      add(field(node, "superclass"));
      break;
    case "cpp":
    case "c":
      for (const b of named(named(node).find((c) => c.type === "base_class_clause"))) if (b.type !== "access_specifier") add(b);
      break;
    default:
      break;
  }
  return { bases, iface, fields: new Map() };
}

function isAbstract(lang: SyntaxLanguage, node: Node, def: DefView, ownerIface: boolean): boolean {
  if (node.type === "function_signature_item" || node.type === "method_elem") return true;
  if (lang === "python") return def.decorators.some((d) => /(^|\.)abstractmethod$/.test(d.name));
  if (lang === "java" || lang === "csharp" || lang === "php") return def.kind === "method" && (field(node, "body") === null || ownerIface);
  return false;
}

/**
 * Fills returns, abstract, params and cls of every definition (defs[i] was parsed from nodes[i]) and collects
 * the bindings of the file.
 */
export function analyzeScopes(lang: SyntaxLanguage, root: Node, defs: DefView[], nodes: readonly Node[], selfNames: readonly string[]): FileScopes {
  const locals: Local[] = [];
  const traitImpls: TraitImpl[] = [];
  const classByQualified = new Map<string, DefView>();
  for (let i = 0; i < defs.length; i++) {
    const d = defs[i]!;
    if (d.kind === "class") {
      d.cls = classInfo(lang, nodes[i]!);
      classByQualified.set(d.qualified, d);
    }
  }
  const innermost = (pos: number, pred: (d: DefView) => boolean): DefView | null => {
    let best: DefView | null = null;
    for (const d of defs) if (d.start <= pos && pos < d.end && pred(d) && (best === null || d.end - d.start <= best.end - best.start)) best = d;
    return best;
  };
  const ownerClass = (pos: number): DefView | null => {
    const d = innermost(pos, (x) => x.kind === "class" || x.kind === "method");
    if (!d) return null;
    return d.kind === "class" ? d : d.owner !== null ? (classByQualified.get(d.owner) ?? null) : null;
  };
  const scopeEnd = (n: Node): number => {
    if (FUNCTION_SCOPED.has(lang)) return innermost(n.startIndex, (d) => d.kind === "function" || d.kind === "method")?.end ?? root.endIndex;
    for (let a = n.parent; a; a = a.parent) if (BLOCK.test(a.type)) return a.endIndex;
    return root.endIndex;
  };
  const collector: Collector = {
    local(name, pos, start, end, type, init, global = false) {
      locals.push({ name, pos, start, end, type, init, global });
    },
    field(owner, name, type, init) {
      if (!owner?.cls) return;
      const slots = owner.cls.fields.get(name);
      const slot = { type, init };
      if (!slots) owner.cls.fields.set(name, [slot]);
      else if (type !== null) slots.unshift(slot);
      else slots.push(slot);
    },
  };
  for (let i = 0; i < defs.length; i++) {
    const d = defs[i]!;
    const node = nodes[i]!;
    if (d.kind === "class") continue;
    const owner = d.owner !== null ? (classByQualified.get(d.owner) ?? null) : null;
    d.returns = returnsOf(lang, node);
    d.abstract = isAbstract(lang, node, d, owner?.cls?.iface ?? false);
    d.params = params(lang, node, parametersOf(lang, node), selfNames, collector, owner);
    if (lang === "go" && node.type === "method_declaration") params(lang, node, field(node, "receiver"), selfNames, collector, owner);
  }

  const self = selfNames;
  const isSelf = (n: Node | null) => n !== null && (n.type === "this" || n.type === "self" || self.includes(n.text));
  const after = (n: Node) => n.endIndex;
  // a binding at module or package level is visible in every function of the file, including earlier ones
  const declare = (nameNode: Node | null, at: Node, type: TypeRef | null, init: Expr | null) => {
    if (!nameNode) return;
    const global = innermost(at.startIndex, (d) => d.kind !== "class") === null;
    collector.local(nameNode.text, at.startIndex, global ? 0 : after(at), global ? root.endIndex : scopeEnd(at), type, init, global);
  };
  /** Bindings of a loop or pattern: shadow outer names with an unknown type. */
  const shadow = (pattern: Node | null, at: Node, start: number, end = scopeEnd(at)) => {
    if (!pattern) return;
    const ids = /^(identifier|variable_name)$/.test(pattern.type) ? [pattern] : pattern.descendantsOfType(lang === "php" ? "variable_name" : "identifier").filter((x): x is Node => x !== null);
    for (const id of ids) collector.local(id.text, at.startIndex, start, end, null, null);
  };
  const returned = (n: Node) => {
    const fn = innermost(n.startIndex, (d) => d.kind === "function" || d.kind === "method");
    let v = named(n)[0];
    if (v?.type === "expression_list") v = named(v)[0];
    const e = exprOf(lang, v, self);
    if (fn && e) fn.returnExprs.push(e);
  };
  // Python, Ruby and PHP declare by assignment: a class-body assignment is a field, one through self is a field of the owner
  const assign = (left: Node | null, right: Node | null, type: TypeRef | null, stmt: Node) => {
    if (!left) return;
    const inClassBody = innermost(stmt.startIndex, () => true)?.kind === "class";
    if (/^(identifier|variable_name)$/.test(left.type)) {
      if (inClassBody) collector.field(ownerClass(stmt.startIndex), left.text.replace(/^\$/, ""), type, exprOf(lang, right, self));
      else declare(left, stmt, type, exprOf(lang, right, self));
      return;
    }
    if (left.type === "instance_variable") {
      collector.field(ownerClass(stmt.startIndex), left.text, type, exprOf(lang, right, self));
      return;
    }
    const m = left.type === "attribute" ? { of: field(left, "object"), name: field(left, "attribute") } : left.type === "member_access_expression" ? { of: field(left, "object"), name: field(left, "name") } : null;
    if (m && isSelf(m.of) && m.name) {
      collector.field(ownerClass(stmt.startIndex), m.name.text, type, exprOf(lang, right, self));
      return;
    }
    if (/pattern_list|tuple_pattern|list_pattern/.test(left.type)) {
      const targets = named(left);
      const values = right && /expression_list|tuple/.test(right.type) ? named(right) : [];
      targets.forEach((t, k) => {
        if (/^(identifier|variable_name)$/.test(t.type)) declare(t, stmt, null, values.length === targets.length ? exprOf(lang, values[k], self) : null);
        else shadow(t, stmt, after(stmt));
      });
    }
  };

  const visit = (n: Node): void => {
    switch (n.type) {
      // ---- python, ruby, php
      case "assignment":
        if (lang === "python" || lang === "ruby") assign(field(n, "left"), field(n, "right"), lang === "python" ? typeRef(field(n, "type")) : null, n);
        break;
      case "assignment_expression":
        if (lang === "php") assign(field(n, "left"), field(n, "right"), null, n);
        break;
      case "named_expression":
        declare(field(n, "name"), n, null, exprOf(lang, field(n, "value"), self));
        break;
      case "with_item": {
        const v = field(n, "value");
        if (v?.type === "as_pattern") {
          const target = named(field(v, "alias") ?? named(v).find((c) => c.type === "as_pattern_target")).find((c) => c.type === "identifier") ?? null;
          if (target) collector.local(target.text, n.startIndex, after(n), scopeEnd(n), null, exprOf(lang, named(v)[0], self));
        }
        break;
      }
      case "for_statement":
      case "for_in_clause":
        if (lang === "python") shadow(field(n, "left"), n, n.startIndex);
        break;
      case "return_statement":
      case "return_expression":
        returned(n);
        break;
      case "property_declaration":
        if (lang === "php") {
          const t = typeRef(field(n, "type"));
          for (const el of named(n).filter((c) => c.type === "property_element")) {
            const v = field(el, "name") ?? named(el)[0];
            if (v) collector.field(ownerClass(n.startIndex), v.text.replace(/^\$/, ""), t, null);
          }
        } else if (lang === "csharp") {
          const nm = field(n, "name");
          if (nm) collector.field(ownerClass(n.startIndex), nm.text, typeRef(field(n, "type")), null);
        }
        break;
      // ---- go
      case "short_var_declaration": {
        const left = named(field(n, "left"));
        const right = named(field(n, "right"));
        left.forEach((l, k) => {
          const init = right.length === left.length ? right[k] : k === 0 && right.length === 1 ? right[0] : null;
          declare(l, n, null, exprOf(lang, init, self));
        });
        break;
      }
      case "var_spec": {
        const t = typeRef(field(n, "type"));
        const names = fields(n, "name");
        const values = named(field(n, "value"));
        names.forEach((nm, k) => declare(nm, n, t, t === null ? exprOf(lang, values.length === names.length ? values[k] : k === 0 ? values[0] : null, self) : null));
        break;
      }
      case "range_clause":
        shadow(field(n, "left"), n, n.startIndex, n.parent?.endIndex ?? n.endIndex);
        break;
      case "field_declaration":
        if (lang === "go" || lang === "rust") {
          const t = typeRef(field(n, "type"));
          const names = fields(n, "name");
          const owner = innermost(n.startIndex, (d) => d.kind === "class");
          for (const nm of names) collector.field(owner, nm.text, t, null);
          if (lang === "go" && names.length === 0 && owner?.cls && t) owner.cls.bases.push(t);
        } else if (lang === "java") {
          const t = typeRef(field(n, "type"));
          for (const d of fields(n, "declarator")) {
            const nm = field(d, "name");
            if (nm) collector.field(ownerClass(n.startIndex), nm.text, t, exprOf(lang, field(d, "value"), self));
          }
        } else if (lang === "csharp") {
          const vd = named(n).find((c) => c.type === "variable_declaration");
          const t = typeRef(field(vd, "type"));
          for (const d of named(vd).filter((c) => c.type === "variable_declarator")) {
            const nm = field(d, "name");
            if (nm) collector.field(ownerClass(n.startIndex), nm.text, t, null);
          }
        } else if (lang === "cpp" || lang === "c") {
          const t = typeRef(field(n, "type"));
          for (const d of fields(n, "declarator")) {
            if (d.type === "function_declarator") continue;
            const nm = declaratorName(d);
            if (nm) collector.field(ownerClass(n.startIndex), nm.text, t, null);
          }
        }
        break;
      // ---- java, c#
      case "local_variable_declaration": {
        const t = typeRef(field(n, "type"));
        const typed = t !== null && t.name !== "var";
        for (const d of fields(n, "declarator")) declare(field(d, "name"), n, typed ? t : null, typed ? null : exprOf(lang, field(d, "value"), self));
        break;
      }
      case "resource":
        declare(field(n, "name"), n, typeRef(field(n, "type")), exprOf(lang, field(n, "value"), self));
        break;
      case "enhanced_for_statement": {
        const nm = field(n, "name");
        if (nm) collector.local(nm.text, n.startIndex, n.startIndex, n.endIndex, typeRef(field(n, "type")), null);
        break;
      }
      case "catch_formal_parameter": {
        const nm = field(n, "name");
        if (nm) collector.local(nm.text, n.startIndex, n.startIndex, (n.parent ?? n).endIndex, typeRef(named(n).find((c) => c.type === "catch_type")), null);
        break;
      }
      case "local_declaration_statement": {
        const vd = named(n).find((c) => c.type === "variable_declaration");
        const t = typeRef(field(vd, "type"));
        for (const d of named(vd).filter((c) => c.type === "variable_declarator")) {
          const nameStart = field(d, "name")?.startIndex;
          const value = named(d).find((c) => c.startIndex !== nameStart && !/argument_list|bracketed/.test(c.type));
          declare(field(d, "name"), n, t, t === null ? exprOf(lang, value, self) : null);
        }
        break;
      }
      case "foreach_statement": {
        const nm = field(n, "left");
        if (lang === "csharp" && nm?.type === "identifier") collector.local(nm.text, n.startIndex, n.startIndex, n.endIndex, typeRef(field(n, "type")), null);
        break;
      }
      case "catch_declaration": {
        const nm = field(n, "name");
        if (nm) collector.local(nm.text, n.startIndex, n.startIndex, (n.parent ?? n).endIndex, typeRef(field(n, "type")), null);
        break;
      }
      // ---- rust
      case "let_declaration": {
        const pat = field(n, "pattern");
        const id = pat?.type === "identifier" ? pat : pat?.type === "mut_pattern" ? (named(pat).find((c) => c.type === "identifier") ?? null) : null;
        if (id) declare(id, n, typeRef(field(n, "type")), exprOf(lang, field(n, "value"), self));
        else shadow(pat, n, after(n));
        break;
      }
      case "for_expression":
        shadow(field(n, "pattern"), n, n.startIndex, n.endIndex);
        break;
      case "impl_item": {
        const trait = typeRef(field(n, "trait"));
        const type = typeRef(field(n, "type"));
        if (trait && type) traitImpls.push({ type: type.name, trait, start: n.startIndex, end: n.endIndex });
        break;
      }
      // ---- c/c++
      case "declaration":
        if (lang === "cpp" || lang === "c") {
          const t = typeRef(field(n, "type"));
          const auto = field(n, "type")?.type === "placeholder_type_specifier";
          for (const d of fields(n, "declarator")) {
            if (d.type === "function_declarator") continue;
            const nm = declaratorName(d);
            const value = d.type === "init_declarator" ? field(d, "value") : null;
            declare(nm, n, auto ? null : t, auto ? exprOf(lang, value, self) : null);
          }
        }
        break;
      default:
        break;
    }
    for (const c of n.namedChildren) if (c) visit(c);
  };
  visit(root);
  return { locals, traitImpls };
}
