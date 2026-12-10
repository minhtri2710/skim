import { existsSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { findingId, type FindingFact, type Severity } from "../model.ts";
import { isTypeScriptFamily } from "../lang/registry.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { importEdges, importEvidence, location, type ImportEdge } from "./imports.ts";

interface Manifest {
  /** Workspace-relative path of the package.json. */
  path: string;
  dependencies: Set<string>;
  devOnly: Set<string>;
}

interface Installed {
  dir: string;
  json: Record<string, unknown>;
}

const DEPENDENCY_FIELDS = ["dependencies", "peerDependencies", "optionalDependencies"] as const;
/** Tool configuration (vite.config.ts, playwright.config.ts): it runs in development and CI, never in production. */
const TOOL_CONFIG = /(^|\/)[^/]+\.config\.[cm]?[jt]s$/;

function keysOf(json: Record<string, unknown>, field: string): string[] {
  const v = json[field];
  return v !== null && typeof v === "object" ? Object.keys(v) : [];
}

function readJson(path: string): Record<string, unknown> | null {
  if (!existsSync(path)) return null;
  try {
    const v: unknown = JSON.parse(readFileSync(path, "utf8"));
    return v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

/** True when an exports map declares a "types" condition anywhere. */
function exportsTypes(v: unknown): boolean {
  if (v === null || typeof v !== "object") return false;
  return Object.entries(v).some(([k, x]) => k === "types" || exportsTypes(x));
}

/** "@scope/name" -> "@types/scope__name", "name" -> "@types/name" (the DefinitelyTyped naming). */
function typesPackage(pkg: string): string {
  return pkg.startsWith("@") ? `@types/${pkg.slice(1).replace("/", "__")}` : `@types/${pkg}`;
}

/** Package metadata read from disk, bounded by the workspace root (or the project root when it lies outside). */
class PackageIndex {
  private readonly manifests = new Map<string, Manifest | null>();
  private readonly installed = new Map<string, Installed | null>();

  constructor(private readonly ws: Workspace) {}

  /** Directories from the file's directory up to and including the bound. */
  private ancestors(file: string): string[] {
    const abs = this.ws.absPath(file);
    const inWorkspace = !relative(this.ws.root, abs).startsWith("..");
    const bound = inWorkspace ? this.ws.root : this.ws.projectOf(file)!.root;
    const out: string[] = [];
    for (let dir = dirname(abs); ; dir = dirname(dir)) {
      out.push(dir);
      if (dir === bound || dirname(dir) === dir) return out;
    }
  }

  manifestOf(file: string): Manifest | null {
    for (const dir of this.ancestors(file)) {
      if (!this.manifests.has(dir)) {
        const json = readJson(join(dir, "package.json"));
        this.manifests.set(
          dir,
          json && {
            path: relative(this.ws.root, join(dir, "package.json")).split("\\").join("/"),
            dependencies: new Set(DEPENDENCY_FIELDS.flatMap((f) => keysOf(json, f))),
            devOnly: new Set(keysOf(json, "devDependencies").filter((d) => !DEPENDENCY_FIELDS.some((f) => keysOf(json, f).includes(d)))),
          },
        );
      }
      const m = this.manifests.get(dir);
      if (m) return m;
    }
    return null;
  }

  /** The package as node resolves it from the file: the nearest node_modules/<pkg>/package.json. */
  installedFrom(file: string, pkg: string): Installed | null {
    for (const dir of this.ancestors(file)) {
      const pdir = join(dir, "node_modules", pkg);
      if (!this.installed.has(pdir)) {
        const json = readJson(join(pdir, "package.json"));
        this.installed.set(pdir, json && { dir: pdir, json });
      }
      const hit = this.installed.get(pdir);
      if (hit) return hit;
    }
    return null;
  }

  hasTypes(file: string, pkg: string, installed: Installed): boolean {
    const { json, dir } = installed;
    if (typeof json.types === "string" || typeof json.typings === "string" || exportsTypes(json.exports)) return true;
    const main = typeof json.main === "string" ? json.main : "index.js";
    const candidates = ["index.d.ts", main.replace(/\.[cm]?js$/, "").concat(".d.ts")];
    if (candidates.some((c) => existsSync(join(dir, c)))) return true;
    return this.installedFrom(file, typesPackage(pkg)) !== null;
  }
}

/** Data files a package ships (a manifest, a wasm module, a stylesheet): importing one adds no calls that types could resolve. */
const DATA_FILE = /^[^ ]+\/[^ /]+\.(json|jsonc|wasm|txt|toml|ya?ml|css|scss|svg|png|jpe?g|gif|webp|woff2?|ttf|html|md)( |$)/;

/** An import of a package's data file; the edge detail starts with the import specifier. */
function isDataImport(e: ImportEdge): boolean {
  return DATA_FILE.test(e.edge.provenance.detail);
}

/** Packages that resolve to the platform, not to node_modules: node:fs, bun:test, and the TypeScript "global" pseudo-package. */
function isPlatform(pkg: string): boolean {
  return pkg.includes(":") || pkg === "global" || pkg === "bun";
}

function finding(ruleId: string, severity: Severity, e: ImportEdge, message: string, extra: Record<string, unknown>): FindingFact {
  const loc = location(e);
  return { id: findingId(ruleId, loc, [e.edge.fromId, e.edge.toId]), ruleId, severity, message, location: loc, evidence: { ...extra, import: importEvidence(e) } };
}

/**
 * Package rules for TypeScript and JavaScript files: imports of deprecated packages, of packages missing from the
 * nearest package.json, of devDependencies from code other than tests and tool config, and of installed packages without types. Files
 * without a package.json above them are not checked against a manifest.
 */
export function packageFindings(store: Store, ws: Workspace, config: RulesConfig): FindingFact[] {
  const { deprecated, undeclared, devInProd, typesMissing } = config;
  if (!deprecated && !undeclared && !devInProd && !typesMissing) return [];
  const index = new PackageIndex(ws);
  const tests = new RegExp(config.testFiles);
  const languages = new Map(store.listFiles().map((f) => [f.path, f.language]));
  const out: FindingFact[] = [];
  for (const e of importEdges(store)) {
    const pkg = e.toPackage;
    if (pkg === undefined || isPlatform(pkg) || !isTypeScriptFamily(languages.get(e.from) ?? null)) continue;
    const manifest = index.manifestOf(e.from);
    const installed = index.installedFrom(e.from, pkg);
    if (undeclared && manifest && !manifest.dependencies.has(pkg) && !manifest.devOnly.has(pkg)) {
      out.push(finding("undeclared", undeclared.severity, e, `${e.from} imports ${pkg}, which ${manifest.path} does not declare`, { package: pkg, manifest: manifest.path }));
    }
    if (devInProd && manifest?.devOnly.has(pkg) && !tests.test(e.from) && !TOOL_CONFIG.test(e.from)) {
      out.push(
        finding("dev-in-prod", devInProd.severity, e, `${e.from} imports ${pkg}, declared only in devDependencies of ${manifest.path}`, { package: pkg, manifest: manifest.path }),
      );
    }
    if (!installed) continue;
    if (deprecated && typeof installed.json.deprecated === "string") {
      const notice = installed.json.deprecated;
      out.push(finding("deprecated", deprecated.severity, e, `${e.from} imports the deprecated package ${pkg}: ${notice}`, { package: pkg, notice }));
    }
    if (typesMissing && !isDataImport(e) && !index.hasTypes(e.from, pkg, installed)) {
      const types = typesPackage(pkg);
      out.push(
        finding("types:missing", typesMissing.severity, e, `${pkg} has no type declarations, so calls and effects through it may be missed; install ${types} if it exists`, {
          package: pkg,
          typesPackage: types,
        }),
      );
    }
  }
  return out;
}
