import ts from "typescript";
import { importedPackage, packageOfDeclaration } from "../extract/modules.ts";
import type { Project } from "../extract/program.ts";
import type { Language } from "../lang/registry.ts";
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
  type SourceMatcher,
  type Taint,
  type TaintHit,
  type Val,
} from "./taint-model.ts";

type Fn = ts.SignatureDeclaration & { body?: ts.Node | undefined };

const EMPTY: Taint = new Map();
/** Call depth below a root function; deeper callees are treated as opaque propagators. */
const MAX_DEPTH = 6;
const PROVENANCE = { source: "type" as const, confidence: 0.9 };

interface Ctx {
  fn: Fn;
  file: string;
  fnStart: number;
  env: Map<ts.Symbol, Val>;
  /** The receiver: what its properties hold, written through this.x. */
  self: Val;
  frames: Frame[];
  ret: Val;
  /** Access chains an equality check holds to a constant here (ctx.headers.host === "a.com"): clean to read. */
  pinned: Set<string>;
}

/** What a run of a function yields: its return value, and its receiver afterwards (a constructor's new object). */
interface Run {
  ret: Val;
  self: Val;
}

/** A property path from a variable or this: o.a.b, this.x, o["k"]; null for computed keys and call results. */
interface Access {
  root: ts.Identifier | "this";
  path: string[];
}

export function hasBody(n: ts.Node): n is Fn & { body: ts.Node } {
  return ts.isFunctionLike(n) && (n as Fn).body !== undefined;
}

function unwrap(e: ts.Expression): ts.Expression {
  let x = e;
  while (ts.isParenthesizedExpression(x) || ts.isNonNullExpression(x) || ts.isAsExpression(x) || ts.isSatisfiesExpression(x) || ts.isTypeAssertionExpression(x) || ts.isAwaitExpression(x)) x = x.expression;
  return x;
}

/** "req.query.id" for req?.query["id"], "c.req.query" for c.req.query("x"), undefined for other expressions. */
function chainOf(e: ts.Expression): string | undefined {
  const x = unwrap(e);
  if (ts.isIdentifier(x)) return x.text;
  if (x.kind === ts.SyntaxKind.ThisKeyword) return "this";
  if (ts.isPropertyAccessExpression(x)) {
    const base = chainOf(x.expression);
    return base === undefined ? undefined : `${base}.${x.name.text}`;
  }
  if (ts.isElementAccessExpression(x)) {
    const base = chainOf(x.expression);
    if (base === undefined) return undefined;
    return ts.isStringLiteralLike(x.argumentExpression) ? `${base}.${x.argumentExpression.text}` : base;
  }
  // a method call keeps its chain (c.req.query("x")); the result of calling a plain function (request(port)) is a new value
  if (ts.isCallExpression(x)) return ts.isIdentifier(unwrap(x.expression)) ? undefined : chainOf(x.expression);
  return undefined;
}

function accessOf(e: ts.Expression): Access | null {
  const x = unwrap(e);
  if (ts.isIdentifier(x)) return { root: x, path: [] };
  if (x.kind === ts.SyntaxKind.ThisKeyword) return { root: "this", path: [] };
  const name = ts.isPropertyAccessExpression(x) ? x.name.text : ts.isElementAccessExpression(x) && ts.isStringLiteralLike(x.argumentExpression) ? x.argumentExpression.text : undefined;
  if (name === undefined) return null;
  const base = accessOf((x as ts.PropertyAccessExpression | ts.ElementAccessExpression).expression);
  return base ? { root: base.root, path: [...base.path, name] } : null;
}

function rootIdentifier(e: ts.Expression): ts.Identifier | undefined {
  const x = unwrap(e);
  if (ts.isIdentifier(x)) return x;
  if (ts.isPropertyAccessExpression(x) || ts.isElementAccessExpression(x) || ts.isCallExpression(x)) return rootIdentifier(x.expression);
  return undefined;
}

function exits(s: ts.Statement): boolean {
  if (ts.isReturnStatement(s) || ts.isThrowStatement(s) || ts.isBreakOrContinueStatement(s)) return true;
  if (ts.isBlock(s)) {
    const last = s.statements[s.statements.length - 1];
    return last !== undefined && exits(last);
  }
  return false;
}

/** The pattern-only source an access chain is (req.query.id); call sources are matched on the call. */
function chainSource(cfg: CompiledTaint, chain: string, lang: Language): SourceMatcher | undefined {
  return cfg.sources.find((s) => s.pattern !== undefined && s.module === undefined && s.member === undefined && applies(s, lang) && s.pattern.test(chain));
}

/** The source a call is: a module or member matcher first, then a pattern over its chain. */
function callSource(cfg: CompiledTaint, info: CallInfo, lang: Language): SourceMatcher | undefined {
  return (
    cfg.sources.find((s) => applies(s, lang) && (s.module !== undefined || s.member !== undefined) && matchesCall(s, info)) ??
    cfg.sources.find((s) => applies(s, lang) && s.pattern !== undefined && s.pattern.test(info.chain))
  );
}

/** The decorator source of a parameter (NestJS @Body()). */
function paramSource(cfg: CompiledTaint, p: ts.ParameterDeclaration, lang: Language): readonly string[] | undefined {
  for (const d of ts.getDecorators(p) ?? []) {
    const callee = ts.isCallExpression(d.expression) ? d.expression.expression : d.expression;
    const name = ts.isIdentifier(callee) ? callee.text : ts.isPropertyAccessExpression(callee) ? callee.name.text : "";
    const m = cfg.paramSources.find((s) => s.languages.has(lang) && s.decorator.test(name));
    if (m) return m.rules;
  }
  return undefined;
}

function languageOfFile(file: string): Language {
  return /\.[cm]?jsx?$/.test(file) ? "javascript" : "typescript";
}

function callChain(call: ts.CallExpression | ts.NewExpression): { chain: string; member: string } {
  const chain = chainOf(call.expression) ?? "";
  return { chain, member: chain.slice(chain.lastIndexOf(".") + 1) };
}

/**
 * Lines of a file where the analyzer may take a source, from syntax alone: source access chains, calls a source
 * matcher may match (its module, which needs the checker, assumed to match) and parameters with a source
 * decorator. A function whose own lines and callees hold none of them yields no finding.
 */
export function sourceLines(sf: ts.SourceFile, file: string, cfg: CompiledTaint): number[] {
  const lang = languageOfFile(file);
  const lines = new Set<number>();
  const add = (n: ts.Node) => lines.add(sf.getLineAndCharacterOfPosition(n.getStart(sf)).line + 1);
  const visit = (n: ts.Node): void => {
    if (ts.isPropertyAccessExpression(n) || ts.isElementAccessExpression(n)) {
      const chain = chainOf(n);
      if (chain !== undefined && chainSource(cfg, chain, lang)) add(n);
    } else if (ts.isCallExpression(n) || ts.isNewExpression(n)) {
      const { chain, member } = callChain(n);
      if (cfg.sources.some((s) => applies(s, lang) && (s.pattern === undefined || s.pattern.test(chain)) && (s.member === undefined || s.member.test(member)))) add(n);
    } else if (ts.isParameter(n) && paramSource(cfg, n, lang)) add(n);
    ts.forEachChild(n, visit);
  };
  visit(sf);
  return [...lines].sort((a, b) => a - b);
}

/** Leading static text of a string expression: literal, template head, or the left end of a + chain. */
function staticPrefix(e: ts.Expression): string {
  const x = unwrap(e);
  if (ts.isStringLiteralLike(x)) return x.text;
  if (ts.isTemplateExpression(x)) return x.head.text;
  if (ts.isBinaryExpression(x) && x.operatorToken.kind === ts.SyntaxKind.PlusToken) return staticPrefix(x.left);
  return "";
}

/**
 * Taint analysis of TS/JS functions on the compiler's AST and checker: values flow through declarations,
 * assignments, templates, concatenation and calls; project callees are analyzed with the taint of their
 * arguments bound to their parameters (memoized per callee and argument taint), so a source in a handler reaches
 * a sink in a helper. Unknown external calls propagate the taint of their arguments and receiver.
 */
export class TsTaintAnalyzer {
  private readonly memo = new Map<string, Run>();
  private readonly active = new Set<string>();

  constructor(
    private readonly cfg: CompiledTaint,
    private readonly project: Project,
    private readonly checker: ts.TypeChecker,
    private readonly hits: TaintHit[],
  ) {}

  private line(n: ts.Node): number {
    const sf = n.getSourceFile();
    return sf.getLineAndCharacterOfPosition(n.getStart(sf)).line + 1;
  }

  private lang(file: string): Language {
    return languageOfFile(file);
  }

  private sourceTaint(rules: readonly string[], n: ts.Node, file: string): Taint {
    const trace = { source: { text: flat(n.getText()), at: `${file}:${this.line(n)}` }, steps: [] };
    return new Map(rules.map((r) => [r, trace]));
  }

  /**
   * Analyzes a function with the given parameter values and receiver; returns its return value and its receiver
   * afterwards. A constructor parameter property (constructor(private name: string)) writes this.name.
   */
  analyze(fn: Fn & { body: ts.Node }, file: string, params: readonly Val[], frames: readonly Frame[], self: Val = CLEAN): Run {
    const key = `${file}:${fn.pos}:${params.map(valKey).join("|")}:${valKey(self)}`;
    const done = this.memo.get(key);
    if (done) return done;
    // a recursive or too deep call is not followed: it leaves its receiver as it was
    if (this.active.has(key) || frames.length >= MAX_DEPTH) return { ret: CLEAN, self };
    this.active.add(key);
    const ctx: Ctx = { fn, file, fnStart: this.line(fn), env: new Map(), self, frames: [...frames], ret: CLEAN, pinned: new Set() };
    fn.parameters.forEach((p, i) => {
      const source = this.paramSource(p, file);
      const v = source.size > 0 ? joinVals(params[i], val(source)) : (params[i] ?? CLEAN);
      this.bind(p.name, v, ctx);
      if (ts.isConstructorDeclaration(fn) && ts.isParameterPropertyDeclaration(p, fn) && ts.isIdentifier(p.name)) ctx.self = put(ctx.self, p.name.text, v);
    });
    if (ts.isBlock(fn.body)) this.walk(fn.body, ctx);
    else {
      this.walk(fn.body, ctx);
      ctx.ret = joinVals(ctx.ret, this.value(fn.body as ts.Expression, ctx));
    }
    this.active.delete(key);
    const run = { ret: ctx.ret, self: ctx.self };
    this.memo.set(key, run);
    return run;
  }

  private paramSource(p: ts.ParameterDeclaration, file: string): Taint {
    const rules = paramSource(this.cfg, p, this.lang(file));
    return rules ? this.sourceTaint(rules, p, file) : EMPTY;
  }

  private symbolOf(id: ts.Identifier): ts.Symbol | undefined {
    if (ts.isShorthandPropertyAssignment(id.parent) && id.parent.name === id) return this.checker.getShorthandAssignmentValueSymbol(id.parent);
    return this.checker.getSymbolAtLocation(id);
  }

  /** Binds a declared name or pattern: { a, b: { c } } takes each property of the value, [x, y] and ...rest the whole value. */
  private bind(name: ts.BindingName, v: Val, ctx: Ctx): void {
    if (ts.isIdentifier(name)) {
      const s = this.checker.getSymbolAtLocation(name);
      if (s) ctx.env.set(s, v);
      return;
    }
    for (const el of name.elements) {
      if (ts.isOmittedExpression(el)) continue;
      const prop = el.propertyName ?? (ts.isIdentifier(el.name) ? el.name : undefined);
      const key = prop && (ts.isIdentifier(prop) || ts.isStringLiteralLike(prop)) ? prop.text : undefined;
      const part = ts.isObjectBindingPattern(name) && !el.dotDotDotToken && key !== undefined ? at(v, key) : val(whole(v));
      this.bind(el.name, el.initializer ? joinVals(part, this.value(el.initializer, ctx)) : part, ctx);
    }
  }

  private rootValue(root: Access["root"], ctx: Ctx): Val {
    if (root === "this") return ctx.self;
    const s = this.symbolOf(root);
    return (s && ctx.env.get(s)) ?? CLEAN;
  }

  private setRoot(root: Access["root"], v: Val, ctx: Ctx): void {
    if (root === "this") {
      ctx.self = v;
      return;
    }
    const s = this.symbolOf(root);
    if (s) ctx.env.set(s, v);
  }

  /** Writes a value into a variable or a property path (replacing what the path held unless merge); a computed key may write any property. */
  private assign(target: ts.Expression, v: Val, merge: boolean, ctx: Ctx): void {
    const step = mapVal(v, (t) => through(t, `${flat(target.getText(), 60)} = ... (${ctx.file}:${this.line(target)})`));
    const a = accessOf(target);
    if (a) {
      const cur = this.rootValue(a.root, ctx);
      const path = a.path.join(".");
      const next = a.path.length === 0 ? (merge ? joinVals(cur, step) : step) : put(cur, path, merge ? joinVals(at(cur, path), step) : step);
      this.setRoot(a.root, next, ctx);
      return;
    }
    const x = unwrap(target);
    const root = x.kind === ts.SyntaxKind.ThisKeyword ? "this" : rootIdentifier(target);
    if (!root) return;
    const t = whole(step);
    this.setRoot(root, mapVal(this.rootValue(root, ctx), (o) => union(o, t)), ctx);
  }

  // ---------------------------------------------------------------- expressions

  /** Everything an expression's value may hold. */
  eval(e: ts.Expression, ctx: Ctx): Taint {
    return whole(this.value(e, ctx));
  }

  /** An expression's value with its properties kept apart: variables, this, property reads, object literals, calls. */
  value(e: ts.Expression, ctx: Ctx): Val {
    if (ts.isParenthesizedExpression(e) || ts.isNonNullExpression(e) || ts.isAsExpression(e) || ts.isSatisfiesExpression(e) || ts.isTypeAssertionExpression(e) || ts.isAwaitExpression(e)) {
      return this.value(e.expression, ctx);
    }
    if (ts.isIdentifier(e)) {
      const s = this.symbolOf(e);
      return (s && ctx.env.get(s)) ?? CLEAN;
    }
    if (e.kind === ts.SyntaxKind.ThisKeyword) return ctx.self;
    if (ts.isPropertyAccessExpression(e) || ts.isElementAccessExpression(e)) {
      if (ctx.pinned.size > 0 && ctx.pinned.has(chainOf(e) ?? "")) return CLEAN;
      const src = this.chainSource(e, ctx.file);
      if (src) return val(src);
      const a = accessOf(e);
      if (a) return at(this.rootValue(a.root, ctx), a.path.join("."));
      return val(this.eval(e.expression, ctx));
    }
    if (ts.isCallExpression(e) || ts.isNewExpression(e)) return this.evalCall(e, ctx);
    if (ts.isConditionalExpression(e)) return joinVals(this.value(e.whenTrue, ctx), this.value(e.whenFalse, ctx));
    if (ts.isBinaryExpression(e)) {
      const k = e.operatorToken.kind;
      if (k === ts.SyntaxKind.BarBarToken || k === ts.SyntaxKind.QuestionQuestionToken || k === ts.SyntaxKind.AmpersandAmpersandToken) return joinVals(this.value(e.left, ctx), this.value(e.right, ctx));
      if (k === ts.SyntaxKind.EqualsToken) return this.value(e.right, ctx);
    }
    if (ts.isObjectLiteralExpression(e)) {
      // later properties replace earlier ones; a spread may hold any property
      let v: Val = CLEAN;
      for (const p of e.properties) {
        if (ts.isSpreadAssignment(p)) v = joinVals(v, this.value(p.expression, ctx));
        else if (ts.isPropertyAssignment(p) || ts.isShorthandPropertyAssignment(p)) {
          const value = ts.isPropertyAssignment(p) ? this.value(p.initializer, ctx) : this.value(p.name, ctx);
          const key = ts.isIdentifier(p.name) || ts.isStringLiteralLike(p.name) || ts.isNumericLiteral(p.name) ? p.name.text : undefined;
          v = key === undefined ? mapVal(v, (t) => union(t, whole(value))) : put(v, key, value);
        }
      }
      return v;
    }
    return val(this.plain(e, ctx));
  }

  /** Taint of the expressions whose value has no properties of its own: templates, operators, arrays. */
  private plain(e: ts.Expression, ctx: Ctx): Taint {
    if (ts.isTemplateExpression(e)) return union(...e.templateSpans.map((s) => this.eval(s.expression, ctx)));
    if (ts.isTaggedTemplateExpression(e)) return ts.isTemplateExpression(e.template) ? this.eval(e.template, ctx) : EMPTY;
    if (ts.isBinaryExpression(e)) {
      const k = e.operatorToken.kind;
      if (k === ts.SyntaxKind.PlusToken || k === ts.SyntaxKind.BarBarToken || k === ts.SyntaxKind.QuestionQuestionToken || k === ts.SyntaxKind.AmpersandAmpersandToken || k === ts.SyntaxKind.CommaToken) {
        return union(this.eval(e.left, ctx), this.eval(e.right, ctx));
      }
      if (k >= ts.SyntaxKind.FirstAssignment && k <= ts.SyntaxKind.LastAssignment) return this.eval(e.right, ctx);
      return EMPTY;
    }
    if (ts.isConditionalExpression(e)) return union(this.eval(e.whenTrue, ctx), this.eval(e.whenFalse, ctx));
    if (ts.isParenthesizedExpression(e) || ts.isNonNullExpression(e) || ts.isAsExpression(e) || ts.isSatisfiesExpression(e) || ts.isTypeAssertionExpression(e) || ts.isAwaitExpression(e) || ts.isSpreadElement(e)) {
      return this.eval(e.expression, ctx);
    }
    if (ts.isArrayLiteralExpression(e)) return union(...e.elements.map((x) => this.eval(x, ctx)));
    return EMPTY;
  }

  private chainSource(e: ts.Expression, file: string): Taint | undefined {
    const chain = chainOf(e);
    const m = chain === undefined ? undefined : chainSource(this.cfg, chain, this.lang(file));
    return m ? this.sourceTaint(m.rules, e, file) : undefined;
  }

  callInfo(call: ts.CallExpression | ts.NewExpression): CallInfo {
    return { ...callChain(call), module: this.moduleOf(call.expression) };
  }

  /** Package of the callee: the import its root name comes from, else the package of the member's declaration; "" for project code, "?" when unknown. */
  private moduleOf(callee: ts.Expression): string {
    const imported = importedPackage(unwrap(callee), this.checker);
    if (imported !== undefined) return imported;
    const x = unwrap(callee);
    const nameNode = ts.isPropertyAccessExpression(x) ? x.name : ts.isIdentifier(x) ? x : undefined;
    let sym = nameNode && this.checker.getSymbolAtLocation(nameNode);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = this.checker.getAliasedSymbol(sym);
    const d = sym?.valueDeclaration ?? sym?.declarations?.[0];
    if (!d) return "?";
    const fileName = d.getSourceFile().fileName;
    const rel = this.project.relPath(fileName);
    if (rel !== null && this.project.isProjectFile(rel)) return "";
    return packageOfDeclaration(this.project.displayPath(fileName), d);
  }

  /** The project function a call runs (a new expression: the class's constructor), when the checker resolves it to one with a body. */
  private callee(call: ts.CallExpression | ts.NewExpression): { fn: Fn & { body: ts.Node }; file: string } | undefined {
    const x = unwrap(call.expression);
    const nameNode = ts.isPropertyAccessExpression(x) ? x.name : ts.isIdentifier(x) ? x : undefined;
    let sym = nameNode && this.checker.getSymbolAtLocation(nameNode);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = this.checker.getAliasedSymbol(sym);
    let d: ts.Node | undefined = sym?.valueDeclaration;
    if (d && (ts.isVariableDeclaration(d) || ts.isPropertyAssignment(d) || ts.isPropertyDeclaration(d)) && d.initializer) d = d.initializer;
    if (d && ts.isNewExpression(call) && ts.isClassLike(d)) d = d.members.find((m) => ts.isConstructorDeclaration(m) && m.body !== undefined);
    if (!d || !hasBody(d)) return undefined;
    const file = this.project.relPath(d.getSourceFile().fileName);
    return file !== null && this.project.isProjectFile(file) ? { fn: d, file } : undefined;
  }

  /**
   * A call's value. A project function runs with its arguments' values and, for a method, its receiver's; the
   * receiver variable then holds what the method left in it, and a new expression yields the object its
   * constructor built. super(...) may store its arguments anywhere in the object. Other calls pass through the
   * taint of their arguments and receiver.
   */
  private evalCall(call: ts.CallExpression | ts.NewExpression, ctx: Ctx): Val {
    const info = this.callInfo(call);
    const lang = this.lang(ctx.file);
    const values = (call.arguments ?? []).map((a) => this.value(a, ctx));
    const args = values.map(whole);
    const source = callSource(this.cfg, info, lang);
    if (source) return val(this.sourceTaint(source.rules, call, ctx.file));
    const x = unwrap(call.expression);
    if (x.kind === ts.SyntaxKind.SuperKeyword) {
      ctx.self = { taint: union(ctx.self.taint, ...args), fields: ctx.self.fields };
      return CLEAN;
    }
    const recv = ts.isPropertyAccessExpression(x) || ts.isElementAccessExpression(x) ? x.expression : undefined;
    const receiver = recv ? this.value(recv, ctx) : CLEAN;
    const sanitizer = this.cfg.sanitizers.find((s) => applies(s, lang) && matchesCall(s, info));
    if (sanitizer) return val(without(union(...args, whole(receiver)), sanitizer.rules));
    const target = this.callee(call);
    if (target) {
      const frames = [...ctx.frames, { file: ctx.file, fnStart: ctx.fnStart, at: this.line(call) }];
      if (ts.isNewExpression(call)) return this.analyze(target.fn, target.file, values, frames).self;
      const run = this.analyze(target.fn, target.file, values, frames, receiver);
      const a = recv && accessOf(recv);
      if (a && a.path.length === 0) this.setRoot(a.root, run.self, ctx);
      return run.ret;
    }
    return val(union(...args, whole(receiver)));
  }

  // ---------------------------------------------------------------- statements

  private walk(n: ts.Node, ctx: Ctx): void {
    if (n !== ctx.fn && ts.isFunctionLike(n)) {
      // closures run with the enclosing environment; their returns are not the enclosing function's
      const ret = ctx.ret;
      if (hasBody(n)) this.walk(n.body, ctx);
      ctx.ret = ret;
      return;
    }
    if (ts.isVariableDeclaration(n)) {
      if (n.initializer) {
        this.walk(n.initializer, ctx);
        const v = this.value(n.initializer, ctx);
        this.bind(n.name, mapVal(v, (t) => through(t, `${flat(n.name.getText(), 60)} = ... (${ctx.file}:${this.line(n)})`)), ctx);
      }
      return;
    }
    if (ts.isBinaryExpression(n) && n.operatorToken.kind >= ts.SyntaxKind.FirstAssignment && n.operatorToken.kind <= ts.SyntaxKind.LastAssignment) {
      this.walk(n.right, ctx);
      const v = this.value(n.right, ctx);
      this.propertySink(n.left, whole(v), ctx);
      this.assign(n.left, v, n.operatorToken.kind !== ts.SyntaxKind.EqualsToken, ctx);
      return;
    }
    if (ts.isIfStatement(n)) return this.walkIf(n, ctx);
    if (ts.isReturnStatement(n)) {
      if (n.expression) {
        this.walk(n.expression, ctx);
        ctx.ret = joinVals(ctx.ret, this.value(n.expression, ctx));
      }
      return;
    }
    if (ts.isJsxAttribute(n)) {
      ts.forEachChild(n, (c) => this.walk(c, ctx));
      const init = n.initializer;
      const expr = init && ts.isJsxExpression(init) ? init.expression : undefined;
      if (expr) {
        const name = n.name.getText();
        const t = this.eval(expr, ctx);
        for (const s of this.cfg.sinks) if (s.jsxAttribute?.test(name) && applies(s, this.lang(ctx.file))) this.report(s.rule, t, n, ctx);
      }
      return;
    }
    ts.forEachChild(n, (c) => this.walk(c, ctx));
    if (ts.isCallExpression(n) || ts.isNewExpression(n)) {
      this.evalCall(n, ctx);
      this.callSinks(n, ctx);
    }
  }

  /**
   * Allowlist checks (includes/has/test) and prefix checks (startsWith) on a variable cut the matching rules; an
   * equality check against a string literal (host === "a.com") makes the variable or access chain that constant.
   */
  private walkIf(n: ts.IfStatement, ctx: Ctx): void {
    this.walk(n.expression, ctx);
    let cond = unwrap(n.expression);
    let negated = false;
    while (ts.isPrefixUnaryExpression(cond) && cond.operator === ts.SyntaxKind.ExclamationToken) {
      negated = !negated;
      cond = unwrap(cond.operand);
    }
    const pinned = this.constantCheck(cond);
    if (pinned) {
      const equal = pinned.equal !== negated;
      const pin = () => this.pin(pinned.subject, ctx);
      if (equal) this.withRestore(ctx, pin, () => this.walk(n.thenStatement, ctx));
      else this.walk(n.thenStatement, ctx);
      if (n.elseStatement) {
        if (equal) this.walk(n.elseStatement, ctx);
        else this.withRestore(ctx, pin, () => this.walk(n.elseStatement!, ctx));
      }
      if (!equal && !n.elseStatement && exits(n.thenStatement)) pin();
      return;
    }
    const guards: { symbol: ts.Symbol; rules: readonly string[] }[] = [];
    const cutVal = (v: Val, rules: readonly string[]) => mapVal(v, (t) => without(t, rules));
    if (ts.isCallExpression(cond) && ts.isPropertyAccessExpression(cond.expression)) {
      const name = cond.expression.name.text;
      const arg = cond.arguments[0];
      const recv = rootIdentifier(cond.expression.expression);
      if ((name === "includes" || name === "has" || name === "test") && arg && ts.isIdentifier(unwrap(arg))) {
        const s = this.symbolOf(unwrap(arg) as ts.Identifier);
        if (s) guards.push({ symbol: s, rules: this.cfg.membershipGuard });
      } else if ((name === "startsWith" || name === "includes") && recv) {
        const s = this.symbolOf(recv);
        if (s) guards.push({ symbol: s, rules: name === "startsWith" ? this.cfg.prefixGuard : [] });
      }
    }
    const cut = () => {
      const saved = guards.map((g) => [g.symbol, ctx.env.get(g.symbol)] as const);
      for (const g of guards) {
        const v = ctx.env.get(g.symbol);
        if (v) ctx.env.set(g.symbol, cutVal(v, g.rules));
      }
      return saved;
    };
    if (!negated && guards.length > 0) {
      const saved = cut();
      this.walk(n.thenStatement, ctx);
      for (const [s, t] of saved) if (t) ctx.env.set(s, t);
    } else this.walk(n.thenStatement, ctx);
    if (n.elseStatement) this.walk(n.elseStatement, ctx);
    if (negated && !n.elseStatement && exits(n.thenStatement)) cut();
  }

  /** The subject of x === "lit" or "lit" !== x (either side), and whether the check is an equality. */
  private constantCheck(cond: ts.Expression): { subject: ts.Expression; equal: boolean } | undefined {
    if (!ts.isBinaryExpression(cond)) return undefined;
    const k = cond.operatorToken.kind;
    const equal = k === ts.SyntaxKind.EqualsEqualsEqualsToken || k === ts.SyntaxKind.EqualsEqualsToken;
    if (!equal && k !== ts.SyntaxKind.ExclamationEqualsEqualsToken && k !== ts.SyntaxKind.ExclamationEqualsToken) return undefined;
    const left = unwrap(cond.left);
    const right = unwrap(cond.right);
    if (ts.isStringLiteralLike(right)) return { subject: left, equal };
    if (ts.isStringLiteralLike(left)) return { subject: right, equal };
    return undefined;
  }

  /** Makes a variable or access chain hold a constant: no rule's taint. */
  private pin(subject: ts.Expression, ctx: Ctx): void {
    const x = unwrap(subject);
    if (ts.isIdentifier(x)) {
      const s = this.symbolOf(x);
      if (s && ctx.env.has(s)) ctx.env.set(s, CLEAN);
      return;
    }
    const chain = chainOf(x);
    if (chain !== undefined) ctx.pinned.add(chain);
  }

  /** Runs body after setup, then restores the variables and pinned chains setup changed. */
  private withRestore(ctx: Ctx, setup: () => void, body: () => void): void {
    const env = new Map(ctx.env);
    const pinned = new Set(ctx.pinned);
    setup();
    const changed = [...ctx.env].filter(([s, v]) => env.get(s) !== v).map(([s]) => s);
    const added = [...ctx.pinned].filter((c) => !pinned.has(c));
    body();
    for (const s of changed) ctx.env.set(s, env.get(s)!);
    for (const c of added) ctx.pinned.delete(c);
  }

  private callSinks(call: ts.CallExpression | ts.NewExpression, ctx: Ctx): void {
    const lang = this.lang(ctx.file);
    const info = this.callInfo(call);
    const text = call.getText();
    const args = call.arguments ?? [];
    for (const s of this.cfg.sinks) {
      if (s.property || s.jsxAttribute || !applies(s, lang) || (s.pattern === undefined && s.module === undefined && s.member === undefined) || !matchesCall(s, info)) continue;
      if (s.when && !s.when.test(text)) continue;
      if (s.unless?.test(text)) continue;
      const picked = s.args === null ? args.map((_, i) => i) : s.args;
      for (const i of picked) {
        const arg = args[i];
        if (!arg) continue;
        if (s.fixedOriginSafe && FIXED_ORIGIN.test(staticPrefix(arg))) continue;
        this.report(s.rule, this.eval(arg, ctx), call, ctx);
      }
    }
  }

  private propertySink(target: ts.Expression, t: Taint, ctx: Ctx): void {
    const x = unwrap(target);
    if (!ts.isPropertyAccessExpression(x)) return;
    for (const s of this.cfg.sinks) if (s.property?.test(x.name.text) && applies(s, this.lang(ctx.file))) this.report(s.rule, t, x.parent, ctx);
  }

  private report(rule: string, t: Taint, node: ts.Node, ctx: Ctx): void {
    const trace = t.get(rule);
    if (!trace) return;
    const sf = node.getSourceFile();
    const startLine = this.line(node);
    const endLine = sf.getLineAndCharacterOfPosition(node.end).line + 1;
    this.hits.push({
      rule,
      trace,
      sink: { text: flat(node.getText()), file: ctx.file, startLine, endLine },
      frames: [...ctx.frames, { file: ctx.file, fnStart: ctx.fnStart, at: startLine }],
      provenance: PROVENANCE,
    });
  }
}

