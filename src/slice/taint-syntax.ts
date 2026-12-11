import type { Node, Tree } from "@vscode/tree-sitter-wasm";
import type { Grammars } from "../lang/treesitter.ts";
import type { EdgeFact, SymbolFact } from "../model.ts";
import { Bindings, definitionNode } from "./stmt-syntax.ts";
import { callParts, named, parameterNodes, rootName, syntaxChain, VOCAB, type StatementLanguage } from "./syntax-lang.ts";
import {
  applies,
  FIXED_ORIGIN,
  flat,
  matchesCall,
  taintKey,
  through,
  union,
  without,
  type CallInfo,
  type CompiledTaint,
  type Frame,
  type Taint,
  type TaintHit,
} from "./taint-model.ts";

const EMPTY: Taint = new Map();
/** Variables resolved through lexical scopes; calls followed only along resolved edges. */
const SCOPE_TAINT_CONFIDENCE = 0.85;
/** Call edges taint follows: scope or lsp provenance at least this confident (typed or inherited, not name guesses or dispatch). */
const FOLLOW_CONFIDENCE = 0.75;
const MAX_DEPTH = 6;
/** Parsed trees kept between uses; trees of functions still running are kept regardless (at most MAX_DEPTH + 1 files). */
export const TREE_CACHE = 32;
const SELF = /^(self|cls)$/;

/** Resolved call edges of the project, by call site. */
export interface CallSites {
  /** Edges at a file and line: project targets to follow, and external targets naming the callee's package. */
  at(file: string, line: number): readonly EdgeFact[];
  symbol(id: string): SymbolFact | undefined;
}

interface Parsed {
  lang: StatementLanguage;
  tree: Tree;
}

interface Ctx {
  file: string;
  lang: StatementLanguage;
  fnStart: number;
  scopes: Bindings;
  env: Map<string, Taint>;
  frames: Frame[];
  ret: Taint;
  /** Lowest confidence of the edges followed to reach this function. */
  confidence: number;
}

/**
 * Taint for Python, Go and Java on tree-sitter trees: variables are keyed by the scope that binds them; values flow
 * through assignments, string building (concatenation, f-strings, format calls, builders) and calls. A call along a
 * resolved edge (scope or lsp, confidence >= 0.75) runs the callee with the taint of its arguments and receiver and
 * yields the taint of its returns; other calls propagate the taint of their arguments and receiver.
 */
export class SyntaxTaintAnalyzer {
  /** Least recently used first. */
  private readonly parsed = new Map<string, Parsed>();
  /** Files with a function on the analysis stack: their nodes are in use, so their trees are not evicted. */
  private readonly pinned = new Map<string, number>();
  /** Trees parsed so far (a file evicted and needed again counts twice). */
  parses = 0;
  private readonly memo = new Map<string, Taint>();
  private readonly active = new Set<string>();

  constructor(
    private readonly cfg: CompiledTaint,
    private readonly grammars: Grammars,
    private readonly sites: CallSites,
    private readonly read: (file: string) => string,
    private readonly hits: TaintHit[],
  ) {}

  /** Frees the parsed trees. */
  dispose(): void {
    for (const p of this.parsed.values()) p.tree.delete();
    this.parsed.clear();
  }

  /** Trees currently held. */
  get cached(): number {
    return this.parsed.size;
  }

  private tree(file: string, lang: StatementLanguage): Node {
    let p = this.parsed.get(file);
    if (p) this.parsed.delete(file);
    else {
      p = { lang, tree: this.grammars.parse(lang, this.read(file)) };
      this.parses++;
      for (const [f, old] of this.parsed) {
        if (this.parsed.size < TREE_CACHE) break;
        if (this.pinned.has(f)) continue;
        old.tree.delete();
        this.parsed.delete(f);
      }
    }
    this.parsed.set(file, p);
    return p.tree.rootNode;
  }

  private pin(file: string): void {
    this.pinned.set(file, (this.pinned.get(file) ?? 0) + 1);
  }

  private unpin(file: string): void {
    const n = this.pinned.get(file)! - 1;
    if (n === 0) this.pinned.delete(file);
    else this.pinned.set(file, n);
  }

  /** Analyzes every outermost function of a file with untainted parameters (sources inside, and parameter sources). */
  analyzeFile(file: string, lang: StatementLanguage): void {
    const v = VOCAB[lang];
    const visit = (n: Node): void => {
      if (v.functions.has(n.type)) {
        this.run(n, file, lang, [], new Map(), [], SCOPE_TAINT_CONFIDENCE);
        return;
      }
      for (const c of named(n)) visit(c);
    };
    const root = this.tree(file, lang);
    this.pin(file);
    try {
      visit(root);
    } finally {
      this.unpin(file);
    }
  }

  /** Runs a project function with the taint of its parameters (by position) and returns the taint of its returns. */
  private analyze(symbol: SymbolFact, lang: StatementLanguage, params: readonly Taint[], keywords: ReadonlyMap<string, Taint>, frames: readonly Frame[], confidence: number): Taint {
    const fn = definitionNode(lang, this.tree(symbol.file, lang), symbol);
    if (!VOCAB[lang].functions.has(fn.type) && !VOCAB[lang].lambdas.has(fn.type)) return EMPTY;
    return this.run(fn, symbol.file, lang, params, keywords, frames, confidence);
  }

  private run(fn: Node, file: string, lang: StatementLanguage, params: readonly Taint[], keywords: ReadonlyMap<string, Taint>, frames: readonly Frame[], confidence: number): Taint {
    const kw = [...keywords].map(([k, t]) => `${k}=${taintKey(t)}`).sort();
    const key = `${file}:${fn.startIndex}:${params.map(taintKey).join("|")}:${kw.join("|")}:${confidence}`;
    const done = this.memo.get(key);
    if (done) return done;
    if (this.active.has(key) || frames.length >= MAX_DEPTH) return EMPTY;
    this.active.add(key);
    this.pin(file);
    try {
      return this.runPinned(fn, file, lang, params, keywords, frames, confidence, key);
    } finally {
      this.unpin(file);
      this.active.delete(key);
    }
  }

  private runPinned(fn: Node, file: string, lang: StatementLanguage, params: readonly Taint[], keywords: ReadonlyMap<string, Taint>, frames: readonly Frame[], confidence: number, key: string): Taint {
    const ctx: Ctx = { file, lang, fnStart: fn.startPosition.row + 1, scopes: new Bindings(lang, fn), env: new Map(), frames: [...frames], ret: new Map(), confidence };
    const sources = this.parameterSources(fn, file, lang);
    parameterNodes(lang, fn).forEach((p, i) => {
      const t = union(params[i], keywords.get(p.name.text), sources.get(p.name.text), p.value ? this.eval(p.value, ctx) : undefined);
      if (t.size > 0) ctx.env.set(this.key(p.name, ctx), t);
    });
    const body = fn.childForFieldName("body");
    if (body) {
      this.walk(body, ctx);
      // an expression body (lambda) is its return value
      if (VOCAB[lang].lambdas.has(fn.type) && body.type !== "block") ctx.ret = union(ctx.ret, this.eval(body, ctx));
    }
    this.memo.set(key, ctx.ret);
    return ctx.ret;
  }

  private key(id: Node, ctx: Ctx): string {
    return ctx.scopes.key(id) ?? `^${id.text}`;
  }

  private source(rules: readonly string[], n: Node, file: string): Taint {
    const trace = { source: { text: flat(n.text), at: `${file}:${n.startPosition.row + 1}` }, steps: [] };
    return new Map(rules.map((r) => [r, trace]));
  }

  /** Spring annotations on Java parameters, and every parameter of a FastAPI route except Depends(...). */
  private parameterSources(fn: Node, file: string, lang: StatementLanguage): Map<string, Taint> {
    const out = new Map<string, Taint>();
    if (lang === "java") {
      for (const p of named(fn.childForFieldName("parameters"))) {
        const mods = named(p).find((c) => c.type === "modifiers") ?? null;
        const annotations = named(mods).map((a) => a.childForFieldName("name")?.text ?? "");
        const m = this.cfg.paramSources.find((s) => s.languages.has(lang) && annotations.some((a) => s.decorator.test(a)));
        const name = p.childForFieldName("name")?.text;
        if (m && name) out.set(name, this.source(m.rules, p, file));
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
          if (id && !SELF.test(id.text) && id.text !== "request") out.set(id.text, this.source(m.rules, p, file));
        }
      }
    }
    return out;
  }

  private matchSource(chain: string, lang: StatementLanguage) {
    return this.cfg.sources.find((s) => applies(s, lang) && s.pattern !== undefined && s.module === undefined && s.member === undefined && s.pattern.test(chain));
  }

  /** The resolved edges of a call: its project target (followed when confident) and the package of an external target. */
  private resolved(call: Node, member: string, ctx: Ctx): { target: EdgeFact | undefined; module: string } {
    let target: EdgeFact | undefined;
    let module = "?";
    for (const e of this.sites.at(ctx.file, call.startPosition.row + 1)) {
      if (e.toId.startsWith("ext:")) {
        const hash = e.toId.indexOf("#");
        const name = e.toId.slice(hash + 1);
        if (name.slice(name.lastIndexOf(".") + 1) === member) module = e.toId.slice(4, hash);
        continue;
      }
      const s = this.sites.symbol(e.toId);
      if (!s || s.name !== member) continue;
      module = "";
      if (e.kind === "calls" && e.provenance.confidence >= FOLLOW_CONFIDENCE && (e.provenance.source === "scope" || e.provenance.source === "lsp")) {
        if (!target || e.provenance.confidence > target.provenance.confidence || (e.provenance.confidence === target.provenance.confidence && e.toId < target.toId)) target = e;
      }
    }
    return { target, module };
  }

  private callInfo(call: Node, ctx: Ctx): CallInfo & { target: EdgeFact | undefined } {
    const parts = callParts(ctx.lang, call);
    const { target, module } = this.resolved(call, parts.member, ctx);
    return { chain: parts.chain, member: parts.member, module, target };
  }

  eval(n: Node, ctx: Ctx): Taint {
    const v = VOCAB[ctx.lang];
    if (n.type === "identifier") return ctx.env.get(this.key(n, ctx)) ?? EMPTY;
    if (v.calls[n.type]) return this.evalCall(n, ctx);
    if (v.members[n.type] !== undefined) {
      const src = this.matchSource(syntaxChain(n.text), ctx.lang);
      if (src) return this.source(src.rules, n, ctx.file);
      const obj = n.childForFieldName(v.members[n.type]!);
      return obj ? this.eval(obj, ctx) : EMPTY;
    }
    if (v.lambdas.has(n.type) || v.functions.has(n.type)) return EMPTY;
    return union(...named(n).map((c) => this.eval(c, ctx)));
  }

  private evalCall(call: Node, ctx: Ctx): Taint {
    const info = this.callInfo(call, ctx);
    const lang = ctx.lang;
    const callSource =
      this.cfg.sources.find((s) => applies(s, lang) && (s.module !== undefined || s.member !== undefined) && matchesCall(s, info)) ?? this.matchSource(info.chain, lang);
    if (callSource) return this.source(callSource.rules, call, ctx.file);
    const parts = callParts(lang, call);
    const args = parts.positional.map((a) => this.eval(a, ctx));
    const keywords = new Map([...parts.keywords].map(([k, a]) => [k, this.eval(a, ctx)] as const));
    const receiver = parts.receiver ? this.eval(parts.receiver, ctx) : EMPTY;
    const all = union(...args, ...keywords.values(), receiver);
    const sanitizer = this.cfg.sanitizers.find((s) => applies(s, lang) && matchesCall(s, info));
    if (sanitizer) return without(all, sanitizer.rules);
    const target = info.target && this.sites.symbol(info.target.toId);
    if (target) {
      // self, cls and Go receivers take the receiver; the arguments fill the remaining parameters
      const params = parameterNodes(lang, definitionNode(lang, this.tree(target.file, lang), target));
      const first = params[0]?.name.text ?? "";
      const bound = target.kind === "method" && ((lang === "python" && SELF.test(first)) || lang === "go");
      const frame = { file: ctx.file, fnStart: ctx.fnStart, at: call.startPosition.row + 1 };
      const confidence = Math.min(ctx.confidence, info.target!.provenance.confidence);
      return this.analyze(target, lang, bound ? [receiver, ...args] : args, keywords, [...ctx.frames, frame], confidence);
    }
    return all;
  }

  // ---------------------------------------------------------------- statements

  private targets(n: Node | null, ctx: Ctx): Node[] {
    if (!n) return [];
    if (n.type === "identifier") return [n];
    if (VOCAB[ctx.lang].members[n.type] !== undefined) {
      // a write into obj.x or obj[i] taints obj
      const root = rootName(ctx.lang, n);
      return root ? [root] : [];
    }
    return named(n).flatMap((c) => this.targets(c, ctx));
  }

  private assign(left: Node | null, t: Taint, augmented: boolean, line: number, ctx: Ctx): void {
    for (const id of this.targets(left, ctx)) {
      const key = this.key(id, ctx);
      const step = through(t, `${id.text} = ... (${ctx.file}:${line})`);
      const whole = left !== null && left.type === "identifier";
      ctx.env.set(key, whole && !augmented ? step : union(ctx.env.get(key), step));
    }
  }

  private walk(n: Node, ctx: Ctx): void {
    const v = VOCAB[ctx.lang];
    if (v.classes.has(n.type)) return;
    if (v.functions.has(n.type) || v.lambdas.has(n.type)) {
      // closures run with the enclosing environment; their returns are not the enclosing function's
      const ret = ctx.ret;
      const body = n.childForFieldName("body");
      if (body) this.walk(body, ctx);
      ctx.ret = ret;
      return;
    }
    const assign = v.assigns[n.type];
    if (assign) {
      const right = n.childForFieldName(assign.right);
      if (right) this.walk(right, ctx);
      const t = right ? this.eval(right, ctx) : EMPTY;
      const augmented = n.type === "augmented_assignment" || ((n.type === "assignment_statement" || n.type === "assignment_expression") && (n.childForFieldName("operator")?.text ?? "=") !== "=");
      for (const left of n.childrenForFieldName(assign.left)) if (left) this.assign(left, t, augmented, n.startPosition.row + 1, ctx);
      return;
    }
    if (n.type === "return_statement" || n.type === "yield_statement") {
      for (const c of named(n)) {
        this.walk(c, ctx);
        ctx.ret = union(ctx.ret, this.eval(c, ctx));
      }
      return;
    }
    if (n.type === "for_statement" || n.type === "for_in_clause" || n.type === "enhanced_for_statement" || n.type === "range_clause") {
      // the loop variable takes the taint of the iterated value
      const iterated = n.childForFieldName("right") ?? n.childForFieldName("value");
      const variable = n.childForFieldName("left") ?? n.childForFieldName("name");
      if (iterated && variable) {
        this.walk(iterated, ctx);
        this.assign(variable, this.eval(iterated, ctx), false, n.startPosition.row + 1, ctx);
        for (const c of named(n)) if (c.id !== iterated.id && c.id !== variable.id) this.walk(c, ctx);
        return;
      }
    }
    for (const c of named(n)) this.walk(c, ctx);
    if (v.calls[n.type]) {
      const parts = callParts(ctx.lang, n);
      const t = this.evalCall(n, ctx);
      // a builder or collection method taints its receiver variable
      if (parts.receiver && v.mutating.test(parts.member)) this.assign(rootName(ctx.lang, parts.receiver), t, true, n.startPosition.row + 1, ctx);
      this.callSinks(n, ctx);
    }
  }

  private callSinks(call: Node, ctx: Ctx): void {
    const info = this.callInfo(call, ctx);
    const { positional } = callParts(ctx.lang, call);
    for (const s of this.cfg.sinks) {
      if (s.property || s.jsxAttribute || !applies(s, ctx.lang) || !matchesCall(s, info)) continue;
      if (s.when && !s.when.test(call.text)) continue;
      if (s.unless?.test(call.text)) continue;
      const picked = s.args === null ? positional.map((_, i) => i) : s.args;
      for (const i of picked) {
        const arg = positional[i];
        if (!arg) continue;
        if (s.fixedOriginSafe && FIXED_ORIGIN.test(staticPrefix(arg))) continue;
        const trace = this.eval(arg, ctx).get(s.rule);
        if (!trace) continue;
        const startLine = call.startPosition.row + 1;
        this.hits.push({
          rule: s.rule,
          trace,
          sink: { text: flat(call.text), file: ctx.file, startLine, endLine: call.endPosition.row + 1 },
          frames: [...ctx.frames, { file: ctx.file, fnStart: ctx.fnStart, at: startLine }],
          provenance: { source: "scope", confidence: ctx.confidence },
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
