import type { Node } from "@vscode/tree-sitter-wasm";
import type { SyntaxLanguage } from "../lang/registry.ts";
import type { Grammars } from "../lang/treesitter.ts";
import {
  applies,
  FIXED_ORIGIN,
  flat,
  matchesCall,
  through,
  union,
  without,
  type CallInfo,
  type CompiledTaint,
  type Taint,
  type TaintHit,
} from "./taint-model.ts";

export type TaintSyntaxLanguage = Extract<SyntaxLanguage, "python" | "go" | "java">;

const EMPTY: Taint = new Map();
const PROVENANCE = { source: "syntax" as const, confidence: 0.5 };

interface Shape {
  functions: ReadonlySet<string>;
  /** Call node types with their callee and argument-list fields. */
  calls: Readonly<Record<string, { callee: string; args: string }>>;
  /** Member access node types with the field of the object. */
  members: Readonly<Record<string, string>>;
  /** Assignment-like node types: field (or child index) of the targets and of the values. */
  assigns: Readonly<Record<string, { left: string; right: string }>>;
  /** Argument nodes that are named (Python keyword arguments): only their value flows, and they have no position. */
  keyword?: { type: string; value: string };
  identifier: ReadonlySet<string>;
}

const SHAPES: Record<TaintSyntaxLanguage, Shape> = {
  python: {
    functions: new Set(["function_definition"]),
    calls: { call: { callee: "function", args: "arguments" } },
    members: { attribute: "object", subscript: "value" },
    assigns: { assignment: { left: "left", right: "right" }, augmented_assignment: { left: "left", right: "right" } },
    keyword: { type: "keyword_argument", value: "value" },
    identifier: new Set(["identifier"]),
  },
  go: {
    functions: new Set(["function_declaration", "method_declaration", "func_literal"]),
    calls: { call_expression: { callee: "function", args: "arguments" } },
    members: { selector_expression: "operand", index_expression: "operand" },
    assigns: {
      short_var_declaration: { left: "left", right: "right" },
      assignment_statement: { left: "left", right: "right" },
      var_spec: { left: "name", right: "value" },
    },
    identifier: new Set(["identifier"]),
  },
  java: {
    functions: new Set(["method_declaration", "constructor_declaration"]),
    calls: { method_invocation: { callee: "name", args: "arguments" }, object_creation_expression: { callee: "type", args: "arguments" } },
    members: { field_access: "object", array_access: "array" },
    assigns: { variable_declarator: { left: "name", right: "value" }, assignment_expression: { left: "left", right: "right" } },
    identifier: new Set(["identifier"]),
  },
};

function named(n: Node | null): Node[] {
  return n ? n.namedChildren.filter((c): c is Node => c !== null && c.type !== "comment") : [];
}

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

interface Ctx {
  file: string;
  fnStart: number;
  env: Map<string, Taint>;
}

/**
 * Intra-function taint for Python, Go and Java on tree-sitter trees: names flow through assignments, string
 * building (concatenation, f-strings, format calls) and calls; there is no type or call resolution, so callees
 * propagate the taint of their arguments and receiver, and flows across functions are not followed.
 */
export class SyntaxTaintAnalyzer {
  constructor(
    private readonly cfg: CompiledTaint,
    private readonly grammars: Grammars,
    private readonly hits: TaintHit[],
  ) {}

  analyzeFile(file: string, lang: TaintSyntaxLanguage, text: string): void {
    const tree = this.grammars.parse(lang, text);
    try {
      const shape = SHAPES[lang];
      const visit = (n: Node): void => {
        if (shape.functions.has(n.type)) this.analyzeFunction(n, file, lang);
        for (const c of named(n)) visit(c);
      };
      visit(tree.rootNode);
    } finally {
      tree.delete();
    }
  }

  private analyzeFunction(fn: Node, file: string, lang: TaintSyntaxLanguage): void {
    const ctx: Ctx = { file, fnStart: fn.startPosition.row + 1, env: new Map() };
    for (const [name, t] of this.parameterSources(fn, file, lang)) ctx.env.set(name, t);
    const body = fn.childForFieldName("body");
    if (body) this.walk(body, ctx, lang);
  }

  private source(rules: readonly string[], n: Node, file: string): Taint {
    const trace = { source: { text: flat(n.text), at: `${file}:${n.startPosition.row + 1}` }, steps: [] };
    return new Map(rules.map((r) => [r, trace]));
  }

  /** NestJS-style parameter sources: Spring annotations on Java parameters, and every parameter of a FastAPI route except Depends(...). */
  private parameterSources(fn: Node, file: string, lang: TaintSyntaxLanguage): [string, Taint][] {
    const out: [string, Taint][] = [];
    if (lang === "java") {
      for (const p of named(fn.childForFieldName("parameters"))) {
        const mods = named(p).find((c) => c.type === "modifiers") ?? null;
        const annotations = named(mods).map((a) => a.childForFieldName("name")?.text ?? "");
        const m = this.cfg.paramSources.find((s) => s.languages.has(lang) && annotations.some((a) => s.decorator.test(a)));
        const name = p.childForFieldName("name")?.text;
        if (m && name) out.push([name, this.source(m.rules, p, file)]);
      }
    } else if (lang === "python" && fn.parent?.type === "decorated_definition") {
      const decorators = named(fn.parent)
        .filter((d) => d.type === "decorator")
        .map((d) => syntaxChain(d.text.replace(/^@/, "")));
      const m = this.cfg.paramSources.find((s) => s.languages.has(lang) && decorators.some((d) => s.decorator.test(d)));
      if (m) {
        for (const p of named(fn.childForFieldName("parameters"))) {
          if (/Depends\s*\(/.test(p.text)) continue;
          const id = p.type === "identifier" ? p : (p.childForFieldName("name") ?? named(p).find((c) => c.type === "identifier"));
          if (id && id.text !== "self" && id.text !== "request") out.push([id.text, this.source(m.rules, p, file)]);
        }
      }
    }
    return out;
  }

  private matchSource(chain: string, lang: TaintSyntaxLanguage) {
    return this.cfg.sources.find((s) => applies(s, lang) && s.pattern !== undefined && s.module === undefined && s.member === undefined && s.pattern.test(chain));
  }

  private callInfo(call: Node, lang: TaintSyntaxLanguage): CallInfo {
    const shape = SHAPES[lang].calls[call.type]!;
    let chain: string;
    if (lang === "java" && call.type === "method_invocation") {
      const obj = call.childForFieldName("object");
      chain = syntaxChain(`${obj ? `${obj.text}.` : ""}${call.childForFieldName("name")?.text ?? ""}`);
    } else chain = syntaxChain(call.childForFieldName(shape.callee)?.text ?? "");
    const member = chain.slice(chain.lastIndexOf(".") + 1);
    return { chain, member, module: chain.includes(".") ? chain.slice(0, chain.indexOf(".")) : "" };
  }

  private receiver(call: Node, lang: TaintSyntaxLanguage, ctx: Ctx): Taint {
    if (lang === "java") {
      const obj = call.childForFieldName("object");
      return obj ? this.eval(obj, ctx, lang) : EMPTY;
    }
    const callee = call.childForFieldName(SHAPES[lang].calls[call.type]!.callee);
    const objField = callee ? SHAPES[lang].members[callee.type] : undefined;
    const obj = objField ? callee!.childForFieldName(objField) : null;
    return obj ? this.eval(obj, ctx, lang) : EMPTY;
  }

  /** Positional argument nodes (keyword arguments excluded) and the values of all arguments. */
  private args(call: Node, lang: TaintSyntaxLanguage): { positional: Node[]; values: Node[] } {
    const list = named(call.childForFieldName(SHAPES[lang].calls[call.type]!.args));
    const kw = SHAPES[lang].keyword;
    const positional = list.filter((a) => a.type !== kw?.type);
    const values = list.map((a) => (a.type === kw?.type ? (a.childForFieldName(kw.value) ?? a) : a));
    return { positional, values };
  }

  eval(n: Node, ctx: Ctx, lang: TaintSyntaxLanguage): Taint {
    const shape = SHAPES[lang];
    if (shape.identifier.has(n.type)) return ctx.env.get(n.text) ?? EMPTY;
    if (shape.calls[n.type]) return this.evalCall(n, ctx, lang);
    if (shape.members[n.type] !== undefined) {
      const src = this.matchSource(syntaxChain(n.text), lang);
      if (src) return this.source(src.rules, n, ctx.file);
      const obj = n.childForFieldName(shape.members[n.type]!);
      return obj ? this.eval(obj, ctx, lang) : EMPTY;
    }
    if (n.type === "lambda" || shape.functions.has(n.type)) return EMPTY;
    return union(...named(n).map((c) => this.eval(c, ctx, lang)));
  }

  private evalCall(call: Node, ctx: Ctx, lang: TaintSyntaxLanguage): Taint {
    const info = this.callInfo(call, lang);
    const callSource =
      this.cfg.sources.find((s) => applies(s, lang) && (s.module !== undefined || s.member !== undefined) && matchesCall(s, info)) ?? this.matchSource(info.chain, lang);
    if (callSource) return this.source(callSource.rules, call, ctx.file);
    const { values } = this.args(call, lang);
    const t = union(...values.map((v) => this.eval(v, ctx, lang)), this.receiver(call, lang, ctx));
    const sanitizer = this.cfg.sanitizers.find((s) => applies(s, lang) && matchesCall(s, info));
    return sanitizer ? without(t, sanitizer.rules) : t;
  }

  private targets(n: Node | null, lang: TaintSyntaxLanguage): string[] {
    if (!n) return [];
    const shape = SHAPES[lang];
    if (shape.identifier.has(n.type)) return [n.text];
    if (shape.members[n.type] !== undefined) {
      // a write into obj.x or obj[i] taints obj
      return this.targets(n.childForFieldName(shape.members[n.type]!), lang);
    }
    return named(n).flatMap((c) => this.targets(c, lang));
  }

  private walk(n: Node, ctx: Ctx, lang: TaintSyntaxLanguage): void {
    const shape = SHAPES[lang];
    if (shape.functions.has(n.type) || n.type === "lambda" || n.type === "class_definition" || n.type === "class_declaration") return;
    const assign = shape.assigns[n.type];
    if (assign) {
      const right = n.childForFieldName(assign.right);
      if (right) this.walk(right, ctx, lang);
      const t = right ? this.eval(right, ctx, lang) : EMPTY;
      const left = n.childForFieldName(assign.left);
      const line = n.startPosition.row + 1;
      const augmented = n.type === "augmented_assignment" || (n.type === "assignment_statement" && !/^=$/.test(n.childForFieldName("operator")?.text ?? "="));
      for (const name of this.targets(left, lang)) {
        const step = through(t, `${name} = ... (${ctx.file}:${line})`);
        const whole = left !== null && shape.identifier.has(left.type);
        ctx.env.set(name, whole && !augmented ? step : union(ctx.env.get(name), step));
      }
      return;
    }
    for (const c of named(n)) this.walk(c, ctx, lang);
    if (shape.calls[n.type]) this.callSinks(n, ctx, lang);
  }

  private callSinks(call: Node, ctx: Ctx, lang: TaintSyntaxLanguage): void {
    const info = this.callInfo(call, lang);
    const { positional } = this.args(call, lang);
    for (const s of this.cfg.sinks) {
      if (s.property || s.jsxAttribute || !applies(s, lang) || !matchesCall(s, info)) continue;
      if (s.when && !s.when.test(call.text)) continue;
      if (s.unless?.test(call.text)) continue;
      const picked = s.args === null ? positional.map((_, i) => i) : s.args;
      for (const i of picked) {
        const arg = positional[i];
        if (!arg) continue;
        if (s.fixedOriginSafe && FIXED_ORIGIN.test(staticPrefix(arg))) continue;
        const trace = this.eval(arg, ctx, lang).get(s.rule);
        if (!trace) continue;
        const startLine = call.startPosition.row + 1;
        this.hits.push({
          rule: s.rule,
          trace,
          sink: { text: flat(call.text), file: ctx.file, startLine, endLine: call.endPosition.row + 1 },
          frames: [{ file: ctx.file, fnStart: ctx.fnStart, at: startLine }],
          provenance: PROVENANCE,
        });
      }
    }
  }
}

/** Leading static text of a string argument (quotes and f/r prefixes removed), "" when it starts dynamically. */
function staticPrefix(n: Node): string {
  const m = /^[a-zA-Z]{0,2}(["'`])(.*)$/s.exec(n.text);
  return m ? m[2]!.split(/[{"'`]/)[0]! : "";
}
