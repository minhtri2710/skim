import type { Node } from "@vscode/tree-sitter-wasm";
import { named, VOCAB, type StatementLanguage } from "./syntax-lang.ts";

/**
 * Constant folding on tree-sitter expressions of Python, Go and Java: literals, the variables a lookup knows,
 * arithmetic, comparisons, boolean operators, conditionals and String.charAt/length/equals. A value is the set of
 * values the expression may have (a variable assigned different constants on two paths has both), so a condition
 * is decided only when every combination agrees.
 */

export type Prim = string | number | boolean;
/** Possible values, at most MAX_VALUES, deduplicated. */
export type Values = readonly Prim[];

const MAX_VALUES = 4;
/** A Java char literal is a one-character string: "+" between it and a number is left unknown (char arithmetic). */
const JAVA_ESCAPES: Record<string, string> = { n: "\n", t: "\t", r: "\r", b: "\b", f: "\f", "0": "\0", "\\": "\\", "'": "'", '"': '"' };

type Lookup = (id: Node) => Values | null;

function dedupe(vs: readonly Prim[]): Values | null {
  const out: Prim[] = [];
  for (const v of vs) if (!out.includes(v)) out.push(v);
  return out.length > MAX_VALUES ? null : out;
}

/** The values either of two may have; null when one is unknown or there are too many. */
export function joinValues(a: Values | null, b: Values | null): Values | null {
  return a === null || b === null ? null : dedupe([...a, ...b]);
}

function truthy(v: Prim): boolean {
  return typeof v === "string" ? v !== "" : typeof v === "number" ? v !== 0 : v;
}

/** True or false when every possible value of a condition agrees, null otherwise. */
export function decided(vs: Values | null): boolean | null {
  if (vs === null || vs.length === 0) return null;
  const first = truthy(vs[0]!);
  return vs.every((v) => truthy(v) === first) ? first : null;
}

function stringText(lang: StatementLanguage, n: Node): string | undefined {
  let out = "";
  for (const c of named(n)) {
    if (c.type === "string_fragment" || c.type === "string_content" || c.type === "interpreted_string_literal_content" || c.type === "raw_string_literal_content") out += c.text;
    else if (c.type === "escape_sequence") {
      const e = JAVA_ESCAPES[c.text.slice(1)];
      if (e === undefined) return undefined;
      out += e;
    } else if (c.type === "string_start" || c.type === "string_end") {
      // python: no prefix (b, f, r change the value or interpolate)
      if (c.type === "string_start" && !/^["']/.test(c.text)) return undefined;
    } else return undefined;
  }
  if (lang === "go" && n.type === "raw_string_literal" && named(n).length === 0) return n.text.slice(1, -1);
  return out;
}

/** The value of a literal node; undefined when n is no literal skim folds. */
function literal(lang: StatementLanguage, n: Node): Prim | undefined {
  switch (n.type) {
    case "decimal_integer_literal":
    case "int_literal":
    case "integer": {
      const t = n.text.replace(/_/g, "").replace(/[lL]$/, "");
      return /^\d+$/.test(t) ? Number(t) : undefined;
    }
    case "decimal_floating_point_literal":
    case "float_literal":
    case "float": {
      const v = Number(n.text.replace(/_/g, "").replace(/[fFdD]$/, ""));
      return Number.isFinite(v) ? v : undefined;
    }
    case "true":
      return true;
    case "false":
      return false;
    case "character_literal": {
      const body = n.text.slice(1, -1);
      if (body.length === 1) return body;
      return body.startsWith("\\") ? JAVA_ESCAPES[body.slice(1)] : undefined;
    }
    case "string_literal":
    case "string":
    case "interpreted_string_literal":
    case "raw_string_literal":
      return stringText(lang, n);
    default:
      return undefined;
  }
}

function isInt(v: Prim): v is number {
  return typeof v === "number" && Number.isInteger(v);
}

function binary(lang: StatementLanguage, op: string, a: Prim, b: Prim): Prim | undefined {
  const nums = typeof a === "number" && typeof b === "number";
  switch (op) {
    case "+":
      if (nums) return a + b;
      if (typeof a === "string" && typeof b === "string") return a + b;
      // Java and Go build strings with +; Python rejects str + int; a Java char + int is arithmetic
      if (lang === "java" && (typeof a === "string" || typeof b === "string")) {
        const other = typeof a === "string" ? b : a;
        const str = typeof a === "string" ? a : (b as string);
        if (typeof other === "number" && str.length === 1) return undefined;
        return String(a) + String(b);
      }
      return undefined;
    case "-":
      return nums ? a - b : undefined;
    case "*":
      return nums ? a * b : undefined;
    case "/":
      if (!nums || b === 0) return undefined;
      return lang !== "python" && isInt(a) && isInt(b) ? Math.trunc(a / b) : a / b;
    case "//":
      return nums && b !== 0 ? Math.floor(a / b) : undefined;
    case "%":
      if (!nums || b === 0) return undefined;
      return lang === "python" ? ((a % b) + b) % b : a % b;
    case "<":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a < b : undefined;
    case "<=":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a <= b : undefined;
    case ">":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a > b : undefined;
    case ">=":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a >= b : undefined;
    case "==":
    case "!=": {
      // Java == compares String references, not their text
      if (typeof a !== typeof b || (lang === "java" && typeof a === "string" && (a.length !== 1 || (b as string).length !== 1))) return undefined;
      return op === "==" ? a === b : a !== b;
    }
    default:
      return undefined;
  }
}

function product(a: Values, b: Values, f: (x: Prim, y: Prim) => Prim | undefined): Values | null {
  const out: Prim[] = [];
  for (const x of a) {
    for (const y of b) {
      const r = f(x, y);
      if (r === undefined) return null;
      out.push(r);
    }
  }
  return dedupe(out);
}

function map(a: Values, f: (x: Prim) => Prim | undefined): Values | null {
  const out: Prim[] = [];
  for (const x of a) {
    const r = f(x);
    if (r === undefined) return null;
    out.push(r);
  }
  return dedupe(out);
}

/** The possible values of an expression, or null when it is not constant. */
export function fold(lang: StatementLanguage, n: Node | null, lookup: Lookup): Values | null {
  if (!n) return null;
  const lit = literal(lang, n);
  if (lit !== undefined) return [lit];
  const f = (x: Node | null) => fold(lang, x, lookup);
  switch (n.type) {
    case "identifier":
      return lookup(n);
    case "parenthesized_expression": {
      const inner = named(n);
      return inner.length === 1 ? f(inner[0]!) : null;
    }
    case "unary_expression":
    case "unary_operator":
    case "not_operator": {
      const operand = n.childForFieldName("operand") ?? n.childForFieldName("argument");
      const op = n.type === "not_operator" ? "!" : (n.childForFieldName("operator")?.text ?? n.text.slice(0, 1));
      const v = f(operand);
      if (v === null) return null;
      if (op === "!") return map(v, (x) => !truthy(x));
      if (op === "-") return map(v, (x) => (typeof x === "number" ? -x : undefined));
      if (op === "+") return map(v, (x) => (typeof x === "number" ? x : undefined));
      return null;
    }
    case "binary_expression":
    case "binary_operator":
    case "boolean_operator": {
      const op = n.childForFieldName("operator")?.text ?? "";
      const left = f(n.childForFieldName("left"));
      if (op === "&&" || op === "||" || op === "and" || op === "or") {
        const d = decided(left);
        const and = op === "&&" || op === "and";
        // short circuit: false && x, true || x
        if (d !== null && d !== and) return lang === "python" ? left : [d];
        const right = f(n.childForFieldName("right"));
        if (d === null) {
          const r = decided(right);
          // x && false, x || true (Java and Go: the operands have no side effects that matter here)
          return lang !== "python" && r !== null && r !== and ? [r] : null;
        }
        return lang === "python" ? right : right === null ? null : map(right, truthy);
      }
      const right = f(n.childForFieldName("right"));
      return left === null || right === null ? null : product(left, right, (a, b) => binary(lang, op, a, b));
    }
    case "comparison_operator": {
      const operands = named(n);
      const ops = n.childrenForFieldName("operators").filter((c): c is Node => c !== null);
      if (operands.length !== 2 || ops.length !== 1) return null;
      const op = ops[0]!.text === "<>" ? "!=" : ops[0]!.text;
      const a = f(operands[0]!);
      const b = f(operands[1]!);
      return a === null || b === null ? null : product(a, b, (x, y) => binary(lang, op, x, y));
    }
    case "method_invocation": {
      // String methods on a constant receiver
      const recv = f(n.childForFieldName("object"));
      if (recv === null || recv.some((r) => typeof r !== "string")) return null;
      const name = n.childForFieldName("name")?.text;
      const args = named(n.childForFieldName("arguments")).map(f);
      if (args.some((a) => a === null)) return null;
      if (name === "length" && args.length === 0) return map(recv, (s) => (s as string).length);
      if (name === "charAt" && args.length === 1) {
        return product(recv, args[0]!, (s, i) => (isInt(i) && i >= 0 && i < (s as string).length ? (s as string)[i] : undefined));
      }
      if (name === "equals" && args.length === 1) return product(recv, args[0]!, (s, o) => (typeof o === "string" ? s === o : false));
      return null;
    }
    default: {
      const cond = VOCAB[lang].conditionals[n.type];
      if (!cond) return null;
      const { condition, branches } = cond(n);
      const [yes, no] = branches;
      if (!yes || !no) return null;
      const d = decided(f(condition));
      if (d !== null) return f(d ? yes : no);
      return joinValues(f(yes), f(no));
    }
  }
}
