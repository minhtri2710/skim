import type { Node, Tree } from "@vscode/tree-sitter-wasm";
import { memberOf } from "../lang/occurrences.ts";
import type { Grammars } from "../lang/treesitter.ts";
import type { EdgeFact, SymbolFact } from "../model.ts";
import { decided, fold, joinValues, type Prim, type Values } from "./fold-syntax.ts";
import { Bindings, definitionNode } from "./stmt-syntax.ts";
import {
  bodyOf,
  callParts,
  chainText,
  cName,
  cNames,
  DART_STATEMENT,
  exitKind,
  exprChain,
  expressions,
  formatNames,
  isBlock,
  isCall,
  isDetachedBody,
  isElement,
  isGenerator,
  isId,
  named,
  objectOf,
  parameterNodes,
  rootName,
  swiftIfParts,
  syntaxChain,
  tailValue,
  VOCAB,
  type Assign,
  type CallParts,
  type StatementLanguage,
} from "./syntax-lang.ts";
import {
  applies,
  at,
  CLEAN,
  FIXED_ORIGIN,
  flat,
  joinVals,
  mapVal,
  matchesCall,
  put,
  through,
  union,
  val,
  valKey,
  whole,
  without,
  type CallInfo,
  type CompiledTaint,
  type Frame,
  type SinkMatcher,
  type Taint,
  type TaintHit,
  type Val,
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
/** The receiver as an access root (variable keys hold @ or ^, so it never collides with one). */
const THIS = "this";
/** this, Kotlin's this_expression and Swift's self; PHP's $this, Ruby's @x and Scala's this are names (see access). */
const THIS_NODES = /^(this|this_expression|self_expression)$/;
/** Languages that pass the receiver as the first parameter (self, a Go or Rust receiver) instead of as this. */
const EXPLICIT_RECEIVER: ReadonlySet<StatementLanguage> = new Set(["python", "go", "rust"]);
/** Languages that read and write fields by bare name inside methods (implicit this). */
const IMPLICIT_THIS: ReadonlySet<StatementLanguage> = new Set(["java", "csharp", "kotlin", "swift", "scala", "dart", "cpp"]);
/** C++ stream extraction: std::cin >> a >> b. */
const EXTRACT = /^(std\.)?cin$/;
/** A constructor that hands its arguments to a base class or another constructor may store them anywhere in the object. */
const DELEGATES = /\bsuper\b|\bthis\s*\(|:\s*base\s*\(|parent::__construct/;

/** A variable (by binding key) or the receiver, and a property path below it: self.repo.name, @name, this.x. */
interface Access {
  root: string;
  path: string[];
}

/** What a run of a function yields: its return value, and its receiver where it leaves (a constructor's new object). */
interface Run {
  ret: Val;
  self: Val;
}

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
  env: Map<string, Val>;
  /** The receiver (this, $this, Ruby's self); null where it is the first parameter (EXPLICIT_RECEIVER). */
  self: Val | null;
  /** Join of the receiver at each return so far. */
  selfOut: Val | null;
  /** Key of the first parameter, for a receiver passed as one. */
  selfKey: string | null;
  /** Constant values of variables (see fold-syntax.ts). */
  consts: Map<string, Values>;
  /** Known elements of list, array and map variables. */
  shapes: Map<string, Shape>;
  /** Access chains variables stand for (see aliased). */
  origins: Map<string, string>;
  frames: Frame[];
  ret: Val;
  /** Lowest confidence of the edges followed to reach this function. */
  confidence: number;
}

/**
 * Taint for the tree-sitter statement languages (Python, Go, Java, Rust, C#, Kotlin, Ruby, PHP, Swift, Scala, Dart, C,
 * C++): variables are keyed
 * by the scope that binds them; values flow through assignments, string building (concatenation, interpolation,
 * format calls and macros, builders) and calls. A call along a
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
  private readonly memo = new Map<string, Run>();
  private readonly active = new Set<string>();
  private hits: TaintHit[] = [];

  constructor(
    private readonly cfg: CompiledTaint,
    private readonly grammars: Grammars,
    private readonly sites: CallSites,
    private readonly read: (file: string) => string,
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

  /**
   * Analyzes every outermost function of a file with untainted parameters (sources inside, and parameter sources) and
   * returns the hits in the order found. Callee runs are memoized within the file only, so a file's hits never depend
   * on which files were analyzed before it.
   */
  analyzeFile(file: string, lang: StatementLanguage): TaintHit[] {
    const v = VOCAB[lang];
    // outermost functions, and blocks outside any function (Sinatra routes, Ktor modules at top level)
    const visit = (n: Node): void => {
      if (v.functions.has(n.type) || v.lambdas.has(n.type)) {
        this.run(n, file, lang, [], new Map(), [], SCOPE_TAINT_CONFIDENCE, CLEAN);
        return;
      }
      // a Dart method body runs with its signature
      if (isDetachedBody(lang, n)) return;
      for (const c of named(n)) visit(c);
    };
    const root = this.tree(file, lang);
    this.memo.clear();
    const hits: TaintHit[] = (this.hits = []);
    this.pin(file);
    try {
      visit(root);
    } finally {
      this.unpin(file);
    }
    return hits;
  }

  /** Runs a project function with its parameters' values (by position) and its receiver (ignored where it is the first parameter). */
  private analyze(symbol: SymbolFact, lang: StatementLanguage, params: readonly Val[], keywords: ReadonlyMap<string, Val>, frames: readonly Frame[], confidence: number, self: Val): Run {
    const fn = definitionNode(lang, this.tree(symbol.file, lang), symbol);
    if (!VOCAB[lang].functions.has(fn.type) && !VOCAB[lang].lambdas.has(fn.type)) return { ret: CLEAN, self };
    return this.run(fn, symbol.file, lang, params, keywords, frames, confidence, self);
  }

  private run(fn: Node, file: string, lang: StatementLanguage, params: readonly Val[], keywords: ReadonlyMap<string, Val>, frames: readonly Frame[], confidence: number, self: Val): Run {
    const receiver = EXPLICIT_RECEIVER.has(lang) ? null : self;
    const kw = [...keywords].map(([k, v]) => `${k}=${valKey(v)}`).sort();
    const key = `${file}:${fn.startIndex}:${params.map(valKey).join("|")}:${kw.join("|")}:${receiver === null ? "^" : valKey(receiver)}:${confidence}`;
    const done = this.memo.get(key);
    if (done) return done;
    // a recursive or too deep call is not followed: it leaves its receiver as it was
    if (this.active.has(key) || frames.length >= MAX_DEPTH) return { ret: CLEAN, self: receiver ?? params[0] ?? CLEAN };
    this.active.add(key);
    this.pin(file);
    try {
      return this.runPinned(fn, file, lang, params, keywords, frames, confidence, key, receiver);
    } finally {
      this.unpin(file);
      this.active.delete(key);
    }
  }

  private runPinned(fn: Node, file: string, lang: StatementLanguage, params: readonly Val[], keywords: ReadonlyMap<string, Val>, frames: readonly Frame[], confidence: number, key: string, self: Val | null): Run {
    const ctx: Ctx = {
      file,
      lang,
      fnStart: fn.startPosition.row + 1,
      scopes: new Bindings(lang, fn),
      env: new Map(),
      self,
      selfOut: null,
      selfKey: null,
      consts: new Map(),
      shapes: new Map(),
      origins: new Map(),
      frames: [...frames],
      ret: CLEAN,
      confidence,
    };
    const sources = this.parameterSources(fn, file, lang);
    parameterNodes(lang, fn).forEach((p, i) => {
      const source = sources.get(p.name.text);
      const v = joinVals(params[i], keywords.get(p.name.text), source ? val(source) : undefined, p.value ? this.value(p.value, ctx) : undefined);
      const k = this.key(p.name, ctx);
      if (i === 0) ctx.selfKey = k;
      if (whole(v).size > 0) ctx.env.set(k, v);
      // PHP constructor promotion: __construct(private Repo $repo) sets $this->repo
      if (p.node.type === "property_promotion_parameter" && ctx.self) ctx.self = put(ctx.self, p.name.text.replace(/^\$/, ""), v);
    });
    const entry = this.selfNow(ctx);
    const body = bodyOf(lang, fn);
    let live = true;
    if (body) {
      live = this.walk(body, ctx);
      // an expression body, a Rust tail expression, a Ruby method's last statement: the return value
      const tail = tailValue(lang, fn, body);
      if (tail && live) ctx.ret = joinVals(ctx.ret, this.value(tail, ctx));
    }
    const out = live ? joinVals(ctx.selfOut ?? undefined, this.selfNow(ctx)) : (ctx.selfOut ?? entry);
    const run = { ret: ctx.ret, self: out };
    this.memo.set(key, run);
    return run;
  }

  /** The receiver now: this, or the first parameter's value where the receiver is passed as one. */
  private selfNow(ctx: Ctx): Val {
    if (ctx.self) return ctx.self;
    return (ctx.selfKey !== null ? ctx.env.get(ctx.selfKey) : undefined) ?? CLEAN;
  }

  private key(id: Node, ctx: Ctx): string {
    return ctx.scopes.key(id) ?? `^${id.text}`;
  }

  private source(rules: readonly string[], n: Node, file: string, text = n.text): Taint {
    const trace = { source: { text: flat(text), at: `${file}:${n.startPosition.row + 1}` }, steps: [] };
    return new Map(rules.map((r) => [r, trace]));
  }

  /**
   * Parameters a framework fills from the request: Spring annotations (Java, Kotlin), ASP.NET [From*] attributes,
   * PHP attributes, Rust extractor types (Query<T>, Json<T>), and every parameter of a FastAPI route except Depends(...).
   */
  private parameterSources(fn: Node, file: string, lang: StatementLanguage): Map<string, Taint> {
    const out = new Map<string, Taint>();
    for (const [name, t] of this.blockSources(fn, file, lang)) out.set(name.text, t);
    if (lang !== "python") {
      const params = parameterNodes(lang, fn);
      for (const [i, p] of params.entries()) {
        const marks = parameterMarks(lang, p.node, fn, i);
        const m = marks.length > 0 ? this.cfg.paramSources.find((s) => s.languages.has(lang) && marks.some((a) => s.decorator.test(a))) : undefined;
        if (m) out.set(p.name.text, this.source(m.rules, p.node, file));
      }
    } else if (fn.parent?.type === "decorated_definition") {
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

  /** Parameters of a lambda that a framework directive fills from the request: Akka HTTP parameter("q") { q => ... }. */
  private blockSources(fn: Node, file: string, lang: StatementLanguage): [Node, Taint][] {
    const host = lang === "scala" && fn.type === "lambda_expression" ? directiveOf(fn) : null;
    if (!host) return [];
    const chain = isCall(lang, host) ? callParts(lang, host).chain : syntaxChain(host.text);
    const m = this.cfg.sources.find((s) => s.block && applies(s, lang) && s.pattern !== undefined && s.pattern.test(chain));
    return m ? parameterNodes(lang, fn).map((p) => [p.name, this.source(m.rules, host, file)]) : [];
  }

  private matchSource(chain: string, lang: StatementLanguage) {
    return this.cfg.sources.find((s) => applies(s, lang) && !s.fills && !s.block && s.pattern !== undefined && s.module === undefined && s.member === undefined && s.pattern.test(chain));
  }

  /** The resolved edges of a call: its project target (a function, or a class it instantiates; followed when confident) and the package of an external target. */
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
      // Ruby instantiates with Repo.new
      if (!s || (s.name !== member && !(s.kind === "class" && member === "new"))) continue;
      module = "";
      if ((e.kind === "calls" || e.kind === "instantiates") && e.provenance.confidence >= FOLLOW_CONFIDENCE && (e.provenance.source === "scope" || e.provenance.source === "lsp")) {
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

  /** Everything an expression's value may hold. */
  eval(n: Node, ctx: Ctx): Taint {
    return whole(this.value(n, ctx));
  }

  /**
   * The variable or receiver an expression names and the property path below it: x, self.repo.name, this.x,
   * $this->x, @x, and in Java, C# and Kotlin a name bound nowhere in the function (a field through implicit this).
   * Null for element reads, call results and other expressions.
   */
  private access(n: Node | null, ctx: Ctx): Access | null {
    if (!n) return null;
    const lang = ctx.lang;
    if (n.type === "parenthesized_expression") return named(n).length === 1 ? this.access(named(n)[0]!, ctx) : null;
    if (THIS_NODES.test(n.type)) return { root: THIS, path: [] };
    if (isId(lang, n)) {
      if (n.type === "instance_variable") return { root: THIS, path: [n.text.slice(1)] };
      if ((lang === "php" && n.text === "$this") || (lang === "scala" && n.text === "this")) return { root: THIS, path: [] };
      const key = ctx.scopes.key(n);
      if (key === null && IMPLICIT_THIS.has(lang)) return { root: THIS, path: [n.text] };
      return { root: key ?? `^${n.text}`, path: [] };
    }
    if (objectOf(lang, n) === undefined || isElement(lang, n) || elementParts(n)) return null;
    const m = memberOf(lang, n);
    const base = m?.of ? this.access(m.of, ctx) : null;
    return base && m ? { root: base.root, path: [...base.path, m.text] } : null;
  }

  private rootValue(root: string, ctx: Ctx): Val {
    return root === THIS ? this.selfNow(ctx) : (ctx.env.get(root) ?? CLEAN);
  }

  /** Writes v at an access, replacing what it held unless merge; a written variable's constants, elements and alias are forgotten. */
  private write(a: Access, v: Val, merge: boolean, ctx: Ctx): void {
    const cur = this.rootValue(a.root, ctx);
    const path = a.path.join(".");
    const next = a.path.length === 0 ? (merge ? joinVals(cur, v) : v) : put(cur, path, merge ? joinVals(at(cur, path), v) : v);
    if (a.root === THIS && ctx.self) {
      ctx.self = next;
      return;
    }
    const key = a.root === THIS ? (ctx.selfKey ?? THIS) : a.root;
    ctx.env.set(key, next);
    ctx.consts.delete(key);
    ctx.shapes.delete(key);
    ctx.origins.delete(key);
  }

  /** Adds taint to the object an element or member write goes into: obj for obj[i] = x, this.items for this.items[0] = x. */
  private taintContainer(n: Node | null, t: Taint, ctx: Ctx): void {
    for (let cur = n; cur; cur = objectOf(ctx.lang, cur) ?? null) {
      const a = this.access(cur, ctx);
      if (a) {
        this.write(a, val(t), true, ctx);
        return;
      }
      if (objectOf(ctx.lang, cur) === undefined) {
        // a builder chain: sql.append(a).append(b)
        const root = rootName(ctx.lang, cur);
        const ra = root && root.id !== cur.id ? this.access(root, ctx) : null;
        if (ra) this.write(ra, val(t), true, ctx);
        return;
      }
    }
  }

  /** An expression's value with its properties kept apart: names, receivers, property reads, struct literals, calls. */
  value(n: Node, ctx: Ctx): Val {
    if (n.type === "parenthesized_expression" && named(n).length === 1) return this.value(named(n)[0]!, ctx);
    if (isId(ctx.lang, n) || THIS_NODES.test(n.type)) {
      // a name bound nowhere in the function and never written: a request global (params, $_GET)
      const a = this.access(n, ctx);
      if (isId(ctx.lang, n) && ctx.scopes.key(n) === null && !(a && (ctx.env.has(a.root) || (a.root === THIS && a.path.length === 1 && this.selfNow(ctx).fields.has(a.path[0]!))))) {
        const src = this.matchSource(n.text, ctx.lang);
        if (src) return val(this.source(src.rules, n, ctx.file));
      }
      return a ? this.readAccess(a, ctx) : CLEAN;
    }
    if (isCall(ctx.lang, n)) return this.evalCall(n, ctx);
    const obj = objectOf(ctx.lang, n);
    if (obj !== undefined) {
      const element = this.element(n, ctx);
      if (element) return val(element);
      const chain = exprChain(ctx.lang, chainText(ctx.lang, n));
      // a conversion read as a property cleans a source chain too: Scala id.toInt, request.getQueryString("id").get.toInt
      const member = memberOf(ctx.lang, n)?.text;
      const sanitizer = member ? this.cfg.sanitizers.find((s) => s.member !== undefined && applies(s, ctx.lang) && matchesCall(s, { chain, member, module: "?" })) : undefined;
      const src = sanitizer ? undefined : this.matchSource(chain, ctx.lang);
      if (src) return val(this.source(src.rules, n, ctx.file, chainText(ctx.lang, n)));
      const a = this.access(n, ctx);
      const out = a ? this.readAccess(a, ctx) : obj ? val(this.eval(obj, ctx)) : CLEAN;
      return sanitizer ? val(without(whole(out), sanitizer.rules)) : out;
    }
    const literal = this.structLiteral(n, ctx);
    if (literal) return literal;
    return val(this.plain(n, ctx));
  }

  private readAccess(a: Access, ctx: Ctx): Val {
    const v = this.rootValue(a.root, ctx);
    return a.path.length === 0 ? v : at(v, a.path.join("."));
  }

  /** A Rust struct expression or a Go struct literal (&T{...} too): its fields by name; null for other nodes (Go maps, slices and arrays are collections). */
  private structLiteral(n: Node, ctx: Ctx): Val | null {
    if (ctx.lang === "rust" && n.type === "struct_expression") {
      const inits = named(n.childForFieldName("body"));
      const base = inits.find((c) => c.type === "base_field_initializer");
      let out: Val = base && named(base)[0] ? this.value(named(base)[0]!, ctx) : CLEAN;
      for (const c of inits) {
        const short = c.type === "shorthand_field_initializer" ? named(c)[0] : undefined;
        if (short) out = put(out, short.text, this.value(short, ctx));
        else if (c.type === "field_initializer") {
          const name = c.childForFieldName("field");
          const value = c.childForFieldName("value");
          if (name && value) out = put(out, name.text, this.value(value, ctx));
        }
      }
      return out;
    }
    if (ctx.lang !== "go") return null;
    if (n.type === "unary_expression" && n.childForFieldName("operand")?.type === "composite_literal") return this.structLiteral(n.childForFieldName("operand")!, ctx);
    if (n.type !== "composite_literal" || /^(map_type|slice_type|array_type|implicit_length_array_type)$/.test(n.childForFieldName("type")?.type ?? "")) return null;
    const inner = (e: Node | undefined) => (e?.type === "literal_element" ? named(e)[0] : e);
    let out: Val = CLEAN;
    for (const el of named(n.childForFieldName("body"))) {
      const [k, value] = el.type === "keyed_element" ? named(el).map(inner) : [undefined, inner(el)];
      if (!value) continue;
      if (k && (k.type === "identifier" || k.type === "field_identifier")) out = put(out, k.text, this.value(value, ctx));
      else {
        // a positional field: any of them
        const t = this.eval(value, ctx);
        out = mapVal(out, (o) => union(o, t));
      }
    }
    return out;
  }

  /** Taint of the expressions whose value has no fields of its own: operators, strings, collections. */
  private plain(n: Node, ctx: Ctx): Taint {
    const v = VOCAB[ctx.lang];
    if (v.lambdas.has(n.type) || v.functions.has(n.type)) return EMPTY;
    if (isNumericCast(n)) return EMPTY;
    const cond = v.conditionals[n.type];
    if (cond) {
      const { condition, branches } = cond(n);
      const d = branches.length === 2 ? decided(this.fold(condition, ctx), ctx.lang) : null;
      if (d !== null) return this.eval(branches[d ? 0 : 1]!, ctx);
    }
    // if, match and when as expressions: the values their branches yield, not their conditions
    const values = branchValues(ctx.lang, n);
    if (values) return union(...values.map((c) => this.eval(c, ctx)));
    return union(...expressions(ctx.lang, named(n)).map((c) => this.eval(c, ctx)));
  }

  /** Rust format!("{name}") reads the variable name. */
  private formatNames(parts: CallParts, ctx: Ctx): Taint {
    const out: Taint[] = [];
    for (const a of parts.positional) for (const name of formatNames(ctx.lang, a)) out.push(whole(ctx.env.get(ctx.scopes.keyAt(name, a.startIndex, a) ?? `^${name}`) ?? CLEAN));
    return union(...out);
  }

  /**
   * A call's value. A project function runs with its arguments' values, a method also with its receiver (this for a
   * call without one), which then holds what the method left in it; a constructor call yields the object its
   * constructor built. Other calls pass through the taint of their arguments and receiver.
   */
  private evalCall(call: Node, ctx: Ctx): Val {
    const info = this.callInfo(call, ctx);
    const lang = ctx.lang;
    const sanitizer = this.cfg.sanitizers.find((s) => applies(s, lang) && matchesCall(s, info));
    // a sanitizer on a source chain (params[:id].to_i) cleans it: the chain is no source then
    const callSource = sanitizer
      ? undefined
      : (this.cfg.sources.find((s) => applies(s, lang) && !s.fills && !s.block && (s.module !== undefined || s.member !== undefined) && matchesCall(s, info)) ?? this.matchSource(info.chain, lang));
    if (callSource) return val(this.source(callSource.rules, call, ctx.file, chainText(lang, call)));
    const parts = callParts(lang, call);
    if (!info.target) {
      const read = this.lookup(parts, ctx);
      if (read) return val(read);
    }
    const args = call.type === "macro_invocation" ? this.macroArgs(call, ctx) : parts.positional.map((a) => this.value(a, ctx));
    const keywords = new Map([...parts.keywords].map(([k, a]) => [k, this.value(a, ctx)] as const));
    const receiver = parts.receiver ? this.value(parts.receiver, ctx) : this.selfNow(ctx);
    const all = union(...args.map(whole), ...[...keywords.values()].map(whole), parts.receiver ? whole(receiver) : EMPTY, this.formatNames(parts, ctx));
    if (sanitizer) return val(without(all, sanitizer.rules));
    const target = info.target && this.sites.symbol(info.target.toId);
    if (!target) return val(all);
    const frames = [...ctx.frames, { file: ctx.file, fnStart: ctx.fnStart, at: call.startPosition.row + 1 }];
    const confidence = Math.min(ctx.confidence, info.target!.provenance.confidence);
    if (target.kind === "class") return this.construct(target, call, lang, args, keywords, frames, confidence, ctx) ?? val(all);
    if (target.kind !== "method") return this.analyze(target, lang, args, keywords, frames, confidence, CLEAN).ret;
    // self, cls, Rust self and Go receivers take the receiver; the arguments fill the remaining parameters
    const params = parameterNodes(lang, definitionNode(lang, this.tree(target.file, lang), target));
    const first = params[0]?.name.text ?? "";
    const bound = (lang === "python" && SELF.test(first)) || lang === "go" || (lang === "rust" && first === "self");
    if (EXPLICIT_RECEIVER.has(lang) && !bound) return this.analyze(target, lang, args, keywords, frames, confidence, CLEAN).ret;
    const run = this.analyze(target, lang, bound ? [parts.receiver ? receiver : CLEAN, ...args] : args, keywords, frames, confidence, receiver);
    const a = parts.receiver ? this.access(parts.receiver, ctx) : { root: THIS, path: [] };
    if (a && valKey(run.self) !== valKey(receiver)) this.write(a, run.self, false, ctx);
    return run.ret;
  }

  /** The values a Rust macro's tokens read: a token tree holds p.name as separate tokens, read here as one field path. */
  private macroArgs(call: Node, ctx: Ctx): Val[] {
    const tokens = named(call).find((c) => c.type === "token_tree")?.children.filter((c): c is Node => c !== null) ?? [];
    const out: Val[] = [];
    for (let i = 0; i < tokens.length; i++) {
      const t = tokens[i]!;
      if (!t.isNamed) continue;
      if (!isId(ctx.lang, t)) {
        out.push(this.value(t, ctx));
        continue;
      }
      const path: string[] = [];
      while (tokens[i + 1]?.type === "." && tokens[i + 2]?.type === "identifier") {
        path.push(tokens[i + 2]!.text);
        i += 2;
      }
      const a = this.access(t, ctx);
      out.push(a ? this.readAccess({ root: a.root, path: [...a.path, ...path] }, ctx) : this.value(t, ctx));
    }
    return out;
  }

  /**
   * The object a constructor call builds: Python __init__, Java and C# constructors (by arity), PHP __construct with
   * promoted parameters, Ruby initialize, Kotlin val and var constructor parameters, and C# object initializers. A
   * constructor that passes its arguments to a base class or another constructor taints the whole object with them.
   * Undefined when the class has no constructor skim can run for the arguments.
   */
  private construct(cls: SymbolFact, call: Node, lang: StatementLanguage, args: readonly Val[], keywords: ReadonlyMap<string, Val>, frames: readonly Frame[], confidence: number, ctx: Ctx): Val | undefined {
    const node = definitionNode(lang, this.tree(cls.file, lang), cls);
    let self: Val = CLEAN;
    let delegates = false;
    if (lang === "kotlin") {
      const ps = named(named(node).find((c) => c.type === "primary_constructor")).filter((c) => c.type === "class_parameter");
      if (ps.length === 0 && (args.length > 0 || keywords.size > 0)) return undefined;
      ps.forEach((p, i) => {
        const name = named(p).find((c) => c.type === "simple_identifier")?.text;
        if (name && named(p).some((c) => c.type === "binding_pattern_kind")) self = put(self, name, keywords.get(name) ?? args[i] ?? CLEAN);
      });
      delegates = named(node).some((c) => c.type === "delegation_specifier" && named(c)[0]?.type === "constructor_invocation" && named(named(c)[0]).some((x) => x.type === "value_arguments" && named(x).length > 0));
    } else {
      const ctor = constructorOf(lang, node, args.length);
      if (ctor) {
        self = (lang === "python" ? this.run(ctor, cls.file, lang, [CLEAN, ...args], keywords, frames, confidence, CLEAN) : this.run(ctor, cls.file, lang, args, keywords, frames, confidence, CLEAN)).self;
        delegates = DELEGATES.test(bodyOf(lang, ctor)?.text ?? "") || (lang === "csharp" && named(ctor).some((c) => c.type === "constructor_initializer"));
      } else if (args.length > 0 || keywords.size > 0) return undefined;
    }
    if (delegates) self = { taint: union(self.taint, ...args.map(whole), ...[...keywords.values()].map(whole)), fields: self.fields };
    // C#: new A(x) { Name = y }
    const init = lang === "csharp" ? named(call).find((c) => c.type === "initializer_expression") : undefined;
    for (const a of named(init)) {
      const left = a.type === "assignment_expression" ? a.childForFieldName("left") : null;
      const right = a.childForFieldName("right");
      if (left && right && isId(lang, left)) self = put(self, left.text, this.value(right, ctx));
    }
    return self;
  }

  // ---------------------------------------------------------------- collections

  private item(n: Node, ctx: Ctx): Item {
    return this.elementItem(n, ctx) ?? { taint: this.eval(n, ctx), values: this.fold(n, ctx) };
  }

  /** The known element a constant index or key reads: a[1], m["k"]. */
  private elementItem(n: Node, ctx: Ctx): Item | undefined {
    const el = elementParts(n);
    if (!el || !el.obj || !isId(ctx.lang, el.obj) || (ctx.lang === "dart" && el.obj.parent?.id !== n.parent?.id)) return undefined;
    const shape = ctx.shapes.get(this.key(el.obj, ctx));
    const key = this.constant(el.index, ctx);
    return shape && key !== undefined ? (pick(shape, key, ctx.lang) ?? { taint: EMPTY, values: null }) : undefined;
  }

  /** The known elements of a sequence variable or of a constant slice of one (Go s[1:], Python s[1:]). */
  private items(n: Node, ctx: Ctx): readonly Item[] | undefined {
    if (isId(ctx.lang, n)) {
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
        if (lang === "csharp") {
          const init = named(n).find((c) => c.type === "initializer_expression");
          return init ? seq(named(init)) : undefined;
        }
        if (lang === "php") {
          const els = named(n);
          if (!els.every((e) => e.type === "array_element_initializer" && !SPREAD.test(named(e)[0]?.type ?? ""))) return undefined;
          if (els.every((e) => named(e).length === 1)) return seq(els.map((e) => named(e)[0]!));
          return els.every((e) => named(e).length === 2) ? map(els.map((e) => [named(e)[0], named(e)[1]] as const)) : undefined;
        }
        const value = n.childForFieldName("value");
        return value ? this.shapeOf(value, ctx) : undefined;
      }
      case "implicit_array_creation_expression": {
        const init = named(n).find((c) => c.type === "initializer_expression");
        return init ? seq(named(init)) : undefined;
      }
      case "array":
        return lang === "ruby" && !named(n).some((c) => SPREAD.test(c.type)) ? seq(named(n)) : undefined;
      case "hash": {
        if (lang !== "ruby") return undefined;
        const els = named(n);
        return els.every((e) => e.type === "pair" && e.childForFieldName("key")?.type !== "hash_key_symbol")
          ? map(els.map((e) => [e.childForFieldName("key"), e.childForFieldName("value")] as const))
          : undefined;
      }
      case "macro_invocation": {
        const p = callParts(lang, n);
        return p.chain === "vec" ? seq(p.positional) : undefined;
      }
      case "array_initializer":
        return seq(named(n));
      case "list_literal":
        // Dart ['-c', cmd]
        return lang === "dart" && named(n).every((e) => !/spread|if_element|for_element/.test(e.type)) ? seq(named(n).filter((e) => !/type_arguments/.test(e.type))) : undefined;
      case "array_literal":
        return lang === "swift" ? seq(named(n)) : undefined;
      case "initializer_list":
        // char *args[] = {"sh", "-c", cmd, NULL}
        return lang === "c" || lang === "cpp" ? seq(named(n).filter((e) => e.type !== "null")) : undefined;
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
        const p = callParts(lang, n);
        if (lang === "scala") return /^(Seq|List|Array|Vector)$/.test(p.chain) ? seq(p.positional) : undefined;
        if (lang === "kotlin") return /^(listOf|mutableListOf|arrayListOf|arrayOf)$/.test(p.chain) && !p.positional.some((a) => SPREAD.test(a.type)) ? seq(p.positional) : undefined;
        if (lang !== "go") return undefined;
        // Go: append(s, a, b) extends the known elements of s
        const first = p.positional[0];
        const base = p.chain === "append" && first && isId(lang, first) ? ctx.shapes.get(this.key(first, ctx)) : undefined;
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
  private lookup(parts: CallParts, ctx: Ctx): Taint | undefined {
    const recv = parts.receiver;
    if (!recv || !isId(ctx.lang, recv)) return undefined;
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
  private mutate(parts: CallParts, ctx: Ctx): boolean {
    const recv = parts.receiver;
    if (!recv || !isId(ctx.lang, recv)) return false;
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
    ctx.env.set(key, val(shapeTaint(next)));
    return true;
  }

  private applied(shape: Shape, parts: CallParts, ctx: Ctx): Shape | "same" | undefined {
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
    if (isId(ctx.lang, n)) return ctx.lang === "rust" && /^[A-Z]/.test(n.text) ? [] : [n];
    if (objectOf(ctx.lang, n) !== undefined) {
      // a write into obj.x or obj[i] taints obj
      const root = rootName(ctx.lang, n);
      return root ? [root] : [];
    }
    // the type of a Rust tuple struct pattern (Some(x)) or of a declaration is no target
    const type = n.childForFieldName("type");
    return named(n)
      .filter((c) => c.id !== type?.id)
      .flatMap((c) => this.targets(c, ctx));
  }

  /**
   * A value written into left: a variable or a property path takes it (replacing what it held unless augmented), an
   * element write adds its taint to the container, a Rust struct pattern binds each field, other patterns bind every
   * name to all of it.
   */
  private assign(left: Node | null, v: Val, augmented: boolean, line: number, ctx: Ctx): void {
    if (!left) return;
    const lang = ctx.lang;
    if (lang === "rust" && isId(lang, left) && /^[A-Z]/.test(left.text)) return;
    const step = mapVal(v, (t) => through(t, `${flat(left.text, 60)} = ... (${ctx.file}:${line})`));
    const a = this.access(left, ctx);
    if (a) {
      this.write(a, step, augmented, ctx);
      return;
    }
    if (objectOf(lang, left) !== undefined) {
      this.taintContainer(left, whole(step), ctx);
      return;
    }
    if (lang === "rust" && left.type === "struct_pattern") {
      for (const f of named(left).filter((c) => c.type === "field_pattern")) {
        const name = f.childForFieldName("name");
        const pattern = f.childForFieldName("pattern");
        if (!name) continue;
        if (pattern) this.assign(pattern, at(v, name.text), augmented, line, ctx);
        else this.write({ root: this.key(name, ctx), path: [] }, mapVal(at(v, name.text), (t) => through(t, `${name.text} = ... (${ctx.file}:${line})`)), augmented, ctx);
      }
      return;
    }
    // the type of a Rust tuple struct pattern (Some(x)) or of a declaration is no target
    const type = left.childForFieldName("type");
    const all = val(whole(v));
    for (const c of named(left)) if (c.id !== type?.id) this.assign(c, all, augmented, line, ctx);
  }

  /** One target of an assignment with its own value. */
  private bind(left: Node, right: Node | null, augmented: boolean, line: number, ctx: Ctx): void {
    const t = right ? this.value(right, ctx) : CLEAN;
    if (isId(ctx.lang, left) && !augmented) {
      const key = this.key(left, ctx);
      const values = right ? this.fold(right, ctx) : null;
      // a collection assigned to a second name is shared: neither name keeps its known elements
      if (right && isId(ctx.lang, right)) ctx.shapes.delete(this.key(right, ctx));
      const shape = right ? this.shapeOf(right, ctx) : undefined;
      const origin = right ? this.originOf(right, ctx) : undefined;
      this.assign(left, t, false, line, ctx);
      if (values) ctx.consts.set(key, values);
      if (shape) ctx.shapes.set(key, shape);
      if (origin !== undefined) ctx.origins.set(key, origin);
      return;
    }
    const el = elementParts(left);
    if (el?.obj && isId(ctx.lang, el.obj) && !augmented) {
      // a[i] = x, m[k] = v on known elements
      const key = this.key(el.obj, ctx);
      const shape = ctx.shapes.get(key);
      const at = this.constant(el.index, ctx);
      if (shape && at !== undefined && right) {
        const item = this.item(right, ctx);
        let next: Shape | undefined;
        if (shape.k === "map") next = { k: "map", entries: new Map(shape.entries).set(at, item) };
        else if (typeof at === "number" && at >= 0 && at < shape.items.length) next = { k: "seq", items: shape.items.map((it, i) => (i === at ? item : it)) };
        if (next) {
          ctx.shapes.set(key, next);
          ctx.env.set(key, val(shapeTaint(next)));
          return;
        }
      }
    }
    this.assign(left, t, augmented, line, ctx);
  }

  /** The access chain a variable now stands for: Runtime.getRuntime for r = Runtime.getRuntime(), response.getWriter for out = response.getWriter(). */
  private originOf(n: Node, ctx: Ctx): string | undefined {
    if (n.type === "parenthesized_expression" && named(n).length === 1) return this.originOf(named(n)[0]!, ctx);
    if (n.type === "cast_expression") {
      const value = n.childForFieldName("value");
      return value ? this.originOf(value, ctx) : undefined;
    }
    if (isId(ctx.lang, n)) return ctx.origins.get(this.key(n, ctx));
    let chain: string | undefined;
    if (isCall(ctx.lang, n)) {
      const p = callParts(ctx.lang, n);
      chain = this.aliased(p.chain, p.receiver, ctx);
    } else if (objectOf(ctx.lang, n) !== undefined && !isElement(ctx.lang, n) && !elementParts(n)) chain = exprChain(ctx.lang, chainText(ctx.lang, n));
    return chain !== undefined && /^[\w$]+(\.[\w$]+)*$/.test(chain) ? chain : undefined;
  }

  private assignment(n: Node, a: Assign, ctx: Ctx): void {
    const right = a.right;
    // a Dart value is a run of siblings (a, .b, (x)): each may call something
    if (ctx.lang === "dart") for (const c of named(n)) this.walk(c, ctx);
    else if (right) this.walk(right, ctx);
    const augmented = a.augmented;
    const line = n.startPosition.row + 1;
    for (const left of a.left) {
      // a, b = x, y and Go's a, b := x, y pair each target with its value
      const ls = LIST.test(left.type) ? named(left) : [left];
      const rs = right && LIST.test(right.type) ? named(right) : right ? [right] : [];
      if (ls.length === rs.length) ls.forEach((l, i) => this.bind(l, rs[i]!, augmented, line, ctx));
      else this.assign(left, right ? this.value(right, ctx) : CLEAN, augmented, line, ctx);
    }
  }

  /** Walks a statement or expression; false when control does not continue after it (return, throw, exit calls). */
  private walk(n: Node, ctx: Ctx): boolean {
    const v = VOCAB[ctx.lang];
    if (v.classes.has(n.type)) return true;
    if (v.functions.has(n.type) || v.lambdas.has(n.type)) {
      // closures run with the enclosing environment; their returns are not the enclosing function's
      const ret = ctx.ret;
      const selfOut = ctx.selfOut;
      const body = bodyOf(ctx.lang, n);
      if (body) {
        const saved = snapshot(ctx);
        for (const [name, t] of this.blockSources(n, ctx.file, ctx.lang)) ctx.env.set(this.key(name, ctx), val(t));
        this.walk(body, ctx);
        restore(ctx, join([saved, snapshot(ctx)]));
      }
      ctx.ret = ret;
      ctx.selfOut = selfOut;
      return true;
    }
    // C# object initializer: its assignments name the new object's members (see construct), not this
    if (n.type === "initializer_expression") {
      for (const c of named(n)) this.walk(c.type === "assignment_expression" ? (c.childForFieldName("right") ?? c) : c, ctx);
      return true;
    }
    const flow = this.control(n, ctx);
    if (flow !== undefined) return flow;
    const assign = v.assigns[n.type]?.(n);
    if (assign) {
      this.assignment(n, assign, ctx);
      return true;
    }
    const updated = v.updates[n.type]?.(n);
    if (updated) {
      for (const id of this.targets(updated, ctx)) ctx.consts.delete(this.key(id, ctx));
      return true;
    }
    const exit = exitKind(n);
    if (exit === "return" || n.type === "yield_statement") {
      for (const c of named(n)) this.walk(c, ctx);
      for (const c of expressions(ctx.lang, named(n))) ctx.ret = joinVals(ctx.ret, this.value(c, ctx));
      if (n.type !== "yield_statement") ctx.selfOut = joinVals(ctx.selfOut ?? undefined, this.selfNow(ctx));
      return n.type === "yield_statement";
    }
    if (n.type === "for_in_clause") {
      const iterated = n.childForFieldName("right");
      if (iterated) this.walk(iterated, ctx);
      this.assign(n.childForFieldName("left"), val(iterated ? this.eval(iterated, ctx) : EMPTY), false, n.startPosition.row + 1, ctx);
      return true;
    }
    const cond = v.conditionals[n.type];
    if (cond) {
      const { condition, branches } = cond(n);
      if (condition) this.walk(condition, ctx);
      const d = branches.length === 2 ? decided(this.fold(condition, ctx), ctx.lang) : null;
      branches.forEach((b, i) => {
        if (d === null || d === (i === 0)) this.walk(b, ctx);
      });
      return true;
    }
    for (const c of named(n)) if (!this.walk(c, ctx)) return false;
    if (isCall(ctx.lang, n)) {
      const parts = callParts(ctx.lang, n);
      const t = this.evalCall(n, ctx);
      const step = (target: Node) => `${flat(target.text, 60)} = ... (${ctx.file}:${n.startPosition.row + 1})`;
      // a builder or collection method taints its receiver
      if (!this.mutate(parts, ctx) && parts.receiver && v.mutating.test(parts.member)) this.taintContainer(parts.receiver, through(whole(t), step(parts.receiver)), ctx);
      // strcpy(dst, src), sprintf(buf, fmt, x): the first argument takes the others
      const dst = v.outFirst?.test(parts.chain) ? parts.positional[0] : undefined;
      if (dst) this.taintContainer(dst, through(union(...parts.positional.slice(1).map((a) => this.eval(a, ctx))), step(dst)), ctx);
      // fgets(buf, n, stdin), recv(fd, buf, n, 0): the source fills its buffer arguments
      const filled = this.filledBy(parts, ctx);
      if (filled) for (const b of filled.args) this.taintContainer(b, through(this.source(filled.rules, n, ctx.file), step(b)), ctx);
      this.callSinks(n, ctx);
      // a project function may change a collection it is passed
      if (this.callInfo(n, ctx).target) for (const a of parts.positional) if (isId(ctx.lang, a)) ctx.shapes.delete(this.key(a, ctx));
    }
    // std::cin >> a >> b reads into a and b
    if ((ctx.lang === "cpp" || ctx.lang === "c") && n.type === "binary_expression" && n.childForFieldName("operator")?.text === ">>" && n.parent?.type !== "binary_expression") {
      const targets: Node[] = [];
      let stream: Node | null = n;
      while (stream?.type === "binary_expression" && stream.childForFieldName("operator")?.text === ">>") {
        targets.unshift(stream.childForFieldName("right")!);
        stream = stream.childForFieldName("left");
      }
      const src = stream && EXTRACT.test(syntaxChain(stream.text)) ? this.matchSource(syntaxChain(stream.text), ctx.lang) : undefined;
      if (src) for (const t of targets) this.assign(t, val(this.source(src.rules, stream!, ctx.file)), false, n.startPosition.row + 1, ctx);
    }
    // Ruby: s << x appends to s
    if (ctx.lang === "ruby" && n.type === "binary" && n.childForFieldName("operator")?.text === "<<") {
      const left = n.childForFieldName("left");
      const right = n.childForFieldName("right");
      if (left && isId(ctx.lang, left)) this.assign(left, val(right ? this.eval(right, ctx) : EMPTY), true, n.startPosition.row + 1, ctx);
    }
    if (exit === "throw") return false;
    return !this.exitsHere(n, ctx);
  }

  /** A statement that calls something that never returns: sys.exit(1), panic!(..), die(..), a bare Ruby raise. */
  private exitsHere(n: Node, ctx: Ctx): boolean {
    const v = VOCAB[ctx.lang];
    const statement = n.parent !== null && isBlock(ctx.lang, n.parent);
    const inner = named(n);
    const call = n.type === "expression_statement" ? (ctx.lang === "dart" ? inner.at(-1) : inner[0]) : statement ? n : undefined;
    if (call && isCall(ctx.lang, call)) return v.exits.test(callParts(ctx.lang, call).chain);
    return ctx.lang === "ruby" && statement && n.type === "identifier" && v.exits.test(n.text);
  }

  private walkAll(stmts: readonly Node[], ctx: Ctx): boolean {
    for (const s of stmts) if (!this.walk(s, ctx)) return false;
    return true;
  }

  /** if let x = y, guard let x = y, while let x = y: each bound name takes the value after it. */
  private swiftBinds(n: Node, ctx: Ctx): void {
    for (const b of kids(n, "bound_identifier")) {
      const value = b.nextNamedSibling;
      if (value) this.walk(value, ctx);
      this.assign(b, value ? this.value(value, ctx) : CLEAN, false, b.startPosition.row + 1, ctx);
    }
  }

  /** A source that fills buffer arguments instead of returning the input: fgets(buf, ...), recv(fd, buf, ...). */
  private filledBy(parts: CallParts, ctx: Ctx): { rules: readonly string[]; args: Node[] } | undefined {
    const m = this.cfg.sources.find((s) => s.fills !== undefined && applies(s, ctx.lang) && s.pattern !== undefined && s.pattern.test(parts.chain));
    if (!m) return undefined;
    return { rules: m.rules, args: m.fills!.map((i) => parts.positional[i]).filter((a): a is Node => a !== undefined) };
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
    const lang = ctx.lang;
    const line = n.startPosition.row + 1;
    switch (n.type) {
      case "if_statement": {
        if (lang === "swift") {
          const { conds, consequence, alternative } = swiftIfParts(n);
          this.swiftBinds(n, ctx);
          return this.choose([{ cond: conds.length === 1 && kids(n, "bound_identifier").length === 0 ? conds[0]! : null, body: consequence }], alternative, ctx);
        }
        if (lang === "dart") {
          const consequence = f("consequence");
          const cond = named(n).find((c) => consequence !== null && c.endIndex <= consequence.startIndex) ?? null;
          return this.choose([{ cond, body: consequence }], f("alternative"), ctx);
        }
        if (lang === "c" || lang === "cpp") {
          const clause = f("condition");
          for (const c of named(clause).slice(0, -1)) this.walk(c, ctx);
          return this.choose([{ cond: named(clause).at(-1) ?? clause, body: f("consequence") }], named(f("alternative"))[0] ?? null, ctx);
        }
        if (lang === "go" && f("initializer")) this.walk(f("initializer")!, ctx);
        const clauses = [{ cond: f("condition"), body: lang === "php" ? f("body") : f("consequence") }];
        let els: Node | null = null;
        if (lang === "python" || lang === "php") {
          for (const alt of kids(n, "alternative")) {
            if (alt.type === "elif_clause" || alt.type === "else_if_clause") clauses.push({ cond: alt.childForFieldName("condition"), body: alt.childForFieldName(lang === "php" ? "body" : "consequence") });
            else els = alt.childForFieldName("body");
          }
        } else els = f("alternative");
        return this.choose(clauses, els, ctx);
      }
      case "guard_statement": {
        // guard let x = y else { leave }: the code after it runs where the conditions hold
        this.swiftBinds(n, ctx);
        for (const c of named(n).filter((x) => x.type !== "statements" && x.type !== "value_binding_pattern")) this.walk(c, ctx);
        return this.choose([{ cond: null, body: named(n).find((c) => c.type === "statements") ?? null }], null, ctx);
      }
      case "if_expression": {
        if (lang === "scala") {
          const clauses: { cond: Node | null; body: Node | null }[] = [];
          let els: Node | null = null;
          for (let cur: Node | null = n; cur; ) {
            clauses.push({ cond: cur.childForFieldName("condition"), body: cur.childForFieldName("consequence") });
            const alt: Node | null = cur.childForFieldName("alternative");
            if (alt?.type === "if_expression") cur = alt;
            else {
              els = alt;
              cur = null;
            }
          }
          return this.choose(clauses, els, ctx);
        }
        if (lang === "kotlin") {
          const bodies = named(n).filter((c) => c.type === "control_structure_body");
          const cond = named(n).find((c) => c.type !== "control_structure_body") ?? null;
          return this.choose([{ cond, body: bodies[0] ?? null }], bodies[1] ?? null, ctx);
        }
        // Rust: else if chains nest in else clauses
        const clauses: { cond: Node | null; body: Node | null }[] = [];
        let els: Node | null = null;
        for (let cur: Node | null = n; cur; ) {
          clauses.push({ cond: cur.childForFieldName("condition"), body: cur.childForFieldName("consequence") });
          const alt: Node | null = named(cur.childForFieldName("alternative"))[0] ?? null;
          if (alt?.type === "if_expression") cur = alt;
          else {
            els = alt;
            cur = null;
          }
        }
        return this.choose(clauses, els, ctx);
      }
      case "if":
      case "unless": {
        // Ruby: an unless clause runs when its condition fails, so it is never decided
        const clauses: { cond: Node | null; body: Node | null }[] = [];
        let els: Node | null = null;
        for (let cur: Node | null = n; cur; ) {
          const cond = cur.childForFieldName("condition");
          if (cur.type === "unless" && cond) this.walk(cond, ctx);
          clauses.push({ cond: cur.type === "unless" ? null : cond, body: cur.childForFieldName("consequence") });
          const alt: Node | null = cur.childForFieldName("alternative");
          if (alt?.type === "elsif") cur = alt;
          else {
            els = alt;
            cur = null;
          }
        }
        return this.choose(clauses, els, ctx);
      }
      case "if_modifier":
      case "unless_modifier": {
        const cond = f("condition");
        if (n.type === "unless_modifier" && cond) this.walk(cond, ctx);
        return this.choose([{ cond: n.type === "if_modifier" ? cond : null, body: f("body") }], null, ctx);
      }
      case "switch_expression":
      case "switch_statement": {
        if (lang === "csharp") {
          if (n.type === "switch_expression") return undefined;
          const value = f("value");
          if (value) this.walk(value, ctx);
          const cases = named(f("body"))
            .filter((s) => s.type === "switch_section")
            .map((s): Case => {
              const all = named(s);
              const stmts = all.filter((c) => /_statement$|^block$/.test(c.type));
              const labels = all.filter((c) => !stmts.includes(c) && c.type !== "when_clause");
              return {
                stmts,
                isDefault: s.children[0]?.type === "default",
                labels: labels.map((l) => (l.type === "constant_pattern" ? this.fold(named(l)[0] ?? null, ctx) : null)),
                falls: stmts.length === 0,
              };
            });
          return this.cases(cases, value ? this.fold(value, ctx) : null, true, ctx);
        }
        if (lang === "php") {
          const cond = f("condition");
          if (cond) this.walk(cond, ctx);
          const cases = named(f("body"))
            .filter((c) => c.type === "case_statement" || c.type === "default_statement")
            .map((c): Case => {
              const value = c.childForFieldName("value");
              const stmts = named(c).filter((x) => x.id !== value?.id);
              return { stmts, isDefault: c.type === "default_statement", labels: value ? [this.fold(value, ctx)] : [], falls: !endsIn(lang, stmts, JUMPS) };
            });
          return this.cases(cases, cond ? this.fold(cond, ctx) : null, true, ctx);
        }
        if (lang === "swift") {
          const value = f("expr");
          if (value) this.walk(value, ctx);
          const cases = named(n)
            .filter((e) => e.type === "switch_entry")
            .map((e): Case => {
              const isDefault = named(e).some((c) => c.type === "default_keyword");
              const labels = named(e).filter((c) => c.type === "switch_pattern");
              return {
                stmts: named(e).filter((c) => c.type === "statements"),
                isDefault,
                labels: labels.map((l) => (named(named(l)[0]).length === 1 ? this.fold(named(named(l)[0])[0]!, ctx) : null)),
                falls: false,
              };
            });
          return this.cases(cases, value ? this.fold(value, ctx) : null, true, ctx);
        }
        if (lang === "dart" || lang === "c" || lang === "cpp") {
          const cond = f("condition");
          if (cond) this.walk(cond, ctx);
          const subject = cond?.type === "condition_clause" || cond?.type === "parenthesized_expression" ? (named(cond).at(-1) ?? null) : cond;
          const groups = named(f("body")).filter((c) => /^(case_statement|switch_statement_case|switch_statement_default)$/.test(c.type));
          const cases = groups.map((c): Case => {
            if (lang === "dart") {
              const all = named(c).filter((x) => x.type !== "case_builtin");
              const stmts = all.filter((x) => DART_STATEMENT.test(x.type));
              const labels = all.filter((x) => !DART_STATEMENT.test(x.type));
              return {
                stmts,
                isDefault: c.type === "switch_statement_default",
                labels: labels.map((l) => (l.type === "constant_pattern" ? this.fold(named(l)[0] ?? null, ctx) : null)),
                falls: stmts.length === 0,
              };
            }
            const value = c.childForFieldName("value");
            const stmts = named(c).filter((x) => x.id !== value?.id);
            return { stmts, isDefault: value === null, labels: value ? [this.fold(value, ctx)] : [], falls: !endsIn(lang, stmts, JUMPS) };
          });
          return this.cases(cases, subject ? this.fold(subject, ctx) : null, true, ctx);
        }
        if (lang !== "java") return undefined;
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
              falls: g.type === "switch_block_statement_group" && !endsIn(lang, stmts, JUMPS),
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
          const labelNodes = [...kids(c, "value"), ...kids(c, "type"), ...kids(c, "communication")];
          const stmts = named(c).filter((x) => !labelNodes.some((l) => l.id === x.id));
          const exprs = labelNodes.flatMap((l) => (l.type === "expression_list" ? named(l) : [l]));
          return {
            stmts,
            isDefault: c.type === "default_case",
            labels: n.type === "expression_switch_statement" ? exprs.map((e) => this.fold(e, ctx)) : exprs.map(() => null),
            falls: endsIn(lang, stmts, new Set(["fallthrough_statement"])),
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
      case "match_expression": {
        const value = f("value");
        if (lang === "scala") {
          if (value) this.walk(value, ctx);
          const t = value ? this.value(value, ctx) : CLEAN;
          const cases = named(f("body"))
            .filter((c) => c.type === "case_clause")
            .map((c): Case => {
              const pattern = c.childForFieldName("pattern");
              const lit = pattern && !/pattern$|^identifier$|^wildcard$/.test(pattern.type) ? this.fold(pattern, ctx) : null;
              return {
                stmts: kids(c, "body"),
                isDefault: pattern?.type === "wildcard" || (pattern?.type === "identifier" && c.childForFieldName("guard") === null),
                labels: [lit],
                falls: false,
                ...(pattern ? { bind: { pattern, taint: t } } : {}),
              };
            });
          return this.cases(cases, value ? this.fold(value, ctx) : null, true, ctx);
        }
        // Rust: an arm's pattern binds parts of the matched value
        if (value) this.walk(value, ctx);
        const t = value ? this.value(value, ctx) : CLEAN;
        const cases = named(f("body"))
          .filter((c) => c.type === "match_arm")
          .map((arm): Case => {
            const pattern = arm.childForFieldName("pattern");
            const body = arm.childForFieldName("value");
            const lit = named(pattern)[0];
            const plain = pattern !== null && named(pattern).length === 1 && pattern.childForFieldName("condition") === null;
            return {
              stmts: [body].filter((x): x is Node => x !== null),
              isDefault: pattern?.text === "_",
              labels: [plain && lit ? this.fold(lit, ctx) : null],
              falls: false,
              ...(pattern ? { bind: { pattern, taint: t } } : {}),
            };
          });
        return this.cases(cases, value ? this.fold(value, ctx) : null, true, ctx);
      }
      case "when_expression": {
        const subject = named(n).find((c) => c.type === "when_subject") ?? null;
        if (subject) this.walk(subject, ctx);
        const value = subject ? (named(subject).at(-1) ?? null) : null;
        const cases = named(n)
          .filter((c) => c.type === "when_entry")
          .map((e): Case => {
            const conds = named(e).filter((c) => c.type === "when_condition");
            return {
              stmts: named(e).filter((c) => c.type === "control_structure_body"),
              isDefault: e.children.some((c) => c?.type === "else"),
              labels: conds.map((c) => (named(c).length === 1 ? this.fold(named(c)[0]!, ctx) : null)),
              falls: false,
            };
          });
        return this.cases(cases, value ? this.fold(value, ctx) : null, subject !== null, ctx);
      }
      case "case": {
        const value = f("value");
        if (value) this.walk(value, ctx);
        const cases = named(n)
          .filter((c) => c.type === "when" || c.type === "else")
          .map((c): Case => {
            if (c.type === "else") return { stmts: named(c), isDefault: true, labels: [], falls: false };
            const body = c.childForFieldName("body");
            return {
              stmts: [body].filter((x): x is Node => x !== null),
              isDefault: false,
              labels: kids(c, "pattern").map((p) => (named(p).length === 1 ? this.fold(named(p)[0]!, ctx) : null)),
              falls: false,
            };
          });
        return this.cases(cases, value ? this.fold(value, ctx) : null, value !== null, ctx);
      }
      case "for_statement": {
        const body = f("body");
        if (lang === "swift") {
          const sbody = named(n).find((c) => c.type === "statements") ?? null;
          const where = named(n).find((c) => c.type === "where_clause");
          return this.loop(ctx, { cond: null, body: sbody, each: { targets: [f("item")], iterated: f("collection") }, line, ...(where ? { update: [] } : {}) });
        }
        if (lang === "dart") {
          const parts = named(n).find((c) => c.type === "for_loop_parts") ?? null;
          const name = parts?.childForFieldName("name") ?? null;
          if (name) return this.loop(ctx, { cond: null, body, each: { targets: [name], iterated: kids(parts!, "value").at(-1) ?? null }, line });
          return this.loop(ctx, { init: parts ? kids(parts, "init") : [], cond: parts?.childForFieldName("condition") ?? null, update: parts ? kids(parts, "update") : [], body });
        }
        if (lang === "c" || lang === "cpp") return this.loop(ctx, { init: kids(n, "initializer"), cond: f("condition"), update: kids(n, "update"), body });
        if (lang === "java" || lang === "csharp" || lang === "php") {
          const init = [...kids(n, "init"), ...kids(n, "initializer"), ...kids(n, "initialize")];
          const update = [...kids(n, "update"), ...kids(n, "increment")];
          return this.loop(ctx, { init, cond: f("condition"), update, body });
        }
        if (lang === "go") {
          const head = named(n).find((c) => c.id !== body?.id) ?? null;
          if (head?.type === "for_clause") {
            const parts = ["initializer", "condition"].map((x) => head.childForFieldName(x)).filter((x): x is Node => x !== null);
            const u = head.childForFieldName("update");
            return this.loop(ctx, { init: parts, cond: null, update: u ? [u] : [], body });
          }
          return this.loop(ctx, { init: head ? [head] : [], cond: null, update: [], body });
        }
        if (lang === "kotlin") {
          const all = named(n);
          const kbody = all.find((c) => c.type === "control_structure_body") ?? null;
          const target = all.find((c) => c.type === "variable_declaration" || c.type === "multi_variable_declaration") ?? null;
          const iterated = all.find((c) => c.id !== target?.id && c.id !== kbody?.id && c.type !== "annotation") ?? null;
          return this.loop(ctx, { cond: null, body: kbody, each: { targets: [target], iterated }, line });
        }
        // Python
        return this.loop(ctx, { cond: null, body, each: { targets: [f("left")], iterated: f("right") }, els: f("alternative"), line });
      }
      case "enhanced_for_statement":
        return this.loop(ctx, { cond: null, body: f("body"), each: { targets: [f("name")], iterated: f("value") }, line });
      case "foreach_statement": {
        const body = f("body");
        if (lang === "csharp") return this.loop(ctx, { cond: null, body, each: { targets: [f("left")], iterated: f("right") }, line });
        const [iterated, ...targets] = named(n).filter((c) => c.id !== body?.id);
        return this.loop(ctx, { cond: null, body, each: { targets, iterated: iterated ?? null }, line });
      }
      case "for_expression": {
        if (lang === "scala") {
          // for (x <- xs; y = f(x) if g(y)): each generator binds, each guard is read
          for (const e of named(f("enumerators")).filter((x) => x.type === "enumerator")) {
            const [target, value] = named(e);
            if (isGenerator(e) && target && value) {
              this.walk(value, ctx);
              this.assign(target, val(this.eval(value, ctx)), false, line, ctx);
            } else for (const c of named(e)) this.walk(c, ctx);
          }
          return this.loop(ctx, { cond: null, body: f("body") });
        }
        return this.loop(ctx, { cond: null, body: f("body"), each: { targets: [f("pattern")], iterated: f("value") }, line });
      }
      case "for_range_loop":
        return this.loop(ctx, { cond: null, body: f("body"), each: { targets: cNames(f("declarator")), iterated: f("right") }, line });
      case "for":
        return this.loop(ctx, { cond: null, body: f("body"), each: { targets: [f("pattern")], iterated: f("value") }, line });
      case "while_statement":
      case "while_expression":
      case "while":
      case "while_modifier": {
        if (lang === "swift") {
          const sbody = named(n).find((c) => c.type === "statements") ?? null;
          const conds = named(n).filter((c) => c.id !== sbody?.id && c.type !== "value_binding_pattern" && c.type !== "simple_identifier");
          this.swiftBinds(n, ctx);
          return this.loop(ctx, { cond: conds.length === 1 && kids(n, "bound_identifier").length === 0 ? conds[0]! : null, body: sbody });
        }
        if (lang === "kotlin") {
          const kbody = named(n).find((c) => c.type === "control_structure_body") ?? null;
          return this.loop(ctx, { cond: named(n).find((c) => c.id !== kbody?.id) ?? null, body: kbody });
        }
        return this.loop(ctx, { cond: f("condition"), body: f("body"), els: lang === "python" ? f("alternative") : null });
      }
      case "until":
      case "until_modifier":
        return this.loop(ctx, { cond: f("condition"), negated: true, body: f("body") });
      case "loop_expression":
        return this.loop(ctx, { cond: null, body: f("body") });
      case "do_statement": {
        if (lang === "swift") {
          const handlers = named(n)
            .filter((c) => c.type === "catch_block")
            .map((c) => named(c).filter((x) => x.type === "statements"));
          return this.attempt(ctx, { body: named(n).filter((c) => c.type === "statements"), handlers, orElse: null, fin: null });
        }
        return this.loop(ctx, { cond: f("condition"), doWhile: true, body: f("body") });
      }
      case "repeat_while_statement":
        return this.loop(ctx, { cond: f("condition"), doWhile: true, body: named(n).find((c) => c.type === "statements") ?? null });
      case "do_while_expression":
        return this.loop(ctx, { cond: f("condition"), doWhile: true, body: f("body") });
      case "do_while_statement": {
        const kbody = named(n).find((c) => c.type === "control_structure_body") ?? null;
        return this.loop(ctx, { cond: named(n).find((c) => c.id !== kbody?.id) ?? null, doWhile: true, body: kbody });
      }
      case "try_statement":
      case "try_with_resources_statement": {
        const resources = f("resources");
        if (resources) this.walk(resources, ctx);
        const handlers: Node[][] = [];
        let orElse: Node[] | null = null;
        let fin: Node[] | null = null;
        const body = f("body");
        for (const c of named(n)) {
          // a Dart handler is the block after its on and catch clauses
          if (lang === "dart") {
            if (c.type === "block" && c.id !== body?.id) handlers.push([c]);
          } else if (c.type === "catch_clause" || c.type === "except_clause" || c.type === "except_group_clause") {
            const block = c.childForFieldName("body") ?? named(c).find((x) => x.type === "block") ?? null;
            handlers.push(block ? [block] : []);
          }
          if (c.type === "else_clause") orElse = kids(c, "body");
          else if (c.type === "finally_clause") fin = [c.childForFieldName("body") ?? named(c).find((x) => x.type === "block")].filter((x): x is Node => x !== null && x !== undefined);
        }
        return this.attempt(ctx, { body: kids(n, "body"), handlers, orElse, fin });
      }
      case "try_expression": {
        if (lang === "scala") {
          const catches = named(n).find((c) => c.type === "catch_clause");
          const handlers = named(named(catches)[0]).filter((c) => c.type === "case_clause").map((c) => kids(c, "body"));
          const fin = named(n).find((c) => c.type === "finally_clause");
          return this.attempt(ctx, { body: kids(n, "body"), handlers, orElse: null, fin: fin ? named(fin) : null });
        }
        if (lang !== "kotlin") return undefined;
        const handlers: Node[][] = [];
        let fin: Node[] | null = null;
        for (const c of named(n)) {
          if (c.type === "catch_block") handlers.push(named(c).filter((x) => x.type === "statements"));
          else if (c.type === "finally_block") fin = named(c).filter((x) => x.type === "statements");
        }
        return this.attempt(ctx, { body: named(n).filter((c) => c.type === "statements"), handlers, orElse: null, fin });
      }
      case "begin":
      case "body_statement": {
        if (lang !== "ruby") return undefined;
        const all = named(n);
        if (!all.some((c) => c.type === "rescue" || c.type === "ensure")) return undefined;
        const handlers = all.filter((c) => c.type === "rescue").map((c) => kids(c, "body"));
        const orElse = all.find((c) => c.type === "else");
        const fin = all.find((c) => c.type === "ensure");
        return this.attempt(ctx, {
          body: all.filter((c) => !/^(rescue|else|ensure)$/.test(c.type)),
          handlers,
          orElse: orElse ? named(orElse) : null,
          fin: fin ? named(fin) : null,
        });
      }
      default:
        return undefined;
    }
  }

  /**
   * A loop: the header once, then the body (and the update and condition) twice from the state before it, since two
   * iterations carry what one iteration writes into the next; the loop may also run no iteration. each: a for-each
   * loop whose targets take the taint of the iterated value.
   */
  private loop(
    ctx: Ctx,
    l: {
      init?: readonly Node[];
      cond: Node | null;
      update?: readonly Node[];
      body: Node | null;
      doWhile?: boolean;
      negated?: boolean;
      each?: { targets: readonly (Node | null)[]; iterated: Node | null };
      els?: Node | null;
      line?: number;
    },
  ): boolean {
    for (const h of l.init ?? []) this.walk(h, ctx);
    if (l.each) {
      const iterated = l.each.iterated;
      if (iterated) this.walk(iterated, ctx);
      const t = val(iterated ? this.eval(iterated, ctx) : EMPTY);
      for (const target of l.each.targets) this.assign(target, t, false, l.line ?? 0, ctx);
    }
    const cond = l.cond;
    if (cond && !l.doWhile) this.walk(cond, ctx);
    const pre = snapshot(ctx);
    const outs: (State | null)[] = [pre];
    if (!(cond && !l.doWhile && !l.negated && decided(this.fold(cond, ctx), ctx.lang) === false)) {
      let cur: State = pre;
      for (let i = 0; i < 2; i++) {
        const out = this.branch(cur, ctx, () => (l.body ? this.walk(l.body, ctx) : true) && this.walkAll(l.update ?? [], ctx) && (cond === null || this.walk(cond, ctx)));
        if (!out) break;
        outs.push(out);
        cur = out;
      }
    }
    this.merge(outs, pre, ctx);
    return l.els ? this.walk(l.els, ctx) : true;
  }

  /** try/catch/else/finally: a handler may start anywhere in the body; else runs after a body that completes. */
  private attempt(ctx: Ctx, t: { body: readonly Node[]; handlers: readonly (readonly Node[])[]; orElse: readonly Node[] | null; fin: readonly Node[] | null }): boolean {
    const pre = snapshot(ctx);
    const ok = this.walkAll(t.body, ctx);
    const after = snapshot(ctx);
    const handlerStart = join([pre, after]);
    const outs = t.handlers.map((h) => this.branch(handlerStart, ctx, () => this.walkAll(h, ctx)));
    let done: State | null = ok ? after : null;
    if (t.orElse && done) {
      const orElse = t.orElse;
      done = this.branch(done, ctx, () => this.walkAll(orElse, ctx));
    }
    const live = this.merge([done, ...outs], handlerStart, ctx);
    const finOk = t.fin ? this.walkAll(t.fin, ctx) : true;
    return live && finOk;
  }

  /** if / else if / else: each clause whose condition may hold runs on a copy of the state before it. */
  private choose(clauses: readonly { cond: Node | null; body: Node | null }[], els: Node | null, ctx: Ctx): boolean {
    const outs: (State | null)[] = [];
    let taken = false;
    for (const c of clauses) {
      if (c.cond) this.walk(c.cond, ctx);
      const d = decided(this.fold(c.cond, ctx), ctx.lang);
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
        const ds = c.labels.map((l) => decided(l, ctx.lang));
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
          const bind = cases[i]!.bind;
          if (bind) this.assign(bind.pattern, bind.taint, false, bind.pattern.startPosition.row + 1, ctx);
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
    return rest.flatMap((a, i): Item[] => {
      // Dart Process.run('sh', ['-c', cmd]): a list after the program continues the vector
      if (i > 0 && a.type !== "variadic_argument") {
        const known = this.items(a, ctx);
        const shape = known ? undefined : this.shapeOf(a, ctx);
        const els = known ?? (shape?.k === "seq" ? shape.items : undefined);
        if (els) return [...els];
      }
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

/** What a function knows at a point: values, constant values, known elements and aliases of its variables, and the receiver. */
interface State {
  self: Val | null;
  env: Map<string, Val>;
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
  /** A Rust match arm's pattern, bound to the matched value. */
  bind?: { pattern: Node; taint: Val };
}

/** Java collections whose elements skim tracks when created empty. */
const COLLECTION = /^(ArrayList|LinkedList|Vector|Stack|ArrayDeque|HashSet|LinkedHashSet|TreeSet|HashMap|LinkedHashMap|TreeMap|Hashtable|ConcurrentHashMap)$/;
/** Multiple assignment targets and values: a, b = x, y; [$a, $b] = [x, y]; let (a, b) = (x, y). */
const LIST = /^(expression_list|pattern_list|tuple_pattern|tuple|left_assignment_list|right_assignment_list|tuple_expression)$/;
const JUMPS: ReadonlySet<string> = new Set(["break_statement", "return_statement", "throw_statement", "yield_statement", "continue_statement", "throw_expression"]);
/** Spread elements: their elements are unknown. */
const SPREAD = /^(splat_argument|hash_splat_argument|list_splat|spread_element|variadic_unpacking|spread_expression)$/;
/** Casts to a number: (int) $x, x as i64 leave nothing to inject. */
const NUMERIC = /^(int|integer|float|double|bool|boolean|long|short|byte|decimal|[iu](8|16|32|64|128|size)|f32|f64)$/i;

function isNumericCast(n: Node): boolean {
  return (n.type === "cast_expression" || n.type === "type_cast_expression") && NUMERIC.test(n.childForFieldName("type")?.text.trim() ?? "");
}

/** The object and the index of an element read: a[i], d[k], $a[0], arr[0] (null for slices). */
function elementParts(n: Node): { obj: Node | null; index: Node | null } | undefined {
  // Swift a[i] (a call with brackets), Dart a[i] (an index selector after a)
  if (n.type === "call_expression" && n.children.length === 2) {
    const args = named(named(n)[1]).find((c) => c.type === "value_arguments");
    if (args?.children[0]?.type === "[") {
      const vs = named(args);
      return vs.length === 1 ? { obj: named(n)[0] ?? null, index: vs[0]!.childForFieldName("value") ?? named(vs[0]!).at(-1) ?? null } : undefined;
    }
  }
  if (n.type === "selector" || n.type === "unconditional_assignable_selector") {
    const sel = n.type === "selector" ? named(n)[0] : n;
    const index = named(sel).find((c) => c.type === "index_selector");
    if (index) return { obj: n.previousNamedSibling, index: named(index)[0] ?? null };
  }
  switch (n.type) {
    case "array_access":
      return { obj: n.childForFieldName("array"), index: n.childForFieldName("index") };
    case "subscript": {
      const sub = n.childForFieldName("subscript");
      return sub?.type === "slice" ? undefined : { obj: n.childForFieldName("value"), index: sub };
    }
    case "index_expression": {
      // Go: operand and index fields; Rust: unnamed
      const obj = n.childForFieldName("operand");
      if (obj) return { obj, index: n.childForFieldName("index") };
      const [o, i] = named(n);
      return { obj: o ?? null, index: i ?? null };
    }
    case "element_reference": {
      const obj = n.childForFieldName("object");
      const idx = named(n).filter((c) => c.id !== obj?.id);
      return idx.length === 1 ? { obj, index: idx[0]! } : undefined;
    }
    case "subscript_expression": {
      const [o, i] = named(n);
      return { obj: o ?? null, index: i ?? null };
    }
    case "element_access_expression": {
      const args = named(n.childForFieldName("subscript"));
      return args.length === 1 ? { obj: n.childForFieldName("expression"), index: named(args[0]!)[0] ?? null } : undefined;
    }
    case "indexing_expression": {
      const [o, suffix] = named(n);
      const idx = named(suffix);
      return idx.length === 1 ? { obj: o ?? null, index: idx[0]! } : undefined;
    }
    default:
      return undefined;
  }
}

/** The named children of a node in a field. */
function kids(n: Node, field: string): Node[] {
  return n.childrenForFieldName(field).filter((c): c is Node => c !== null);
}

/**
 * The values an if, match or when expression yields: the tail expression of each branch. Undefined for other
 * nodes, and for statements (their branches yield nothing that flows on).
 */
function branchValues(lang: StatementLanguage, n: Node): Node[] | undefined {
  const tail = (b: Node | null | undefined): Node[] => {
    if (!b) return [];
    if (b.type === "else_clause") return tail(named(b)[0]);
    if (b.type === "if_expression" || b.type === "match_expression" || b.type === "when_expression") return branchValues(lang, b) ?? [];
    if (!isBlock(lang, b) && b.type !== "block") return [b];
    const last = named(b).at(-1);
    if (!last) return [];
    if (lang === "rust" && last.type === "expression_statement") return last.text.trimEnd().endsWith(";") ? [] : tail(named(last)[0]);
    return tail(last);
  };
  switch (n.type) {
    case "if_expression":
      if (lang === "kotlin") return named(n).filter((c) => c.type === "control_structure_body").flatMap(tail);
      return [n.childForFieldName("consequence"), n.childForFieldName("alternative")].flatMap(tail);
    case "match_expression":
      return named(n.childForFieldName("body")).filter((a) => a.type === "match_arm").flatMap((a) => tail(a.childForFieldName("value")));
    case "when_expression":
      return named(n).filter((e) => e.type === "when_entry").flatMap((e) => named(e).filter((c) => c.type === "control_structure_body").flatMap(tail));
    case "switch_expression":
      return lang === "csharp" ? named(n).filter((a) => a.type === "switch_expression_arm").map((a) => named(a).at(-1)!) : undefined;
    default:
      return undefined;
  }
}

/**
 * Names of the annotations, attributes and extractor types on a parameter that a framework fills from the request:
 * RequestParam (Java, Kotlin), FromQuery (C#), Query (Rust Query<T>, web::Query<T>), MapQueryString (PHP).
 */
function parameterMarks(lang: StatementLanguage, p: Node, fn: Node, index: number): string[] {
  const last = (t: string) => t.replace(/<[\s\S]*$/, "").replace(/\(.*$/s, "").split(/::|\.|\\/).pop()!.trim();
  switch (lang) {
    case "java":
      return named(named(p).find((c) => c.type === "modifiers")).map((a) => last(a.childForFieldName("name")?.text ?? ""));
    case "scala":
      return named(p)
        .filter((c) => c.type === "annotation")
        .map((a) => last(a.childForFieldName("name")?.text ?? ""));
    case "c":
    case "cpp": {
      // the command line: main's argv
      const name = cName(fn.childForFieldName("declarator"));
      return name?.text === "main" && index === 1 ? ["main.argv"] : [];
    }
    case "kotlin": {
      // the annotations precede the parameter as a parameter_modifiers sibling
      const prev = p.previousNamedSibling;
      const mods = prev?.type === "parameter_modifiers" ? named(prev) : named(named(p).find((c) => c.type === "parameter_modifiers"));
      return mods.filter((a) => a.type === "annotation").map((a) => last(a.text.replace(/^@/, "")));
    }
    case "csharp":
    case "php":
      return named(p)
        .filter((c) => c.type === "attribute_list")
        .flatMap((l) => l.descendantsOfType("attribute"))
        .map((a) => last(a?.childForFieldName("name")?.text ?? named(a)[0]?.text ?? ""));
    case "rust": {
      const t = p.childForFieldName("type");
      if (!t) return [];
      // web::Query<T>, axum::extract::Path<T>, Json<T>: the generic's base name
      const base = t.type === "generic_type" ? t.childForFieldName("type") : null;
      return base ? [last(base.text)] : [];
    }
    default:
      return [];
  }
}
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
function endsIn(lang: StatementLanguage, stmts: readonly Node[], types: ReadonlySet<string>): boolean {
  let last = stmts.at(-1);
  while (last && (isBlock(lang, last) || last.type === "block" || last.type === "statement_list" || last.type === "expression_statement")) last = named(last).at(-1);
  return last !== undefined && types.has(last.type);
}

function snapshot(ctx: Ctx): State {
  return { self: ctx.self, env: ctx.env, consts: ctx.consts, shapes: ctx.shapes, origins: ctx.origins };
}

function copy(s: State): State {
  return { self: s.self, env: new Map(s.env), consts: new Map(s.consts), shapes: new Map(s.shapes), origins: new Map(s.origins) };
}

function restore(ctx: Ctx, s: State): void {
  const c = copy(s);
  ctx.self = c.self;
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
  const env = new Map<string, Val>();
  for (const s of states) for (const [k, v] of s.env) env.set(k, joinVals(env.get(k), v));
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
  return { self: first.self === null ? null : joinVals(...states.map((s) => s.self ?? undefined)), env, consts, shapes, origins };
}

/** The constructor a class runs for a number of arguments: Java and C# by arity, Python __init__, PHP __construct, Ruby initialize. */
function constructorOf(lang: StatementLanguage, cls: Node, arity: number): Node | null {
  const members = named(cls.childForFieldName("body")).map((m) => (m.type === "decorated_definition" ? (m.childForFieldName("definition") ?? m) : m));
  const name = (m: Node) => m.childForFieldName("name")?.text;
  let ctors: Node[];
  switch (lang) {
    case "java":
    case "csharp":
      ctors = members.filter((m) => m.type === "constructor_declaration");
      break;
    case "python":
      ctors = members.filter((m) => m.type === "function_definition" && name(m) === "__init__");
      break;
    case "php":
      ctors = members.filter((m) => m.type === "method_declaration" && name(m) === "__construct");
      break;
    case "ruby":
      ctors = members.filter((m) => m.type === "method" && name(m) === "initialize");
      break;
    default:
      return null;
  }
  if (ctors.length <= 1) return ctors[0] ?? null;
  return ctors.find((c) => parameterNodes(lang, c).length === arity) ?? null;
}

/** The Akka HTTP directive call a lambda is the block argument of: parameter("q") { q => ... }. */
function directiveOf(lambda: Node): Node | null {
  const block = lambda.parent;
  const call = block?.type === "block" ? block.parent : null;
  return call?.type === "call_expression" && call.childForFieldName("arguments")?.id === block!.id ? call.childForFieldName("function") : null;
}

/** Leading static text of a string argument (quotes and f/r prefixes removed), "" when it starts dynamically. */
function staticPrefix(n: Node): string {
  const m = /^[a-zA-Z]{0,2}(["'`])(.*)$/s.exec(n.text);
  return m ? m[2]!.split(/[{"'`]/)[0]! : "";
}
