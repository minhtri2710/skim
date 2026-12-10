import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import ts from "typescript";
import { CallExtractor } from "../extract/calls.ts";
import { extractEffects } from "../extract/effects.ts";
import { extractEntryPoints } from "../extract/entrypoints.ts";
import { ModuleResolver } from "../extract/modules.ts";
import { loadProject, type Project } from "../extract/program.ts";
import { SymbolTable } from "../extract/symbols.ts";
import { sha256, type EdgeFact, type EffectFact, type EntryPointFact, type SymbolFact } from "../model.ts";
import type { Store } from "../store/db.ts";
import { SCHEMA_VERSION } from "../store/schema.ts";
import { merkleHashes } from "./merkle.ts";

/** Bump when extraction output changes for unchanged input, so every file is re-extracted once. */
const EXTRACTOR_VERSION = 1;
const LOCKFILES = ["package-lock.json", "bun.lock", "bun.lockb", "yarn.lock", "pnpm-lock.yaml"];

export interface IndexReport {
  scanned: number;
  /** Sorted paths of new or changed files whose facts were rebuilt. */
  reextracted: string[];
  /** Sorted paths of files whose facts were deleted. */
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

interface Plan {
  project: Project;
  resolver: ModuleResolver;
  merkle: Map<string, string>;
  contentHashes: Map<string, string>;
  changed: string[];
  removed: string[];
}

function hashFile(root: string, rel: string): string {
  return sha256(readFileSync(join(root, rel), "utf8"));
}

/**
 * Input outside the import graph that changes extraction results for every file: schema and
 * extractor versions, the compiler version, tsconfigs and ambient declarations, and lockfiles
 * (which pin the typings of external packages).
 */
function globalSalt(project: Project): string {
  const inputs = [...project.ambientFiles, ...LOCKFILES.filter((f) => existsSync(join(project.root, f)))].sort();
  return sha256(JSON.stringify([SCHEMA_VERSION, EXTRACTOR_VERSION, ts.version, inputs.map((f) => [f, hashFile(project.root, f)])]));
}

function plan(root: string, store: Store): Plan {
  const project = loadProject(root);
  const resolver = new ModuleResolver(project);
  const contentHashes = new Map<string, string>();
  const imports = new Map<string, readonly string[]>();
  for (const file of project.files) {
    const text = readFileSync(join(project.root, file), "utf8");
    contentHashes.set(file, sha256(text));
    imports.set(file, resolver.importedFiles(file, text));
  }
  const merkle = merkleHashes({ contentHashes, imports, salt: globalSalt(project) });
  const stored = new Map(store.listFiles().map((f) => [f.path, f]));
  return {
    project,
    resolver,
    merkle,
    contentHashes,
    changed: project.files.filter((f) => stored.get(f)?.merkleHash !== merkle.get(f)),
    removed: [...stored.keys()].filter((f) => !merkle.has(f)).sort(),
  };
}

/** True when the stored index does not match the tree under root. */
export function isStale(root: string, store: Store): boolean {
  const p = plan(root, store);
  return p.changed.length > 0 || p.removed.length > 0;
}

function extract(p: Plan, files: readonly string[]): Map<string, FileFacts> {
  const symbols = new SymbolTable(p.project);
  const calls = new CallExtractor(p.project, symbols);
  const out = new Map<string, FileFacts>();
  for (const file of files) {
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
 * Incremental, idempotent index of the project under root. Files whose Merkle hash changed are
 * re-extracted; the whole update runs in one transaction, so a failure keeps the previous index.
 */
export function indexProject(root: string, store: Store): IndexReport {
  const p = plan(root, store);
  const facts = extract(p, p.changed);
  store.transaction(() => {
    for (const file of [...p.removed, ...p.changed]) store.deleteFactsForFile(file);
    // Symbols of every file first: edges and entry points may reference symbols of other changed files.
    for (const file of p.changed) {
      store.upsertFile({ path: file, contentHash: p.contentHashes.get(file)!, merkleHash: p.merkle.get(file)! });
      for (const s of facts.get(file)!.symbols) store.upsertSymbol(s);
    }
    for (const file of p.changed) {
      const f = facts.get(file)!;
      for (const e of f.edges) store.upsertEdge(e);
      for (const e of f.effects) store.upsertEffect(e);
      for (const e of f.entryPoints) store.upsertEntryPoint(e);
    }
  });
  const counts = store.counts();
  return {
    scanned: p.project.files.length,
    reextracted: p.changed,
    removed: p.removed,
    symbols: counts.symbols,
    edges: counts.edges,
    effects: counts.effects,
    entryPoints: counts.entry_points,
  };
}
