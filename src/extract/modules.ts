import { builtinModules } from "node:module";
import ts from "typescript";
import { DEPENDENCY_TYPES, moduleId, type DependencyType, type EdgeFact } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { ManifestIndex } from "./manifests.ts";
import type { Project } from "./program.ts";
import { lineOf } from "./symbols.ts";

const BUILTINS = new Set(builtinModules.filter((m) => !m.startsWith("_")));
const TS_LIB_FILE = /^lib(\.[\w-]+)*\.d\.ts$/;

/** Package of a bare specifier: "@scope/name/sub" -> "@scope/name", "fs/promises" -> "node:fs/promises". */
function packageOfSpecifier(spec: string): string {
  const bare = spec.startsWith("node:") ? spec.slice(5) : spec;
  if (BUILTINS.has(bare)) return `node:${bare}`;
  const parts = spec.split("/");
  return spec.startsWith("@") ? parts.slice(0, 2).join("/") : parts[0]!;
}

/**
 * Package that owns a declaration, from its file path the way DefinitelyTyped lays packages out:
 * node_modules/<pkg>/... or node_modules/@types/<pkg>/... (with @types/scope__name -> @scope/name).
 * Declarations inside an ambient \`declare module "x"\` belong to x. TypeScript lib files are "global".
 */
export function packageOfDeclaration(displayPath: string, decl: ts.Node | undefined): string {
  for (let n = decl; n; n = n.parent) {
    if (ts.isModuleDeclaration(n) && ts.isStringLiteral(n.name)) return packageOfSpecifier(n.name.text);
  }
  if (TS_LIB_FILE.test(displayPath)) return "global";
  const segs = displayPath.split("/");
  const nm = segs.lastIndexOf("node_modules");
  if (nm === -1) return displayPath;
  const first = segs[nm + 1];
  if (first === "@types") {
    const name = segs[nm + 2] ?? "";
    return name.includes("__") ? `@${name.replace("__", "/")}` : packageOfSpecifier(name);
  }
  if (first?.startsWith("@")) return `${first}/${segs[nm + 2] ?? ""}`;
  return first ?? displayPath;
}

/**
 * Package named by the bare import an expression's root identifier comes from ("@nestjs/common" for Get in
 * import { Get } from "@nestjs/common"), whether it resolves to node_modules or, through tsconfig paths, to
 * project source; undefined for local names and relative imports.
 */
export function importedPackage(expr: ts.Expression, checker: ts.TypeChecker): string | undefined {
  let root: ts.Expression = expr;
  while (ts.isPropertyAccessExpression(root) || ts.isCallExpression(root) || ts.isElementAccessExpression(root) || ts.isParenthesizedExpression(root) || ts.isNonNullExpression(root)) root = root.expression;
  if (!ts.isIdentifier(root)) return undefined;
  const decl = checker.getSymbolAtLocation(root)?.declarations?.[0];
  return decl && importOf(decl)?.pkg;
}

/** The argument of require("x"), or undefined. */
function requireSpecifier(expr: ts.Expression | undefined): ts.Expression | undefined {
  return expr && ts.isCallExpression(expr) && ts.isIdentifier(expr.expression) && expr.expression.text === "require" && expr.arguments.length === 1 ? expr.arguments[0] : undefined;
}

/**
 * Bare package a binding declaration imports, with the exported name it binds (undefined for a default or namespace
 * binding): ES imports, import = require, const x = require("x") and const { a } = require("x"); undefined otherwise.
 */
function importOf(decl: ts.Declaration): { pkg: string; name: string | undefined } | undefined {
  let spec: ts.Expression | undefined;
  let name: string | undefined;
  if (ts.isImportSpecifier(decl) || ts.isImportClause(decl) || ts.isNamespaceImport(decl)) {
    if (ts.isImportSpecifier(decl)) name = (decl.propertyName ?? decl.name).text;
    let n: ts.Node = decl;
    while (!ts.isImportDeclaration(n) && n.parent) n = n.parent;
    spec = ts.isImportDeclaration(n) ? n.moduleSpecifier : undefined;
  } else if (ts.isImportEqualsDeclaration(decl)) {
    spec = ts.isExternalModuleReference(decl.moduleReference) ? decl.moduleReference.expression : undefined;
  } else if (ts.isBindingElement(decl) && ts.isObjectBindingPattern(decl.parent) && ts.isVariableDeclaration(decl.parent.parent)) {
    const key = decl.propertyName ?? decl.name;
    if (!ts.isIdentifier(key)) return undefined;
    name = key.text;
    spec = requireSpecifier(decl.parent.parent.initializer);
  } else if (ts.isVariableDeclaration(decl)) {
    spec = requireSpecifier(decl.initializer);
  }
  return spec && ts.isStringLiteralLike(spec) && !spec.text.startsWith(".") && !spec.text.startsWith("/") ? { pkg: packageOfSpecifier(spec.text), name } : undefined;
}

const MAX_BINDING_HOPS = 8;

/**
 * The package and qualified name syntax alone gives an expression: the import its root binding comes from, followed
 * through local variables initialized from a call, `new` or member access. "app.post" with `const app = express()`
 * gives { pkg: "express", name: "express.post" }; "pool.query" with `const pool = new Pool()` and Pool from "pg" gives
 * { pkg: "pg", name: "Pool.query" }. Undefined for project code, parameters and relative imports.
 */
export function syntacticImport(expr: ts.Expression, checker: ts.TypeChecker, hops = 0): { pkg: string; name: string } | undefined {
  let x = expr;
  while (ts.isParenthesizedExpression(x) || ts.isNonNullExpression(x) || ts.isAsExpression(x) || ts.isSatisfiesExpression(x) || ts.isTypeAssertionExpression(x) || ts.isAwaitExpression(x)) x = x.expression;
  if (ts.isPropertyAccessExpression(x)) {
    const base = syntacticImport(x.expression, checker, hops);
    return base && { pkg: base.pkg, name: `${base.name}.${x.name.text}` };
  }
  // the value a call or construction returns comes from the same package: express() is an express application
  if (ts.isCallExpression(x) || ts.isNewExpression(x)) return syntacticImport(x.expression, checker, hops);
  if (!ts.isIdentifier(x) || hops > MAX_BINDING_HOPS) return undefined;
  const decl = checker.getSymbolAtLocation(x)?.declarations?.[0];
  if (!decl) return undefined;
  const imported = importOf(decl);
  if (imported) return { pkg: imported.pkg, name: imported.name ?? x.text };
  return ts.isVariableDeclaration(decl) && ts.isIdentifier(decl.name) && decl.initializer ? syntacticImport(decl.initializer, checker, hops + 1) : undefined;
}

function externalModuleId(pkg: string): string {
  return `ext:${pkg}#<module>`;
}

interface ModuleFacts {
  readonly file: string;
  /** Sorted imports edges from this module to project modules and ext:<pkg>#<module>. */
  readonly edges: readonly EdgeFact[];
  /** Sorted external package names this module imports. */
  readonly externals: readonly string[];
  /** Sorted project files this module imports. */
  readonly imports: readonly string[];
}

/**
 * How a specifier is used apart from its target: erased at compile time, loaded by import(), loaded by a configured
 * require-like function, or none of these (null).
 */
type ImportMode = "type-only" | "dynamic-import" | "exotic-require" | null;

interface Specifier {
  node: ts.StringLiteralLike;
  mode: ImportMode;
}

/** Value names an import clause binds (inline "type" specifiers excluded). */
function boundNames(clause: ts.ImportClause): ts.Identifier[] {
  const names: ts.Identifier[] = [];
  if (clause.name) names.push(clause.name);
  const b = clause.namedBindings;
  if (b && ts.isNamespaceImport(b)) names.push(b.name);
  if (b && ts.isNamedImports(b)) for (const e of b.elements) if (!e.isTypeOnly) names.push(e.name);
  return names;
}

/** For each import alias of a file that is used at all: whether some use is in a value position (one walk per file). */
function aliasUses(sf: ts.SourceFile, checker: ts.TypeChecker): Map<ts.Symbol, boolean> {
  const out = new Map<ts.Symbol, boolean>();
  const visit = (node: ts.Node): void => {
    if (ts.isImportDeclaration(node)) return;
    if (ts.isIdentifier(node)) {
      const sym = ts.isShorthandPropertyAssignment(node.parent) && node.parent.name === node ? checker.getShorthandAssignmentValueSymbol(node.parent) : checker.getSymbolAtLocation(node);
      if (sym && sym.flags & ts.SymbolFlags.Alias) out.set(sym, (out.get(sym) ?? false) || !ts.isPartOfTypeNode(node));
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return out;
}

function specifierNodes(sf: ts.SourceFile, checker: ts.TypeChecker, exoticRequires: ReadonlySet<string>): Specifier[] {
  const out: Specifier[] = [];
  let uses: Map<ts.Symbol, boolean> | undefined;
  // type-only: every bound name is used, and only in type positions (an unused name may be a value kept for its side effects)
  const onlyTypeUses = (clause: ts.ImportClause): boolean => {
    uses ??= aliasUses(sf, checker);
    return boundNames(clause).every((n) => {
      const sym = checker.getSymbolAtLocation(n);
      return sym !== undefined && uses!.get(sym) === false;
    });
  };
  const visit = (node: ts.Node): void => {
    if (ts.isImportDeclaration(node) && ts.isStringLiteralLike(node.moduleSpecifier)) {
      const c = node.importClause;
      out.push({ node: node.moduleSpecifier, mode: c && (c.isTypeOnly || onlyTypeUses(c)) ? "type-only" : null });
    } else if (ts.isExportDeclaration(node) && node.moduleSpecifier && ts.isStringLiteralLike(node.moduleSpecifier)) {
      const c = node.exportClause;
      const typeOnly = node.isTypeOnly || (c !== undefined && ts.isNamedExports(c) && c.elements.length > 0 && c.elements.every((e) => e.isTypeOnly));
      out.push({ node: node.moduleSpecifier, mode: typeOnly ? "type-only" : null });
    } else if (
      ts.isImportEqualsDeclaration(node) &&
      ts.isExternalModuleReference(node.moduleReference) &&
      ts.isStringLiteralLike(node.moduleReference.expression)
    ) {
      out.push({ node: node.moduleReference.expression, mode: node.isTypeOnly ? "type-only" : null });
    } else if (ts.isCallExpression(node) && node.arguments.length === 1) {
      const arg = node.arguments[0]!;
      const isImport = node.expression.kind === ts.SyntaxKind.ImportKeyword;
      const isRequire = ts.isIdentifier(node.expression) && node.expression.text === "require";
      const isExotic = !isImport && !isRequire && exoticRequires.size > 0 && exoticRequires.has(node.expression.getText(sf));
      if ((isImport || isRequire || isExotic) && ts.isStringLiteralLike(arg)) out.push({ node: arg, mode: isImport ? "dynamic-import" : isExotic ? "exotic-require" : null });
    } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) && ts.isStringLiteral(node.argument.literal)) {
      out.push({ node: node.argument.literal, mode: "type-only" });
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return out;
}

const isRelative = (specifier: string) => specifier.startsWith(".") || specifier.startsWith("/");

/** Sorts dependency types into DEPENDENCY_TYPES order. */
function orderTypes(types: Iterable<DependencyType>): DependencyType[] {
  const set = new Set(types);
  return DEPENDENCY_TYPES.filter((t) => set.has(t));
}

type ResolvedImport =
  | { kind: "project"; file: string }
  | { kind: "external"; pkg: string; resolvedFile: string | undefined }
  | { kind: "unresolved" }
  /** A relative import of a non-source project file such as JSON or a .d.ts. */
  | { kind: "other" };

export class ModuleResolver {
  private readonly caches = new Map<ts.CompilerOptions, ts.ModuleResolutionCache>();

  private readonly exoticRequires: ReadonlySet<string>;

  /** exoticRequires: callee texts (want, window.require) whose string argument is imported, as exotic-require. */
  constructor(
    private readonly project: Project,
    private readonly manifests: ManifestIndex,
    exoticRequires: readonly string[],
  ) {
    this.exoticRequires = new Set(exoticRequires);
  }

  private cache(options: ts.CompilerOptions): ts.ModuleResolutionCache {
    let cache = this.caches.get(options);
    if (!cache) {
      cache = ts.createModuleResolutionCache(this.project.root, (f) => f, options);
      this.caches.set(options, cache);
    }
    return cache;
  }

  /** The one resolution path for both import edges and the Merkle dependency graph. */
  resolve(file: string, specifier: string, mode: ts.ResolutionMode): ResolvedImport {
    const project = this.project;
    const options = project.options(file);
    const containing = project.absPath(file);
    const resolved = ts.resolveModuleName(specifier, containing, options, ts.sys, this.cache(options), undefined, mode).resolvedModule;
    const rel = resolved ? project.relPath(resolved.resolvedFileName) : null;
    if (resolved && !resolved.isExternalLibraryImport && rel !== null && project.isProjectFile(rel)) return { kind: "project", file: rel };
    if (isRelative(specifier)) return resolved ? { kind: "other" } : { kind: "unresolved" };
    return {
      kind: "external",
      pkg: packageOfSpecifier(specifier),
      resolvedFile: resolved ? project.displayPath(resolved.resolvedFileName) : undefined,
    };
  }

  /** Project files a file imports, from a cheap pre-parse of its text (no program needed). */
  importedFiles(file: string, text: string): string[] {
    const info = ts.preProcessFile(text, true, true);
    const out = new Set<string>();
    for (const ref of info.importedFiles) {
      const r = this.resolve(file, ref.fileName, ref.resolutionMode);
      if (r.kind === "project") out.add(r.file);
    }
    return [...out].sort();
  }

  forFile(file: string): ModuleFacts {
    const sf = this.project.sourceFile(file);
    const options = this.project.options(file);
    const from = moduleId(file);
    const edges = new Map<string, { edge: EdgeFact; base: DependencyType[]; modes: ImportMode[] }>();
    const externals = new Set<string>();
    const imports = new Set<string>();
    for (const { node: spec, mode } of specifierNodes(sf, this.project.checker(file), this.exoticRequires)) {
      const r = this.resolve(file, spec.text, ts.getModeForUsageLocation(sf, spec, options));
      let toId: string;
      let detail: string;
      let confidence = 1;
      let base: DependencyType[];
      if (r.kind === "other") continue;
      if (r.kind === "project") {
        toId = moduleId(r.file);
        detail = spec.text;
        imports.add(r.file);
        // a bare specifier reaching a project file went through tsconfig paths or package.json imports (#subpath)
        base = isRelative(spec.text) ? ["local"] : ["local", "aliased"];
      } else if (r.kind === "unresolved") {
        toId = `unresolved:${spec.text}`;
        detail = `unresolved ${spec.text}`;
        confidence = 0.5;
        base = ["unknown"];
      } else {
        externals.add(r.pkg);
        toId = externalModuleId(r.pkg);
        detail = r.resolvedFile ? `${spec.text} -> ${r.resolvedFile}` : `${spec.text} (unresolved)`;
        if (!r.resolvedFile) confidence = 0.5;
        base = this.manifests.packageTypes(file, r.pkg);
      }
      const line = lineOf(sf, spec.getStart(sf));
      const key = `${toId}|${line}`;
      const seen = edges.get(key);
      if (seen) seen.modes.push(mode);
      else {
        const edge: EdgeFact = { fromId: from, toId, kind: "imports", provenance: { source: "ast", file, startLine: line, endLine: line, confidence, detail } };
        edges.set(key, { edge, base, modes: [mode] });
      }
    }
    // a mode holds for an edge only when every specifier behind it has it (one value import on the line wins)
    const typed = [...edges.values()].map(({ edge, base, modes }) => {
      const mode = modes.every((m) => m === modes[0]) ? modes[0] : null;
      return { ...edge, dependencyTypes: orderTypes(mode ? [...base, mode] : base) };
    });
    return {
      file,
      edges: sortBy(typed, (e) => [e.toId, e.provenance.startLine]),
      externals: [...externals].sort(),
      imports: [...imports].sort(),
    };
  }
}
