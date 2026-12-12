import { existsSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import type { DependencyType } from "../model.ts";
import type { Workspace } from "../workspace/workspace.ts";

/** The nearest package.json of a file, by the dependency field that declares each package. */
interface Manifest {
  /** Workspace-relative path of the package.json. */
  path: string;
  dependencies: Set<string>;
  devDependencies: Set<string>;
  optionalDependencies: Set<string>;
  peerDependencies: Set<string>;
  /** bundleDependencies (or bundledDependencies): the names listed, or every dependency for true. */
  bundledDependencies: Set<string>;
}

export interface Installed {
  dir: string;
  json: Record<string, unknown>;
}

function keysOf(json: Record<string, unknown>, field: string): Set<string> {
  const v = json[field];
  return new Set(v !== null && typeof v === "object" ? Object.keys(v) : []);
}

function bundledOf(json: Record<string, unknown>): Set<string> {
  const v = json["bundleDependencies"] ?? json["bundledDependencies"];
  if (v === true) return keysOf(json, "dependencies");
  return new Set(Array.isArray(v) ? v.filter((n): n is string => typeof n === "string") : []);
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

/** Packages that resolve to the platform, not to node_modules: node:fs, bun:test, bun. */
function isCorePackage(pkg: string): boolean {
  return pkg.includes(":") || pkg === "bun";
}

/** Package metadata read from disk, bounded by the workspace root (or the project root when it lies outside). */
export class ManifestIndex {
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

  /** Absolute paths of the package.json files in and above a project's root, up to the bound; they decide the dependency types of its imports. */
  rootManifests(prefix: string): string[] {
    return this.ancestors(`${prefix}package.json`).map((d) => join(d, "package.json")).filter((p) => existsSync(p));
  }

  manifestOf(file: string): Manifest | null {
    for (const dir of this.ancestors(file)) {
      if (!this.manifests.has(dir)) {
        const json = readJson(join(dir, "package.json"));
        this.manifests.set(
          dir,
          json && {
            path: relative(this.ws.root, join(dir, "package.json")).split("\\").join("/"),
            dependencies: keysOf(json, "dependencies"),
            devDependencies: keysOf(json, "devDependencies"),
            optionalDependencies: keysOf(json, "optionalDependencies"),
            peerDependencies: keysOf(json, "peerDependencies"),
            bundledDependencies: bundledOf(json),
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

  /**
   * Dependency types of an external package imported from a file: core for the platform; otherwise each field of
   * the nearest package.json that declares it (npm-bundled when it also bundles it), npm-no-pkg when that manifest
   * declares it nowhere, and npm-unknown without any package.json above the file.
   */
  packageTypes(file: string, pkg: string): DependencyType[] {
    if (isCorePackage(pkg)) return ["core"];
    const m = this.manifestOf(file);
    if (!m) return ["npm-unknown"];
    const out: DependencyType[] = [];
    if (m.dependencies.has(pkg)) out.push("npm");
    if (m.devDependencies.has(pkg)) out.push("npm-dev");
    if (m.optionalDependencies.has(pkg)) out.push("npm-optional");
    if (m.peerDependencies.has(pkg)) out.push("npm-peer");
    if (m.bundledDependencies.has(pkg)) out.push("npm-bundled");
    return out.length > 0 ? out : ["npm-no-pkg"];
  }
}
