import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { isTypeScriptFamily } from "../lang/registry.ts";
import { findingId, MODULE_NAME, type FindingFact, type SymbolFact } from "../model.ts";
import { readText, workspaceFiles } from "../nav/files.ts";
import { displayTarget } from "../slice/target.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { RulesConfig } from "./config.ts";
import { importEdges } from "./imports.ts";

/**
 * knip-style dead code rules. unused:file: a TS/JS or Python file that no entry file reaches through imports.
 * unused:export: a top-level TS/JS export that no other file references (calls, reads, types, imports and
 * re-exports all count, from the checker's reference facts). unused:dependency: a package.json dependency that no
 * file imports, no script runs, and no config file names. Entry files: package.json main/module/exports/bin and
 * the files its scripts run, pyproject scripts, files with entry points (routes, consumers, ...), test files,
 * conventional names (index, main, cli, server, app, *.config.*, __main__, __init__, manage, wsgi, asgi) and
 * the entries regexes of .skim-rules.yaml.
 */

const DEFAULT_ENTRIES = new RegExp(
  [
    "(^|/)(index|main|cli|server|app)\\.[cm]?[jt]sx?$",
    "\\.d\\.[cm]?ts$",
    "(^|/)[^/]+\\.config\\.[cm]?[jt]s$",
    "(^|/)(__main__|__init__|main|app|cli|server|manage|wsgi|asgi|setup|conftest)\\.py$",
  ].join("|"),
);
const DECLARATION = /\.d\.[cm]?ts$/;
const EXPORT_KINDS = new Set<SymbolFact["kind"]>(["function", "arrow", "class", "interface", "type", "enum", "variable"]);
const DEPENDENCY_FIELDS = ["dependencies", "devDependencies", "optionalDependencies"] as const;
/** Config-file shorthands: "react" in an ESLint config names eslint-plugin-react. */
const SHORTHAND = /^(?:eslint-plugin-|eslint-config-|prettier-plugin-|babel-preset-|babel-plugin-|@babel\/preset-|@babel\/plugin-)(.+)$/;
const UNUSED_CAVEAT = "static imports and references only: files loaded by computed paths, reflection or framework conventions skim does not know are not seen";

type Json = Record<string, unknown>;

function readJson(path: string): Json | null {
  if (!existsSync(path)) return null;
  try {
    const v: unknown = JSON.parse(readFileSync(path, "utf8"));
    return v !== null && typeof v === "object" && !Array.isArray(v) ? (v as Json) : null;
  } catch {
    return null;
  }
}

function strings(v: unknown): string[] {
  if (typeof v === "string") return [v];
  if (v !== null && typeof v === "object") return Object.values(v).flatMap(strings);
  return [];
}

function keysOf(json: Json, field: string): string[] {
  const v = json[field];
  return v !== null && typeof v === "object" ? Object.keys(v) : [];
}

interface Manifest {
  /** Logical path of the package.json and its directory prefix ("" or "dir/"). */
  path: string;
  dir: string;
  json: Json;
  text: string;
}

function manifests(ws: Workspace, files: readonly string[]): Manifest[] {
  return files
    .filter((f) => f === "package.json" || f.endsWith("/package.json"))
    .flatMap((path) => {
      const text = readText(ws, path);
      let json: unknown;
      try {
        json = text === null ? null : JSON.parse(text);
      } catch {
        return [];
      }
      if (json === null || typeof json !== "object" || Array.isArray(json)) return [];
      return [{ path, dir: path.slice(0, -"package.json".length), json: json as Json, text: text! }];
    });
}

/** A path named by a manifest, as an existing workspace file: as written, or its source under src/ for a build output. */
function sourceOf(dir: string, rel: string, known: ReadonlySet<string>): string | null {
  const clean = rel.replace(/^\.\//, "");
  const direct = dir + clean;
  if (known.has(direct)) return direct;
  const stem = clean.replace(/^(dist|build|lib|out)\//, "src/").replace(/\.(d\.)?[cm]?[jt]sx?$/, "");
  for (const ext of [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"]) if (known.has(dir + stem + ext)) return dir + stem + ext;
  for (const ext of ["/index.ts", "/index.js"]) if (known.has(dir + clean.replace(/\/$/, "") + ext)) return dir + clean.replace(/\/$/, "") + ext;
  return null;
}

/** Words of package.json scripts, split at whitespace and shell operators. */
function scriptWords(json: Json): string[] {
  return strings(json.scripts).flatMap((s) => s.split(/[\s;&|()<>="'`]+/)).filter((w) => w !== "");
}

function manifestEntries(m: Manifest, known: ReadonlySet<string>): string[] {
  const named = [...strings(m.json.main), ...strings(m.json.module), ...strings(m.json.exports), ...strings(m.json.bin), ...strings(m.json.browser)];
  return [...named, ...scriptWords(m.json)].map((p) => sourceOf(m.dir, p, known)).filter((p): p is string => p !== null);
}

/** Files named by "pkg.module:function" console scripts in pyproject.toml files. */
function pyprojectEntries(ws: Workspace, files: readonly string[], known: ReadonlySet<string>): string[] {
  const out: string[] = [];
  for (const path of files.filter((f) => f === "pyproject.toml" || f.endsWith("/pyproject.toml"))) {
    const dir = path.slice(0, -"pyproject.toml".length);
    for (const m of (readText(ws, path) ?? "").matchAll(/=\s*["']([A-Za-z_][\w.]*):[\w.]+["']/g)) {
      const mod = m[1]!.replace(/\./g, "/");
      const hit = [`${dir}${mod}.py`, `${dir}${mod}/__init__.py`, `${dir}src/${mod}.py`, `${dir}src/${mod}/__init__.py`].find((f) => known.has(f));
      if (hit) out.push(hit);
    }
  }
  return out;
}

/** 1-based line of the first occurrence of a quoted key in a text; 1 when absent. */
function lineOfKey(text: string, key: string): number {
  const at = text.indexOf(JSON.stringify(key));
  return at < 0 ? 1 : text.slice(0, at).split("\n").length;
}

export function unusedFindings(ws: Workspace, store: Store, config: RulesConfig): FindingFact[] {
  const { unusedExport, unusedFile, unusedDependency } = config;
  if (!unusedExport && !unusedFile && !unusedDependency) return [];
  const all = workspaceFiles(ws);
  const known = new Set(all);
  const tests = new RegExp(config.testFiles);
  const extra = config.entries.map((r) => new RegExp(r));
  const pkgs = manifests(ws, all);
  const edges = importEdges(store);
  const analyzed = new Set(store.listSymbols().filter((s) => s.kind === "module").map((s) => s.file));
  const files = store.listFiles().filter((f) => analyzed.has(f.path) && (isTypeScriptFamily(f.language) || f.language === "python"));

  const entries = new Set<string>([...pkgs.flatMap((m) => manifestEntries(m, known)), ...pyprojectEntries(ws, all, known)]);
  for (const ep of store.listEntryPoints()) entries.add(ep.symbolId.slice(0, ep.symbolId.indexOf("#")));
  for (const f of files) if (tests.test(f.path) || DEFAULT_ENTRIES.test(f.path) || extra.some((re) => re.test(f.path))) entries.add(f.path);

  const next = new Map<string, string[]>();
  for (const e of edges) {
    if (!e.toFile || e.toFile === e.from) continue;
    const list = next.get(e.from);
    if (list) list.push(e.toFile);
    else next.set(e.from, [e.toFile]);
  }
  const reached = new Set(entries);
  const queue = [...entries];
  while (queue.length > 0) for (const to of next.get(queue.pop()!) ?? []) if (!reached.has(to)) reached.add(to), queue.push(to);
  const unreachable = files.filter((f) => !reached.has(f.path)).map((f) => f.path);
  const entryCount = entries.size;

  const out: FindingFact[] = [];
  if (unusedFile) {
    for (const file of unreachable) {
      const loc = { file, startLine: 1, endLine: 1 };
      out.push({
        id: findingId("unused:file", loc, [`${file}#${MODULE_NAME}`]),
        ruleId: "unused:file",
        severity: unusedFile.severity,
        message: `${file} is not reached through imports from any entry file (${entryCount} entry files: package.json entries and scripts, entry points, tests, conventional names, entries in .skim-rules.yaml)`,
        location: loc,
        evidence: { file, importedBy: edges.filter((e) => e.toFile === file && e.from !== file).map((e) => e.from).sort(), provenance: { source: "rule", confidence: 0.8, detail: UNUSED_CAVEAT } },
      });
    }
  }

  if (unusedExport) {
    const fileOf = new Map(store.listSymbols().map((s) => [s.id, s.file]));
    const used = new Set<string>();
    for (const r of store.listRefs()) if (r.provenance.file !== fileOf.get(r.toId)) used.add(r.toId);
    for (const e of store.listEdges()) if (e.kind !== "imports" && e.provenance.file !== fileOf.get(e.toId)) used.add(e.toId);
    for (const ep of store.listEntryPoints()) used.add(ep.symbolId);
    const skip = new Set([...entries, ...unreachable]);
    for (const s of store.listSymbols()) {
      if (!s.exported || !EXPORT_KINDS.has(s.kind) || s.id.slice(s.file.length + 1).includes(".")) continue;
      if (!isTypeScriptFamily(files.find((f) => f.path === s.file)?.language ?? null) || skip.has(s.file) || DECLARATION.test(s.file) || used.has(s.id)) continue;
      const loc = { file: s.file, startLine: s.range.startLine, endLine: s.range.startLine };
      out.push({
        id: findingId("unused:export", loc, [s.id]),
        ruleId: "unused:export",
        severity: unusedExport.severity,
        message: `${s.kind} ${s.name} is exported from ${s.file} but no other file uses it: remove the export, or the code if nothing uses it`,
        location: loc,
        evidence: { symbol: displayTarget(s.id), kind: s.kind, provenance: { source: "type", confidence: 0.9, detail: UNUSED_CAVEAT } },
      });
    }
  }

  if (unusedDependency) {
    for (const m of pkgs) {
      const owned = (file: string) => file.startsWith(m.dir) && !pkgs.some((o) => o !== m && o.dir.length > m.dir.length && o.dir.startsWith(m.dir) && file.startsWith(o.dir));
      const imported = new Set(edges.filter((e) => e.toPackage !== undefined && owned(e.from)).map((e) => e.toPackage!));
      const absDir = dirname(ws.absPath(m.path));
      const tsTypes = strings((readJson(join(absDir, "tsconfig.json"))?.compilerOptions as Json | undefined)?.types);
      const words = new Set(scriptWords(m.json));
      const configs = all
        .filter((f) => f.startsWith(m.dir) && !f.slice(m.dir.length).includes("/") && /(rc|config)/i.test(f.slice(m.dir.length)) && f !== m.path)
        .map((f) => readText(ws, f) ?? "")
        .join("\n");
      const bins = (pkg: string): string[] => {
        const json = readJson(join(absDir, "node_modules", pkg, "package.json"));
        if (!json) return [];
        return typeof json.bin === "string" ? [pkg.replace(/^@[^/]+\//, "")] : keysOf(json, "bin");
      };
      const isUsed = (pkg: string): boolean => {
        if (imported.has(pkg) || tsTypes.includes(pkg)) return true;
        const typed = /^@types\/(.+)$/.exec(pkg)?.[1];
        if (typed !== undefined) {
          const of = typed.includes("__") ? `@${typed.replace("__", "/")}` : typed;
          if (imported.has(of) || tsTypes.includes(typed) || (typed === "node" && [...imported].some((p) => p.startsWith("node:")))) return true;
        }
        if (words.has(pkg) || bins(pkg).some((b) => words.has(b))) return true;
        const short = SHORTHAND.exec(pkg)?.[1];
        return configs.includes(`"${pkg}"`) || configs.includes(`'${pkg}'`) || (short !== undefined && (configs.includes(`"${short}"`) || configs.includes(`'${short}'`)));
      };
      for (const field of DEPENDENCY_FIELDS) {
        for (const pkg of keysOf(m.json, field).sort()) {
          if (isUsed(pkg)) continue;
          const line = lineOfKey(m.text, pkg);
          const loc = { file: m.path, startLine: line, endLine: line };
          out.push({
            id: findingId("unused:dependency", loc, [`ext:${pkg}#${MODULE_NAME}`]),
            ruleId: "unused:dependency",
            severity: unusedDependency.severity,
            message: `${pkg} is listed in ${field} of ${m.path} but no file imports it, no script runs it and no config file names it`,
            location: loc,
            evidence: { package: pkg, field, manifest: m.path, provenance: { source: "rule", confidence: 0.8, detail: UNUSED_CAVEAT } },
          });
        }
      }
    }
  }
  return out;
}
