import { findingId, type FindingFact, type Severity } from "../model.ts";
import { readText, workspaceFiles } from "../nav/files.ts";
import { importEdges } from "../rules/imports.ts";
import type { CallGraph } from "../slice/graph.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { isLockfile, parseLockfile, type Ecosystem, type LockedPackage } from "./lockfiles.ts";
import { fetchVulns, fixedVersions, OsvCache, queryPackages, severityOf, type OsvStats, type VulnSeverity } from "./osv.ts";

/**
 * reachable: a project module imports the package and code in that module is reached from an entry point;
 * imported: imported, but no entry point reaches the importing modules; not-imported: no project module imports
 * it by that name (a transitive dependency, or an import name that differs from the package name).
 */
type Reachability = "reachable" | "imported" | "not-imported";

const SEVERITY: Record<VulnSeverity["level"], Severity> = { critical: "error", high: "error", moderate: "warning", low: "note", unknown: "note" };

/** Pinned packages of every discovered lockfile, sorted by file and line. */
function lockedPackages(ws: Workspace): LockedPackage[] {
  return workspaceFiles(ws)
    .filter(isLockfile)
    .flatMap((file) => {
      const text = readText(ws, file);
      return text === null ? [] : parseLockfile(file, text);
    });
}

/** The import names a package is used under: npm and crates exact (crates with _), PyPI normalized, Go by module prefix. */
function importMatcher(ecosystem: Ecosystem, name: string): (imported: string) => boolean {
  const norm = (s: string) => s.toLowerCase().replace(/[-_.]+/g, "_");
  switch (ecosystem) {
    case "npm":
      return (i) => i === name;
    case "Go":
      return (i) => i === name || i.startsWith(`${name}/`);
    case "crates.io":
      return (i) => i === name.replace(/-/g, "_");
    case "PyPI":
    case "RubyGems":
      return (i) => norm(i.split(/[./]/)[0]!) === norm(name);
  }
}

/** Files with code reached from any entry point (the entry points' own files included). */
function reachedFiles(graph: CallGraph): Set<string> {
  const out = new Set<string>();
  for (const e of graph.allEntryPoints()) {
    for (const r of graph.traverse(e.symbolId, "callees", DEFAULT_DEPTH)) out.add(r.id.slice(0, r.id.indexOf("#")));
  }
  return out;
}

function reachability(store: Store, pkg: LockedPackage, reached: () => Set<string>): { state: Reachability; importers: string[] } {
  const matches = importMatcher(pkg.ecosystem, pkg.name);
  const importers = [...new Set(importEdges(store.listEdges("imports")).filter((e) => e.toPackage !== undefined && matches(e.toPackage)).map((e) => e.from))].sort();
  if (importers.length === 0) return { state: "not-imported", importers };
  const files = reached();
  return { state: importers.some((f) => files.has(f)) ? "reachable" : "imported", importers };
}

/**
 * Vulnerability findings from the OSV cache only (no network): every locked package with a cached query result,
 * one finding per OSV id, with severity, fixed versions and reachability. Packages without a cached result are
 * reported by audit's caveat, not guessed.
 */
export function vulnFindings(ws: Workspace, store: Store, graph: CallGraph, cacheRoot: string): FindingFact[] {
  const cache = new OsvCache(cacheRoot);
  let reached: Set<string> | undefined;
  const lazyReached = () => (reached ??= reachedFiles(graph));
  const out: FindingFact[] = [];
  for (const pkg of lockedPackages(ws)) {
    const result = cache.query(pkg);
    if (!result || result.ids.length === 0) continue;
    const reach = reachability(store, pkg, lazyReached);
    for (const id of result.ids) {
      const record = cache.vuln(id);
      if (!record) continue;
      const v = record.vuln;
      const sev = severityOf(v);
      const fixed = fixedVersions(v, pkg);
      const ruleId = `vuln:${id}`;
      const location = { file: pkg.file, startLine: pkg.line, endLine: pkg.line };
      const where = reach.state === "reachable" ? `reachable: imported by ${reach.importers.join(", ")}, which entry points reach` : reach.state === "imported" ? `imported by ${reach.importers.join(", ")}, not reached from an entry point` : "not imported by project code (transitive or differently named)";
      out.push({
        id: findingId(ruleId, location, [`${pkg.ecosystem}:${pkg.name}@${pkg.version}`]),
        ruleId,
        severity: SEVERITY[sev.level],
        message: `${pkg.name} ${pkg.version} (${pkg.ecosystem}): ${v.summary ?? id} [${sev.level}]; ${fixed.length > 0 ? `fixed in ${fixed.join(", ")}` : "no fixed version"}; ${where}`,
        location,
        evidence: {
          package: { ecosystem: pkg.ecosystem, name: pkg.name, version: pkg.version },
          osv: { id, aliases: v.aliases ?? [], summary: v.summary ?? null, modified: v.modified ?? null, url: `https://osv.dev/vulnerability/${id}` },
          severity: sev,
          fixed,
          reachability: reach.state,
          importers: reach.importers,
          fetchedAt: result.fetchedAt,
          provenance: { source: "scan", confidence: 1, detail: "OSV" },
        },
      });
    }
  }
  return out;
}

interface AuditRun {
  packages: LockedPackage[];
  stats: OsvStats;
  /** Oldest fetch time of the query results used. */
  oldestFetch: string | null;
}

/** Queries OSV for every locked package (cache first unless refresh) and caches every vulnerability record. */
export async function runAudit(ws: Workspace, refresh: boolean): Promise<AuditRun> {
  const packages = lockedPackages(ws);
  const cache = new OsvCache(ws.root);
  const stats: OsvStats = { batchRequests: 0, vulnRequests: 0 };
  const results = await queryPackages(cache, packages, refresh, stats);
  await fetchVulns(cache, results.flatMap((r) => r.ids), refresh, stats);
  const times = results.map((r) => r.fetchedAt).sort();
  return { packages, stats, oldestFetch: times[0] ?? null };
}

