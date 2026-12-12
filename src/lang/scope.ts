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

interface CallExpr {
  k: "call";
  /** Null for a plain call by name. */
  recv: Expr | null;
  name: string;
  pos: number;
  args: number;
}

/** A field: its declared type or the expression assigned to it (resolved in the declaring file). */
interface Slot {
  type: TypeRef | null;
  init: Expr | null;
}

interface ClassInfo {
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
interface TraitImpl {
  type: string;
  trait: TypeRef;
  start: number;
  end: number;
}

export interface FileScopes {
  locals: Local[];
  traitImpls: TraitImpl[];
}

const FUNCTION_SCOPED: ReadonlySet<SyntaxLanguage> = new Set(["python", "ruby", "php"]);
/** Languages where a bare name inside a method can be a field or method of the enclosing class. */
export const IMPLICIT_THIS: ReadonlySet<SyntaxLanguage> = new Set(["java", "csharp", "cpp", "c", "ruby", "kotlin", "swift", "scala", "dart", "elixir"]);
const BLOCK =
  /^(block|statement_list|constructor_body|compound_statement|declaration_list|source_file|program|translation_unit|compilation_unit|switch_block_statement_group|switch_section|class_body|enhanced_for_statement|foreach_statement|for_expression|for_statement|func_literal|closure_expression|lambda_expression|lambda|statements|function_body|lambda_literal|template_body|extension_body|do_block)$/;
/** Languages whose parameters are the "parameter" children of a list that also holds defaults and modifiers. */
const PARAMETER_NODES: ReadonlySet<SyntaxLanguage> = new Set(["kotlin", "swift"]);
/** Type nodes of Kotlin and Swift declarations (a declaration's type is its first such child). */
const TYPE_NODE = /^(user_type|nullable_type|optional_type|type_annotation|function_type|array_type|dictionary_type)$/;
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
    case "type_annotation":
    case "type_projection":
    case "compound_type":
      return typeRef(field(n, "base") ?? named(n)[0]);
    case "user_type": {
      const ids = named(n).filter((c) => c.type === "type_identifier");
      return ids.length === 0 ? null : { name: ids.at(-1)!.text, qualifier: ids.length > 1 ? ids.slice(0, -1).map((c) => c.text).join(".") : null };
    }
    case "stable_type_identifier":
      return splitQualified(n.text, /\./);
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
    // C struct A, C++ class A as a type
    case "struct_specifier":
    case "class_specifier":
    case "union_specifier":
      return field(n, "body") ? null : typeRef(field(n, "name"));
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
  if (n.type === "call_expression" && (lang === "kotlin" || lang === "swift")) {
    const [fn, suffix] = named(n);
    const list = named(suffix).find((c) => c.type === "value_arguments") ?? null;
    if (!fn) return null;
    const member = memberParts(lang, fn);
    if (member) return { recv: member.of, name: member.name, args: list };
    return fn.type === "simple_identifier" ? { recv: null, name: fn.text, args: list } : null;
  }
  if (n.type === "function_call" && lang === "lua") {
    const fn = field(n, "name");
    const member = fn ? memberParts(lang, fn) : null;
    if (member) return { recv: member.of, name: member.name, args };
    return fn?.type === "identifier" ? { recv: null, name: fn.text, args } : null;
  }
  switch (n.type) {
    case "call":
      if (lang === "ruby") {
        const m = field(n, "method");
        return m ? { recv: field(n, "receiver"), name: m.text, args } : null;
      }
      if (lang === "elixir") {
        const target = field(n, "target");
        const list = named(n).find((c) => c.type === "arguments") ?? null;
        if (target?.type === "identifier") return { recv: null, name: target.text, args: list };
        const right = target?.type === "dot" ? field(target, "right") : null;
        return right ? { recv: field(target, "left"), name: right.text, args: list } : null;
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
      of = field(n, lang === "rust" || lang === "scala" ? "value" : "argument");
      name = field(n, "field");
      break;
    case "navigation_expression": {
      // Kotlin has no fields here; Swift names them target and suffix
      of = field(n, "target") ?? named(n)[0] ?? null;
      const suffix = field(n, "suffix") ?? named(n).at(-1) ?? null;
      name = suffix?.type === "navigation_suffix" ? (named(suffix).find((c) => c.type === "simple_identifier") ?? null) : null;
      break;
    }
    case "dot_index_expression":
    case "method_index_expression":
      of = field(n, "table");
      name = field(n, n.type === "dot_index_expression" ? "field" : "method");
      break;
    case "dot":
      if (lang !== "elixir") return null;
      of = field(n, "left");
      name = field(n, "right");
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
function argCount(args: Node | null): number {
  return named(args).length;
}

/**
 * A Dart postfix chain (a primary followed by selectors, siblings in the tree: this.store.save(o) is this,
 * .store, .save, (o)) as an expression: a member selector is a field, an argument selector calls what precedes it.
 */
function dartChain(lang: SyntaxLanguage, chain: readonly Node[], selfNames: readonly string[]): Expr | null {
  if (chain.length === 0) return null;
  let e = exprOf(lang, chain[0], selfNames);
  for (const s of chain.slice(1)) {
    if (!e) return null;
    const member = s.type === "selector" ? named(s)[0] : s;
    const id = member && /assignable_selector$/.test(member.type) ? named(member).find((c) => c.type === "identifier") : null;
    if (id) {
      e = { k: "field", of: e, name: id.text, pos: s.startIndex };
      continue;
    }
    const args = member?.type === "argument_part" ? named(member).find((c) => c.type === "arguments") : null;
    if (!args) return null;
    if (e.k === "field") e = { k: "call", recv: e.of, name: e.name, pos: e.pos, args: argCount(args) };
    else if (e.k === "name") e = { k: "call", recv: null, name: e.name, pos: e.pos, args: argCount(args) };
    else return null;
  }
  return e;
}

export function exprOf(lang: SyntaxLanguage, n: Node | null | undefined, selfNames: readonly string[]): Expr | null {
  if (!n) return null;
  const pos = n.startIndex;
  if (PASS_THROUGH.has(n.type)) return exprOf(lang, field(n, "value") ?? named(n).at(-1), selfNames);
  if (lang === "dart" && /^(selector|unconditional_assignable_selector|conditional_assignable_selector)$/.test(n.type)) {
    const chain = named(n.parent);
    return dartChain(lang, chain.slice(0, chain.findIndex((c) => c.startIndex === n.startIndex && c.type === n.type) + 1), selfNames);
  }
  switch (n.type) {
    case "this":
    case "self":
    case "this_expression":
    case "self_expression":
      return { k: "self", pos };
    case "super":
    case "base":
    case "super_expression":
      return { k: "super", pos };
    case "simple_identifier":
    case "alias":
      if (selfNames.includes(n.text)) return { k: "self", pos };
      return { k: "name", name: n.text, pos };
    case "atom":
      return { k: "name", name: n.text, pos };
    case "instance_expression": {
      const inner = named(n)[0];
      const t = typeRef(inner?.type === "call_expression" ? field(inner, "function") : inner);
      return t ? { k: "new", type: t, pos } : null;
    }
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

const RETURN_FIELD: Partial<Record<SyntaxLanguage, string>> = { python: "return_type", go: "result", java: "type", csharp: "returns", rust: "return_type", php: "return_type", cpp: "type", c: "type", scala: "return_type" };

function returnsOf(lang: SyntaxLanguage, node: Node): TypeRef | null {
  if (lang === "kotlin" || lang === "swift") {
    // the type after the parameters (Swift labels it "name" like the function's name)
    const kids = named(node);
    const last = Math.max(
      kids.findLastIndex((c) => c.type === "function_value_parameters" || c.type === "parameter"),
      kids.findIndex((c) => c.type === "simple_identifier"),
    );
    return last < 0 ? null : typeRef(kids.slice(last + 1).find((c) => TYPE_NODE.test(c.type)));
  }
  if (lang === "dart") {
    const sig = node.type === "function_signature" ? node : named(node).find((c) => c.type === "function_signature" || c.type === "getter_signature");
    const t = named(sig)[0];
    return t && t.type !== "identifier" ? typeRef(t) : null;
  }
  const f = RETURN_FIELD[lang];
  if (!f) return null;
  const r = field(node, f);
  if (r?.type === "parameter_list") return typeRef(field(named(r)[0], "type"));
  return typeRef(r);
}

function parametersOf(lang: SyntaxLanguage, node: Node): Node | null {
  switch (lang) {
    case "kotlin":
      return named(node).find((c) => c.type === "function_value_parameters") ?? null;
    case "swift":
      return node;
    case "dart":
      return node.descendantsOfType("formal_parameter_list")[0] ?? null;
    case "lua":
      // M.f = function(a) end: the parameters of the function value
      return node.type === "assignment_statement" ? field(node.descendantsOfType("function_definition")[0], "parameters") : field(node, "parameters");
    case "elixir": {
      // def name(a, b) or def name(a, b) when guard: the arguments of the head call
      let head = named(named(node).find((c) => c.type === "arguments"))[0];
      if (head?.type === "binary_operator") head = field(head, "left") ?? undefined;
      return head?.type === "call" ? (named(head).find((c) => c.type === "arguments") ?? null) : null;
    }
    default:
      break;
  }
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

function params(lang: SyntaxLanguage, fn: Node, list: Node | null, self: readonly string[], c: Collector, owner: DefView | null, end = fn.endIndex): number {
  let count = 0;
  const start = fn.startIndex;
  for (const p of named(list)) {
    if (PARAMETER_NODES.has(lang) && p.type !== "parameter") continue;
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
            c.local(nm.text, nm.startIndex, start, end, t, null);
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
        if (lang === "kotlin" || lang === "swift" || lang === "dart") {
          name = field(p, "name") ?? named(p).find((c) => c.type === "simple_identifier" || c.type === "identifier") ?? null;
          type = typeRef(named(p).find((c) => TYPE_NODE.test(c.type) || c.type === "type_identifier"));
          break;
        }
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
    if (name && /identifier|variable_name/.test(name.type)) c.local(name.text, name.startIndex, start, end, type, init);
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
    case "kotlin":
      iface = node.children.some((c) => c?.type === "interface");
      for (const d of named(node).filter((c) => c.type === "delegation_specifier")) {
        const inv = named(d)[0];
        add(inv?.type === "constructor_invocation" ? named(inv)[0] : inv);
      }
      break;
    case "swift":
      iface = node.type === "protocol_declaration";
      for (const s of named(node).filter((c) => c.type === "inheritance_specifier")) add(field(s, "inherits_from"));
      break;
    case "scala": {
      iface = node.type === "trait_definition";
      // extends A with B: one type field per base
      const ext = field(node, "extend");
      if (ext) for (const t of fields(ext, "type")) add(t);
      break;
    }
    case "dart":
      iface = node.children.some((c) => c?.type === "abstract");
      add(named(field(node, "superclass")).find((c) => c.type === "type_identifier"));
      for (const m of named(named(field(node, "superclass")).find((c) => c.type === "mixins"))) add(m);
      for (const i of named(field(node, "interfaces"))) add(i);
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
  if (lang === "kotlin") return def.kind === "method" && (!named(node).some((c) => c.type === "function_body") || ownerIface);
  if (lang === "swift") return node.type === "protocol_function_declaration";
  if (lang === "scala") return node.type === "function_declaration";
  if (lang === "dart") return def.kind === "method" && node.type === "declaration";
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
    // a Dart body is a sibling of its signature node: parameters are visible to the end of the definition
    d.params = params(lang, node, parametersOf(lang, node), selfNames, collector, owner, d.end);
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
  /** A declaration directly in a class body is a field of the class; elsewhere a local or module-level binding. */
  const member = (at: Node, nameNode: Node | null, type: TypeRef | null, init: Expr | null) => {
    if (!nameNode) return;
    if (innermost(at.startIndex, () => true)?.kind === "class") collector.field(ownerClass(at.startIndex), nameNode.text, type, init);
    else declare(nameNode, at, type, init);
  };
  /** Bindings of a loop or pattern: shadow outer names with an unknown type. */
  const shadow = (pattern: Node | null, at: Node, start: number, end = scopeEnd(at)) => {
    if (!pattern) return;
    const ids = /^(identifier|variable_name)$/.test(pattern.type) ? [pattern] : pattern.descendantsOfType(lang === "php" ? "variable_name" : "identifier").filter((x): x is Node => x !== null);
    for (const id of ids) collector.local(id.text, at.startIndex, start, end, null, null);
  };
  const returned = (n: Node) => {
    const fn = innermost(n.startIndex, (d) => d.kind === "function" || d.kind === "method");
    let v = field(n, "result") ?? named(n)[0];
    if (v?.type === "expression_list") v = named(v)[0];
    const e = lang === "dart" ? dartChain(lang, named(n), self) : exprOf(lang, v, self);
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
      // ---- lua: local a, b = x, y declares; a plain assignment to a name is a global
      case "assignment_statement": {
        if (lang !== "lua") break;
        const list = named(n).find((c) => c.type === "variable_list");
        const exprs = named(n).find((c) => c.type === "expression_list");
        const names = list ? fields(list, "name") : [];
        const values = exprs ? fields(exprs, "value") : [];
        names.forEach((nm, k) => {
          const v = values[k];
          // the import binding of local m = require("x") is the module; a top-level table is its own class
          if (nm.type !== "identifier" || (v?.type === "function_call" && field(v, "name")?.text === "require")) return;
          const stmt = n.parent?.type === "variable_declaration" ? n.parent : n;
          const table = v?.type === "table_constructor" && stmt.parent?.type === "chunk";
          declare(nm, stmt, table ? { name: nm.text, qualifier: null } : null, table ? null : exprOf(lang, v, self));
        });
        break;
      }
      case "return_statement":
      case "return_expression":
      case "control_transfer_statement":
        returned(n);
        break;
      case "jump_expression":
        if (n.children[0]?.type === "return") returned(n);
        break;
      case "property_declaration":
        if (lang === "kotlin") {
          const v = named(n).find((c) => c.type === "variable_declaration");
          const nm = named(v).find((c) => c.type === "simple_identifier") ?? null;
          const t = typeRef(named(v).find((c) => TYPE_NODE.test(c.type)));
          const init = named(n).find((c) => !/^(modifiers|binding_pattern_kind|variable_declaration|property_delegate|getter|setter)$/.test(c.type));
          member(n, nm, t, t === null ? exprOf(lang, init, self) : null);
        } else if (lang === "swift") {
          const nm = named(field(n, "name")).find((c) => c.type === "simple_identifier") ?? null;
          const t = typeRef(named(n).find((c) => c.type === "type_annotation"));
          member(n, nm, t, t === null ? exprOf(lang, field(n, "value"), self) : null);
        } else if (lang === "php") {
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
      // ---- kotlin, scala, dart
      case "class_parameter": {
        const nm = field(n, "name") ?? named(n).find((c) => c.type === "simple_identifier") ?? null;
        const declared = lang === "scala" || named(n).some((c) => c.type === "binding_pattern_kind");
        if (nm && declared) collector.field(ownerClass(n.startIndex), nm.text, typeRef(field(n, "type") ?? named(n).find((c) => TYPE_NODE.test(c.type))), null);
        break;
      }
      case "val_definition":
      case "var_definition": {
        const pat = field(n, "pattern");
        const t = typeRef(field(n, "type"));
        if (pat?.type === "identifier") member(n, pat, t, t === null ? exprOf(lang, field(n, "value"), self) : null);
        else shadow(pat, n, after(n));
        break;
      }
      case "initialized_variable_definition": {
        const t = typeRef(named(n).find((c) => c.type === "type_identifier"));
        declare(field(n, "name"), n, t, t === null ? dartChain(lang, fields(n, "value"), self) : null);
        break;
      }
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
      // ---- c/c++, dart
      case "declaration":
        if (lang === "dart" && innermost(n.startIndex, () => true)?.kind === "class") {
          const t = typeRef(named(n).find((c) => c.type === "type_identifier"));
          for (const list of named(n).filter((c) => /^initialized_identifier_list|static_final_declaration_list$/.test(c.type))) {
            for (const item of named(list)) {
              const [nm, ...init] = named(item);
              if (nm?.type === "identifier") collector.field(ownerClass(n.startIndex), nm.text, t, t === null ? dartChain(lang, init, self) : null);
            }
          }
        }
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
