import { existsSync } from "node:fs";
import { join } from "node:path";
import { ManifestIndex, type Installed } from "../extract/manifests.ts";
import { findingId, type DependencyType, type FindingFact, type Severity } from "../model.ts";
import { isTypeScriptFamily } from "../lang/registry.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { importEdges, importEvidence, location, type ImportEdge } from "./imports.ts";

/** Tool configuration (vite.config.ts, playwright.config.ts): it runs in development and CI, never in production. */
const TOOL_CONFIG = /(^|\/)[^/]+\.config\.[cm]?[jt]s$/;
/** Dependency types that make a package available in production installs. */
const PRODUCTION: readonly DependencyType[] = ["npm", "npm-optional", "npm-peer"];

/** True when an exports map declares a "types" condition anywhere. */
function exportsTypes(v: unknown): boolean {
  if (v === null || typeof v !== "object") return false;
  return Object.entries(v).some(([k, x]) => k === "types" || exportsTypes(x));
}

/** "@scope/name" -> "@types/scope__name", "name" -> "@types/name" (the DefinitelyTyped naming). */
function typesPackage(pkg: string): string {
  return pkg.startsWith("@") ? `@types/${pkg.slice(1).replace("/", "__")}` : `@types/${pkg}`;
}

function hasTypes(index: ManifestIndex, file: string, pkg: string, installed: Installed): boolean {
  const { json, dir } = installed;
  if (typeof json.types === "string" || typeof json.typings === "string" || exportsTypes(json.exports)) return true;
  const main = typeof json.main === "string" ? json.main : "index.js";
  const candidates = ["index.d.ts", main.replace(/\.[cm]?js$/, "").concat(".d.ts")];
  if (candidates.some((c) => existsSync(join(dir, c)))) return true;
  return index.installedFrom(file, typesPackage(pkg)) !== null;
}

/** Data files a package ships (a manifest, a wasm module, a stylesheet): importing one adds no calls that types could resolve. */
const DATA_FILE = /^[^ ]+\/[^ /]+\.(json|jsonc|wasm|txt|toml|ya?ml|css|scss|svg|png|jpe?g|gif|webp|woff2?|ttf|html|md)( |$)/;

/** An import of a package's data file; the edge detail starts with the import specifier. */
function isDataImport(e: ImportEdge): boolean {
  return DATA_FILE.test(e.edge.provenance.detail);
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
  const index = new ManifestIndex(ws);
  const tests = new RegExp(config.testFiles);
  const languages = new Map(store.listFiles().map((f) => [f.path, f.language]));
  const out: FindingFact[] = [];
  for (const e of importEdges(store.listEdges("imports"))) {
    const pkg = e.toPackage;
    const types = e.edge.dependencyTypes ?? [];
    // "global" is TypeScript's pseudo-package of lib declarations
    if (pkg === undefined || pkg === "global" || types.includes("core") || !isTypeScriptFamily(languages.get(e.from) ?? null)) continue;
    const manifest = index.manifestOf(e.from);
    const installed = index.installedFrom(e.from, pkg);
    if (undeclared && manifest && types.includes("npm-no-pkg")) {
      out.push(finding("undeclared", undeclared.severity, e, `${e.from} imports ${pkg}, which ${manifest.path} does not declare`, { package: pkg, manifest: manifest.path }));
    }
    const devOnly = types.includes("npm-dev") && !types.some((t) => PRODUCTION.includes(t));
    if (devInProd && manifest && devOnly && !tests.test(e.from) && !TOOL_CONFIG.test(e.from)) {
      out.push(
        finding("dev-in-prod", devInProd.severity, e, `${e.from} imports ${pkg}, declared only in devDependencies of ${manifest.path}`, { package: pkg, manifest: manifest.path }),
      );
    }
    if (!installed) continue;
    if (deprecated && typeof installed.json.deprecated === "string") {
      const notice = installed.json.deprecated;
      out.push(finding("deprecated", deprecated.severity, e, `${e.from} imports the deprecated package ${pkg}: ${notice}`, { package: pkg, notice }));
    }
    if (typesMissing && !isDataImport(e) && !hasTypes(index, e.from, pkg, installed)) {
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
