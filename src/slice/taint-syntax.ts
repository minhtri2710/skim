import type { Node, Tree } from "@vscode/tree-sitter-wasm";
import type { Grammars } from "../lang/treesitter.ts";
import type { EdgeFact, SymbolFact } from "../model.ts";
import { decided, fold, joinValues, type Prim, type Values } from "./fold-syntax.ts";
import { Bindings, definitionNode } from "./stmt-syntax.ts";
import { callParts, fieldNodes, named, parameterNodes, rootName, syntaxChain, VOCAB, type StatementLanguage } from "./syntax-lang.ts";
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
  type SinkMatcher,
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
  /** Constant values of variables (see fold-syntax.ts). */
  consts: Map<string, Values>;
  /** Known elements of list, array and map variables. */
  shapes: Map<string, Shape>;
  /** Access chains variables stand for (see aliased). */
  origins: Map<string, string>;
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
    const ctx: Ctx = { file, lang, fnStart: fn.startPosition.row + 1, scopes: new Bindings(lang, fn), env: new Map(), consts: new Map(), shapes: new Map(), origins: new Map(), frames: [...frames], ret: new Map(), confidence };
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
    return { chain: this.aliased(parts.chain, parts.receiver, ctx), member: parts.member, module, target };
  }

  /** A chain whose root variable holds the result of another chain: r.exec for r = Runtime.getRuntime() is Runtime.getRuntime.exec. */
  private aliased(chain: string, receiver: Node | null, ctx: Ctx): string {
    const root = receiver ? rootName(ctx.lang, receiver) : null;
    if (!root || !chain.startsWith(`${root.text}.`)) return chain;
    const origin = ctx.origins.get(this.key(root, ctx));
    return origin === undefined ? chain : origin + chain.slice(root.text.length);
  }

  private fold(n: Node | null, ctx: Ctx): Values | null {
    return fold(ctx.lang, n, (id) => ctx.consts.get(this.key(id, ctx)) ?? null);
  }

  eval(n: Node, ctx: Ctx): Taint {
    const v = VOCAB[ctx.lang];
    if (n.type === "identifier") return ctx.env.get(this.key(n, ctx)) ?? EMPTY;
    if (v.calls[n.type]) return this.evalCall(n, ctx);
    if (v.members[n.type] !== undefined) {
      const element = this.element(n, ctx);
      if (element) return element;
      const src = this.matchSource(syntaxChain(n.text), ctx.lang);
      if (src) return this.source(src.rules, n, ctx.file);
      const obj = n.childForFieldName(v.members[n.type]!);
      return obj ? this.eval(obj, ctx) : EMPTY;
    }
    if (v.lambdas.has(n.type) || v.functions.has(n.type)) return EMPTY;
    const cond = v.conditionals[n.type];
    if (cond) {
      const { condition, branches } = cond(n);
      const d = branches.length === 2 ? decided(this.fold(condition, ctx)) : null;
      if (d !== null) return this.eval(branches[d ? 0 : 1]!, ctx);
    }
    return union(...named(n).map((c) => this.eval(c, ctx)));
  }

  private evalCall(call: Node, ctx: Ctx): Taint {
    const info = this.callInfo(call, ctx);
    const lang = ctx.lang;
    const callSource =
      this.cfg.sources.find((s) => applies(s, lang) && (s.module !== undefined || s.member !== undefined) && matchesCall(s, info)) ?? this.matchSource(info.chain, lang);
    if (callSource) return this.source(callSource.rules, call, ctx.file);
    const parts = callParts(lang, call);
    if (!info.target) {
      const read = this.lookup(parts, ctx);
      if (read) return read;
    }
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

  // ---------------------------------------------------------------- collections

  private item(n: Node, ctx: Ctx): Item {
    return this.elementItem(n, ctx) ?? { taint: this.eval(n, ctx), values: this.fold(n, ctx) };
  }

  /** The known element a constant index or key reads: a[1], m["k"]. */
  private elementItem(n: Node, ctx: Ctx): Item | undefined {
    const index = INDEX_FIELD[n.type];
    if (index === undefined) return undefined;
    const obj = n.childForFieldName(VOCAB[ctx.lang].members[n.type]!);
    if (obj?.type !== "identifier") return undefined;
    const shape = ctx.shapes.get(this.key(obj, ctx));
    const key = this.constant(n.childForFieldName(index), ctx);
    return shape && key !== undefined ? (pick(shape, key, ctx.lang) ?? { taint: EMPTY, values: null }) : undefined;
  }

  /** The known elements of a sequence variable or of a constant slice of one (Go s[1:], Python s[1:]). */
  private items(n: Node, ctx: Ctx): readonly Item[] | undefined {
    if (n.type === "identifier") {
      const s = ctx.shapes.get(this.key(n, ctx));
      return s?.k === "seq" ? s.items : undefined;
    }
    let obj: Node | null = null;
    let lo: Node | null = null;
    let hi: Node | null = null;
    if (n.type === "slice_expression") {
      obj = n.childForFieldName("operand");
      lo = n.childForFieldName("start");
      hi = n.childForFieldName("end");
    } else if (n.type === "subscript" && n.childForFieldName("subscript")?.type === "slice") {
      obj = n.childForFieldName("value");
      const parts = n.childForFieldName("subscript")!.children;
      const colon = parts.findIndex((c) => c?.type === ":");
      lo = parts.slice(0, colon).find((c): c is Node => c !== null && c.isNamed) ?? null;
      hi = parts.slice(colon + 1).find((c): c is Node => c !== null && c.isNamed) ?? null;
      if (parts.filter((c) => c?.type === ":").length > 1) return undefined;
    } else return undefined;
    const all = obj ? this.items(obj, ctx) : undefined;
    if (!all) return undefined;
    const from = lo ? this.constant(lo, ctx) : 0;
    const to = hi ? this.constant(hi, ctx) : all.length;
    if (typeof from !== "number" || typeof to !== "number" || from < 0 || to > all.length || from > to) return undefined;
    return all.slice(from, to);
  }

  /** The single constant an index or key folds to. */
  private constant(n: Node | null | undefined, ctx: Ctx): Prim | undefined {
    const v = n ? this.fold(n, ctx) : null;
    return v !== null && v.length === 1 ? v[0] : undefined;
  }

  /** The elements of a list, array or map value built in place, or undefined when they are not all known. */
  private shapeOf(n: Node, ctx: Ctx): Shape | undefined {
    const lang = ctx.lang;
    const seq = (els: readonly Node[]): Shape => ({ k: "seq", items: els.map((e) => this.item(e, ctx)) });
    const map = (pairs: readonly (readonly [Node | null | undefined, Node | null | undefined])[]): Shape | undefined => {
      const entries = new Map<Prim, Item>();
      for (const [k, val] of pairs) {
        const key = this.constant(k, ctx);
        if (key === undefined || !val) return undefined;
        entries.set(key, this.item(val, ctx));
      }
      return { k: "map", entries };
    };
    switch (n.type) {
      case "parenthesized_expression": {
        const inner = named(n);
        return inner.length === 1 ? this.shapeOf(inner[0]!, ctx) : undefined;
      }
      case "cast_expression":
      case "array_creation_expression": {
        const value = n.childForFieldName("value");
        return value ? this.shapeOf(value, ctx) : undefined;
      }
      case "array_initializer":
        return seq(named(n));
      case "list":
      case "tuple":
        return named(n).some((c) => c.type === "list_splat") ? undefined : seq(named(n));
      case "dictionary": {
        const els = named(n);
        return els.every((e) => e.type === "pair") ? map(els.map((e) => [e.childForFieldName("key"), e.childForFieldName("value")] as const)) : undefined;
      }
      case "composite_literal": {
        const els = named(n.childForFieldName("body"));
        const inner = (e: Node | undefined) => (e?.type === "literal_element" ? named(e)[0] : e);
        if (els.every((e) => e.type === "literal_element")) return seq(els.map((e) => inner(e)!).filter((e) => e !== undefined));
        if (els.every((e) => e.type === "keyed_element")) return map(els.map((e) => [inner(named(e)[0]), inner(named(e)[1])] as const));
        return undefined;
      }
      case "object_creation_expression": {
        const p = callParts(lang, n);
        if (p.positional.length > 0 || !COLLECTION.test(p.chain)) return undefined;
        return /Map$|^Hashtable$/.test(p.chain) ? { k: "map", entries: new Map() } : { k: "seq", items: [] };
      }
      case "method_invocation": {
        const p = callParts(lang, n);
        if (/^(Arrays\.asList|List\.of|Set\.of)$/.test(p.chain)) return seq(p.positional);
        if (p.chain === "Map.of" && p.positional.length % 2 === 0) {
          const pairs: [Node, Node][] = [];
          for (let i = 0; i < p.positional.length; i += 2) pairs.push([p.positional[i]!, p.positional[i + 1]!]);
          return map(pairs);
        }
        return undefined;
      }
      case "call_expression": {
        // Go: append(s, a, b) extends the known elements of s
        const p = callParts(lang, n);
        const base = p.chain === "append" && p.positional[0]?.type === "identifier" ? ctx.shapes.get(this.key(p.positional[0], ctx)) : undefined;
        if (base?.k !== "seq" || p.positional.some((a) => a.type === "variadic_argument")) return undefined;
        return { k: "seq", items: [...base.items, ...p.positional.slice(1).map((a) => this.item(a, ctx))] };
      }
      default:
        return undefined;
    }
  }

  /** An element read by a constant index or key from a variable whose elements are known: a[1], m["k"]. */
  private element(n: Node, ctx: Ctx): Taint | undefined {
    if (n.type === "slice_expression" || n.type === "subscript") {
      const part = this.items(n, ctx);
      if (part) return union(...part.map((it) => it.taint));
    }
    return this.elementItem(n, ctx)?.taint;
  }

  /** get(i), get(k), getOrDefault(k, d) and pop() on a variable whose elements are known. */
  private lookup(parts: ReturnType<typeof callParts>, ctx: Ctx): Taint | undefined {
    const recv = parts.receiver;
    if (recv?.type !== "identifier") return undefined;
    const shape = ctx.shapes.get(this.key(recv, ctx));
    if (!shape) return undefined;
    const [a, b] = parts.positional;
    if (parts.member === "pop" && !a && shape.k === "seq") return shape.items.at(-1)?.taint ?? EMPTY;
    if (!/^(get|getOrDefault|pop|elementAt)$/.test(parts.member) || !a) return undefined;
    const key = this.constant(a, ctx);
    if (key === undefined) return undefined;
    const hit = pick(shape, key, ctx.lang);
    if (hit) return hit.taint;
    return b ? this.eval(b, ctx) : EMPTY;
  }

  /** Applies a method call to the known elements of its receiver; false when the receiver has none (any more). */
  private mutate(parts: ReturnType<typeof callParts>, ctx: Ctx): boolean {
    const recv = parts.receiver;
    if (recv?.type !== "identifier") return false;
    const key = this.key(recv, ctx);
    const shape = ctx.shapes.get(key);
    if (!shape) return false;
    const next = this.applied(shape, parts, ctx);
    if (next === "same") return true;
    if (next === undefined) {
      ctx.shapes.delete(key);
      return false;
    }
    ctx.shapes.set(key, next);
    ctx.env.set(key, shapeTaint(next));
    return true;
  }

  private applied(shape: Shape, parts: ReturnType<typeof callParts>, ctx: Ctx): Shape | "same" | undefined {
    const args = parts.positional;
    const index = (n: Node | undefined, len: number, insert: boolean): number | undefined => {
      const i = this.constant(n, ctx);
      if (typeof i !== "number" || !Number.isInteger(i)) return undefined;
      const at = i < 0 && ctx.lang === "python" ? len + i : i;
      return at >= 0 && (insert ? at <= len : at < len) ? at : undefined;
    };
    if (shape.k === "seq") {
      const items = [...shape.items];
      switch (parts.member) {
        case "add":
        case "append":
        case "insert": {
          if (args.length === 1 && parts.member !== "insert") return { k: "seq", items: [...items, this.item(args[0]!, ctx)] };
          const at = args.length === 2 ? index(args[0], items.length, true) : undefined;
          if (at === undefined) return undefined;
          items.splice(at, 0, this.item(args[1]!, ctx));
          return { k: "seq", items };
        }
        case "set": {
          const at = args.length === 2 ? index(args[0], items.length, false) : undefined;
          if (at === undefined) return undefined;
          items[at] = this.item(args[1]!, ctx);
          return { k: "seq", items };
        }
        case "pop":
        case "remove": {
          if (args.length === 0 && parts.member === "pop" && items.length > 0) return { k: "seq", items: items.slice(0, -1) };
          const v = this.constant(args[0], ctx);
          // remove(int) and pop(i) take an index; remove(value) the first equal element, when every element is known
          let at = typeof v === "number" && !(ctx.lang === "python" && parts.member === "remove") ? index(args[0], items.length, false) : undefined;
          if (typeof v === "string" && items.every((it) => it.values?.length === 1)) {
            const found = items.findIndex((it) => it.values![0] === v);
            if (found < 0) return "same";
            at = found;
          }
          if (at === undefined || args.length !== 1) return undefined;
          items.splice(at, 1);
          return { k: "seq", items };
        }
        case "clear":
          return { k: "seq", items: [] };
      }
    } else {
      const entries = new Map(shape.entries);
      const key = this.constant(args[0], ctx);
      switch (parts.member) {
        case "put":
        case "putIfAbsent":
        case "setdefault": {
          if (key === undefined || args.length !== 2) return undefined;
          if (parts.member !== "put" && entries.has(key)) return "same";
          entries.set(key, this.item(args[1]!, ctx));
          return { k: "map", entries };
        }
        case "remove":
        case "pop":
          if (key === undefined) return undefined;
          entries.delete(key);
          return { k: "map", entries };
        case "clear":
          return { k: "map", entries: new Map() };
      }
    }
    return VOCAB[ctx.lang].mutating.test(parts.member) || /^(addAll|putAll|extend|update|insert|sort)$/.test(parts.member) ? undefined : "same";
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

  /** Taint written into left (whole: replaces; otherwise added); the constants, elements and aliases of its variables are forgotten. */
  private assign(left: Node | null, t: Taint, augmented: boolean, line: number, ctx: Ctx): void {
    for (const id of this.targets(left, ctx)) {
      const key = this.key(id, ctx);
      const step = through(t, `${id.text} = ... (${ctx.file}:${line})`);
      const whole = left !== null && left.type === "identifier";
      ctx.env.set(key, whole && !augmented ? step : union(ctx.env.get(key), step));
      ctx.consts.delete(key);
      ctx.shapes.delete(key);
      ctx.origins.delete(key);
    }
  }

  /** One target of an assignment with its own value. */
  private bind(left: Node, right: Node | null, augmented: boolean, line: number, ctx: Ctx): void {
    const t = right ? this.eval(right, ctx) : EMPTY;
    if (left.type === "identifier" && !augmented) {
      const key = this.key(left, ctx);
      const values = right ? this.fold(right, ctx) : null;
      // a collection assigned to a second name is shared: neither name keeps its known elements
      if (right?.type === "identifier") ctx.shapes.delete(this.key(right, ctx));
      const shape = right ? this.shapeOf(right, ctx) : undefined;
      const origin = right ? this.originOf(right, ctx) : undefined;
      this.assign(left, t, false, line, ctx);
      if (values) ctx.consts.set(key, values);
      if (shape) ctx.shapes.set(key, shape);
      if (origin !== undefined) ctx.origins.set(key, origin);
      return;
    }
    const index = INDEX_FIELD[left.type];
    const obj = index !== undefined ? left.childForFieldName(VOCAB[ctx.lang].members[left.type]!) : null;
    if (obj?.type === "identifier" && !augmented) {
      // a[i] = x, m[k] = v on known elements
      const key = this.key(obj, ctx);
      const shape = ctx.shapes.get(key);
      const at = this.constant(left.childForFieldName(index!), ctx);
      if (shape && at !== undefined && right) {
        const item = this.item(right, ctx);
        let next: Shape | undefined;
        if (shape.k === "map") next = { k: "map", entries: new Map(shape.entries).set(at, item) };
        else if (typeof at === "number" && at >= 0 && at < shape.items.length) next = { k: "seq", items: shape.items.map((it, i) => (i === at ? item : it)) };
        if (next) {
          ctx.shapes.set(key, next);
          ctx.env.set(key, shapeTaint(next));
          return;
        }
      }
    }
    this.assign(left, t, augmented, line, ctx);
  }

  /** The access chain a variable now stands for: Runtime.getRuntime for r = Runtime.getRuntime(), response.getWriter for out = response.getWriter(). */
  private originOf(n: Node, ctx: Ctx): string | undefined {
    const v = VOCAB[ctx.lang];
    if (n.type === "parenthesized_expression" && named(n).length === 1) return this.originOf(named(n)[0]!, ctx);
    if (n.type === "cast_expression") {
      const value = n.childForFieldName("value");
      return value ? this.originOf(value, ctx) : undefined;
    }
    if (n.type === "identifier") return ctx.origins.get(this.key(n, ctx));
    let chain: string | undefined;
    if (v.calls[n.type]) {
      const p = callParts(ctx.lang, n);
      chain = this.aliased(p.chain, p.receiver, ctx);
    } else if (v.members[n.type] !== undefined && INDEX_FIELD[n.type] === undefined) chain = syntaxChain(n.text);
    return chain !== undefined && /^[\w$]+(\.[\w$]+)*$/.test(chain) ? chain : undefined;
  }

  private assignment(n: Node, shape: { left: string; right: string }, ctx: Ctx): void {
    const right = n.childForFieldName(shape.right);
    if (right) this.walk(right, ctx);
    const augmented = n.type === "augmented_assignment" || ((n.type === "assignment_statement" || n.type === "assignment_expression") && (n.childForFieldName("operator")?.text ?? "=") !== "=");
    const line = n.startPosition.row + 1;
    for (const left of fieldNodes(n, shape.left)) {
      // a, b = x, y and Go's a, b := x, y pair each target with its value
      const ls = LIST.test(left.type) ? named(left) : [left];
      const rs = right && LIST.test(right.type) ? named(right) : right ? [right] : [];
      if (ls.length === rs.length) ls.forEach((l, i) => this.bind(l, rs[i]!, augmented, line, ctx));
      else this.assign(left, right ? this.eval(right, ctx) : EMPTY, augmented, line, ctx);
    }
  }

  /** Walks a statement or expression; false when control does not continue after it (return, throw, exit calls). */
  private walk(n: Node, ctx: Ctx): boolean {
    const v = VOCAB[ctx.lang];
    if (v.classes.has(n.type)) return true;
    if (v.functions.has(n.type) || v.lambdas.has(n.type)) {
      // closures run with the enclosing environment; their returns are not the enclosing function's
      const ret = ctx.ret;
      const body = n.childForFieldName("body");
      if (body) {
        const saved = snapshot(ctx);
        this.walk(body, ctx);
        restore(ctx, join([saved, snapshot(ctx)]));
      }
      ctx.ret = ret;
      return true;
    }
    const flow = this.control(n, ctx);
    if (flow !== undefined) return flow;
    const assign = v.assigns[n.type];
    if (assign) {
      this.assignment(n, assign, ctx);
      return true;
    }
    if (v.updates.has(n.type)) {
      for (const id of this.targets(named(n)[0] ?? null, ctx)) ctx.consts.delete(this.key(id, ctx));
      return true;
    }
    if (n.type === "return_statement" || n.type === "yield_statement") {
      for (const c of named(n)) {
        this.walk(c, ctx);
        ctx.ret = union(ctx.ret, this.eval(c, ctx));
      }
      return n.type === "yield_statement";
    }
    if (n.type === "for_in_clause") {
      const iterated = n.childForFieldName("right");
      if (iterated) this.walk(iterated, ctx);
      this.assign(n.childForFieldName("left"), iterated ? this.eval(iterated, ctx) : EMPTY, false, n.startPosition.row + 1, ctx);
      return true;
    }
    const cond = v.conditionals[n.type];
    if (cond) {
      const { condition, branches } = cond(n);
      if (condition) this.walk(condition, ctx);
      const d = branches.length === 2 ? decided(this.fold(condition, ctx)) : null;
      branches.forEach((b, i) => {
        if (d === null || d === (i === 0)) this.walk(b, ctx);
      });
      return true;
    }
    for (const c of named(n)) if (!this.walk(c, ctx)) return false;
    if (v.calls[n.type]) {
      const parts = callParts(ctx.lang, n);
      const t = this.evalCall(n, ctx);
      // a builder or collection method taints its receiver variable
      if (!this.mutate(parts, ctx) && parts.receiver && v.mutating.test(parts.member)) this.assign(rootName(ctx.lang, parts.receiver), t, true, n.startPosition.row + 1, ctx);
      this.callSinks(n, ctx);
      // a project function may change a collection it is passed
      if (this.callInfo(n, ctx).target) for (const a of parts.positional) if (a.type === "identifier") ctx.shapes.delete(this.key(a, ctx));
    }
    if (n.type === "throw_statement" || n.type === "raise_statement") return false;
    if (n.type === "expression_statement") {
      const call = named(n)[0];
      if (call && v.calls[call.type] && v.exits.test(callParts(ctx.lang, call).chain)) return false;
    }
    return true;
  }

  private walkAll(stmts: readonly Node[], ctx: Ctx): boolean {
    for (const s of stmts) if (!this.walk(s, ctx)) return false;
    return true;
  }

  /** Runs body from a copy of state; the state after it, or null when control leaves through return or throw. */
  private branch(state: State, ctx: Ctx, body: () => boolean): State | null {
    restore(ctx, copy(state));
    return body() ? snapshot(ctx) : null;
  }

  /** Continues with the join of the branches that fall through; false when none does. */
  private merge(outs: readonly (State | null)[], fallback: State, ctx: Ctx): boolean {
    const live = outs.filter((s): s is State => s !== null);
    restore(ctx, live.length > 0 ? join(live) : fallback);
    return live.length > 0;
  }

  /** Control flow statements: branches run on copies of the state and join where they meet; undefined for other nodes. */
  private control(n: Node, ctx: Ctx): boolean | undefined {
    const f = (name: string) => n.childForFieldName(name);
    switch (n.type) {
      case "if_statement": {
        if (ctx.lang === "go" && f("initializer")) this.walk(f("initializer")!, ctx);
        const clauses = [{ cond: f("condition"), body: f("consequence") }];
        let els: Node | null = null;
        if (ctx.lang === "python") {
          for (const alt of fieldNodes(n, "alternative")) {
            if (alt.type === "elif_clause") clauses.push({ cond: alt.childForFieldName("condition"), body: alt.childForFieldName("consequence") });
            else els = alt.childForFieldName("body");
          }
        } else els = f("alternative");
        return this.choose(clauses, els, ctx);
      }
      case "switch_expression":
      case "switch_statement": {
        if (ctx.lang !== "java") return undefined;
        const cond = f("condition");
        if (cond) this.walk(cond, ctx);
        const cases = named(f("body"))
          .filter((g) => g.type === "switch_block_statement_group" || g.type === "switch_rule")
          .map((g): Case => {
            const labels = named(g).filter((x) => x.type === "switch_label");
            const stmts = named(g).filter((x) => x.type !== "switch_label");
            return {
              stmts,
              isDefault: labels.some((l) => /^default\b/.test(l.text)),
              labels: labels.flatMap((l) => named(l)).map((e) => this.fold(e, ctx)),
              falls: g.type === "switch_block_statement_group" && !endsIn(stmts, JUMPS),
            };
          });
        return this.cases(cases, cond ? this.fold(cond, ctx) : null, true, ctx);
      }
      case "expression_switch_statement":
      case "type_switch_statement":
      case "select_statement": {
        const cs = named(n).filter((c) => /_case$/.test(c.type));
        for (const h of named(n)) if (!/_case$/.test(h.type)) this.walk(h, ctx);
        const value = n.type === "expression_switch_statement" ? f("value") : null;
        const cases = cs.map((c): Case => {
          const labelNodes = [...fieldNodes(c, "value"), ...fieldNodes(c, "type"), ...fieldNodes(c, "communication")];
          const stmts = named(c).filter((x) => !labelNodes.some((l) => l.id === x.id));
          const exprs = labelNodes.flatMap((l) => (l.type === "expression_list" ? named(l) : [l]));
          return {
            stmts,
            isDefault: c.type === "default_case",
            labels: n.type === "expression_switch_statement" ? exprs.map((e) => this.fold(e, ctx)) : exprs.map(() => null),
            falls: endsIn(stmts, new Set(["fallthrough_statement"])),
          };
        });
        return this.cases(cases, value ? this.fold(value, ctx) : null, value !== null || n.type !== "expression_switch_statement", ctx);
      }
      case "match_statement": {
        const subject = f("subject");
        if (subject) this.walk(subject, ctx);
        const cases = named(f("body"))
          .filter((c) => c.type === "case_clause")
          .map((c): Case => ({ stmts: [c.childForFieldName("consequence")].filter((x): x is Node => x !== null), isDefault: /^case\s+_\s*:/.test(c.text), labels: [null], falls: false }));
        return this.cases(cases, null, true, ctx);
      }
      case "for_statement":
      case "enhanced_for_statement":
      case "while_statement":
      case "do_statement": {
        const body = f("body");
        let update: Node[] = [];
        if (n.type === "for_statement" && ctx.lang === "java") {
          for (const h of fieldNodes(n, "init")) this.walk(h, ctx);
          update = fieldNodes(n, "update");
        } else if (n.type === "for_statement" && ctx.lang === "go") {
          const head = named(n).find((c) => c.id !== body?.id) ?? null;
          if (head?.type === "for_clause") {
            const init = head.childForFieldName("initializer");
            if (init) this.walk(init, ctx);
            const c = head.childForFieldName("condition");
            if (c) this.walk(c, ctx);
            const u = head.childForFieldName("update");
            update = u ? [u] : [];
          } else if (head) this.walk(head, ctx);
        } else if (n.type === "for_statement" || n.type === "enhanced_for_statement") {
          // the loop variable takes the taint of the iterated value
          const iterated = f("right") ?? f("value");
          if (iterated) this.walk(iterated, ctx);
          this.assign(f("left") ?? f("name"), iterated ? this.eval(iterated, ctx) : EMPTY, false, n.startPosition.row + 1, ctx);
        }
        const cond = n.type === "while_statement" || n.type === "do_statement" || (n.type === "for_statement" && ctx.lang === "java") ? f("condition") : null;
        if (cond && n.type !== "do_statement") this.walk(cond, ctx);
        const pre = snapshot(ctx);
        const outs: (State | null)[] = [pre];
        if (!(cond && n.type !== "do_statement" && decided(this.fold(cond, ctx)) === false)) {
          // two iterations carry what one iteration writes into the next
          let cur: State = pre;
          for (let i = 0; i < 2; i++) {
            const out = this.branch(cur, ctx, () => (body ? this.walk(body, ctx) : true) && this.walkAll(update, ctx) && (cond === null || this.walk(cond, ctx)));
            if (!out) break;
            outs.push(out);
            cur = out;
          }
        }
        this.merge(outs, pre, ctx);
        const els = f("alternative");
        return els ? this.walk(els, ctx) : true;
      }
      case "try_statement":
      case "try_with_resources_statement": {
        const resources = f("resources");
        if (resources) this.walk(resources, ctx);
        const pre = snapshot(ctx);
        const body = f("body");
        const ok = body ? this.walk(body, ctx) : true;
        const after = snapshot(ctx);
        // a handler may start anywhere in the body
        const handlerStart = join([pre, after]);
        const outs: (State | null)[] = [];
        let done: State | null = ok ? after : null;
        let fin: Node | null = null;
        for (const c of named(n)) {
          if (c.type === "catch_clause" || c.type === "except_clause" || c.type === "except_group_clause") {
            const block = c.childForFieldName("body") ?? named(c).find((x) => x.type === "block") ?? null;
            outs.push(this.branch(handlerStart, ctx, () => (block ? this.walk(block, ctx) : true)));
          } else if (c.type === "else_clause" && done) {
            const block = c.childForFieldName("body");
            const d = done;
            done = this.branch(d, ctx, () => (block ? this.walk(block, ctx) : true));
          } else if (c.type === "finally_clause") fin = named(c).find((x) => x.type === "block") ?? null;
        }
        const live = this.merge([done, ...outs], handlerStart, ctx);
        const finOk = fin ? this.walk(fin, ctx) : true;
        return live && finOk;
      }
      default:
        return undefined;
    }
  }

  /** if / else if / else: each clause whose condition may hold runs on a copy of the state before it. */
  private choose(clauses: readonly { cond: Node | null; body: Node | null }[], els: Node | null, ctx: Ctx): boolean {
    const outs: (State | null)[] = [];
    let taken = false;
    for (const c of clauses) {
      if (c.cond) this.walk(c.cond, ctx);
      const d = decided(this.fold(c.cond, ctx));
      if (d === false) continue;
      const before = snapshot(ctx);
      outs.push(this.branch(before, ctx, () => (c.body ? this.walk(c.body, ctx) : true)));
      restore(ctx, before);
      if (d === true) {
        taken = true;
        break;
      }
    }
    const pre = snapshot(ctx);
    if (!taken) outs.push(els ? this.branch(pre, ctx, () => this.walk(els, ctx)) : pre);
    return this.merge(outs, pre, ctx);
  }

  /**
   * switch and match: the cases the subject's constant values may select (all when it is unknown), each from the
   * state before the switch and through the cases it falls into; the default, or no case, when a value matches none.
   */
  private cases(cases: readonly Case[], subject: Values | null, hasSubject: boolean, ctx: Ctx): boolean {
    const pre = snapshot(ctx);
    const possible: boolean[] = [];
    let unmatched = true;
    let decidedTrue = false;
    for (const c of cases) {
      if (c.isDefault) {
        possible.push(false);
        continue;
      }
      if (!hasSubject) {
        // a Go switch without a value: the first case whose condition holds
        const ds = c.labels.map((l) => decided(l));
        possible.push(!decidedTrue && ds.some((d) => d !== false));
        if (ds.some((d) => d === true)) decidedTrue = true;
      } else possible.push(subject === null || c.labels.some((l) => l === null || l.some((x) => subject.includes(x))));
    }
    if (!hasSubject) unmatched = !decidedTrue;
    else if (subject !== null && cases.every((c) => c.isDefault || c.labels.every((l) => l !== null))) {
      unmatched = subject.some((s) => !cases.some((c) => !c.isDefault && c.labels.some((l) => l!.includes(s))));
    }
    const d = cases.findIndex((c) => c.isDefault);
    if (d >= 0) possible[d] = unmatched;
    const outs: (State | null)[] = d < 0 && unmatched ? [pre] : [];
    cases.forEach((_, i) => {
      if (!possible[i]) return;
      outs.push(
        this.branch(pre, ctx, () => {
          for (let j = i; j < cases.length; j++) {
            if (!this.walkAll(cases[j]!.stmts, ctx)) return false;
            if (!cases[j]!.falls) break;
          }
          return true;
        }),
      );
    });
    return this.merge(outs, pre, ctx);
  }

  // ---------------------------------------------------------------- sinks

  /**
   * The argument vector of a process call: the elements of one array or list argument, or the arguments from
   * argv.from on when they spread (Go exec.Command, ProcessBuilder); null when the call takes a command string.
   */
  private vector(args: readonly Node[], argv: NonNullable<SinkMatcher["argv"]>, ctx: Ctx): Item[] | null {
    const rest = args.slice(argv.from);
    if (rest.length === 1) {
      const a = rest[0]!;
      const known = this.items(a, ctx);
      if (known) return [...known];
      const shape = this.shapeOf(a, ctx);
      if (shape?.k === "seq") return [...shape.items];
      if (!argv.spread) return null;
    }
    return rest.flatMap((a): Item[] => {
      if (a.type !== "variadic_argument") return [this.item(a, ctx)];
      const inner = named(a)[0];
      const known = inner ? this.items(inner, ctx) : undefined;
      return known ? [...known] : [{ taint: inner ? this.eval(inner, ctx) : EMPTY, values: null, spread: true }];
    });
  }

  /** The tainted element that makes an argument vector injectable: the program itself, or the command of a shell -c. */
  private injected(vec: readonly Item[], rule: string): Item | undefined {
    const [program, flag] = vec;
    if (!program) return undefined;
    if (program.taint.has(rule) || program.spread) return program.taint.has(rule) ? program : undefined;
    if (!program.values || !program.values.every((v) => typeof v === "string" && SHELL.test(v))) return undefined;
    if (!flag) return undefined;
    if (flag.spread) return flag.taint.has(rule) ? flag : undefined;
    if (!flag.values || !flag.values.every((v) => typeof v === "string" && SHELL_FLAG.test(v))) return undefined;
    return vec.slice(2).find((it) => it.taint.has(rule));
  }

  private callSinks(call: Node, ctx: Ctx): void {
    const info = this.callInfo(call, ctx);
    const { positional } = callParts(ctx.lang, call);
    const startLine = call.startPosition.row + 1;
    const hit = (rule: string, trace: Taint extends Map<string, infer T> ? T : never) =>
      this.hits.push({
        rule,
        trace,
        sink: { text: flat(call.text), file: ctx.file, startLine, endLine: call.endPosition.row + 1 },
        frames: [...ctx.frames, { file: ctx.file, fnStart: ctx.fnStart, at: startLine }],
        provenance: { source: "scope", confidence: ctx.confidence },
      });
    for (const s of this.cfg.sinks) {
      if (s.property || s.jsxAttribute || !applies(s, ctx.lang) || !matchesCall(s, info)) continue;
      if (s.when && !s.when.test(call.text)) continue;
      if (s.unless?.test(call.text)) continue;
      const picked = s.args === null ? positional.map((_, i) => i) : [...s.args];
      if (s.argv) {
        const vec = this.vector(positional, s.argv, ctx);
        if (vec === null) picked.push(s.argv.from);
        else {
          const it = this.injected(vec, s.rule);
          if (it) hit(s.rule, it.taint.get(s.rule)!);
        }
      }
      for (const i of picked) {
        const arg = positional[i];
        if (!arg) continue;
        if (s.fixedOriginSafe && FIXED_ORIGIN.test(staticPrefix(arg))) continue;
        const trace = this.eval(arg, ctx).get(s.rule);
        if (trace) hit(s.rule, trace);
      }
    }
  }
}

/** An element of a collection: its taint and constant values. spread: an unknown run of elements (Go args...). */
interface Item {
  taint: Taint;
  values: Values | null;
  spread?: true;
}

/** Known elements of a list, array or map variable. */
type Shape = { k: "seq"; items: readonly Item[] } | { k: "map"; entries: ReadonlyMap<Prim, Item> };

/** What a function knows at a point: taint, constant values, known elements and aliases of its variables. */
interface State {
  env: Map<string, Taint>;
  consts: Map<string, Values>;
  shapes: Map<string, Shape>;
  origins: Map<string, string>;
}

interface Case {
  stmts: readonly Node[];
  isDefault: boolean;
  /** Constant values of each label expression (null: unknown). */
  labels: readonly (Values | null)[];
  /** Control continues into the next case (Java without break, Go fallthrough). */
  falls: boolean;
}

/** Java collections whose elements skim tracks when created empty. */
const COLLECTION = /^(ArrayList|LinkedList|Vector|Stack|ArrayDeque|HashSet|LinkedHashSet|TreeSet|HashMap|LinkedHashMap|TreeMap|Hashtable|ConcurrentHashMap)$/;
/** Index or key field of element reads: a[i], d[k], m[k]. */
const INDEX_FIELD: Record<string, string> = { array_access: "index", subscript: "subscript", index_expression: "index" };
/** Multiple assignment targets and values. */
const LIST = /^(expression_list|pattern_list|tuple_pattern|tuple)$/;
const JUMPS: ReadonlySet<string> = new Set(["break_statement", "return_statement", "throw_statement", "yield_statement", "continue_statement"]);
/** Programs that run their -c argument as a shell command. */
const SHELL = /^(.*[\/\\])?(sh|bash|zsh|dash|ksh|csh|tcsh|fish|cmd|cmd\.exe|powershell|powershell\.exe|pwsh|pwsh\.exe)$/i;
const SHELL_FLAG = /^(-c|\/c|\/k|-command)$/i;

function shapeTaint(s: Shape): Taint {
  return union(...(s.k === "seq" ? s.items : [...s.entries.values()]).map((it) => it.taint));
}

function pick(shape: Shape, key: Prim, lang: StatementLanguage): Item | undefined {
  if (shape.k === "map") return shape.entries.get(key);
  if (typeof key !== "number" || !Number.isInteger(key)) return undefined;
  return shape.items[key < 0 && lang === "python" ? shape.items.length + key : key];
}

/** The last statement of a run, through nested blocks, is one of types. */
function endsIn(stmts: readonly Node[], types: ReadonlySet<string>): boolean {
  let last = stmts.at(-1);
  while (last && (last.type === "block" || last.type === "statement_list")) last = named(last).at(-1);
  return last !== undefined && types.has(last.type);
}

function snapshot(ctx: Ctx): State {
  return { env: ctx.env, consts: ctx.consts, shapes: ctx.shapes, origins: ctx.origins };
}

function copy(s: State): State {
  return { env: new Map(s.env), consts: new Map(s.consts), shapes: new Map(s.shapes), origins: new Map(s.origins) };
}

function restore(ctx: Ctx, s: State): void {
  const c = copy(s);
  ctx.env = c.env;
  ctx.consts = c.consts;
  ctx.shapes = c.shapes;
  ctx.origins = c.origins;
}

function joinItem(a: Item, b: Item): Item {
  return { taint: union(a.taint, b.taint), values: joinValues(a.values, b.values), ...(a.spread || b.spread ? { spread: true as const } : {}) };
}

function joinShape(a: Shape | undefined, b: Shape | undefined): Shape | undefined {
  if (!a || !b) return undefined;
  if (a.k === "seq" && b.k === "seq") return a.items.length === b.items.length ? { k: "seq", items: a.items.map((it, i) => joinItem(it, b.items[i]!)) } : undefined;
  if (a.k === "map" && b.k === "map") {
    const entries = new Map<Prim, Item>();
    for (const [k, it] of a.entries) {
      const other = b.entries.get(k);
      entries.set(k, other ? joinItem(it, other) : { taint: it.taint, values: null });
    }
    for (const [k, it] of b.entries) if (!a.entries.has(k)) entries.set(k, { taint: it.taint, values: null });
    return { k: "map", entries };
  }
  return undefined;
}

/** The state where paths meet: any path's taint; constants, elements and aliases all paths agree on. */
function join(states: readonly State[]): State {
  if (states.length === 1) return states[0]!;
  const [first, ...rest] = states as [State, ...State[]];
  const env = new Map<string, Taint>();
  for (const s of states) for (const [k, t] of s.env) env.set(k, union(env.get(k), t));
  const consts = new Map<string, Values>();
  for (const [k, v] of first.consts) {
    let acc: Values | null = v;
    for (const s of rest) acc = joinValues(acc, s.consts.get(k) ?? null);
    if (acc) consts.set(k, acc);
  }
  const shapes = new Map<string, Shape>();
  for (const [k, v] of first.shapes) {
    let acc: Shape | undefined = v;
    for (const s of rest) acc = joinShape(acc, s.shapes.get(k));
    if (acc) shapes.set(k, acc);
  }
  const origins = new Map<string, string>();
  for (const [k, v] of first.origins) if (rest.every((s) => s.origins.get(k) === v)) origins.set(k, v);
  return { env, consts, shapes, origins };
}

/** Leading static text of a string argument (quotes and f/r prefixes removed), "" when it starts dynamically. */
function staticPrefix(n: Node): string {
  const m = /^[a-zA-Z]{0,2}(["'`])(.*)$/s.exec(n.text);
  return m ? m[2]!.split(/[{"'`]/)[0]! : "";
}
