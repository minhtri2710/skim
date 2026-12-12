import ts from "typescript";
import type { EdgeFact, EdgeKind, ProvenanceSource } from "../model.ts";
import { sortBy } from "../sort.ts";
import { packageOfDeclaration, syntacticImport } from "./modules.ts";
import type { Project } from "./program.ts";
import { lineOf, type SymbolTable } from "./symbols.ts";

export interface ExternalTarget {
  /** Package from the declaration path, e.g. "pg" for node_modules/@types/pg/index.d.ts, or "global". */
  pkg: string;
  /** Qualified declaration name, e.g. "Pool.query". */
  name: string;
  /** Last segment of name, e.g. "query". */
  member: string;
  /** Display path of the declaration file; the package name when it has no declarations (see untypedTarget). */
  declFile: string;
}

interface CallTarget {
  toId: string;
  source: ProvenanceSource;
  confidence: number;
  detail: string;
  external?: ExternalTarget;
}

export interface CallSite {
  fromId: string;
  file: string;
  kind: "calls" | "instantiates";
  node: ts.CallExpression | ts.NewExpression;
  line: number;
  /** Sorted by toId. */
  targets: CallTarget[];
}

export interface FileCalls {
  /** Sorted by source position. */
  readonly calls: readonly CallSite[];
  /** Sorted calls, instantiates and references edges. */
  readonly edges: readonly EdgeFact[];
}

/** Confidence of an external call target inferred from imports when the callee has no declaration. */
const UNTYPED_CONFIDENCE = 0.85;

const NAMED_CONTAINERS = new Set([
  ts.SyntaxKind.FunctionDeclaration,
  ts.SyntaxKind.MethodDeclaration,
  ts.SyntaxKind.MethodSignature,
  ts.SyntaxKind.PropertySignature,
  ts.SyntaxKind.PropertyDeclaration,
  ts.SyntaxKind.PropertyAssignment,
  ts.SyntaxKind.GetAccessor,
  ts.SyntaxKind.SetAccessor,
  ts.SyntaxKind.ClassDeclaration,
  ts.SyntaxKind.ClassExpression,
  ts.SyntaxKind.InterfaceDeclaration,
  ts.SyntaxKind.ModuleDeclaration,
  ts.SyntaxKind.VariableDeclaration,
  ts.SyntaxKind.EnumDeclaration,
  ts.SyntaxKind.TypeAliasDeclaration,
]);

/** "Pool.query" for the query method of class Pool; namespaces are included, string-named ambient modules end the walk. */
function qualifiedDeclarationName(decl: ts.Node): string {
  const parts: string[] = [];
  for (let n: ts.Node | undefined = decl; n && !ts.isSourceFile(n); n = n.parent) {
    if (ts.isModuleDeclaration(n) && !ts.isIdentifier(n.name)) break;
    if (!NAMED_CONTAINERS.has(n.kind)) continue;
    const name = (n as ts.NamedDeclaration).name;
    if (name && (ts.isIdentifier(name) || ts.isStringLiteralLike(name) || ts.isPrivateIdentifier(name))) parts.unshift(name.text);
  }
  return parts.length > 0 ? parts.join(".") : "<anonymous>";
}

function resolveAlias(checker: ts.TypeChecker, symbol: ts.Symbol | undefined): ts.Symbol | undefined {
  return symbol && symbol.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(symbol) : symbol;
}

function calleeNameNode(expr: ts.Expression): ts.Node {
  if (ts.isPropertyAccessExpression(expr)) return expr.name;
  if (ts.isElementAccessExpression(expr)) return expr.argumentExpression;
  return expr;
}

function isAbstractOrInterfaceMember(decl: ts.Node): boolean {
  if (ts.isInterfaceDeclaration(decl.parent)) return true;
  if (ts.isClassLike(decl.parent)) {
    return ts.getModifiers(decl as ts.HasModifiers)?.some((m) => m.kind === ts.SyntaxKind.AbstractKeyword) ?? false;
  }
  return false;
}

function memberName(decl: ts.Node): string | undefined {
  const name = (decl as ts.NamedDeclaration).name;
  return name && (ts.isIdentifier(name) || ts.isStringLiteralLike(name) || ts.isPrivateIdentifier(name)) ? name.text : undefined;
}

function isFunctionLikeValue(decl: ts.Node): boolean {
  if (ts.isFunctionDeclaration(decl) || ts.isMethodDeclaration(decl) || ts.isFunctionExpression(decl) || ts.isArrowFunction(decl)) return true;
  if (ts.isVariableDeclaration(decl) || ts.isPropertyAssignment(decl) || ts.isPropertyDeclaration(decl)) {
    const init = decl.initializer;
    return init !== undefined && (ts.isArrowFunction(init) || ts.isFunctionExpression(init));
  }
  return false;
}

/** The node a symbol fact is anchored on for a declaration (see symbols.ts). */
function symbolAnchor(decl: ts.Node): ts.Node {
  if ((ts.isArrowFunction(decl) || ts.isFunctionExpression(decl) || ts.isClassExpression(decl)) &&
    (ts.isVariableDeclaration(decl.parent) || ts.isPropertyAssignment(decl.parent) || ts.isPropertyDeclaration(decl.parent))) {
    return decl.parent;
  }
  if (ts.isConstructorDeclaration(decl)) return symbolAnchor(decl.parent);
  return decl;
}

export class CallExtractor {
  constructor(
    private readonly project: Project,
    private readonly symbols: SymbolTable,
  ) {}

  private exactProjectSymbol(file: string, decl: ts.Node): string | undefined {
    const anchor = symbolAnchor(decl);
    return this.symbols.forFile(file).atDeclaration(anchor.getStart(anchor.getSourceFile()));
  }

  /** Stable id of any declaration: a project symbol id, "<relpath>#<Qualified.name>" for project declarations without a symbol (interface members), or ext:. */
  private declarationId(decl: ts.Node): CallTarget {
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    if (rel === null || !this.project.isProjectFile(rel)) return this.externalTarget(decl);
    const exact = this.exactProjectSymbol(rel, decl);
    return { toId: exact ?? `${rel}#${qualifiedDeclarationName(decl)}`, source: "type", confidence: 1, detail: "resolved" };
  }

  /** The external declaration an expression refers to (e.g. the class in "new SendMessageCommand()"), or undefined for project code. */
  externalOf(expr: ts.Expression, checker: ts.TypeChecker): ExternalTarget | undefined {
    const symbol = resolveAlias(checker, checker.getSymbolAtLocation(calleeNameNode(expr)));
    const decl = symbol?.valueDeclaration ?? symbol?.declarations?.[0];
    if (!decl) return this.untypedTarget(expr, checker)?.external;
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    if (rel !== null && this.project.isProjectFile(rel)) return undefined;
    return this.externalTarget(decl).external;
  }

  /** Project symbol an expression refers to when it names a function, method, class or module-level variable declared in the project. */
  projectSymbolOf(expr: ts.Expression, checker: ts.TypeChecker): string | undefined {
    const symbol = resolveAlias(checker, checker.getSymbolAtLocation(calleeNameNode(expr)));
    const decl = symbol?.valueDeclaration;
    if (!decl) return undefined;
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    if (rel === null || !this.project.isProjectFile(rel)) return undefined;
    return this.exactProjectSymbol(rel, decl);
  }

  private externalTarget(decl: ts.Node): CallTarget {
    const declFile = this.project.displayPath(decl.getSourceFile().fileName);
    const pkg = packageOfDeclaration(declFile, decl);
    const name = qualifiedDeclarationName(ts.isConstructorDeclaration(decl) ? decl.parent : decl);
    const member = name.slice(name.lastIndexOf(".") + 1);
    return {
      toId: `ext:${pkg}#${name}`,
      source: "type",
      confidence: 1,
      detail: declFile,
      external: { pkg, name, member, declFile },
    };
  }

  /**
   * The external target of a callee without any declaration, as when the package's types are not installed: the
   * import its receiver binding comes from names the package (see syntacticImport). Inferred from syntax, so below
   * the confidence of a declaration.
   */
  private untypedTarget(expr: ts.Expression, checker: ts.TypeChecker): CallTarget | undefined {
    const origin = syntacticImport(expr, checker);
    if (!origin) return undefined;
    const { pkg, name } = origin;
    const member = name.slice(name.lastIndexOf(".") + 1);
    return {
      toId: `ext:${pkg}#${name}`,
      source: "ast",
      confidence: UNTYPED_CONFIDENCE,
      detail: `no declaration; import of ${pkg}`,
      external: { pkg, name, member, declFile: pkg },
    };
  }

  private resolveTargets(call: ts.CallExpression | ts.NewExpression, checker: ts.TypeChecker, fromId: string): CallTarget[] {
    const calleeSymbol = resolveAlias(checker, checker.getSymbolAtLocation(calleeNameNode(call.expression)));
    const calleeDecl = calleeSymbol?.valueDeclaration ?? calleeSymbol?.declarations?.[0];
    // a call of a function or method declared once runs that declaration: there is no overload to resolve
    const single = ts.isCallExpression(call) && calleeDecl !== undefined && calleeSymbol!.declarations!.length === 1 &&
      (ts.isFunctionDeclaration(calleeDecl) || ts.isMethodDeclaration(calleeDecl) || ts.isMethodSignature(calleeDecl));
    const signatureDecl = single ? calleeDecl : checker.getResolvedSignature(call)?.declaration;
    const named = signatureDecl && !ts.isJSDocSignature(signatureDecl) && memberName(signatureDecl) !== undefined;
    const decl: ts.Node | undefined =
      (named || ts.isConstructorDeclaration(signatureDecl ?? call) ? signatureDecl : undefined) ?? calleeDecl ?? signatureDecl;
    if (!decl || ts.isJSDocSignature(decl)) {
      const untyped = this.untypedTarget(call.expression, checker);
      if (untyped) return [untyped];
      const text = call.expression.getText().replace(/\s+/g, " ").slice(0, 80);
      return [{ toId: `unresolved:${text}`, source: "ast", confidence: 0.3, detail: "no declaration" }];
    }
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    const inProject = rel !== null && this.project.isProjectFile(rel);
    if (isAbstractOrInterfaceMember(decl)) {
      // Dispatch is resolved at query time through "overrides" edges, so this file's facts never depend on implementers.
      const target = this.declarationId(decl);
      return [{ ...target, confidence: 0.8, detail: `dispatch ${qualifiedDeclarationName(decl)}` }];
    }
    if (!inProject) return [this.externalTarget(decl)];
    const exact = this.exactProjectSymbol(rel, decl);
    const toId = exact ?? this.symbols.forFile(rel).ownerAt(decl.getStart(decl.getSourceFile()));
    if (!exact && toId === fromId) return [];
    return [{ toId, source: "type", confidence: exact ? 1 : 0.9, detail: exact ? "resolved" : "enclosing symbol of local function" }];
  }

  forFile(file: string): FileCalls {
    const sf = this.project.sourceFile(file);
    const checker = this.project.checker(file);
    const table = this.symbols.forFile(file);
    const calls: CallSite[] = [];
    const edges = new Map<string, EdgeFact>();
    const addEdge = (fromId: string, kind: EdgeKind, t: CallTarget, line: number): void => {
      const key = `${fromId}|${t.toId}|${kind}|${line}`;
      if (edges.has(key)) return;
      edges.set(key, {
        fromId,
        toId: t.toId,
        kind,
        provenance: { source: t.source, file, startLine: line, endLine: line, confidence: t.confidence, detail: t.detail },
      });
    };
    const calleeNames = new Set<ts.Node>();

    const visit = (node: ts.Node): void => {
      if (ts.isTypeNode(node) || ts.isImportDeclaration(node) || ts.isExportDeclaration(node) || ts.isInterfaceDeclaration(node) || ts.isTypeAliasDeclaration(node)) {
        return;
      }
      if (ts.isClassLike(node)) this.addOverrides(node, sf, checker, table, addEdge);
      if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
        if (node.expression.kind !== ts.SyntaxKind.ImportKeyword) {
          calleeNames.add(calleeNameNode(node.expression));
          const start = node.getStart(sf);
          const fromId = table.ownerAt(start);
          const kind = ts.isNewExpression(node) ? "instantiates" : "calls";
          const targets = sortBy(this.resolveTargets(node, checker, fromId), (t) => [t.toId]);
          const line = lineOf(sf, start);
          if (targets.length > 0) calls.push({ fromId, file, kind, node, line, targets });
          for (const t of targets) addEdge(fromId, kind, t, line);
        }
      } else if (ts.isIdentifier(node) && !calleeNames.has(node) && !isDeclarationName(node)) {
        this.addReference(node, sf, checker, table.ownerAt(node.getStart(sf)), addEdge);
      }
      ts.forEachChild(node, visit);
    };
    visit(sf);
    return {
      calls,
      edges: sortBy([...edges.values()], (e) => [e.fromId, e.toId, e.kind, e.provenance.startLine]),
    };
  }

  /** "overrides" edges from each method or property of a class to the member it implements or overrides in its direct base types. */
  private addOverrides(
    node: ts.ClassLikeDeclaration,
    sf: ts.SourceFile,
    checker: ts.TypeChecker,
    table: ReturnType<SymbolTable["forFile"]>,
    addEdge: (fromId: string, kind: EdgeKind, t: CallTarget, line: number) => void,
  ): void {
    const bases = (node.heritageClauses ?? []).flatMap((c) => c.types.map((t) => checker.getTypeAtLocation(t)));
    if (bases.length === 0) return;
    for (const member of node.members) {
      const name = memberName(member);
      if (!name || !(ts.isMethodDeclaration(member) || ts.isGetAccessor(member) || ts.isSetAccessor(member) || ts.isPropertyDeclaration(member) || isFunctionLikeValue(member))) continue;
      const fromId = table.atDeclaration(member.getStart(sf));
      if (!fromId) continue;
      for (const base of bases) {
        const decl = base.getProperty(name)?.declarations?.[0];
        if (!decl) continue;
        const target = this.declarationId(decl);
        addEdge(fromId, "overrides", { ...target, detail: `overrides ${qualifiedDeclarationName(decl)}` }, lineOf(sf, member.getStart(sf)));
      }
    }
  }

  private getterTarget(decl: ts.GetAccessorDeclaration, fromId: string): CallTarget | undefined {
    if (isAbstractOrInterfaceMember(decl)) return { ...this.declarationId(decl), confidence: 0.8, detail: `dispatch ${qualifiedDeclarationName(decl)}` };
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    if (rel === null || !this.project.isProjectFile(rel)) return undefined;
    const toId = this.exactProjectSymbol(rel, decl);
    return toId && toId !== fromId ? { toId, source: "type", confidence: 1, detail: "getter" } : undefined;
  }

  private addReference(
    node: ts.Identifier,
    sf: ts.SourceFile,
    checker: ts.TypeChecker,
    fromId: string,
    addEdge: (fromId: string, kind: EdgeKind, t: CallTarget, line: number) => void,
  ): void {
    const symbol = resolveAlias(checker, checker.getSymbolAtLocation(node));
    const valueDecl = symbol?.valueDeclaration;
    const decl = valueDecl && ts.isExportAssignment(valueDecl) ? wrappedDeclaration(valueDecl.expression, checker) : valueDecl;
    if (!decl) return;
    if (ts.isGetAccessor(decl) && !isAssignmentTarget(node)) {
      // reading an accessor property runs the getter: a call (overriding getters are reached through dispatch)
      const target = this.getterTarget(decl, fromId);
      if (target) addEdge(fromId, "calls", target, lineOf(sf, node.getStart(sf)));
      return;
    }
    const isFunction = isFunctionLikeValue(decl);
    if (!isFunction && !ts.isVariableDeclaration(decl)) return;
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    if (rel === null || !this.project.isProjectFile(rel)) return;
    const toId = this.exactProjectSymbol(rel, decl);
    if (!toId || toId === fromId) return;
    const kind: EdgeKind = isFunction ? "references" : "reads";
    addEdge(fromId, kind, { toId, source: "type", confidence: 1, detail: isFunction ? "value reference" : "variable read" }, lineOf(sf, node.getStart(sf)));
  }
}

/**
 * The declaration a default export wraps in higher-order calls: X in "export default observer(X)",
 * "withRouter(observer(X))" or "connect(map)(X)" (the first argument, innermost first); undefined otherwise.
 */
function wrappedDeclaration(expr: ts.Expression, checker: ts.TypeChecker): ts.Declaration | undefined {
  let e = expr;
  while (ts.isCallExpression(e) && e.arguments.length > 0) e = e.arguments[0]!;
  if (e === expr || !ts.isIdentifier(e)) return undefined;
  return resolveAlias(checker, checker.getSymbolAtLocation(e))?.valueDeclaration;
}

function isAssignmentTarget(node: ts.Identifier): boolean {
  const access = ts.isPropertyAccessExpression(node.parent) && node.parent.name === node ? node.parent : node;
  const p = access.parent;
  return ts.isBinaryExpression(p) && p.left === access && p.operatorToken.kind >= ts.SyntaxKind.FirstAssignment && p.operatorToken.kind <= ts.SyntaxKind.LastAssignment;
}

function isDeclarationName(node: ts.Identifier): boolean {
  const parent = node.parent;
  return (ts.isDeclarationStatement(parent) || ts.isVariableDeclaration(parent) || ts.isParameter(parent) ||
    ts.isPropertyAssignment(parent) || ts.isMethodDeclaration(parent) || ts.isPropertyDeclaration(parent) ||
    ts.isBindingElement(parent) || ts.isFunctionExpression(parent) || ts.isClassExpression(parent) ||
    ts.isImportSpecifier(parent) || ts.isImportClause(parent) || ts.isNamespaceImport(parent)) &&
    (parent as ts.NamedDeclaration).name === node;
}
