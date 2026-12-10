import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import ts from "typescript";
import { CallExtractor } from "../extract/calls.ts";
import { extractEffects } from "../extract/effects.ts";
import { extractEntryPoints } from "../extract/entrypoints.ts";
import { ModuleResolver } from "../extract/modules.ts";
import { loadProject, type Project } from "../extract/program.ts";
import { SymbolTable } from "../extract/symbols.ts";
import { languageOf } from "../lang/registry.ts";
import { sha256, type EdgeFact, type EffectFact, type EntryPointFact, type SymbolFact } from "../model.ts";
import type { Store } from "../store/db.ts";
import { SCHEMA_VERSION } from "../store/schema.ts";
import { discoverFiles, type Workspace, type WorkspaceProject } from "../workspace/workspace.ts";
import { merkleHashes } from "./merkle.ts";

/** Bump when extraction output changes for unchanged input, so every file is re-extracted once. */
const EXTRACTOR_VERSION = 1;
const LOCKFILES = ["package-lock.json", "bun.lock", "bun.lockb", "yarn.lock", "pnpm-lock.yaml"];

export interface IndexReport {
  scanned: number;
  /** Sorted logical paths of new or changed files whose facts were rebuilt. */
  reextracted: string[];
  /** Sorted logical paths of files whose facts were deleted. */
  removed: string[];
  symbols: number;
  edges: number;
  effects: number;
  entryPoints: number;
}

interface FileFacts {
  symbols: readonly SymbolFact[];
  edges: readonly EdgeFact[];
  effects: readonly EffectFact[];
  entryPoints: readonly EntryPointFact[];
}

/** Index plan of one workspace project; each project has its own Merkle state. */
interface ProjectPlan {
  workspaceProject: WorkspaceProject;
  project: Project;
  resolver: ModuleResolver;
  merkle: Map<string, string>;
  contentHashes: Map<string, string>;
  changed: string[];
}

interface Plan {
  projects: ProjectPlan[];
  changed: string[];
  removed: string[];
}

/**
 * Input outside the import graph that changes extraction results for every file of a project: schema and
 * extractor versions, the compiler version, tsconfigs and ambient declarations, and lockfiles
 * (which pin the typings of external packages).
 */
function globalSalt(project: Project): string {
  const lockfiles = LOCKFILES.filter((f) => existsSync(join(project.root, f))).map((f) => project.prefix + f);
  const inputs = [...project.ambientFiles, ...lockfiles].sort();
  return sha256(JSON.stringify([SCHEMA_VERSION, EXTRACTOR_VERSION, ts.version, inputs.map((f) => [f, sha256(readFileSync(project.absPath(f), "utf8"))])]));
}

function planProject(ws: Workspace, wp: WorkspaceProject, stored: ReadonlyMap<string, string>): ProjectPlan {
  const project = loadProject(wp, discoverFiles(ws, wp));
  const resolver = new ModuleResolver(project);
  const contentHashes = new Map<string, string>();
  const imports = new Map<string, readonly string[]>();
  for (const file of project.files) {
    const text = readFileSync(project.absPath(file), "utf8");
    contentHashes.set(file, sha256(text));
    imports.set(file, resolver.importedFiles(file, text));
  }
  const merkle = merkleHashes({ contentHashes, imports, salt: globalSalt(project) });
  return {
    workspaceProject: wp,
    project,
    resolver,
    merkle,
    contentHashes,
    changed: project.files.filter((f) => stored.get(f) !== merkle.get(f)),
  };
}

function plan(ws: Workspace, store: Store): Plan {
  const stored = new Map(store.listFiles().map((f) => [f.path, f.merkleHash]));
  const projects = ws.projects.map((p) => planProject(ws, p, stored));
  const current = new Set(projects.flatMap((p) => p.project.files));
  return {
    projects,
    changed: projects.flatMap((p) => p.changed).sort(),
    removed: [...stored.keys()].filter((f) => !current.has(f)).sort(),
  };
}

/** True when the stored index does not match the workspace on disk. */
export function isStale(ws: Workspace, store: Store): boolean {
  const p = plan(ws, store);
  return p.changed.length > 0 || p.removed.length > 0 || !sameProjects(ws, store);
}

function sameProjects(ws: Workspace, store: Store): boolean {
  return JSON.stringify(store.listProjects()) === JSON.stringify(ws.projects.map((p) => ({ name: p.name, path: p.path })));
}

function extract(p: ProjectPlan): Map<string, FileFacts> {
  const symbols = new SymbolTable(p.project);
  const calls = new CallExtractor(p.project, symbols);
  const out = new Map<string, FileFacts>();
  for (const file of p.changed) {
    const fileCalls = calls.forFile(file);
    const entry = extractEntryPoints(p.project, file, fileCalls, calls, symbols);
    out.set(file, {
      symbols: symbols.forFile(file).symbols,
      edges: [...p.resolver.forFile(file).edges, ...fileCalls.edges, ...entry.edges],
      effects: extractEffects(p.project, file, fileCalls, calls),
      entryPoints: entry.entryPoints,
    });
  }
  return out;
}

/**
 * Incremental, idempotent index of every project of the workspace. Files whose Merkle hash changed are
 * re-extracted; the whole update runs in one transaction, so a failure keeps the previous index.
 */
export function indexWorkspace(ws: Workspace, store: Store): IndexReport {
  const p = plan(ws, store);
  const facts = p.projects.map((pp) => ({ pp, facts: extract(pp) }));
  store.transaction(() => {
    for (const wp of ws.projects) store.upsertProject({ name: wp.name, path: wp.path });
    for (const file of [...p.removed, ...p.changed]) store.deleteFactsForFile(file);
    const live = new Set(ws.projects.map((wp) => wp.name));
    for (const old of store.listProjects()) if (!live.has(old.name)) store.deleteProject(old.name);
    // Symbols of every file first: edges and entry points may reference symbols of other changed files.
    for (const { pp, facts: f } of facts) {
      for (const file of pp.changed) {
        store.upsertFile({
          path: file,
          project: pp.workspaceProject.name,
          language: languageOf(file)!,
          contentHash: pp.contentHashes.get(file)!,
          merkleHash: pp.merkle.get(file)!,
        });
        for (const s of f.get(file)!.symbols) store.upsertSymbol(s);
      }
    }
    for (const { pp, facts: f } of facts) {
      for (const file of pp.changed) {
        const ff = f.get(file)!;
        for (const e of ff.edges) store.upsertEdge(e);
        for (const e of ff.effects) store.upsertEffect(e);
        for (const e of ff.entryPoints) store.upsertEntryPoint(e);
      }
    }
  });
  const counts = store.counts();
  return {
    scanned: p.projects.reduce((n, pp) => n + pp.project.files.length, 0),
    reextracted: p.changed,
    removed: p.removed,
    symbols: counts.symbols,
    edges: counts.edges,
    effects: counts.effects,
    entryPoints: counts.entry_points,
  };
}
