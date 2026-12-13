import { existsSync, readFileSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";
import ts from "typescript";
import { CallExtractor } from "../extract/calls.ts";
import { RefExtractor } from "../extract/refs.ts";
import { extractEffects } from "../extract/effects.ts";
import { extractEntryPoints } from "../extract/entrypoints.ts";
import { ManifestIndex } from "../extract/manifests.ts";
import { ModuleResolver } from "../extract/modules.ts";
import { loadProject, type Project } from "../extract/program.ts";
import { SymbolTable } from "../extract/symbols.ts";
import { isSyntaxLanguage, isTypeScriptFamily, languageOf, type Language, type SyntaxLanguage } from "../lang/registry.ts";
import { PackageLayout, SyntaxProject, syntaxSaltInputs } from "../lang/syntax.ts";
import { compileCatalog, type Catalog } from "../lang/catalog.ts";
import { GRAMMAR_VERSION, loadGrammars } from "../lang/treesitter.ts";
import { sha256, type EdgeFact, type EffectFact, type EntryPointFact, type RefFact, type SymbolFact } from "../model.ts";
import type { FileStat, Store } from "../store/db.ts";
import { SCHEMA_VERSION } from "../store/schema.ts";
import { discoverFiles, type Workspace, type WorkspaceProject } from "../workspace/workspace.ts";
import { buildLinks, type Links } from "../link/link.ts";
import { sortBy } from "../sort.ts";
import { merkleHashes } from "./merkle.ts";
import { edgeKey, lspSalt, resolveWithLsp, type LspSite } from "../lsp/backend.ts";

/** Bump when extraction output changes for unchanged input, so every file is re-extracted once. */
const EXTRACTOR_VERSION = 14;
const LOCKFILES = ["package-lock.json", "bun.lock", "bun.lockb", "yarn.lock", "pnpm-lock.yaml"];
/**
 * A file whose size and mtime match its stat cache entry is trusted unchanged only when its mtime is this much
 * older than the moment it was last read (git's racily-clean rule, with a margin for coarse mtime clocks): an
 * edit in the same clock tick as the read could otherwise keep both.
 */
export const RACY_MS = 2000;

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
  /** Services, routes (code and declared) and cross-service link edges after linking. */
  services: number;
  routes: number;
  links: number;
  /** API documents and Backstage catalog files that could not be used. */
  warnings: string[];
  /** Limits of this run's evidence (an LSP server missing, failed or timed out). */
  caveats: string[];
  /** Requests sent to language servers (0 unless lsp.enabled). */
  lspRequests: number;
  /** Sorted logical paths of the files read from disk (the stat cache did not vouch for them). */
  read: string[];
}

interface FileFacts {
  symbols: readonly SymbolFact[];
  edges: readonly EdgeFact[];
  refs: readonly RefFact[];
  effects: readonly EffectFact[];
  entryPoints: readonly EntryPointFact[];
  lspSites?: readonly LspSite[];
}

/** Index plan of one workspace project; each project has its own Merkle state over every recorded file. */
interface ProjectPlan {
  workspaceProject: WorkspaceProject;
  project: Project;
  /** Null when no syntax file needed parsing: a warm refresh loads no grammar. */
  syntax: SyntaxProject | null;
  resolver: ModuleResolver;
  catalog: Catalog;
  /** Every recorded file (any known language) as sorted logical paths. */
  files: string[];
  /** Every discovered file, recorded or not (manifests, API documents), as sorted logical paths. */
  discovered: string[];
  languages: Map<string, Language>;
  merkle: Map<string, string>;
  contentHashes: Map<string, string>;
  changed: string[];
  /** Stat cache entries to write for files that stay indexed (changed or not). */
  stats: Map<string, FileStat>;
  /** Files read from disk this run (the stat cache did not vouch for them). */
  read: string[];
}

interface Plan {
  projects: ProjectPlan[];
  changed: string[];
  removed: string[];
  /** The stat cache before this run. */
  stored: ReadonlyMap<string, FileStat>;
}

/**
 * Input outside the import graph that changes extraction results for every file of a project: schema and
 * extractor versions, the compiler version, tsconfigs and ambient declarations, lockfiles (which pin the
 * typings of external packages), and the package.json files that decide the dependency types of imports.
 */
function globalSalt(project: Project, all: readonly string[], ws: Workspace, manifests: ManifestIndex): string {
  const lockfiles = LOCKFILES.filter((f) => existsSync(join(project.root, f))).map((f) => project.prefix + f);
  const packageJsons = all.filter((f) => /(^|\/)package\.json$/.test(f));
  const inputs = [...new Set([...project.ambientFiles, ...lockfiles, ...packageJsons, ...syntaxSaltInputs(all)])].sort();
  // package.json files above the project root (a workspace root manifest), by workspace-relative path
  const outer = manifests
    .rootManifests(project.prefix)
    .filter((abs) => ws.fromAbsolute(abs) === null)
    .map((abs) => [relative(ws.root, abs).split(sep).join("/"), sha256(readFileSync(abs, "utf8"))]);
  return sha256(
    JSON.stringify([
      outer,
      SCHEMA_VERSION,
      EXTRACTOR_VERSION,
      ts.version,
      GRAMMAR_VERSION,
      ws.config.effects,
      ws.config.entryPoints,
      ws.config.exoticRequireStrings,
      lspSalt(ws.config.lsp),
      inputs.map((f) => [f, sha256(readFileSync(project.absPath(f), "utf8"))]),
    ]),
  );
}

interface Stored {
  merkle: ReadonlyMap<string, string>;
  contentHashes: ReadonlyMap<string, string>;
  stats: ReadonlyMap<string, FileStat>;
}

async function planProject(ws: Workspace, wp: WorkspaceProject, stored: Stored): Promise<ProjectPlan> {
  const discovered = discoverFiles(ws, wp);
  const project = loadProject(wp, discovered);
  const all = discovered.map((f) => wp.prefix + f);
  const languages = new Map<string, Language>();
  for (const f of all) {
    const lang = languageOf(f);
    // TS/JS files outside the programs (e.g. not in any tsconfig) are not analyzed, like before.
    if (lang !== null && (!isTypeScriptFamily(lang) || project.isProjectFile(f))) languages.set(f, lang);
  }
  const files = [...languages.keys()].sort();
  const syntaxLangs = new Set<SyntaxLanguage>();
  for (const lang of languages.values()) if (isSyntaxLanguage(lang)) syntaxLangs.add(lang);
  const catalog = compileCatalog(ws.config);
  // built, with its grammars, only once a syntax file needs import resolution or extraction
  let syntax: SyntaxProject | null = null;
  const syntaxProject = async () => (syntax ??= new SyntaxProject(wp.prefix, all, project.absPath, await loadGrammars(syntaxLangs), catalog));
  const layout = new PackageLayout(all);
  const manifests = new ManifestIndex(ws);
  const resolver = new ModuleResolver(project, manifests, ws.config.exoticRequireStrings);
  const salt = globalSalt(project, all, ws, manifests);
  // resolved imports depend on the file's text, the files that exist, which of them are project files, and the inputs of the salt
  const depsKey = sha256(JSON.stringify([salt, all, files]));
  const contentHashes = new Map<string, string>();
  const imports = new Map<string, readonly string[]>();
  const stats = new Map<string, FileStat>();
  const read: string[] = [];
  for (const file of files) {
    const checkedMs = Date.now();
    const st = statSync(project.absPath(file));
    const prev = stored.stats.get(file);
    const prevHash = stored.contentHashes.get(file);
    const trusted = prev !== undefined && prevHash !== undefined && prev.size === st.size && prev.mtimeMs === st.mtimeMs && st.mtimeMs + RACY_MS <= prev.checkedMs;
    let hash: string;
    let text: string | null = null;
    if (trusted) hash = prevHash;
    else {
      text = readFileSync(project.absPath(file), "utf8");
      hash = sha256(text);
      read.push(file);
    }
    contentHashes.set(file, hash);
    // the cache holds resolved imports only: a syntax file's same-package files follow from the listing, and storing
    // them would make the cache quadratic in package size (5,700 files of one Java package)
    const lang = languages.get(file)!;
    let deps: readonly string[];
    if (prev !== undefined && hash === prevHash && prev.depsKey === depsKey) deps = prev.deps;
    else if (isTypeScriptFamily(lang)) deps = resolver.importedFiles(file, (text ??= readFileSync(project.absPath(file), "utf8")));
    else if (isSyntaxLanguage(lang)) deps = (await syntaxProject()).importedFiles(file);
    else deps = [];
    imports.set(file, isSyntaxLanguage(lang) ? mergeSorted(deps, layout.siblings(file, lang)) : deps);
    stats.set(file, { path: file, size: st.size, mtimeMs: st.mtimeMs, checkedMs: trusted ? prev.checkedMs : checkedMs, depsKey, deps: [...deps] });
  }
  const merkle = merkleHashes({ contentHashes, imports, salt });
  const changed = files.filter((f) => stored.merkle.get(f) !== merkle.get(f));
  if (changed.some((f) => isSyntaxLanguage(languages.get(f)!))) await syntaxProject();
  return {
    workspaceProject: wp,
    project,
    syntax,
    resolver,
    catalog,
    files,
    discovered: all,
    languages,
    merkle,
    contentHashes,
    changed,
    stats,
    read,
  };
}

async function plan(ws: Workspace, store: Store): Promise<Plan> {
  const rows = store.listFiles();
  const stored: Stored = {
    merkle: new Map(rows.map((f) => [f.path, f.merkleHash])),
    contentHashes: new Map(rows.map((f) => [f.path, f.contentHash])),
    stats: new Map(store.listFileStats().map((s) => [s.path, s])),
  };
  const projects: ProjectPlan[] = [];
  for (const p of ws.projects) projects.push(await planProject(ws, p, stored));
  const current = new Set(projects.flatMap((p) => p.files));
  return {
    projects,
    changed: projects.flatMap((p) => p.changed).sort(),
    removed: [...stored.merkle.keys()].filter((f) => !current.has(f)).sort(),
    stored: stored.stats,
  };
}

/** Union of two sorted lists, sorted, without duplicates. */
function mergeSorted(a: readonly string[], b: readonly string[]): readonly string[] {
  if (a.length === 0) return b;
  if (b.length === 0) return a;
  return [...new Set([...a, ...b])].sort();
}

function sameStat(a: FileStat, b: FileStat): boolean {
  return a.size === b.size && a.mtimeMs === b.mtimeMs && a.checkedMs === b.checkedMs && a.depsKey === b.depsKey && a.deps.join("\0") === b.deps.join("\0");
}

/** True when the stored index does not match the workspace on disk. */
export async function isStale(ws: Workspace, store: Store): Promise<boolean> {
  const p = await plan(ws, store);
  return p.changed.length > 0 || p.removed.length > 0 || !sameProjects(ws, store);
}

function sameProjects(ws: Workspace, store: Store): boolean {
  return JSON.stringify(store.listProjects()) === JSON.stringify(ws.projects.map((p) => ({ name: p.name, path: p.path })));
}

/** Extracts the changed files of a project, handing each file's facts to emit as soon as they are built. */
function extract(p: ProjectPlan, emit: (file: string, facts: FileFacts) => void): void {
  const symbols = new SymbolTable(p.project);
  const calls = new CallExtractor(p.project, symbols);
  const refs = new RefExtractor(p.project, symbols);
  // TS/JS files one tsconfig program at a time, each program released after its last file (facts go by file, so
  // the order does not change them); a declaration in a released program's file loads that program again
  const program = (file: string) => (isTypeScriptFamily(p.languages.get(file)!) ? p.project.programIndex(file) : -1);
  const order = sortBy(p.changed, (f) => [program(f), f]);
  for (const [i, file] of order.entries()) {
    const lang = p.languages.get(file)!;
    if (isSyntaxLanguage(lang)) {
      emit(file, p.syntax!.facts(file));
      continue;
    }
    if (!isTypeScriptFamily(lang)) {
      emit(file, { symbols: [], edges: [], refs: [], effects: [], entryPoints: [] });
      continue;
    }
    const fileCalls = calls.forFile(file);
    const entry = extractEntryPoints(p.project, file, fileCalls, calls, symbols, p.catalog);
    emit(file, {
      symbols: symbols.forFile(file).symbols,
      edges: [...p.resolver.forFile(file).edges, ...fileCalls.edges, ...entry.edges],
      refs: refs.forFile(file),
      effects: extractEffects(p.project, file, fileCalls, calls, p.catalog),
      entryPoints: entry.entryPoints,
    });
    const next = order[i + 1];
    if (next === undefined || program(next) !== program(file)) p.project.releaseProgram(file);
  }
}

function writeFacts(store: Store, pp: ProjectPlan, file: string, ff: FileFacts): void {
  store.upsertFile({
    path: file,
    project: pp.workspaceProject.name,
    language: pp.languages.get(file)!,
    contentHash: pp.contentHashes.get(file)!,
    merkleHash: pp.merkle.get(file)!,
  });
  for (const s of ff.symbols) store.upsertSymbol(s);
  for (const e of ff.edges) store.upsertEdge(e);
  for (const r of ff.refs) store.upsertRef(r);
  for (const e of ff.effects) store.upsertEffect(e);
  for (const e of ff.entryPoints) store.upsertEntryPoint(e);
}

/**
 * Incremental, idempotent index of every project of the workspace. Files whose Merkle hash changed are
 * re-extracted; the whole update runs in one transaction, so a failure keeps the previous index. Each file's facts
 * are written as soon as they are extracted, so they are not all held in memory with the compiler programs; only
 * the language-server pass (lsp.enabled), which rewrites edges across files, extracts every file first.
 */
export async function indexWorkspace(ws: Workspace, store: Store): Promise<IndexReport> {
  const p = await plan(ws, store);
  const caveats: string[] = [];
  let lspRequests = 0;
  let extracted: { pp: ProjectPlan; facts: Map<string, FileFacts> }[] | null = null;
  if (ws.config.lsp.enabled) {
    extracted = [];
    for (const pp of p.projects) {
      const facts = new Map<string, FileFacts>();
      extract(pp, (file, ff) => facts.set(file, ff));
      const r = await withLsp(ws, store, pp, facts);
      caveats.push(...r.caveats);
      lspRequests += r.requests;
      extracted.push({ pp, facts });
    }
  }
  let links: Links | undefined;
  store.transaction(() => {
    // edges and entry points may reference symbols of changed files written later
    store.deferForeignKeys();
    for (const wp of ws.projects) store.upsertProject({ name: wp.name, path: wp.path });
    for (const file of [...p.removed, ...p.changed]) store.deleteFactsForFile(file);
    const live = new Set(ws.projects.map((wp) => wp.name));
    for (const old of store.listProjects()) if (!live.has(old.name)) store.deleteProject(old.name);
    if (extracted) for (const { pp, facts } of extracted) for (const file of pp.changed) writeFacts(store, pp, file, facts.get(file)!);
    else for (const pp of p.projects) extract(pp, (file, ff) => writeFacts(store, pp, file, ff));
    // the stat cache of every indexed file: rewritten when a file was re-extracted (its row was deleted) or its stat moved
    const changed = new Set(p.changed);
    for (const pp of p.projects) {
      for (const [file, s] of pp.stats) {
        const prev = p.stored.get(file);
        if (changed.has(file) || prev === undefined || !sameStat(prev, s)) store.upsertFileStat(s);
      }
    }
    // links span services, so any change can add or remove one: rebuilt from the stored facts every time
    links = buildLinks(ws, store, p.projects.flatMap((pp) => pp.discovered).sort());
    store.replaceLinks(links.services, links.routes, links.edges);
  });
  const counts = store.counts();
  return {
    scanned: p.projects.reduce((n, pp) => n + pp.files.length, 0),
    reextracted: p.changed,
    removed: p.removed,
    symbols: counts.symbols,
    edges: counts.edges,
    effects: counts.effects,
    entryPoints: counts.entry_points,
    services: counts.services,
    routes: counts.routes,
    links: links!.edges.length,
    warnings: links!.warnings,
    caveats,
    lspRequests,
    read: p.projects.flatMap((pp) => pp.read).sort(),
  };
}

/** Replaces uncertain scope call edges of the re-extracted files by language-server answers (called when lsp.enabled). */
async function withLsp(ws: Workspace, store: Store, pp: ProjectPlan, facts: Map<string, FileFacts>): Promise<{ caveats: string[]; requests: number }> {
  const sites = pp.changed.flatMap((f) => facts.get(f)!.lspSites ?? []);
  if (sites.length === 0) return { caveats: [], requests: 0 };
  const result = await resolveWithLsp(ws.config.lsp, ws.root, {
    root: pp.workspaceProject.root,
    absPath: pp.project.absPath,
    fromAbsolute: (path) => ws.fromAbsolute(path),
    symbols: (file) => facts.get(file)?.symbols ?? store.listSymbols(file),
    contentHash: (file) => pp.contentHashes.get(file),
    language: (file) => pp.languages.get(file),
  }, sites);
  for (const file of pp.changed) {
    const ff = facts.get(file)!;
    const own = result.edges.filter((e) => e.provenance.file === file);
    if (own.length === 0) continue;
    const kept = ff.edges.filter((e) => !result.superseded.has(edgeKey({ ...e, line: e.provenance.startLine })));
    facts.set(file, { ...ff, edges: [...kept, ...own] });
  }
  return { caveats: result.caveats, requests: result.requests };
}
