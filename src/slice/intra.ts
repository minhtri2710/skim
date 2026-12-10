import ts from "typescript";
import type { Range, SymbolFact } from "../model.ts";

/**
 * Statement-level analysis inside one symbol: the backward slice of a call site and the flow map.
 * Both use the same def-use helpers below (identifier reads, writes and statement anchors).
 */

type SliceReason = "sink" | "data" | "param" | "control" | "guard";

interface SliceLine {
  startLine: number;
  endLine: number;
  reason: SliceReason;
  text: string;
}

export interface IntraSlice {
  /** Call site the slice is computed for. */
  sink: { startLine: number; endLine: number; text: string };
  /** Sorted by line; one entry per contributing statement or header. */
  lines: SliceLine[];
  /** Names the slice reads from outside the symbol (closures, module scope, imports), sorted. */
  inputs: string[];
}

type FlowKind = "entry" | "decision" | "loop" | "try" | "action" | "return" | "throw";

export interface FlowNode {
  kind: FlowKind;
  startLine: number;
  endLine: number;
  /** Nesting depth below the entry node. */
  depth: number;
  label: string;
  reads: string[];
  writes: string[];
  calls: string[];
}

const MAX_TEXT = 160;
const MAX_LABEL = 80;

function flat(text: string, max: number): string {
  const t = text.replace(/\s+/g, " ").trim();
  return t.length > max ? `${t.slice(0, max - 3)}...` : t;
}

function line(sf: ts.SourceFile, pos: number): number {
  return sf.getLineAndCharacterOfPosition(pos).line + 1;
}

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
export function scopeOf(sf: ts.SourceFile, symbol: SymbolFact): ts.Node {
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
    if (ts.isClassLike(n)) return n;
  }
  throw new Error(`no declaration for ${symbol.id} at ${symbol.file}:${symbol.range.startLine}:${symbol.range.startCol}; re-run skim index`);
}

/** The statement (or concise arrow body) that contains a node, below the scope. */
function statementOf(node: ts.Node, scope: ts.Node): ts.Node {
  let n = node;
  while (n.parent && n !== scope) {
    const p = n.parent;
    if (ts.isBlock(p) || ts.isSourceFile(p) || ts.isCaseClause(p) || ts.isDefaultClause(p) || ts.isModuleBlock(p)) return n;
    if (ts.isArrowFunction(p) && p.body === n) return n;
    if (ts.isClassLike(p) || ts.isObjectLiteralExpression(p)) return n;
    if (p === scope && !ts.isBlock(n)) return n;
    n = p;
  }
  return n;
}

/** Root identifier of an access chain: x for x.a.b[c] and x(...).y. */
function rootIdentifier(expr: ts.Expression): ts.Identifier | undefined {
  let e: ts.Expression = expr;
  for (;;) {
    if (ts.isIdentifier(e)) return e;
    if (ts.isPropertyAccessExpression(e) || ts.isElementAccessExpression(e) || ts.isNonNullExpression(e) || ts.isParenthesizedExpression(e)) {
      e = e.expression;
    } else if (ts.isAsExpression(e) || ts.isTypeAssertionExpression(e) || ts.isSatisfiesExpression(e)) {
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
  if (ts.isTypeReferenceNode(p) || ts.isQualifiedName(p)) return false;
  return true;
}

function valueSymbol(id: ts.Identifier, checker: ts.TypeChecker): ts.Symbol | undefined {
  if (ts.isShorthandPropertyAssignment(id.parent) && id.parent.name === id) {
    return checker.getShorthandAssignmentValueSymbol(id.parent);
  }
  return checker.getSymbolAtLocation(id);
}

/** Identifiers read inside a node, skipping type positions. */
function readIdentifiers(node: ts.Node): ts.Identifier[] {
  const out: ts.Identifier[] = [];
  const visit = (n: ts.Node): void => {
    if (ts.isTypeNode(n)) return;
    if (ts.isIdentifier(n)) {
      if (isValueRead(n)) out.push(n);
      return;
    }
    ts.forEachChild(n, visit);
  };
  visit(node);
  return out;
}

function bindingNames(name: ts.BindingName): ts.Identifier[] {
  if (ts.isIdentifier(name)) return [name];
  return name.elements.flatMap((e) => (ts.isOmittedExpression(e) ? [] : bindingNames(e.name)));
}

function isAssignmentOperator(kind: ts.SyntaxKind): boolean {
  return kind >= ts.SyntaxKind.FirstAssignment && kind <= ts.SyntaxKind.LastAssignment;
}

const MUTATING_METHODS = new Set(["push", "unshift", "splice", "set", "add", "delete", "clear", "assign", "sort", "reverse", "fill"]);

interface Write {
  /** Root identifier written. */
  target: ts.Identifier;
  /** Expression whose identifiers flow into the target. */
  value: ts.Node;
  node: ts.Node;
}

/** Assignments, increments and mutating method calls inside a scope, in source order. */
function writesIn(scope: ts.Node): Write[] {
  const out: Write[] = [];
  const visit = (n: ts.Node): void => {
    if (ts.isBinaryExpression(n) && isAssignmentOperator(n.operatorToken.kind)) {
      const targets = ts.isObjectLiteralExpression(n.left) || ts.isArrayLiteralExpression(n.left)
        ? readIdentifiers(n.left)
        : [rootIdentifier(n.left)].filter((t): t is ts.Identifier => t !== undefined);
      for (const target of targets) out.push({ target, value: n, node: n });
    } else if ((ts.isPrefixUnaryExpression(n) || ts.isPostfixUnaryExpression(n)) &&
      (n.operator === ts.SyntaxKind.PlusPlusToken || n.operator === ts.SyntaxKind.MinusMinusToken)) {
      const target = rootIdentifier(n.operand);
      if (target) out.push({ target, value: n, node: n });
    } else if (ts.isCallExpression(n) && ts.isPropertyAccessExpression(n.expression) && MUTATING_METHODS.has(n.expression.name.text)) {
      const target = rootIdentifier(n.expression.expression);
      if (target) out.push({ target, value: n, node: n });
    }
    ts.forEachChild(n, visit);
  };
  visit(scope);
  return out;
}

function exits(stmt: ts.Statement): boolean {
  if (ts.isReturnStatement(stmt) || ts.isThrowStatement(stmt) || ts.isBreakOrContinueStatement(stmt)) return true;
  if (ts.isBlock(stmt)) {
    const last = stmt.statements[stmt.statements.length - 1];
    return last !== undefined && exits(last);
  }
  return false;
}

function headerEnd(n: ts.Node): number {
  if (ts.isIfStatement(n) || ts.isWhileStatement(n)) return n.expression.end + 1;
  if (ts.isDoStatement(n)) return n.end;
  if (ts.isForStatement(n) || ts.isForInStatement(n) || ts.isForOfStatement(n)) return n.statement.pos;
  if (ts.isSwitchStatement(n)) return n.expression.end + 1;
  if (ts.isTryStatement(n)) return n.tryBlock.getStart() + 1;
  if (ts.isCaseClause(n)) return n.expression.end + 1;
  return n.end;
}

function controlExpression(n: ts.Node): ts.Node | undefined {
  if (ts.isIfStatement(n) || ts.isWhileStatement(n) || ts.isDoStatement(n) || ts.isSwitchStatement(n) || ts.isCaseClause(n)) return n.expression;
  if (ts.isForStatement(n)) return n;
  if (ts.isForInStatement(n) || ts.isForOfStatement(n)) return n.expression;
  if (ts.isConditionalExpression(n)) return n.condition;
  return undefined;
}

/** Ancestors between node and scope that decide whether node runs. */
function controlAncestors(node: ts.Node, scope: ts.Node): ts.Node[] {
  const out: ts.Node[] = [];
  let child = node;
  for (let p = node.parent; p && p !== scope; child = p, p = p.parent) {
    if (ts.isIfStatement(p) && child !== p.expression) out.push(p);
    else if ((ts.isWhileStatement(p) || ts.isDoStatement(p) || ts.isForInStatement(p) || ts.isForOfStatement(p)) && child === p.statement) out.push(p);
    else if (ts.isForStatement(p) && child === p.statement) out.push(p);
    else if (ts.isTryStatement(p) && child === p.tryBlock) out.push(p);
    else if (ts.isCaseClause(p) || (ts.isSwitchStatement(p) && child !== p.expression)) out.push(p);
    else if (ts.isConditionalExpression(p) && child !== p.condition) out.push(p);
  }
  return out;
}

/** Earlier sibling statements of the node's enclosing blocks that may exit before it runs: if (c) return/throw. */
function guardsBefore(node: ts.Node, scope: ts.Node): ts.IfStatement[] {
  const out: ts.IfStatement[] = [];
  let child = node;
  for (let p = node.parent; p; child = p, p = p.parent) {
    if (ts.isBlock(p) || ts.isSourceFile(p) || ts.isCaseClause(p) || ts.isDefaultClause(p)) {
      for (const s of p.statements) {
        if (s.pos >= child.pos) break;
        if (ts.isIfStatement(s) && (exits(s.thenStatement) || (s.elseStatement !== undefined && exits(s.elseStatement)))) out.push(s);
      }
    }
    if (p === scope) break;
  }
  return out;
}

interface Seed {
  node: ts.Node;
  reason: SliceReason;
  /** Expression whose identifiers are followed back to their definitions. */
  uses: ts.Node | undefined;
}

/** Def-use closure of the seeds inside the scope, for values as they are when the sink runs. */
function backward(sf: ts.SourceFile, scope: ts.Node, sink: ts.Node, checker: ts.TypeChecker, seeds: readonly Seed[]): { lines: SliceLine[]; inputs: string[] } {
  const lines = new Map<string, SliceLine>();
  const add = (start: number, end: number, reason: SliceReason) => {
    const startLine = line(sf, start);
    const endLine = line(sf, end);
    const key = `${startLine}-${endLine}`;
    const existing = lines.get(key);
    if (existing && existing.reason !== "data") return;
    const text = sf.text.slice(sf.getPositionOfLineAndCharacter(startLine - 1, 0), sf.getLineEndOfPosition(end));
    lines.set(key, { startLine, endLine, reason, text: flat(text, MAX_TEXT) });
  };
  const writes = writesIn(scope);
  const loopsAroundSink = controlAncestors(sink, scope).filter((n) => !ts.isIfStatement(n) && !ts.isTryStatement(n) && !ts.isConditionalExpression(n));
  const inputs = new Set<string>();
  const seenSymbols = new Set<ts.Symbol>();
  const seenNodes = new Set<ts.Node>();
  const work: ts.Identifier[] = [];

  const include = (node: ts.Node, reason: SliceReason, uses: ts.Node | undefined) => {
    if (seenNodes.has(node)) return;
    seenNodes.add(node);
    add(node.getStart(sf), reason === "control" || reason === "guard" ? headerEnd(node) : node.end, reason);
    if (uses) work.push(...readIdentifiers(uses));
    for (const c of controlAncestors(node, scope)) include(c, "control", controlExpression(c));
  };
  for (const seed of seeds) include(seed.node, seed.reason, seed.uses);

  while (work.length > 0) {
    const id = work.pop()!;
    const symbol = valueSymbol(id, checker);
    if (!symbol || seenSymbols.has(symbol)) continue;
    seenSymbols.add(symbol);
    const decls = (symbol.declarations ?? []).filter((d) => d.getSourceFile() === sf && within(d, scope) && d !== scope);
    if (decls.length === 0) {
      inputs.add(id.text);
      continue;
    }
    for (const decl of decls) {
      let root: ts.Node = decl;
      while (ts.isBindingElement(root) || ts.isObjectBindingPattern(root) || ts.isArrayBindingPattern(root)) root = root.parent;
      if (ts.isParameter(root)) include(root, "param", root.initializer);
      else if (ts.isVariableDeclaration(root)) {
        const stmt = statementOf(root, scope);
        // for (const x of xs): the loop header defines x
        if (ts.isForOfStatement(stmt) || ts.isForInStatement(stmt)) include(stmt, "control", stmt.expression);
        else include(stmt, "data", root.initializer ?? root);
        if (ts.isBindingElement(decl) && decl.initializer) work.push(...readIdentifiers(decl.initializer));
      } else if (ts.isFunctionDeclaration(decl) || ts.isClassDeclaration(decl)) include(statementOf(decl, scope), "data", undefined);
      else if (ts.isCatchClause(decl.parent?.parent ?? decl)) include(decl, "data", undefined);
    }
    for (const w of writes) {
      if (valueSymbol(w.target, checker) !== symbol) continue;
      const before = w.node.getStart(sf) < sink.getStart(sf);
      const inLoop = loopsAroundSink.some((l) => within(w.node, l));
      if (before || inLoop) include(statementOf(w.node, scope), "data", w.value);
    }
  }
  return {
    lines: [...lines.values()].sort((a, b) => a.startLine - b.startLine || a.endLine - b.endLine),
    inputs: [...inputs].sort(),
  };
}

/** Last statement of the exiting branch of an early-exit guard. */
function exitStatement(g: ts.IfStatement): ts.Statement {
  let exit: ts.Statement = exits(g.thenStatement) ? g.thenStatement : g.elseStatement!;
  while (ts.isBlock(exit)) exit = exit.statements[exit.statements.length - 1]!;
  return exit;
}

/** Backward slice of a call site inside its symbol: data dependences, parameters, enclosing conditions and early-exit guards. */
export function intraSlice(sf: ts.SourceFile, scope: ts.Node, sink: ts.CallExpression | ts.NewExpression, checker: ts.TypeChecker): IntraSlice {
  const seeds: Seed[] = [{ node: sink, reason: "sink", uses: sink }];
  for (const g of guardsBefore(statementOf(sink, scope), scope)) {
    seeds.push({ node: g, reason: "guard", uses: g.expression }, { node: exitStatement(g), reason: "guard", uses: undefined });
  }
  const { lines, inputs } = backward(sf, scope, sink, checker, seeds);
  return {
    sink: { startLine: line(sf, sink.getStart(sf)), endLine: line(sf, sink.end), text: flat(sink.getText(sf), MAX_TEXT) },
    lines,
    inputs,
  };
}

export interface Condition {
  /** "control": an enclosing condition; "guard": an earlier if that returns or throws. */
  kind: "control" | "guard";
  startLine: number;
  endLine: number;
  text: string;
  /** Statements the condition depends on, including the condition itself. */
  deps: SliceLine[];
}

/** Conditions that decide whether the sink runs, each with its own backward slice. */
export function conditionsOf(sf: ts.SourceFile, scope: ts.Node, sink: ts.CallExpression | ts.NewExpression, checker: ts.TypeChecker): Condition[] {
  const nodes: { node: ts.Node; kind: Condition["kind"]; uses: ts.Node | undefined }[] = [
    ...controlAncestors(sink, scope).map((n) => ({ node: n, kind: "control" as const, uses: controlExpression(n) })),
    ...guardsBefore(statementOf(sink, scope), scope).map((g) => ({ node: g, kind: "guard" as const, uses: g.expression })),
  ];
  return nodes
    .map(({ node, kind, uses }) => ({
      kind,
      startLine: line(sf, node.getStart(sf)),
      endLine: line(sf, headerEnd(node)),
      text: flat(sf.text.slice(node.getStart(sf), headerEnd(node)), MAX_TEXT),
      deps: backward(sf, scope, sink, checker, [{ node, reason: kind, uses }]).lines,
    }))
    .sort((a, b) => a.startLine - b.startLine);
}

/** Call expressions inside the scope that start on a line, outermost first; with a column, the call starting there. */
export function callsAt(sf: ts.SourceFile, scope: ts.Node, range: Pick<Range, "startLine"> & { startCol?: number }): (ts.CallExpression | ts.NewExpression)[] {
  const out: (ts.CallExpression | ts.NewExpression)[] = [];
  const visit = (n: ts.Node): void => {
    if ((ts.isCallExpression(n) || ts.isNewExpression(n)) && line(sf, n.getStart(sf)) === range.startLine) {
      const col = sf.getLineAndCharacterOfPosition(n.getStart(sf)).character + 1;
      if (range.startCol === undefined || col === range.startCol) out.push(n);
    }
    ts.forEachChild(n, visit);
  };
  visit(scope);
  return out;
}

// ---------------------------------------------------------------- flow map

/** "req.body.items" for access chains rooted at an identifier, else the identifier. */
function accessText(id: ts.Identifier): string {
  let n: ts.Node = id;
  while (ts.isPropertyAccessExpression(n.parent) && n.parent.expression === n && !ts.isCallExpression(n.parent.parent)) n = n.parent;
  while (ts.isPropertyAccessExpression(n.parent) && n.parent.expression === n && ts.isCallExpression(n.parent.parent) && n.parent.parent.expression !== n.parent) n = n.parent;
  return flat(n.getText(), 60);
}

function nestedFunctionLocal(id: ts.Identifier, checker: ts.TypeChecker, stmt: ts.Node): boolean {
  const decl = valueSymbol(id, checker)?.declarations?.[0];
  if (!decl || !within(decl, stmt)) return false;
  for (let p: ts.Node | undefined = decl.parent; p && p !== stmt; p = p.parent) if (isFunctionLike(p)) return true;
  return false;
}

function callNames(node: ts.Node, sf: ts.SourceFile): string[] {
  const out: string[] = [];
  const visit = (n: ts.Node): void => {
    if (ts.isCallExpression(n) || ts.isNewExpression(n)) {
      const callee = flat(n.expression.getText(sf), 60);
      out.push(ts.isNewExpression(n) ? `new ${callee}` : callee);
    }
    if (ts.isTypeNode(n)) return;
    ts.forEachChild(n, visit);
  };
  visit(node);
  return out;
}

function uniqueSorted(xs: string[]): string[] {
  return [...new Set(xs)].sort();
}

/** Per-statement flow nodes of a symbol: entry, decisions, loops, actions and exits with their reads, writes and calls. */
export function flowMap(sf: ts.SourceFile, scope: ts.Node, checker: ts.TypeChecker): FlowNode[] {
  const nodes: FlowNode[] = [];
  const reads = (n: ts.Node | undefined, stmt: ts.Node) =>
    n ? uniqueSorted(readIdentifiers(n).filter((id) => !nestedFunctionLocal(id, checker, stmt)).map(accessText)) : [];
  const writesOf = (n: ts.Node): string[] => {
    const out: string[] = [];
    if (ts.isVariableStatement(n)) for (const d of n.declarationList.declarations) out.push(...bindingNames(d.name).map((i) => i.text));
    for (const w of writesIn(n)) if (!nestedFunctionLocal(w.target, checker, n)) out.push(w.target.text);
    return uniqueSorted(out);
  };
  const emit = (kind: FlowKind, n: ts.Node, depth: number, end: number, readFrom: ts.Node | undefined, writes: string[] = []) => {
    nodes.push({
      kind,
      startLine: line(sf, n.getStart(sf)),
      endLine: line(sf, end),
      depth,
      label: flat(sf.text.slice(n.getStart(sf), end), MAX_LABEL),
      reads: reads(readFrom, n),
      writes,
      calls: readFrom ? uniqueSorted(callNames(readFrom, sf)) : [],
    });
  };
  const walk = (s: ts.Statement, depth: number): void => {
    if (ts.isBlock(s)) return s.statements.forEach((c) => walk(c, depth));
    if (ts.isIfStatement(s)) {
      emit("decision", s, depth, headerEnd(s), s.expression);
      walk(s.thenStatement, depth + 1);
      if (s.elseStatement) walk(s.elseStatement, depth + 1);
      return;
    }
    if (ts.isSwitchStatement(s)) {
      emit("decision", s, depth, headerEnd(s), s.expression);
      for (const clause of s.caseBlock.clauses) clause.statements.forEach((c) => walk(c, depth + 1));
      return;
    }
    if (ts.isIterationStatement(s, false)) {
      const header = ts.isForStatement(s) ? s : ts.isForInStatement(s) || ts.isForOfStatement(s) ? s.expression : (s as ts.WhileStatement | ts.DoStatement).expression;
      const writes = (ts.isForInStatement(s) || ts.isForOfStatement(s)) && ts.isVariableDeclarationList(s.initializer)
        ? s.initializer.declarations.flatMap((d) => bindingNames(d.name).map((i) => i.text))
        : [];
      emit("loop", s, depth, ts.isDoStatement(s) ? s.getStart(sf) + 2 : headerEnd(s), ts.isForStatement(s) ? undefined : header, writes);
      walk(s.statement, depth + 1);
      return;
    }
    if (ts.isTryStatement(s)) {
      emit("try", s, depth, headerEnd(s), undefined);
      walk(s.tryBlock, depth + 1);
      if (s.catchClause) walk(s.catchClause.block, depth + 1);
      if (s.finallyBlock) walk(s.finallyBlock, depth + 1);
      return;
    }
    if (ts.isReturnStatement(s)) return emit("return", s, depth, s.end, s.expression);
    if (ts.isThrowStatement(s)) return emit("throw", s, depth, s.end, s.expression);
    if (ts.isLabeledStatement(s)) return walk(s.statement, depth);
    if (ts.isFunctionDeclaration(s) || ts.isClassDeclaration(s) || ts.isInterfaceDeclaration(s) || ts.isTypeAliasDeclaration(s) || ts.isImportDeclaration(s) || ts.isEmptyStatement(s)) {
      return;
    }
    emit("action", s, depth, s.end, s, writesOf(s));
  };

  if (ts.isSourceFile(scope)) {
    scope.statements.forEach((s) => walk(s, 0));
    return nodes;
  }
  if (isFunctionLike(scope)) {
    const params = scope.parameters.flatMap((p) => bindingNames(p.name).map((i) => i.text));
    const header = scope.body ? scope.body.getStart(sf) : scope.end;
    nodes.push({
      kind: "entry",
      startLine: line(sf, scope.getStart(sf)),
      endLine: line(sf, header),
      depth: 0,
      label: flat(sf.text.slice(scope.getStart(sf), header), MAX_LABEL),
      reads: [],
      writes: params,
      calls: [],
    });
    const body = scope.body;
    if (body && ts.isBlock(body)) body.statements.forEach((s) => walk(s, 1));
    else if (body) emit("return", body, 1, body.end, body);
    return nodes;
  }
  emit("action", scope, 0, scope.end, scope, ts.isVariableDeclaration(scope) ? bindingNames(scope.name).map((i) => i.text) : []);
  return nodes;
}
