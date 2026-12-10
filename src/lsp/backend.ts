import { existsSync, mkdirSync, readFileSync, realpathSync, statSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { sha256, type EdgeFact, type SymbolFact } from "../model.ts";
import type { LspConfig } from "../rules/config.ts";
import { LspClient, LspTimeoutError, type LspLocation } from "./client.ts";

/** Confidence of a call edge whose target a language server reported. */
export const LSP_CONFIDENCE = 0.95;

/** Languages with an LSP server configuration, and their LSP language ids. */
export const LSP_LANGUAGES = { python: "python", go: "go", java: "java", rust: "rust", csharp: "csharp" } as const;
export type LspLanguage = keyof typeof LSP_LANGUAGES;

/** Defaults, used only when lsp.enabled is true and the binary is on PATH. */
export const DEFAULT_SERVERS: Record<LspLanguage, readonly string[]> = {
  python: ["pyright-langserver", "--stdio"],
  go: ["gopls"],
  java: ["jdtls"],
  rust: ["rust-analyzer"],
  csharp: ["csharp-ls"],
};

/** A call site the scope resolver left unresolved or below the typed confidence. */
export interface LspSite {
  file: string;
  fromId: string;
  /** 1-based line of the call (the edge's line). */
  line: number;
  /** 0-based line and UTF-16 character of the called name. */
  nameLine: number;
  nameCol: number;
  /** Scope edges of this call that an answer replaces. */
  replaces: { toId: string; kind: EdgeFact["kind"] }[];
}

/** What the backend needs from the index run of one workspace project. */
export interface LspProject {
  /** Absolute project root (the server's workspace folder). */
  root: string;
  absPath(file: string): string;
  /** Logical path of an absolute path, or null outside the project. */
  fromAbsolute(path: string): string | null;
  /** Symbols of a project file (any language), or [] for files skim does not analyze. */
  symbols(file: string): readonly SymbolFact[];
  /** Content hash of a recorded file. */
  contentHash(file: string): string | undefined;
  language(file: string): string | undefined;
}

interface CachedAnswer {
  /** Logical path of each target, its range, and the target file's content hash when answered. */
  targets: { file: string; line: number; character: number; hash: string }[];
}

interface CacheFile {
  /** file -> { key of the file's state and server, answers by "line:col" }. */
  files: Record<string, { key: string; answers: Record<string, CachedAnswer> }>;
}

const CACHE_FILE = "lsp-cache.json";
const SKIM_DIR = ".skim";

export interface LspResult {
  edges: EdgeFact[];
  /** Scope edges superseded by an LSP answer (fromId|toId|kind|line). */
  superseded: Set<string>;
  caveats: string[];
  /** Requests sent to language servers in this run (initialize and shutdown included). */
  requests: number;
}

export function edgeKey(e: Pick<EdgeFact, "fromId" | "toId" | "kind"> & { line: number }): string {
  return `${e.fromId}|${e.toId}|${e.kind}|${e.line}`;
}

/** The LSP settings and server identities that change extraction results, for the index salt ("" when off). */
export function lspSalt(config: LspConfig): string {
  if (!config.enabled) return "";
  const servers = (Object.keys(LSP_LANGUAGES) as LspLanguage[]).map((lang) => serverIdentity(config.servers[lang]?.command ?? DEFAULT_SERVERS[lang]));
  return JSON.stringify([config.servers, servers]);
}

/** Identity of a server binary without starting it: command, resolved path, size and mtime. */
function serverIdentity(command: readonly string[]): string | null {
  const bin = Bun.which(command[0]!);
  if (bin === null) return null;
  const st = statSync(bin);
  return JSON.stringify([command, bin, st.size, st.mtimeMs]);
}

/**
 * Asks language servers for the definition at each site, maps the answer to a project symbol and returns
 * "lsp" edges. Answers are cached in <workspace>/.skim/lsp-cache.json per file, keyed by the file's content
 * hash and the server identity, and per position, so unchanged files make no requests; an answer is reused
 * only while every file it points into keeps the content hash it was answered for.
 */
export async function resolveWithLsp(config: LspConfig, workspaceRoot: string, project: LspProject, sites: readonly LspSite[]): Promise<LspResult> {
  const result: LspResult = { edges: [], superseded: new Set(), caveats: [], requests: 0 };
  if (!config.enabled || sites.length === 0) return result;
  const cachePath = join(workspaceRoot, SKIM_DIR, CACHE_FILE);
  const cache = readCache(cachePath);
  const byLang = new Map<LspLanguage, LspSite[]>();
  for (const s of sites) {
    const lang = project.language(s.file);
    if (lang === undefined || !(lang in LSP_LANGUAGES)) continue;
    const list = byLang.get(lang as LspLanguage);
    if (list) list.push(s);
    else byLang.set(lang as LspLanguage, [s]);
  }
  for (const lang of [...byLang.keys()].sort()) {
    const command = config.servers[lang]?.command ?? DEFAULT_SERVERS[lang];
    const identity = serverIdentity(command);
    if (identity === null) {
      result.caveats.push(`lsp: ${lang} server '${command[0]}' is not on PATH; ${lang} calls use scope resolution only`);
      continue;
    }
    await resolveLanguage(lang, command, identity, config, project, byLang.get(lang)!, cache, result);
  }
  writeCache(cachePath, cache);
  result.edges.sort((a, b) => (edgeKey({ ...a, line: a.provenance.startLine }) < edgeKey({ ...b, line: b.provenance.startLine }) ? -1 : 1));
  return result;
}

async function resolveLanguage(
  lang: LspLanguage,
  command: readonly string[],
  identity: string,
  config: LspConfig,
  project: LspProject,
  sites: readonly LspSite[],
  cache: CacheFile,
  result: LspResult,
): Promise<void> {
  const byFile = new Map<string, LspSite[]>();
  for (const s of sites) {
    const list = byFile.get(s.file);
    if (list) list.push(s);
    else byFile.set(s.file, [s]);
  }
  let client: LspClient | null = null;
  let failure: string | null = null;
  const start = async (): Promise<LspClient | null> => {
    if (client || failure !== null) return client;
    const c = new LspClient(command, project.root, config.timeoutMs);
    client = c;
    try {
      await c.initialize(pathToFileURL(project.root).href);
    } catch (err) {
      failure = describe(err, config.timeoutMs);
      c.kill(new Error(failure));
    }
    return failure === null ? c : null;
  };
  try {
    for (const file of [...byFile.keys()].sort()) {
      const key = sha256(JSON.stringify([identity, project.contentHash(file) ?? ""]));
      const entry = cache.files[file]?.key === key ? cache.files[file]! : { key, answers: {} };
      cache.files[file] = entry;
      const fileSites = byFile.get(file)!;
      const uri = pathToFileURL(project.absPath(file)).href;
      let opened = false;
      const missing = fileSites.filter((s) => !valid(entry.answers[pos(s)], project));
      if (missing.length > 0 && failure === null) {
        const c = await start();
        if (c) {
          c.didOpen(uri, LSP_LANGUAGES[lang], readFileSync(project.absPath(file), "utf8"));
          opened = true;
          const queue = [...new Map(missing.map((s) => [pos(s), s])).values()];
          const worker = async () => {
            for (let s = queue.shift(); s !== undefined && failure === null; s = queue.shift()) {
              try {
                const locs = await c.definition(uri, { line: s.nameLine, character: s.nameCol });
                entry.answers[pos(s)] = { targets: toTargets(locs, project) };
              } catch (err) {
                failure = describe(err, config.timeoutMs);
              }
            }
          };
          await Promise.all(Array.from({ length: Math.min(config.concurrency, queue.length) }, worker));
          if (opened) c.notify("textDocument/didClose", { textDocument: { uri } });
        }
      }
      for (const s of fileSites) {
        const answer = entry.answers[pos(s)];
        if (answer && valid(answer, project)) addEdges(s, answer, project, result);
      }
    }
  } finally {
    if (client) {
      const c: LspClient = client;
      await c.close();
      result.requests += c.requests;
    }
  }
  if (failure !== null) result.caveats.push(`lsp: ${lang} server '${command[0]}' failed (${failure}); remaining ${lang} calls use scope resolution only`);
}

function describe(err: unknown, timeoutMs: number): string {
  if (err instanceof LspTimeoutError) return `no answer within ${timeoutMs} ms, killed`;
  return err instanceof Error ? err.message : String(err);
}

const pos = (s: LspSite) => `${s.nameLine}:${s.nameCol}`;

function toTargets(locs: readonly LspLocation[], project: LspProject): CachedAnswer["targets"] {
  const out: CachedAnswer["targets"] = [];
  for (const l of locs) {
    if (!l.uri.startsWith("file:")) continue;
    let abs = fileURLToPath(l.uri);
    let file = project.fromAbsolute(abs);
    if (file === null && existsSync(abs)) {
      abs = realpathSync(abs);
      file = project.fromAbsolute(abs);
    }
    const hash = file === null ? undefined : project.contentHash(file);
    if (file === null || hash === undefined) continue;
    out.push({ file, line: l.range.start.line, character: l.range.start.character, hash });
  }
  return out;
}

/** An answer is usable while every target file still has the content it was answered for. */
function valid(answer: CachedAnswer | undefined, project: LspProject): answer is CachedAnswer {
  return answer !== undefined && answer.targets.every((t) => project.contentHash(t.file) === t.hash);
}

/** The innermost symbol whose range contains the position (0-based line and character). */
function symbolAt(symbols: readonly SymbolFact[], line: number, character: number): SymbolFact | null {
  const l = line + 1;
  const c = character + 1;
  let best: SymbolFact | null = null;
  for (const s of symbols) {
    if (s.kind === "module") continue;
    const r = s.range;
    const after = l > r.startLine || (l === r.startLine && c >= r.startCol);
    const before = l < r.endLine || (l === r.endLine && c < r.endCol);
    if (!after || !before) continue;
    if (!best || r.startLine > best.range.startLine || (r.startLine === best.range.startLine && r.startCol >= best.range.startCol)) best = s;
  }
  return best;
}

function addEdges(site: LspSite, answer: CachedAnswer, project: LspProject, result: LspResult): void {
  const targets = answer.targets.map((t) => symbolAt(project.symbols(t.file), t.line, t.character)).filter((s): s is SymbolFact => s !== null && s.id !== site.fromId);
  if (targets.length === 0) return;
  for (const r of site.replaces) result.superseded.add(edgeKey({ fromId: site.fromId, toId: r.toId, kind: r.kind, line: site.line }));
  for (const t of targets) {
    result.edges.push({
      fromId: site.fromId,
      toId: t.id,
      kind: t.kind === "class" ? "instantiates" : "calls",
      provenance: { source: "lsp", file: site.file, startLine: site.line, endLine: site.line, confidence: LSP_CONFIDENCE, detail: "textDocument/definition" },
    });
  }
}

/** What a references query needs from the workspace. */
export interface LspFiles {
  /** Absolute root of the workspace project owning the file (the server's workspace folder). */
  root: string;
  absPath(file: string): string;
  fromAbsolute(path: string): string | null;
}

export interface LspReferences {
  /** Logical path and 0-based position of each reference the server reported inside the workspace. */
  locations: { file: string; line: number; character: number }[];
  caveats: string[];
}

/**
 * textDocument/references at a symbol's name (opt-in, at query time, not cached: the answer depends on every
 * file of the project). A missing, failing or slow server is a caveat and yields no locations.
 */
export async function lspReferences(config: LspConfig, lang: string, files: LspFiles, file: string, line: number, character: number): Promise<LspReferences> {
  if (!config.enabled || !(lang in LSP_LANGUAGES)) return { locations: [], caveats: [] };
  const language = lang as LspLanguage;
  const command = config.servers[language]?.command ?? DEFAULT_SERVERS[language];
  if (serverIdentity(command) === null) return { locations: [], caveats: [`lsp: ${language} server '${command[0]}' is not on PATH; references come from the index only`] };
  const client = new LspClient(command, files.root, config.timeoutMs);
  try {
    await client.initialize(pathToFileURL(files.root).href);
    const uri = pathToFileURL(files.absPath(file)).href;
    client.didOpen(uri, LSP_LANGUAGES[language], readFileSync(files.absPath(file), "utf8"));
    const locs = await client.references(uri, { line, character });
    const out: LspReferences["locations"] = [];
    for (const l of locs) {
      if (!l.uri.startsWith("file:")) continue;
      let abs = fileURLToPath(l.uri);
      let logical = files.fromAbsolute(abs);
      if (logical === null && existsSync(abs)) {
        abs = realpathSync(abs);
        logical = files.fromAbsolute(abs);
      }
      if (logical !== null) out.push({ file: logical, line: l.range.start.line, character: l.range.start.character });
    }
    return { locations: out, caveats: [] };
  } catch (err) {
    const why = describe(err, config.timeoutMs);
    client.kill(new Error(why));
    return { locations: [], caveats: [`lsp: ${language} server '${command[0]}' failed (${why}); references come from the index only`] };
  } finally {
    await client.close();
  }
}

function readCache(path: string): CacheFile {
  if (!existsSync(path)) return { files: {} };
  try {
    const parsed = JSON.parse(readFileSync(path, "utf8")) as CacheFile;
    return parsed && typeof parsed.files === "object" ? parsed : { files: {} };
  } catch {
    // a corrupt cache only costs requests
    return { files: {} };
  }
}

function writeCache(path: string, cache: CacheFile): void {
  mkdirSync(dirname(path), { recursive: true });
  const files = Object.fromEntries(Object.entries(cache.files).sort(([a], [b]) => (a < b ? -1 : 1)));
  writeFileSync(path, JSON.stringify({ files }));
}
