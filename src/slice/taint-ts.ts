import ts from "typescript";
import { packageOfDeclaration, packageOfSpecifier } from "../extract/modules.ts";
import type { Project } from "../extract/program.ts";
import type { Language } from "../lang/registry.ts";
import {
  applies,
  FIXED_ORIGIN,
  flat,
  matchesCall,
  through,
  taintKey,
  union,
  without,
  type CallInfo,
  type CompiledTaint,
  type Frame,
  type Taint,
  type TaintHit,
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
  env: Map<ts.Symbol, Taint>;
  frames: Frame[];
  ret: Taint;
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
export function chainOf(e: ts.Expression): string | undefined {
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
  if (ts.isCallExpression(x)) return chainOf(x.expression);
  return undefined;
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
  private readonly memo = new Map<string, Taint>();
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
    return /\.[cm]?jsx?$/.test(file) ? "javascript" : "typescript";
  }

  private sourceTaint(rules: readonly string[], n: ts.Node, file: string): Taint {
    const trace = { source: { text: flat(n.getText()), at: `${file}:${this.line(n)}` }, steps: [] };
    return new Map(rules.map((r) => [r, trace]));
  }

  /** Analyzes a function with the given parameter taints and returns the taint of its return value. */
  analyze(fn: Fn & { body: ts.Node }, file: string, params: readonly Taint[], frames: readonly Frame[]): Taint {
    const key = `${file}:${fn.pos}:${params.map(taintKey).join("|")}`;
    const done = this.memo.get(key);
    if (done) return done;
    if (this.active.has(key) || frames.length >= MAX_DEPTH) return EMPTY;
    this.active.add(key);
    const ctx: Ctx = { fn, file, fnStart: this.line(fn), env: new Map(), frames: [...frames], ret: new Map() };
    fn.parameters.forEach((p, i) => this.bind(p.name, union(params[i], this.paramSource(p, file)), ctx));
    if (ts.isBlock(fn.body)) this.walk(fn.body, ctx);
    else {
      this.walk(fn.body, ctx);
      ctx.ret = union(ctx.ret, this.eval(fn.body as ts.Expression, ctx));
    }
    this.active.delete(key);
    this.memo.set(key, ctx.ret);
    return ctx.ret;
  }

  private paramSource(p: ts.ParameterDeclaration, file: string): Taint {
    for (const d of ts.getDecorators(p) ?? []) {
      const callee = ts.isCallExpression(d.expression) ? d.expression.expression : d.expression;
      const name = ts.isIdentifier(callee) ? callee.text : ts.isPropertyAccessExpression(callee) ? callee.name.text : "";
      const m = this.cfg.paramSources.find((s) => s.languages.has(this.lang(file)) && s.decorator.test(name));
      if (m) return this.sourceTaint(m.rules, p, file);
    }
    return EMPTY;
  }

  private symbolOf(id: ts.Identifier): ts.Symbol | undefined {
    if (ts.isShorthandPropertyAssignment(id.parent) && id.parent.name === id) return this.checker.getShorthandAssignmentValueSymbol(id.parent);
    return this.checker.getSymbolAtLocation(id);
  }

  private bind(name: ts.BindingName, t: Taint, ctx: Ctx): void {
    if (ts.isIdentifier(name)) {
      const s = this.checker.getSymbolAtLocation(name);
      if (s) ctx.env.set(s, t);
      return;
    }
    for (const el of name.elements) if (!ts.isOmittedExpression(el)) this.bind(el.name, t, ctx);
  }

  private assign(target: ts.Expression, t: Taint, merge: boolean, ctx: Ctx): void {
    const root = rootIdentifier(target);
    const s = root && this.symbolOf(root);
    if (!s) return;
    const whole = ts.isIdentifier(unwrap(target));
    const step = through(t, `${flat(target.getText(), 60)} = ... (${ctx.file}:${this.line(target)})`);
    // a property write taints the object; it never cleans it
    ctx.env.set(s, whole && !merge ? step : union(ctx.env.get(s), step));
  }

  // ---------------------------------------------------------------- expressions

  eval(e: ts.Expression, ctx: Ctx): Taint {
    if (ts.isIdentifier(e)) {
      const s = this.symbolOf(e);
      return (s && ctx.env.get(s)) ?? EMPTY;
    }
    if (ts.isPropertyAccessExpression(e) || ts.isElementAccessExpression(e)) {
      const src = this.chainSource(e, ctx.file);
      if (src) return src;
      return this.eval(e.expression, ctx);
    }
    if (ts.isCallExpression(e) || ts.isNewExpression(e)) return this.evalCall(e, ctx);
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
    if (ts.isObjectLiteralExpression(e)) {
      return union(
        ...e.properties.map((p) =>
          ts.isPropertyAssignment(p) ? this.eval(p.initializer, ctx) : ts.isShorthandPropertyAssignment(p) ? this.eval(p.name, ctx) : ts.isSpreadAssignment(p) ? this.eval(p.expression, ctx) : EMPTY,
        ),
      );
    }
    if (ts.isArrayLiteralExpression(e)) return union(...e.elements.map((x) => this.eval(x, ctx)));
    return EMPTY;
  }

  private chainSource(e: ts.Expression, file: string): Taint | undefined {
    const chain = chainOf(e);
    if (chain === undefined) return undefined;
    const lang = this.lang(file);
    const m = this.cfg.sources.find((s) => s.pattern !== undefined && s.module === undefined && s.member === undefined && applies(s, lang) && s.pattern.test(chain));
    return m ? this.sourceTaint(m.rules, e, file) : undefined;
  }

  callInfo(call: ts.CallExpression | ts.NewExpression): CallInfo {
    const chain = chainOf(call.expression) ?? "";
    const member = chain.slice(chain.lastIndexOf(".") + 1);
    return { chain, member, module: this.moduleOf(call.expression) };
  }

  /** Package of the callee: the import its root name comes from, else the package of the member's declaration; "" for project code, "?" when unknown. */
  private moduleOf(callee: ts.Expression): string {
    const root = rootIdentifier(callee);
    const decl = root && this.checker.getSymbolAtLocation(root)?.declarations?.[0];
    if (decl && (ts.isImportSpecifier(decl) || ts.isImportClause(decl) || ts.isNamespaceImport(decl) || ts.isImportEqualsDeclaration(decl))) {
      let n: ts.Node = decl;
      while (!ts.isImportDeclaration(n) && !ts.isImportEqualsDeclaration(n) && n.parent) n = n.parent;
      const spec = ts.isImportDeclaration(n) ? n.moduleSpecifier : ts.isImportEqualsDeclaration(n) && ts.isExternalModuleReference(n.moduleReference) ? n.moduleReference.expression : undefined;
      if (spec && ts.isStringLiteralLike(spec) && !spec.text.startsWith(".") && !spec.text.startsWith("/")) return packageOfSpecifier(spec.text);
    }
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

  /** The project function a call runs, when the checker resolves it to one with a body. */
  private callee(call: ts.CallExpression | ts.NewExpression): { fn: Fn & { body: ts.Node }; file: string } | undefined {
    const x = unwrap(call.expression);
    const nameNode = ts.isPropertyAccessExpression(x) ? x.name : ts.isIdentifier(x) ? x : undefined;
    let sym = nameNode && this.checker.getSymbolAtLocation(nameNode);
    if (sym && sym.flags & ts.SymbolFlags.Alias) sym = this.checker.getAliasedSymbol(sym);
    let d: ts.Node | undefined = sym?.valueDeclaration;
    if (d && (ts.isVariableDeclaration(d) || ts.isPropertyAssignment(d) || ts.isPropertyDeclaration(d)) && d.initializer) d = d.initializer;
    if (!d || !hasBody(d)) return undefined;
    const file = this.project.relPath(d.getSourceFile().fileName);
    return file !== null && this.project.isProjectFile(file) ? { fn: d, file } : undefined;
  }

  private evalCall(call: ts.CallExpression | ts.NewExpression, ctx: Ctx): Taint {
    const info = this.callInfo(call);
    const lang = this.lang(ctx.file);
    const args = (call.arguments ?? []).map((a) => this.eval(a, ctx));
    const callSource =
      this.cfg.sources.find((s) => applies(s, lang) && (s.module !== undefined || s.member !== undefined) && matchesCall(s, info)) ??
      this.cfg.sources.find((s) => applies(s, lang) && s.pattern !== undefined && s.pattern.test(info.chain));
    if (callSource) return this.sourceTaint(callSource.rules, call, ctx.file);
    const x = unwrap(call.expression);
    const receiver = ts.isPropertyAccessExpression(x) || ts.isElementAccessExpression(x) ? this.eval(x.expression, ctx) : EMPTY;
    const sanitizer = this.cfg.sanitizers.find((s) => applies(s, lang) && matchesCall(s, info));
    if (sanitizer) return without(union(...args, receiver), sanitizer.rules);
    const target = this.callee(call);
    if (target) return this.analyze(target.fn, target.file, args, [...ctx.frames, { file: ctx.file, fnStart: ctx.fnStart, at: this.line(call) }]);
    return union(...args, receiver);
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
        const t = this.eval(n.initializer, ctx);
        this.bind(n.name, through(t, `${flat(n.name.getText(), 60)} = ... (${ctx.file}:${this.line(n)})`), ctx);
      }
      return;
    }
    if (ts.isBinaryExpression(n) && n.operatorToken.kind >= ts.SyntaxKind.FirstAssignment && n.operatorToken.kind <= ts.SyntaxKind.LastAssignment) {
      this.walk(n.right, ctx);
      const t = this.eval(n.right, ctx);
      this.propertySink(n.left, t, ctx);
      this.assign(n.left, t, n.operatorToken.kind !== ts.SyntaxKind.EqualsToken, ctx);
      return;
    }
    if (ts.isIfStatement(n)) return this.walkIf(n, ctx);
    if (ts.isReturnStatement(n)) {
      if (n.expression) {
        this.walk(n.expression, ctx);
        ctx.ret = union(ctx.ret, this.eval(n.expression, ctx));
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

  /** Allowlist checks (includes/has/test) and prefix checks (startsWith) on a variable cut the matching rules. */
  private walkIf(n: ts.IfStatement, ctx: Ctx): void {
    this.walk(n.expression, ctx);
    let cond = unwrap(n.expression);
    let negated = false;
    while (ts.isPrefixUnaryExpression(cond) && cond.operator === ts.SyntaxKind.ExclamationToken) {
      negated = !negated;
      cond = unwrap(cond.operand);
    }
    const guards: { symbol: ts.Symbol; rules: readonly string[] }[] = [];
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
        const t = ctx.env.get(g.symbol);
        if (t) ctx.env.set(g.symbol, without(t, g.rules));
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

