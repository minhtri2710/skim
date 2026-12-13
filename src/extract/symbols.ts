import ts from "typescript";
import { MODULE_NAME, moduleId, sha256, symbolId, type Range, type SymbolFact, type SymbolKind } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { Project } from "./program.ts";

/** Long types are cut short (...): printing a large structural or ORM type in full can make the checker expand it deeply. */
const SIGNATURE_FLAGS = ts.TypeFormatFlags.WriteArrowStyleSignature;
const HTTP_METHODS = new Set(["get", "post", "put", "patch", "delete", "all", "head", "options"]);
const CONSUMER_CALLBACK_PROPS = new Set(["eachMessage", "eachBatch", "handleMessage", "handleMessageBatch"]);
const CONSUMER_REGISTRATION_METHODS = new Set(["consume", "process"]);

interface FileSymbols {
  readonly file: string;
  /** Sorted by range, then id. The module symbol comes first. */
  readonly symbols: readonly SymbolFact[];
  /** Id of the symbol whose declaration node starts exactly at this offset. */
  atDeclaration(start: number): string | undefined;
  /** Id of the innermost symbol containing the offset; the module symbol when no other does. */
  ownerAt(offset: number): string;
}

export function rangeOf(sf: ts.SourceFile, start: number, end: number): Range {
  const s = sf.getLineAndCharacterOfPosition(start);
  const e = sf.getLineAndCharacterOfPosition(end);
  return { startLine: s.line + 1, startCol: s.character + 1, endLine: e.line + 1, endCol: e.character + 1 };
}

export function lineOf(sf: ts.SourceFile, offset: number): number {
  return sf.getLineAndCharacterOfPosition(offset).line + 1;
}

function propertyNameText(name: ts.PropertyName | ts.BindingName | undefined): string | undefined {
  if (!name) return undefined;
  if (ts.isIdentifier(name) || ts.isPrivateIdentifier(name) || ts.isStringLiteralLike(name) || ts.isNumericLiteral(name)) {
    return name.text;
  }
  return undefined;
}

function calleeName(expr: ts.Expression): string | undefined {
  if (ts.isPropertyAccessExpression(expr)) return expr.name.text;
  if (ts.isIdentifier(expr)) return expr.text;
  return undefined;
}

/**
 * Role of an anonymous function passed to a route registration (router.post("/x", fn)) or a
 * queue consumer registration (consumer.run({ eachMessage: fn }), channel.consume(q, fn),
 * queue.process(fn), new Worker("q", fn), emitter.on("message", fn)). Only these anonymous
 * functions become symbols; other anonymous functions belong to their enclosing symbol.
 */
function anonymousCallbackRole(fn: ts.ArrowFunction | ts.FunctionExpression): "route-handler" | "consumer" | null {
  const parent = fn.parent;
  if ((ts.isCallExpression(parent) || ts.isNewExpression(parent)) && parent.arguments?.includes(fn)) {
    const name = calleeName(parent.expression);
    const first = parent.arguments[0];
    const firstIsString = first !== undefined && ts.isStringLiteralLike(first);
    if (ts.isCallExpression(parent) && ts.isPropertyAccessExpression(parent.expression)) {
      if (name && HTTP_METHODS.has(name) && firstIsString) return "route-handler";
      if (name && CONSUMER_REGISTRATION_METHODS.has(name)) return "consumer";
      if (name === "on" && firstIsString && (first as ts.StringLiteralLike).text === "message") return "consumer";
    }
    if (ts.isNewExpression(parent) && name === "Worker" && firstIsString) return "consumer";
    return null;
  }
  if (ts.isPropertyAssignment(parent) && parent.initializer === fn) {
    const prop = propertyNameText(parent.name);
    if (prop && CONSUMER_CALLBACK_PROPS.has(prop) && ts.isObjectLiteralExpression(parent.parent)) {
      const call = parent.parent.parent;
      if (ts.isCallExpression(call) && call.arguments.includes(parent.parent)) return "consumer";
    }
  }
  return null;
}

/** Decorator names of a class or member as written: "Get" for @Get("/x"), "ns.Dec" for @ns.Dec. */
function decoratorNames(node: ts.Node): string[] {
  const target = ts.isVariableDeclaration(node) && node.initializer && ts.isClassExpression(node.initializer) ? node.initializer : node;
  if (!ts.canHaveDecorators(target)) return [];
  return (ts.getDecorators(target) ?? []).map((d) => (ts.isCallExpression(d.expression) ? d.expression.expression : d.expression).getText().replace(/\s+/g, ""));
}

function hasModifier(node: ts.Node, kind: ts.SyntaxKind): boolean {
  return ts.canHaveModifiers(node) && (ts.getModifiers(node)?.some((m) => m.kind === kind) ?? false);
}

function isFunctionInitializer(node: ts.Node | undefined): node is ts.ArrowFunction | ts.FunctionExpression {
  return node !== undefined && (ts.isArrowFunction(node) || ts.isFunctionExpression(node));
}

interface Collected {
  fact: SymbolFact;
  start: number;
  end: number;
}

class FileSymbolCollector {
  private readonly out: Collected[] = [];
  private readonly used = new Set<string>();
  private readonly exports = new Set<ts.Symbol>();

  constructor(
    private readonly project: Project,
    private readonly file: string,
    private readonly sf: ts.SourceFile,
    private readonly checker: ts.TypeChecker,
  ) {
    const moduleSymbol = checker.getSymbolAtLocation(sf);
    if (moduleSymbol) {
      for (const e of checker.getExportsOfModule(moduleSymbol)) {
        this.exports.add(e);
        if (e.flags & ts.SymbolFlags.Alias) this.exports.add(checker.getAliasedSymbol(e));
      }
    }
  }

  collect(): Collected[] {
    this.out.push({
      fact: {
        id: moduleId(this.file),
        kind: "module",
        name: MODULE_NAME,
        file: this.file,
        range: rangeOf(this.sf, 0, this.sf.end),
        exported: false,
        signature: "",
        bodyHash: "",
        decorators: [],
      },
      start: 0,
      end: this.sf.end,
    });
    this.used.add(MODULE_NAME);
    this.sf.statements.forEach((s) => this.visit(s, []));
    return this.out;
  }

  private isExported(name: ts.Node | undefined): boolean {
    if (!name) return false;
    const s = this.checker.getSymbolAtLocation(name);
    if (!s) return false;
    return this.exports.has(s) || this.exports.has(this.checker.getExportSymbolOfSymbol(s));
  }

  private signature(kind: SymbolKind, node: ts.Node, nameNode: ts.Node | undefined): string {
    const c = this.checker;
    let text: string;
    if (kind === "interface" || kind === "type" || kind === "enum") {
      text = declarationText(this.sf, node);
    } else if (kind === "class") {
      const sym = nameNode ? c.getSymbolAtLocation(nameNode) : undefined;
      const type = sym ? c.getTypeOfSymbolAtLocation(sym, node) : c.getTypeAtLocation(node);
      text = type
        .getConstructSignatures()
        .map((s) => c.signatureToString(s, node, SIGNATURE_FLAGS, ts.SignatureKind.Construct))
        .join("; ");
    } else if (kind === "variable" || kind === "field") {
      text = c.typeToString(c.getTypeAtLocation(nameNode ?? node), node, SIGNATURE_FLAGS);
    } else {
      const fn = ts.isVariableDeclaration(node) || ts.isPropertyAssignment(node) || ts.isPropertyDeclaration(node)
        ? node.initializer
        : node;
      const sym = nameNode ? c.getSymbolAtLocation(nameNode) : undefined;
      const overloaded = (sym?.declarations?.length ?? 0) > 1 && ts.isFunctionDeclaration(node);
      const sigs = overloaded
        ? c.getTypeOfSymbolAtLocation(sym!, node).getCallSignatures()
        : fn && ts.isFunctionLike(fn)
          ? [c.getSignatureFromDeclaration(fn)].filter((s): s is ts.Signature => s !== undefined)
          : [];
      text = sigs.map((s) => c.signatureToString(s, node, SIGNATURE_FLAGS)).join("; ");
    }
    return text.split(this.project.root + "/").join(this.project.prefix);
  }

  private add(
    prefix: readonly string[],
    name: string,
    kind: SymbolKind,
    node: ts.Node,
    nameNode: ts.Node | undefined,
    exported: boolean,
  ): string[] {
    let qualified = [...prefix, name].join(".");
    const start = node.getStart(this.sf);
    if (this.used.has(qualified)) qualified = `${qualified}@${lineOf(this.sf, start)}`;
    this.used.add(qualified);
    this.out.push({
      fact: {
        id: symbolId(this.file, qualified),
        kind,
        name,
        file: this.file,
        range: rangeOf(this.sf, start, node.end),
        exported,
        signature: this.signature(kind, node, nameNode),
        bodyHash: "",
        decorators: decoratorNames(node),
      },
      start,
      end: node.end,
    });
    return [...prefix, qualified.slice(prefix.length === 0 ? 0 : prefix.join(".").length + 1)];
  }

  private visitChildren(node: ts.Node, prefix: readonly string[]): void {
    ts.forEachChild(node, (child) => this.visit(child, prefix));
  }

  private visitClass(node: ts.ClassLikeDeclaration, name: string, prefix: readonly string[], declNode: ts.Node, exported: boolean): void {
    const nameNode = node.name ?? (ts.isVariableDeclaration(declNode) ? declNode.name : undefined);
    const inner = this.add(prefix, name, "class", declNode, nameNode, exported);
    for (const member of node.members) {
      const memberName = propertyNameText(member.name);
      const memberExported = exported && !hasModifier(member, ts.SyntaxKind.PrivateKeyword) && !(member.name && ts.isPrivateIdentifier(member.name));
      if ((ts.isMethodDeclaration(member) || ts.isGetAccessor(member) || ts.isSetAccessor(member)) && member.body && memberName) {
        this.visitChildren(member.body, this.add(inner, memberName, "method", member, member.name, memberExported));
      } else if (ts.isMethodDeclaration(member) && hasModifier(member, ts.SyntaxKind.AbstractKeyword) && memberName && !this.used.has([...inner, memberName].join("."))) {
        // an abstract method: the target of calls through the base type (an overload signature without body is not)
        this.add(inner, memberName, "method", member, member.name, memberExported);
      } else if (ts.isPropertyDeclaration(member) && isFunctionInitializer(member.initializer) && memberName) {
        const kind = ts.isArrowFunction(member.initializer) ? "arrow" : "method";
        this.visitChildren(member.initializer, this.add(inner, memberName, kind, member, member.name, memberExported));
      } else if (ts.isPropertyDeclaration(member) && memberName && !hasModifier(member, ts.SyntaxKind.DeclareKeyword)) {
        const field = this.add(inner, memberName, "field", member, member.name, memberExported);
        if (member.initializer) this.visit(member.initializer, field);
      } else {
        this.visitChildren(member, inner);
      }
    }
  }

  private visitObjectLiteral(node: ts.ObjectLiteralExpression, prefix: readonly string[], exported: boolean): void {
    for (const prop of node.properties) {
      const name = propertyNameText(prop.name);
      if (ts.isMethodDeclaration(prop) && prop.body && name) {
        this.visitChildren(prop.body, this.add(prefix, name, "method", prop, prop.name, exported));
      } else if (ts.isPropertyAssignment(prop) && name && isFunctionInitializer(prop.initializer)) {
        const kind = ts.isArrowFunction(prop.initializer) ? "arrow" : "method";
        this.visitChildren(prop.initializer, this.add(prefix, name, kind, prop, prop.name, exported));
      } else if (ts.isPropertyAssignment(prop) && name && ts.isObjectLiteralExpression(prop.initializer)) {
        this.visitObjectLiteral(prop.initializer, [...prefix, name], exported);
      } else {
        this.visitChildren(prop, prefix);
      }
    }
  }

  private visit(node: ts.Node, prefix: readonly string[]): void {
    const topLevel = prefix.length === 0;
    if (ts.isFunctionDeclaration(node)) {
      if (!node.body) return;
      const isDefault = hasModifier(node, ts.SyntaxKind.DefaultKeyword);
      const name = node.name?.text ?? (isDefault ? "default" : undefined);
      if (name === undefined) return this.visitChildren(node.body, prefix);
      const exported = isDefault || this.isExported(node.name);
      return this.visitChildren(node.body, this.add(prefix, name, "function", node, node.name, exported));
    }
    if (ts.isClassDeclaration(node)) {
      const isDefault = hasModifier(node, ts.SyntaxKind.DefaultKeyword);
      const name = node.name?.text ?? (isDefault ? "default" : undefined);
      if (name === undefined) return this.visitChildren(node, prefix);
      return this.visitClass(node, name, prefix, node, isDefault || this.isExported(node.name));
    }
    if (ts.isInterfaceDeclaration(node) || ts.isTypeAliasDeclaration(node) || ts.isEnumDeclaration(node)) {
      const kind = ts.isInterfaceDeclaration(node) ? "interface" : ts.isTypeAliasDeclaration(node) ? "type" : "enum";
      const exported = hasModifier(node, ts.SyntaxKind.DefaultKeyword) || this.isExported(node.name);
      const inner = this.add(prefix, node.name.text, kind, node, node.name, exported);
      if (ts.isEnumDeclaration(node)) {
        for (const m of node.members) {
          const name = propertyNameText(m.name);
          if (name !== undefined) this.add(inner, name, "field", m, m.name, exported);
        }
      }
      // interface members are what calls through the interface type target (dispatched via overrides edges);
      // an overloaded member is one symbol, at its first signature
      if (ts.isInterfaceDeclaration(node)) {
        const seen = new Set<string>();
        for (const m of node.members) {
          const name = propertyNameText(m.name);
          if (name === undefined || seen.has(name)) continue;
          seen.add(name);
          if (ts.isMethodSignature(m)) this.add(inner, name, "method", m, m.name, exported);
          else if (ts.isPropertySignature(m)) this.add(inner, name, "field", m, m.name, exported);
        }
      }
      return;
    }
    if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name)) {
      const name = node.name.text;
      const init = node.initializer;
      const exported = topLevel && this.isExported(node.name);
      if (isFunctionInitializer(init)) {
        const kind = ts.isArrowFunction(init) ? "arrow" : "function";
        return this.visitChildren(init, this.add(prefix, name, kind, node, node.name, exported));
      }
      if (init && ts.isClassExpression(init)) return this.visitClass(init, name, prefix, node, exported);
      if (init && ts.isObjectLiteralExpression(init)) {
        const inner = topLevel ? this.add(prefix, name, "variable", node, node.name, exported) : [...prefix, name];
        return this.visitObjectLiteral(init, inner, exported);
      }
      if (topLevel) {
        const inner = this.add(prefix, name, "variable", node, node.name, exported);
        if (init) this.visit(init, inner);
        return;
      }
      return this.visitChildren(node, prefix);
    }
    if (ts.isExportAssignment(node) && isFunctionInitializer(node.expression)) {
      const kind = ts.isArrowFunction(node.expression) ? "arrow" : "function";
      return this.visitChildren(node.expression, this.add(prefix, "default", kind, node.expression, undefined, true));
    }
    if (isFunctionInitializer(node)) {
      const role = anonymousCallbackRole(node);
      if (role) {
        const name = `callback@${lineOf(this.sf, node.getStart(this.sf))}`;
        return this.visitChildren(node, this.add(prefix, name, role, node, undefined, false));
      }
    }
    this.visitChildren(node, prefix);
  }
}

/**
 * Code tokens in [start, end), skipping comments and whitespace. Nested symbols are replaced by their kind, so a
 * parent's hash does not change when a child changes or moves (anonymous callback ids carry their line).
 */
function tokenText(sf: ts.SourceFile, start: number, end: number, nested: readonly Collected[]): string {
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, true, sf.languageVariant, sf.text, undefined, start, end - start);
  const out: string[] = [];
  let i = 0;
  for (let kind = scanner.scan(); kind !== ts.SyntaxKind.EndOfFileToken; kind = scanner.scan()) {
    const pos = scanner.getTokenStart();
    while (i < nested.length && nested[i]!.end <= pos) i++;
    const inner = nested[i];
    if (inner && inner.start <= pos) {
      if (out[out.length - 1] !== inner.fact.kind) out.push(inner.fact.kind);
      continue;
    }
    out.push(scanner.getTokenText());
  }
  return out.join(" ");
}

const SIGNATURE_LIMIT = 300;
const MODIFIER_TOKENS = new Set(["export", "default", "declare"]);

/**
 * The contract of an interface, type alias or enum: its tokens without comments and export modifiers. Past the
 * limit the text is cut and a hash of the whole stands for the rest, so any change still changes the signature.
 */
function declarationText(sf: ts.SourceFile, node: ts.Node): string {
  const start = node.getStart(sf);
  const scanner = ts.createScanner(ts.ScriptTarget.Latest, true, sf.languageVariant, sf.text, undefined, start, node.end - start);
  const out: string[] = [];
  for (let kind = scanner.scan(); kind !== ts.SyntaxKind.EndOfFileToken; kind = scanner.scan()) {
    const t = scanner.getTokenText();
    if (out.length === 0 && MODIFIER_TOKENS.has(t)) continue;
    out.push(t);
  }
  const text = out.join(" ");
  return text.length <= SIGNATURE_LIMIT ? text : `${text.slice(0, SIGNATURE_LIMIT)} ... #${sha256(text).slice(0, 12)}`;
}

/** Fills bodyHash: each symbol hashes its own tokens with its direct children replaced by placeholders. */
function hashBodies(sf: ts.SourceFile, sorted: readonly Collected[]): void {
  for (const c of sorted) {
    const inside = sorted.filter((o) => o !== c && o.start >= c.start && o.end <= c.end);
    const direct = inside.filter((o) => !inside.some((p) => p !== o && p.start <= o.start && o.end <= p.end));
    c.fact.bodyHash = sha256(tokenText(sf, c.start, c.end, direct));
  }
}

/** Per-file symbol extraction, cached for the lifetime of a Project. */
export class SymbolTable {
  private readonly cache = new Map<string, FileSymbols>();

  constructor(readonly project: Project) {}

  forFile(file: string): FileSymbols {
    const cached = this.cache.get(file);
    if (cached) return cached;
    const sf = this.project.sourceFile(file);
    const collected = new FileSymbolCollector(this.project, file, sf, this.project.checker(file)).collect();
    const byStart = new Map<number, string>();
    for (const c of collected) if (c.fact.kind !== "module") byStart.set(c.start, c.fact.id);
    const sorted = sortBy(collected, (c) => [c.start, -c.end, c.fact.id]);
    hashBodies(sf, sorted);
    const result: FileSymbols = {
      file,
      symbols: sorted.map((c) => c.fact),
      atDeclaration: (start) => byStart.get(start),
      ownerAt(offset) {
        let best = sorted[0]!;
        for (const c of sorted) {
          if (c.start > offset) break;
          if (offset < c.end && c.end - c.start <= best.end - best.start) best = c;
        }
        return best.fact.id;
      },
    };
    this.cache.set(file, result);
    return result;
  }
}
