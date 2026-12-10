import { builtinModules } from "node:module";
import ts from "typescript";
import { moduleId, type EdgeFact } from "../model.ts";
import { sortBy } from "../sort.ts";
import type { Project } from "./program.ts";
import { lineOf } from "./symbols.ts";

const BUILTINS = new Set(builtinModules.filter((m) => !m.startsWith("_")));
const TS_LIB_FILE = /^lib(\.[\w-]+)*\.d\.ts$/;

/** Package of a bare specifier: "@scope/name/sub" -> "@scope/name", "fs/promises" -> "node:fs/promises". */
export function packageOfSpecifier(spec: string): string {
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
  if (!decl || !(ts.isImportSpecifier(decl) || ts.isImportClause(decl) || ts.isNamespaceImport(decl) || ts.isImportEqualsDeclaration(decl))) return undefined;
  let n: ts.Node = decl;
  while (!ts.isImportDeclaration(n) && !ts.isImportEqualsDeclaration(n) && n.parent) n = n.parent;
  const spec = ts.isImportDeclaration(n) ? n.moduleSpecifier : ts.isImportEqualsDeclaration(n) && ts.isExternalModuleReference(n.moduleReference) ? n.moduleReference.expression : undefined;
  return spec && ts.isStringLiteralLike(spec) && !spec.text.startsWith(".") && !spec.text.startsWith("/") ? packageOfSpecifier(spec.text) : undefined;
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

function specifierNodes(sf: ts.SourceFile): ts.StringLiteralLike[] {
  const out: ts.StringLiteralLike[] = [];
  const visit = (node: ts.Node): void => {
    if ((ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) && node.moduleSpecifier && ts.isStringLiteralLike(node.moduleSpecifier)) {
      out.push(node.moduleSpecifier);
    } else if (
      ts.isImportEqualsDeclaration(node) &&
      ts.isExternalModuleReference(node.moduleReference) &&
      ts.isStringLiteralLike(node.moduleReference.expression)
    ) {
      out.push(node.moduleReference.expression);
    } else if (ts.isCallExpression(node) && node.arguments.length === 1) {
      const arg = node.arguments[0]!;
      const isImport = node.expression.kind === ts.SyntaxKind.ImportKeyword;
      const isRequire = ts.isIdentifier(node.expression) && node.expression.text === "require";
      if ((isImport || isRequire) && ts.isStringLiteralLike(arg)) out.push(arg);
    } else if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument) && ts.isStringLiteral(node.argument.literal)) {
      out.push(node.argument.literal);
    }
    ts.forEachChild(node, visit);
  };
  visit(sf);
  return out;
}

type ResolvedImport =
  | { kind: "project"; file: string }
  | { kind: "external"; pkg: string; resolvedFile: string | undefined }
  | { kind: "unresolved" }
  /** A relative import of a non-source project file such as JSON or a .d.ts. */
  | { kind: "other" };

export class ModuleResolver {
  private readonly caches = new Map<ts.CompilerOptions, ts.ModuleResolutionCache>();

  constructor(private readonly project: Project) {}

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
    if (specifier.startsWith(".") || specifier.startsWith("/")) return resolved ? { kind: "other" } : { kind: "unresolved" };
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
    const edges = new Map<string, EdgeFact>();
    const externals = new Set<string>();
    const imports = new Set<string>();
    for (const spec of specifierNodes(sf)) {
      const r = this.resolve(file, spec.text, ts.getModeForUsageLocation(sf, spec, options));
      let toId: string;
      let detail: string;
      let confidence = 1;
      if (r.kind === "other") continue;
      if (r.kind === "project") {
        toId = moduleId(r.file);
        detail = spec.text;
        imports.add(r.file);
      } else if (r.kind === "unresolved") {
        toId = `unresolved:${spec.text}`;
        detail = `unresolved ${spec.text}`;
        confidence = 0.5;
      } else {
        externals.add(r.pkg);
        toId = externalModuleId(r.pkg);
        detail = r.resolvedFile ? `${spec.text} -> ${r.resolvedFile}` : `${spec.text} (unresolved)`;
        if (!r.resolvedFile) confidence = 0.5;
      }
      const line = lineOf(sf, spec.getStart(sf));
      const key = `${toId}|${line}`;
      if (!edges.has(key)) {
        edges.set(key, {
          fromId: from,
          toId,
          kind: "imports",
          provenance: { source: "ast", file, startLine: line, endLine: line, confidence, detail },
        });
      }
    }
    return {
      file,
      edges: sortBy([...edges.values()], (e) => [e.toId, e.provenance.startLine]),
      externals: [...externals].sort(),
      imports: [...imports].sort(),
    };
  }
}
