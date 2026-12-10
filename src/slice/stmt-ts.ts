import ts from "typescript";
import type { SymbolFact } from "../model.ts";
import type { Branch, Call, Header, Ref, Span, Stmt, StmtKind, Unit, Write } from "./stmt.ts";

/** TypeScript adapter of the statement core: reads, writes and calls keyed by the checker's symbols. */

function isFunctionLike(n: ts.Node): n is ts.FunctionLikeDeclaration {
  return (
    ts.isFunctionDeclaration(n) || ts.isMethodDeclaration(n) || ts.isArrowFunction(n) || ts.isFunctionExpression(n) ||
    ts.isGetAccessor(n) || ts.isSetAccessor(n) || ts.isConstructorDeclaration(n)
  );
}

function within(inner: ts.Node, outer: ts.Node): boolean {
  return inner.pos >= outer.pos && inner.end <= outer.end;
}

/**
 * The node whose code belongs to a symbol: the function for function-like symbols, the declaration
 * for variables and classes, and the source file for module symbols.
 */
function scopeOf(sf: ts.SourceFile, symbol: SymbolFact): ts.Node {
  if (symbol.kind === "module") return sf;
  const offset = sf.getPositionOfLineAndCharacter(symbol.range.startLine - 1, symbol.range.startCol - 1);
  const candidates: ts.Node[] = [];
  const visit = (n: ts.Node): void => {
    if (n.end < offset || n.pos > offset) return;
    if (n.getStart(sf) === offset) candidates.push(n);
    ts.forEachChild(n, visit);
  };
  visit(sf);
  for (const n of candidates) {
    if (isFunctionLike(n) && n.body) return n;
    if ((ts.isVariableDeclaration(n) || ts.isPropertyAssignment(n) || ts.isPropertyDeclaration(n)) && n.initializer) {
      return isFunctionLike(n.initializer) ? n.initializer : n;
    }
    if (ts.isClassLike(n) || ts.isInterfaceDeclaration(n) || ts.isTypeAliasDeclaration(n) || ts.isEnumDeclaration(n)) return n;
  }
  throw new Error(`no declaration for ${symbol.id} at ${symbol.file}:${symbol.range.startLine}:${symbol.range.startCol}; re-run skim index`);
}

/** Root identifier of an access chain: x for x.a.b[c] and x(...).y. */
function rootIdentifier(expr: ts.Expression): ts.Identifier | undefined {
  let e: ts.Expression = expr;
  for (;;) {
    if (ts.isIdentifier(e)) return e;
    if (
      ts.isPropertyAccessExpression(e) || ts.isElementAccessExpression(e) || ts.isNonNullExpression(e) || ts.isParenthesizedExpression(e) ||
      ts.isAsExpression(e) || ts.isTypeAssertionExpression(e) || ts.isSatisfiesExpression(e)
    ) {
      e = e.expression;
    } else {
      return undefined;
    }
  }
}

/** True for identifiers that name a variable at this position (not property names, labels, or declarations). */
function isValueRead(id: ts.Identifier): boolean {
  const p = id.parent;
  if (ts.isPropertyAccessExpression(p) && p.name === id) return false;
  if ((ts.isPropertyAssignment(p) || ts.isPropertyDeclaration(p) || ts.isMethodDeclaration(p) || ts.isPropertySignature(p)) && p.name === id) return false;
  if ((ts.isVariableDeclaration(p) || ts.isParameter(p) || ts.isFunctionDeclaration(p) || ts.isClassDeclaration(p) || ts.isFunctionExpression(p)) && p.name === id) return false;
  if (ts.isBindingElement(p) && (p.name === id || p.propertyName === id)) return false;
  if (ts.isLabeledStatement(p) || ts.isBreakOrContinueStatement(p)) return false;
  if (ts.isImportSpecifier(p) || ts.isImportClause(p) || ts.isNamespaceImport(p) || ts.isExportSpecifier(p)) return false;
  if (ts.isTypeReferenceNode(p) || ts.isQualifiedName(p) || ts.isTypeParameterDeclaration(p)) return false;
  return true;
}

function bindingNames(name: ts.BindingName): ts.Identifier[] {
  if (ts.isIdentifier(name)) return [name];
  return name.elements.flatMap((e) => (ts.isOmittedExpression(e) ? [] : bindingNames(e.name)));
}

function bindingInitializers(name: ts.BindingName): ts.Expression[] {
  if (ts.isIdentifier(name)) return [];
  return name.elements.flatMap((e) => (ts.isOmittedExpression(e) ? [] : [...(e.initializer ? [e.initializer] : []), ...bindingInitializers(e.name)]));
}

function isAssignmentOperator(kind: ts.SyntaxKind): boolean {
  return kind >= ts.SyntaxKind.FirstAssignment && kind <= ts.SyntaxKind.LastAssignment;
}

const MUTATING_METHODS = new Set(["push", "unshift", "splice", "set", "add", "delete", "clear", "assign", "sort", "reverse", "fill"]);

/** "req.body.items" for access chains rooted at an identifier, else the identifier. */
function accessText(id: ts.Identifier): string {
  let n: ts.Node = id;
  while (ts.isPropertyAccessExpression(n.parent) && n.parent.expression === n && !ts.isCallExpression(n.parent.parent)) n = n.parent;
  while (ts.isPropertyAccessExpression(n.parent) && n.parent.expression === n && ts.isCallExpression(n.parent.parent) && n.parent.parent.expression !== n.parent) n = n.parent;
  return n.getText().replace(/\s+/g, " ").trim().slice(0, 60);
}

function flat(text: string, max: number): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 3)}...` : t;
}

class Builder {
  private readonly keys = new Map<ts.Symbol, string>();

  constructor(
    private readonly sf: ts.SourceFile,
    private readonly scope: ts.Node,
    private readonly checker: ts.TypeChecker,
  ) {}

  private start(n: ts.Node): number {
    return n.getStart(this.sf);
  }

  private symbol(id: ts.Identifier): ts.Symbol | undefined {
    if (ts.isShorthandPropertyAssignment(id.parent) && id.parent.name === id) return this.checker.getShorthandAssignmentValueSymbol(id.parent);
    return this.checker.getSymbolAtLocation(id);
  }

  private keyOf(s: ts.Symbol): string {
    let k = this.keys.get(s);
    if (k === undefined) this.keys.set(s, (k = `s${this.keys.size}`));
    return k;
  }

  /** The symbol's key when it is declared inside the unit, null when it is declared outside, undefined without a symbol. */
  private ref(id: ts.Identifier): Ref {
    const s = this.symbol(id);
    const local = s && (s.declarations ?? []).some((d) => d.getSourceFile() === this.sf && within(d, this.scope) && d !== this.scope);
    return { key: s === undefined ? undefined : local ? this.keyOf(s) : null, name: id.text, access: accessText(id) };
  }

  /** Identifiers read inside a node (closures included), skipping type positions. */
  reads(node: ts.Node | undefined): Ref[] {
    const out: Ref[] = [];
    const visit = (n: ts.Node): void => {
      if (ts.isTypeNode(n)) return;
      if (ts.isIdentifier(n)) {
        if (isValueRead(n)) out.push(this.ref(n));
        return;
      }
      ts.forEachChild(n, visit);
    };
    if (node) visit(node);
    return out;
  }

  private write(id: ts.Identifier, kind: Write["kind"], span: Span, at: number, value: ts.Node[]): Write {
    // a parameter property declares a parameter and a property; reads in the body see the parameter
    const s = ts.isParameter(id.parent) && id.parent.name === id && ts.isParameterPropertyDeclaration(id.parent, id.parent.parent)
      ? (this.checker.getSymbolsOfParameterPropertyDeclaration(id.parent, id.text)[0] ?? this.symbol(id))
      : this.symbol(id);
    return { key: s ? this.keyOf(s) : `?${id.text}`, name: id.text, kind, start: span.start, end: span.end, at, reads: value.flatMap((v) => this.reads(v)) };
  }

  private params(fn: ts.SignatureDeclaration, controls: Header[] = []): Write[] {
    return fn.parameters.flatMap((p) => {
      const span = { start: this.start(p), end: p.end };
      return bindingNames(p.name).map((id) => ({ ...this.write(id, "param", span, span.start, [...(p.initializer ? [p.initializer] : []), ...bindingInitializers(p.name)]), controls }));
    });
  }

  /** Calls and closures in parameter defaults, as a statement hidden from flow maps. */
  private defaults(fn: ts.SignatureDeclaration): Stmt[] {
    const inits = fn.parameters.flatMap((p) => [...(p.initializer ? [p.initializer] : []), ...bindingInitializers(p.name)]);
    if (inits.length === 0) return [];
    const st = this.stmt("hidden", fn.parameters[0]!, fn.parameters[fn.parameters.length - 1]!.end, inits, []);
    st.reads = [];
    return [st];
  }

  /** The statements of a function: parameter defaults, then the body. */
  private body(fn: ts.FunctionLikeDeclaration): Stmt[] {
    const body = fn.body;
    const stmts = !body ? [] : ts.isBlock(body) ? this.stmts(body.statements) : [this.simple("return", body, body)];
    return [...this.defaults(fn), ...stmts];
  }

  /** A nested function's body as a closure branch. */
  closure(fn: ts.FunctionLikeDeclaration, controls: Header[] = []): Branch {
    return { role: "closure", stmts: this.body(fn), params: this.params(fn, controls), controls };
  }

  /** Writes, calls and closures of an expression region, not descending into nested functions. */
  private collect(node: ts.Node, span: Span, out: { writes: Write[]; calls: Call[]; closures: Branch[] }, controls: Header[] = []): void {
    const visit = (n: ts.Node, controls: Header[]): void => {
      if (ts.isTypeNode(n)) return;
      if (isFunctionLike(n)) {
        out.closures.push(this.closure(n, controls));
        return;
      }
      if (ts.isClassLike(n) && n !== node) {
        for (const m of n.members) visit(m, controls);
        return;
      }
      if (ts.isBinaryExpression(n) && isAssignmentOperator(n.operatorToken.kind)) {
        const ids: ts.Identifier[] = [];
        if (ts.isObjectLiteralExpression(n.left) || ts.isArrayLiteralExpression(n.left)) {
          const find = (x: ts.Node): void => {
            if (ts.isIdentifier(x)) {
              if (isValueRead(x)) ids.push(x);
            } else ts.forEachChild(x, find);
          };
          find(n.left);
        } else {
          const root = rootIdentifier(n.left);
          if (root) ids.push(root);
        }
        for (const id of ids) out.writes.push({ ...this.write(id, "assign", span, this.start(n), [n]), controls });
      } else if ((ts.isPrefixUnaryExpression(n) || ts.isPostfixUnaryExpression(n)) && (n.operator === ts.SyntaxKind.PlusPlusToken || n.operator === ts.SyntaxKind.MinusMinusToken)) {
        const t = rootIdentifier(n.operand);
        if (t) out.writes.push({ ...this.write(t, "assign", span, this.start(n), [n]), controls });
      } else if (ts.isCallExpression(n) && ts.isPropertyAccessExpression(n.expression) && MUTATING_METHODS.has(n.expression.name.text)) {
        const t = rootIdentifier(n.expression.expression);
        if (t) out.writes.push({ ...this.write(t, "assign", span, this.start(n), [n]), controls });
      }
      if (ts.isCallExpression(n) || ts.isNewExpression(n)) {
        const start = this.start(n);
        const callee = flat(n.expression.getText(this.sf), 60);
        out.calls.push({
          start,
          end: n.end,
          col: this.sf.getLineAndCharacterOfPosition(start).character + 1,
          text: n.getText(this.sf),
          callee: ts.isNewExpression(n) ? `new ${callee}` : callee,
          reads: this.reads(n),
          controls,
        });
      }
      if (ts.isConditionalExpression(n)) {
        visit(n.condition, controls);
        const h: Header = { start: this.start(n), end: n.end, reads: this.reads(n.condition) };
        visit(n.whenTrue, [...controls, h]);
        visit(n.whenFalse, [...controls, h]);
        return;
      }
      ts.forEachChild(n, (c) => visit(c, controls));
    };
    visit(node, controls);
  }

  private stmt(kind: StmtKind, n: ts.Node, headerEnd: number, header: (ts.Node | undefined)[], branches: Branch[], extraWrites: Write[] = []): Stmt {
    const start = this.start(n);
    const span = { start, end: headerEnd };
    const out = { writes: [...extraWrites], calls: [] as Call[], closures: [] as Branch[] };
    for (const h of header) if (h) this.collect(h, span, out);
    return {
      kind,
      start,
      end: n.end,
      headerEnd,
      reads: header.flatMap((h) => this.reads(h)),
      writes: out.writes,
      calls: out.calls,
      branches: [...out.closures, ...branches],
    };
  }

  /** A statement without sub-statements: every read, write and call in it. */
  private simple(kind: StmtKind, n: ts.Node, readFrom: ts.Node | undefined): Stmt {
    return this.stmt(kind, n, n.end, [readFrom], []);
  }

  private block(s: ts.Statement, role: Branch["role"] = "controlled"): Branch {
    return { role, stmts: this.stmts(ts.isBlock(s) ? s.statements : [s]), params: [] };
  }

  stmts(list: readonly ts.Statement[]): Stmt[] {
    return list.flatMap((s) => this.statement(s));
  }

  private statement(s: ts.Statement): Stmt[] {
    if (ts.isBlock(s)) return this.stmts(s.statements);
    if (ts.isLabeledStatement(s)) return this.statement(s.statement);
    if (ts.isIfStatement(s)) {
      const branches = [this.block(s.thenStatement), ...(s.elseStatement ? [this.block(s.elseStatement)] : [])];
      return [{ ...this.stmt("decision", s, s.expression.end + 1, [s.expression], branches), isIf: true }];
    }
    if (ts.isSwitchStatement(s)) {
      const branches = s.caseBlock.clauses.map((c): Branch => ({
        role: "controlled",
        stmts: this.stmts(c.statements),
        params: [],
        ...(ts.isCaseClause(c) ? { label: { start: this.start(c), end: c.expression.end + 1, reads: this.reads(c.expression) } } : {}),
      }));
      return [this.stmt("decision", s, s.expression.end + 1, [s.expression], branches)];
    }
    if (ts.isForStatement(s)) {
      const init = s.initializer;
      const headerEnd = s.statement.pos;
      const span = { start: this.start(s), end: headerEnd };
      const decls = init && ts.isVariableDeclarationList(init) ? init.declarations : [];
      const writes = decls.flatMap((d) => bindingNames(d.name).map((id) => this.write(id, "decl", span, this.start(d), d.initializer ? [d.initializer] : [])));
      return [this.stmt("loop", s, headerEnd, [init, s.condition, s.incrementor], [this.block(s.statement)], writes)];
    }
    if (ts.isForInStatement(s) || ts.isForOfStatement(s)) {
      const headerEnd = s.statement.pos;
      const span = { start: this.start(s), end: headerEnd };
      const ids = ts.isVariableDeclarationList(s.initializer) ? s.initializer.declarations.flatMap((d) => bindingNames(d.name)) : [rootIdentifier(s.initializer as ts.Expression)].filter((x): x is ts.Identifier => x !== undefined);
      const writes = ids.map((id) => this.write(id, "loop", span, span.start, [s.expression]));
      return [this.stmt("loop", s, headerEnd, [s.expression], [this.block(s.statement)], writes)];
    }
    if (ts.isWhileStatement(s)) return [this.stmt("loop", s, s.expression.end + 1, [s.expression], [this.block(s.statement)])];
    if (ts.isDoStatement(s)) return [{ ...this.stmt("loop", s, this.start(s) + 2, [s.expression], [this.block(s.statement)]), controlEnd: s.end }];
    if (ts.isTryStatement(s)) {
      const branches: Branch[] = [this.block(s.tryBlock)];
      if (s.catchClause) {
        const v = s.catchClause.variableDeclaration;
        const span = { start: v ? this.start(v) : this.start(s.catchClause), end: v ? v.end : this.start(s.catchClause) };
        branches.push({ role: "free", stmts: this.stmts(s.catchClause.block.statements), params: v ? bindingNames(v.name).map((id) => this.write(id, "decl", span, span.start, [])) : [] });
      }
      if (s.finallyBlock) branches.push(this.block(s.finallyBlock, "free"));
      return [this.stmt("try", s, this.start(s.tryBlock) + 1, [], branches)];
    }
    if (ts.isReturnStatement(s)) return [this.simple("return", s, s.expression)];
    if (ts.isThrowStatement(s)) return [this.simple("throw", s, s.expression)];
    if (ts.isBreakOrContinueStatement(s)) return [this.simple("jump", s, undefined)];
    if (ts.isFunctionDeclaration(s) || ts.isClassDeclaration(s)) {
      const span = { start: this.start(s), end: s.end };
      const writes = s.name ? [this.write(s.name, "decl", span, span.start, [])] : [];
      const closures = ts.isFunctionDeclaration(s) ? [this.closure(s)] : [];
      return [this.stmt("hidden", s, s.end, ts.isClassDeclaration(s) ? [s] : [], closures, writes)];
    }
    if (ts.isInterfaceDeclaration(s) || ts.isTypeAliasDeclaration(s)) {
      // declares a name local to the unit, though no value reads it
      return [this.stmt("hidden", s, s.end, [], [], [this.write(s.name, "decl", { start: this.start(s), end: s.end }, this.start(s), [])])];
    }
    if (ts.isImportDeclaration(s) || ts.isEmptyStatement(s)) return [this.stmt("hidden", s, s.end, [], [])];
    if (ts.isVariableStatement(s)) {
      const span = { start: this.start(s), end: s.end };
      const writes = s.declarationList.declarations.flatMap((d) =>
        bindingNames(d.name).map((id) => this.write(id, "decl", span, span.start, [...(d.initializer ? [d.initializer] : []), ...bindingInitializers(d.name)])),
      );
      return [this.stmt("action", s, s.end, [s], [], writes)];
    }
    return [this.simple("action", s, s)];
  }

  unit(): Unit {
    const { scope, sf } = this;
    if (ts.isSourceFile(scope)) return { text: sf.text, entry: null, params: [], body: this.stmts(scope.statements) };
    if (isFunctionLike(scope)) {
      const header = scope.body ? this.start(scope.body) : scope.end;
      return { text: sf.text, entry: { start: this.start(scope), end: header }, params: this.params(scope), body: this.body(scope) };
    }
    const span = { start: this.start(scope), end: scope.end };
    const writes = ts.isVariableDeclaration(scope) ? bindingNames(scope.name).map((id) => this.write(id, "decl", span, span.start, scope.initializer ? [scope.initializer] : [])) : [];
    return { text: sf.text, entry: null, params: [], body: [this.stmt("action", scope, scope.end, [scope], [], writes)] };
  }
}

/** The statement unit of a TS/JS symbol. */
export function tsUnit(sf: ts.SourceFile, symbol: SymbolFact, checker: ts.TypeChecker): Unit {
  return new Builder(sf, scopeOf(sf, symbol), checker).unit();
}
