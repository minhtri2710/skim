import type { Node } from "@vscode/tree-sitter-wasm";

/** One argument of a call or decorator as written. */
export interface Arg {
  /** Keyword or annotation key (name=..., key = ...), null for positional arguments. */
  name: string | null;
  text: string;
  /** Static string value when the argument is a string literal or a concatenation of them. */
  str: string | null;
  /** Every string literal inside the argument, in source order (array and list values). */
  strings: string[];
  /** Keyed values nested in the argument: Go composite literal fields, Python kwargs, Java key = value pairs. */
  keys: Record<string, string>;
  /** "a.b.c" split into receiver "a.b" and name "c" when the argument is a plain (dotted) name. */
  ref: { receiver: string | null; name: string } | null;
}

const QUOTED = /^[rbfuRBFU]*("""|'''|"|'|`)([\s\S]*)\1$/;
const STRING_TYPES = new Set(["string", "concatenated_string", "interpreted_string_literal", "raw_string_literal", "string_literal", "text_block"]);
const REF_TYPES = new Set(["identifier", "attribute", "selector_expression", "field_access", "scoped_identifier", "field_identifier"]);
const BINARY_TYPES = new Set(["binary_operator", "binary_expression"]);

/** Static string value of a literal, a concatenation of literals, or an f-string as written (placeholders kept). */
function staticString(n: Node | null): string | null {
  if (!n) return null;
  if (n.type === "parenthesized_expression" || n.type === "literal_element") return staticString(n.namedChildren.find((c) => c !== null) ?? null);
  if (n.type === "concatenated_string") {
    const parts = n.namedChildren.map((c) => staticString(c));
    return parts.every((p): p is string => p !== null) ? parts.join("") : null;
  }
  if (BINARY_TYPES.has(n.type) && n.childForFieldName("operator")?.text === "+") {
    const l = staticString(n.childForFieldName("left"));
    const r = staticString(n.childForFieldName("right"));
    return l !== null && r !== null ? l + r : null;
  }
  if (!STRING_TYPES.has(n.type)) return null;
  return QUOTED.exec(n.text)?.[2] ?? n.text;
}

function strings(n: Node): string[] {
  const s = staticString(n);
  if (s !== null) return [s];
  return n.namedChildren.flatMap((c) => (c ? strings(c) : []));
}

/** Keyed values inside an argument: Go composite literal fields, Python keyword arguments, Java key = value pairs. */
function keys(n: Node, out: Record<string, string> = {}): Record<string, string> {
  let key: Node | null = null;
  let value: Node | null = null;
  if (n.type === "keyed_element") {
    key = n.namedChildren[0] ?? null;
    value = n.namedChildren[1] ?? null;
  } else if (n.type === "keyword_argument" || n.type === "element_value_pair" || n.type === "pair") {
    key = n.childForFieldName(n.type === "keyword_argument" ? "name" : "key");
    value = n.childForFieldName("value");
  }
  if (key && value && !(key.text in out)) out[key.text] = staticString(value) ?? value.text;
  for (const c of n.namedChildren) if (c) keys(c, out);
  return out;
}

function ref(n: Node): Arg["ref"] {
  if (!REF_TYPES.has(n.type)) return null;
  const text = n.text.replace(/\s+/g, "");
  const dot = text.lastIndexOf(".");
  return dot < 0 ? { receiver: null, name: text } : { receiver: text.slice(0, dot), name: text.slice(dot + 1) };
}

function arg(name: string | null, value: Node): Arg {
  return { name, text: value.text.replace(/\s+/g, " ").trim(), str: staticString(value), strings: strings(value), keys: keys(value), ref: ref(value) };
}

/** Arguments of an argument list node (call arguments, decorator call arguments, annotation arguments). */
export function argsOf(list: Node | null): Arg[] {
  if (!list) return [];
  const out: Arg[] = [];
  for (const c of list.namedChildren) {
    if (!c || /comment/.test(c.type)) continue;
    if (c.type === "keyword_argument" || c.type === "element_value_pair") {
      const k = c.childForFieldName(c.type === "keyword_argument" ? "name" : "key");
      const v = c.childForFieldName("value");
      if (k && v) out.push(arg(k.text, v));
    } else if (c.type === "value_argument" || c.type === "argument") {
      // Kotlin (name = value), Swift (label: value) and Dart (name: value) wrap each argument
      const kids = c.namedChildren.filter((k): k is Node => k !== null && !/comment/.test(k.type));
      const v = c.childForFieldName("value") ?? kids.at(-1);
      const label = c.childForFieldName("name") ?? (kids.length > 1 ? kids[0] : null) ?? c.namedChildren.find((k) => k?.type === "named_argument") ?? null;
      if (v) out.push(arg(label ? label.text.replace(/[:=\s]+$/, "") : null, v));
    } else if (c.type === "named_argument") {
      const kids = c.namedChildren.filter((k): k is Node => k !== null);
      if (kids.length >= 2) out.push(arg(kids[0]!.text.replace(/[:\s]+$/, ""), kids.at(-1)!));
    } else out.push(arg(null, c));
  }
  return out;
}

/** Name and arguments of a Python decorator, a Java or Kotlin annotation, or a C# attribute. */
export function decoratorOf(n: Node): { name: string; args: Arg[] } | null {
  if (n.type === "attribute") {
    const name = n.childForFieldName("name")?.text;
    return name ? { name, args: argsOf(n.namedChildren.find((c) => c?.type === "attribute_argument_list") ?? null) } : null;
  }
  if (n.type === "annotation" && n.childForFieldName("name") === null) {
    // Kotlin: (annotation (user_type)) or (annotation (constructor_invocation (user_type) (value_arguments)))
    const inner = n.namedChildren.find((c) => c !== null && (c.type === "user_type" || c.type === "constructor_invocation"));
    const type = inner?.type === "constructor_invocation" ? inner.namedChildren.find((c) => c?.type === "user_type") : inner;
    const args = inner?.type === "constructor_invocation" ? inner.namedChildren.find((c) => c?.type === "value_arguments") : null;
    return type ? { name: type.text.replace(/\s+/g, ""), args: argsOf(args ?? null) } : null;
  }
  if (n.type === "decorator") {
    const expr = n.namedChildren.find((c) => c !== null && !/comment/.test(c.type));
    if (!expr) return null;
    if (expr.type === "call") return { name: expr.childForFieldName("function")!.text.replace(/\s+/g, ""), args: argsOf(expr.childForFieldName("arguments")) };
    return { name: expr.text.replace(/\s+/g, ""), args: [] };
  }
  if (n.type === "annotation" || n.type === "marker_annotation") {
    const name = n.childForFieldName("name")?.text;
    return name ? { name, args: argsOf(n.childForFieldName("arguments")) } : null;
  }
  return null;
}
