import ts from "typescript";
import { DYNAMIC_MEMBER_ACCESS, type RefFact, type RefKind } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { Project } from "./program.ts";
import { rangeOf, type SymbolTable } from "./symbols.ts";

function resolveAlias(checker: ts.TypeChecker, symbol: ts.Symbol | undefined): ts.Symbol | undefined {
  return symbol && symbol.flags & ts.SymbolFlags.Alias ? checker.getAliasedSymbol(symbol) : symbol;
}

/** The node a symbol fact is anchored on for a declaration (see symbols.ts). */
function anchorOf(decl: ts.Node): ts.Node {
  if ((ts.isArrowFunction(decl) || ts.isFunctionExpression(decl) || ts.isClassExpression(decl)) &&
    (ts.isVariableDeclaration(decl.parent) || ts.isPropertyAssignment(decl.parent) || ts.isPropertyDeclaration(decl.parent))) {
    return decl.parent;
  }
  if (ts.isConstructorDeclaration(decl)) return anchorOf(decl.parent);
  return decl;
}

const IMPORT_NAMES = (n: ts.Node) => ts.isImportSpecifier(n) || ts.isExportSpecifier(n) || ts.isImportClause(n);

/** True for the name of the declaration itself (not an occurrence that uses it); import and export names are uses. */
function declaresName(id: ts.Identifier | ts.PrivateIdentifier): boolean {
  const p = id.parent;
  if (IMPORT_NAMES(p) || ts.isNamespaceImport(p)) return false;
  return ts.isDeclarationStatement(p) || ts.isVariableDeclaration(p) || ts.isParameter(p) || ts.isPropertyAssignment(p) ||
    ts.isMethodDeclaration(p) || ts.isPropertyDeclaration(p) || ts.isBindingElement(p) || ts.isFunctionExpression(p) ||
    ts.isClassExpression(p) || ts.isMethodSignature(p) || ts.isPropertySignature(p) || ts.isGetAccessor(p) || ts.isSetAccessor(p) ||
    ts.isEnumMember(p) || ts.isTypeParameterDeclaration(p)
    ? (p as ts.NamedDeclaration).name === id
    : false;
}

function isAssignmentTarget(n: ts.Node): boolean {
  let child = n;
  for (let p = n.parent; p; child = p, p = p.parent) {
    if (ts.isPropertyAccessExpression(p) && p.name === child) continue;
    if (ts.isParenthesizedExpression(p) || ts.isNonNullExpression(p)) continue;
    if (ts.isBinaryExpression(p)) return p.left === child && p.operatorToken.kind >= ts.SyntaxKind.FirstAssignment && p.operatorToken.kind <= ts.SyntaxKind.LastAssignment;
    if (ts.isPrefixUnaryExpression(p) || ts.isPostfixUnaryExpression(p)) return p.operator === ts.SyntaxKind.PlusPlusToken || p.operator === ts.SyntaxKind.MinusMinusToken;
    return false;
  }
  return false;
}

function kindOf(id: ts.Identifier | ts.PrivateIdentifier): RefKind {
  for (let n: ts.Node = id; n.parent; n = n.parent) {
    const p = n.parent;
    if (IMPORT_NAMES(n) || ts.isImportDeclaration(p) || ts.isExportDeclaration(p) || ts.isImportEqualsDeclaration(p)) return "import";
    if (ts.isTypeNode(n) && !ts.isExpressionWithTypeArguments(n)) return "type";
    if (ts.isHeritageClause(p)) return ts.isClassLike(p.parent) && p.token === ts.SyntaxKind.ExtendsKeyword ? "read" : "type";
    if (ts.isExpression(n) && !ts.isIdentifier(n) && !ts.isPropertyAccessExpression(n)) break;
    if (ts.isStatement(p) || ts.isSourceFile(p)) break;
  }
  const callee = ts.isPropertyAccessExpression(id.parent) && id.parent.name === id ? id.parent : id;
  const p = callee.parent;
  if ((ts.isCallExpression(p) || ts.isNewExpression(p) || ts.isDecorator(p)) && p.expression === callee) return "call";
  if (ts.isTaggedTemplateExpression(p) && p.tag === callee) return "call";
  return isAssignmentTarget(id) ? "write" : "read";
}

/**
 * Every identifier of a TS/JS file the checker binds to a project symbol: calls, reads, writes, type positions
 * and import or export clauses, with the identifier's exact range.
 */
export class RefExtractor {
  constructor(
    private readonly project: Project,
    private readonly symbols: SymbolTable,
  ) {}

  private target(decl: ts.Node): string | undefined {
    const rel = this.project.relPath(decl.getSourceFile().fileName);
    if (rel === null || !this.project.isProjectFile(rel)) return undefined;
    const anchor = anchorOf(decl);
    return this.symbols.forFile(rel).atDeclaration(anchor.getStart(anchor.getSourceFile()));
  }

  forFile(file: string): RefFact[] {
    const sf = this.project.sourceFile(file);
    const checker = this.project.checker(file);
    const table = this.symbols.forFile(file);
    const out = new Map<string, RefFact>();
    const add = (at: ts.Node, toId: string, kind: RefKind, detail: string): void => {
      const start = at.getStart(sf);
      const range = rangeOf(sf, start, at.end);
      const key = `${range.startLine}:${range.startCol}:${toId}`;
      if (!out.has(key)) {
        out.set(key, { fromId: table.ownerAt(start), toId, kind, range, provenance: { source: "type", file, startLine: range.startLine, endLine: range.endLine, confidence: 1, detail } });
      }
    };
    const declOf = (symbol: ts.Symbol | undefined) => symbol?.valueDeclaration ?? symbol?.declarations?.[0];
    const visit = (node: ts.Node): void => {
      // obj["name"] names a member like obj.name; obj[key] may read any member of a project class or enum
      if (ts.isElementAccessExpression(node)) {
        const arg = node.argumentExpression;
        if (ts.isStringLiteralLike(arg) || ts.isNumericLiteral(arg)) {
          const decl = declOf(resolveAlias(checker, checker.getSymbolAtLocation(arg)));
          const toId = decl ? this.target(decl) : undefined;
          if (toId) add(arg, toId, isAssignmentTarget(node) ? "write" : "read", "checker");
        } else {
          let receiver: ts.Expression = node.expression;
          while (ts.isParenthesizedExpression(receiver) || ts.isAsExpression(receiver) || ts.isTypeAssertionExpression(receiver) || ts.isNonNullExpression(receiver) || ts.isSatisfiesExpression(receiver)) receiver = receiver.expression;
          const decl = declOf(checker.getApparentType(checker.getTypeAtLocation(receiver)).getSymbol());
          const toId = decl && (ts.isClassLike(decl) || ts.isEnumDeclaration(decl)) ? this.target(decl) : undefined;
          if (toId) add(arg, toId, "read", DYNAMIC_MEMBER_ACCESS);
        }
      }
      // const { name } = obj names the member name of obj's type
      if (ts.isBindingElement(node) && ts.isObjectBindingPattern(node.parent)) {
        const prop = node.propertyName ?? node.name;
        if (ts.isIdentifier(prop) || ts.isStringLiteralLike(prop)) {
          const decl = declOf(checker.getTypeAtLocation(node.parent).getProperty(prop.text));
          const toId = decl ? this.target(decl) : undefined;
          if (toId) add(prop, toId, "read", "checker");
        }
      }
      if ((ts.isIdentifier(node) || ts.isPrivateIdentifier(node)) && !declaresName(node)) {
        const located = ts.isShorthandPropertyAssignment(node.parent) && ts.isIdentifier(node) && node.parent.name === node
          ? checker.getShorthandAssignmentValueSymbol(node.parent)
          : checker.getSymbolAtLocation(node);
        const symbol = resolveAlias(checker, located);
        const decl = symbol?.valueDeclaration ?? symbol?.declarations?.[0];
        const toId = decl ? this.target(decl) : undefined;
        if (toId) {
          const start = node.getStart(sf);
          const range = rangeOf(sf, start, node.end);
          const key = `${range.startLine}:${range.startCol}:${toId}`;
          if (!out.has(key)) {
            const kind = kindOf(node);
            // an enum used as a value other than E.member (Object.values(E), z.nativeEnum(E)) may read every member
            const p = node.parent;
            const whole = ts.isEnumDeclaration(decl!) && kind === "read" && !((ts.isPropertyAccessExpression(p) || ts.isElementAccessExpression(p)) && p.expression === node);
            out.set(key, {
              fromId: table.ownerAt(start),
              toId,
              kind,
              range,
              provenance: { source: "type", file, startLine: range.startLine, endLine: range.endLine, confidence: 1, detail: whole ? DYNAMIC_MEMBER_ACCESS : "checker" },
            });
          }
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(sf);
    return sortBy([...out.values()], (r) => [r.range.startLine, r.range.startCol, r.toId]);
  }
}
