import type { Node } from "@vscode/tree-sitter-wasm";
import { isId, named, VOCAB, type StatementLanguage } from "./syntax-lang.ts";

/**
 * Constant folding on tree-sitter expressions of the statement languages: literals, the variables a lookup knows,
 * arithmetic, comparisons, boolean operators, conditionals and Java's String.charAt/length/equals. A value is the set of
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

/** Truthiness by language: Ruby treats only false (and nil) as false; PHP also "0". */
function truthy(v: Prim, lang: StatementLanguage): boolean {
  if (lang === "ruby") return v !== false;
  if (typeof v === "string") return v !== "" && !(lang === "php" && v === "0");
  return typeof v === "number" ? v !== 0 : v;
}

/** True or false when every possible value of a condition agrees, null otherwise. */
export function decided(vs: Values | null, lang: StatementLanguage): boolean | null {
  if (vs === null || vs.length === 0) return null;
  const first = truthy(vs[0]!, lang);
  return vs.every((v) => truthy(v, lang) === first) ? first : null;
}

function stringText(lang: StatementLanguage, n: Node): string | undefined {
  // Scala and Dart keep a string's text in the node itself: "a", 'a', """a""", r'a'; escapes and $x are not folded
  if (lang === "scala" || lang === "dart") {
    if (named(n).length > 0) return undefined;
    const m = /^(r?)("""|'''|"|')([\s\S]*)\2$/.exec(n.text);
    if (!m) return undefined;
    const [, raw, quote, body] = m as unknown as [string, string, string, string];
    if (!raw && quote.length === 1 && body.includes("\\")) return undefined;
    return body;
  }
  let out = "";
  for (const c of named(n)) {
    if (/^(string_fragment|string_content|string_literal_content|interpreted_string_literal_content|raw_string_literal_content|line_str_text|raw_string_content)$/.test(c.type)) out += c.text;
    else if (c.type === "str_escaped_char") {
      const e = JAVA_ESCAPES[c.text.slice(1)];
      if (e === undefined) return undefined;
      out += e;
    }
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
    case "number_literal": {
      // C and C++: decimal integers and floats with suffixes
      const t = n.text.replace(/'/g, "").replace(/([uU]?[lL]{0,2}|[lL]{1,2}[uU])$/, "");
      if (/^\d+$/.test(t)) return Number(t);
      const v = /^(\d+\.\d*|\.\d+)([eE][+-]?\d+)?[fFlL]?$/.test(n.text) ? Number(n.text.replace(/[fFlL]$/, "")) : NaN;
      return Number.isFinite(v) ? v : undefined;
    }
    case "decimal_integer_literal":
    case "int_literal":
    case "integer_literal":
    case "integer": {
      const t = n.text.replace(/_/g, "").replace(/([iu](8|16|32|64|128|size)|[uUlL]+)$/, "");
      return /^\d+$/.test(t) ? Number(t) : undefined;
    }
    case "decimal_floating_point_literal":
    case "double_literal":
    case "real_literal":
    case "floating_point_literal":
    case "float_literal":
    case "float": {
      const v = Number(n.text.replace(/_/g, "").replace(/[fFdD]$/, ""));
      return Number.isFinite(v) ? v : undefined;
    }
    case "true":
      return true;
    case "false":
      return false;
    case "boolean_literal":
    case "boolean":
      return /^true$/i.test(n.text) ? true : /^false$/i.test(n.text) ? false : undefined;
    case "verbatim_string_literal":
      return n.text.slice(2, -1).replace(/""/g, '"');
    case "character_literal": {
      const body = n.text.slice(1, -1);
      if (body.length === 1) return body;
      return body.startsWith("\\") ? JAVA_ESCAPES[body.slice(1)] : undefined;
    }
    case "line_string_literal":
    case "string_literal":
    case "string":
    case "encapsed_string":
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
      // Java, Kotlin and C# build strings with + from any value; Python, Ruby and Go reject str + int; a Java char + int is arithmetic
      if ((lang === "java" || lang === "kotlin" || lang === "csharp") && (typeof a === "string" || typeof b === "string")) {
        const other = typeof a === "string" ? b : a;
        const str = typeof a === "string" ? a : (b as string);
        if (typeof other === "number" && str.length === 1 && lang === "java") return undefined;
        return String(a) + String(b);
      }
      return undefined;
    case ".": {
      // PHP concatenation: strings and integers
      if (lang !== "php") return undefined;
      const text = (x: Prim) => (typeof x === "string" ? x : isInt(x) ? String(x) : undefined);
      const [x, y] = [text(a), text(b)];
      return x === undefined || y === undefined ? undefined : x + y;
    }
    case "-":
      return nums ? a - b : undefined;
    case "*":
      return nums ? a * b : undefined;
    case "/":
      if (!nums || b === 0) return undefined;
      if (lang === "python" || lang === "php" || !isInt(a) || !isInt(b)) return a / b;
      return lang === "ruby" ? Math.floor(a / b) : Math.trunc(a / b);
    case "//":
      return nums && b !== 0 ? Math.floor(a / b) : undefined;
    case "%":
      if (!nums || b === 0) return undefined;
      return lang === "python" || lang === "ruby" ? ((a % b) + b) % b : a % b;
    case "<":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a < b : undefined;
    case "<=":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a <= b : undefined;
    case ">":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a > b : undefined;
    case ">=":
      return nums || (lang !== "java" && typeof a === "string" && typeof b === "string") ? a >= b : undefined;
    case "===":
    case "!==":
      return typeof a === typeof b ? (op === "===" ? a === b : a !== b) : op === "!==";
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
  if (isId(lang, n)) return lookup(n);
  switch (n.type) {
    case "parenthesized_expression": {
      const inner = named(n);
      return inner.length === 1 ? f(inner[0]!) : null;
    }
    case "unary_expression":
    case "unary_operator":
    case "not_operator":
    case "prefix_unary_expression":
    case "prefix_expression":
    case "unary_op_expression":
    case "unary": {
      const operand = n.childForFieldName("operand") ?? n.childForFieldName("argument") ?? named(n)[0] ?? null;
      const token = n.childForFieldName("operator")?.text ?? n.children.find((c) => c !== null && !c.isNamed)?.type ?? "";
      const op = n.type === "not_operator" || token === "not" ? "!" : token;
      const v = f(operand);
      if (v === null) return null;
      if (op === "!") return map(v, (x) => !truthy(x, lang));
      if (op === "-") return map(v, (x) => (typeof x === "number" ? -x : undefined));
      if (op === "+") return map(v, (x) => (typeof x === "number" ? x : undefined));
      return null;
    }
    case "binary_expression":
    case "binary_operator":
    case "boolean_operator":
    case "binary":
    case "equality_expression":
    case "comparison_expression":
    case "conjunction_expression":
    case "disjunction_expression":
    case "additive_expression":
    case "multiplicative_expression": {
      // Kotlin's operands and operator have no fields
      const [l, r] = n.childForFieldName("left") ? [n.childForFieldName("left"), n.childForFieldName("right")] : [named(n)[0] ?? null, named(n)[1] ?? null];
      const op = n.childForFieldName("operator")?.text ?? n.children.find((c) => c !== null && !c.isNamed)?.type ?? "";
      const left = f(l);
      // Python and Ruby and/or yield an operand, the other languages a boolean
      const operand = lang === "python" || lang === "ruby";
      if (op === "&&" || op === "||" || op === "and" || op === "or") {
        const d = decided(left, lang);
        const and = op === "&&" || op === "and";
        // short circuit: false && x, true || x
        if (d !== null && d !== and) return operand ? left : [d];
        const right = f(r);
        if (d === null) {
          const rd = decided(right, lang);
          // x && false, x || true (the operands have no side effects that matter here)
          return !operand && rd !== null && rd !== and ? [rd] : null;
        }
        return operand ? right : right === null ? null : map(right, (x) => truthy(x, lang));
      }
      const right = f(r);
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
      const d = decided(f(condition), lang);
      if (d !== null) return f(d ? yes : no);
      return joinValues(f(yes), f(no));
    }
  }
}
