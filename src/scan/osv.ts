import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { z } from "zod";
import { sha256 } from "../model.ts";
import { SKIM_DIR } from "../store/db.ts";
import type { Ecosystem } from "./lockfiles.ts";

export const OSV_URL = "https://api.osv.dev";
/** OSV accepts at most 1000 queries per batch. */
const BATCH = 1000;
const TIMEOUT_MS = 30_000;

export class OsvError extends Error {}

export interface PackageQuery {
  ecosystem: Ecosystem;
  name: string;
  version: string;
}

export interface QueryResult extends PackageQuery {
  /** Sorted OSV ids affecting this version. */
  ids: string[];
  fetchedAt: string;
}

const VulnSchema = z
  .object({
    id: z.string(),
    summary: z.string().optional(),
    details: z.string().optional(),
    aliases: z.array(z.string()).optional(),
    modified: z.string().optional(),
    severity: z.array(z.object({ type: z.string(), score: z.string() })).optional(),
    database_specific: z.record(z.string(), z.unknown()).optional(),
    affected: z
      .array(
        z.object({
          package: z.object({ ecosystem: z.string(), name: z.string() }).partial().optional(),
          ranges: z.array(z.object({ type: z.string(), events: z.array(z.record(z.string(), z.string())) })).optional(),
          versions: z.array(z.string()).optional(),
        }),
      )
      .optional(),
  })
  .loose();

export type OsvVuln = z.infer<typeof VulnSchema>;

export interface CachedVuln {
  vuln: OsvVuln;
  fetchedAt: string;
}

const BatchSchema = z.object({
  results: z.array(z.object({ vulns: z.array(z.object({ id: z.string() })).optional(), next_page_token: z.string().optional() }).loose()),
});

/** Cache under <root>/.skim/osv: vulns/<id>.json and queries/<sha256(ecosystem, name, version)>.json. */
export class OsvCache {
  readonly dir: string;
  constructor(root: string) {
    this.dir = join(root, SKIM_DIR, "osv");
  }

  private static queryKey(q: PackageQuery): string {
    return sha256(`${q.ecosystem}\0${q.name}\0${q.version}`);
  }

  private read<T>(path: string): T | null {
    if (!existsSync(path)) return null;
    try {
      return JSON.parse(readFileSync(path, "utf8")) as T;
    } catch {
      return null; // a torn or foreign file is a cache miss
    }
  }

  private write(path: string, value: unknown): void {
    mkdirSync(join(path, ".."), { recursive: true });
    const tmp = `${path}.${process.pid}.tmp`;
    writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`);
    renameSync(tmp, path);
  }

  query(q: PackageQuery): QueryResult | null {
    return this.read<QueryResult>(join(this.dir, "queries", `${OsvCache.queryKey(q)}.json`));
  }

  putQuery(r: QueryResult): void {
    this.write(join(this.dir, "queries", `${OsvCache.queryKey(r)}.json`), r);
  }

  vuln(id: string): CachedVuln | null {
    return this.read<CachedVuln>(join(this.dir, "vulns", `${safeId(id)}.json`));
  }

  putVuln(v: CachedVuln): void {
    this.write(join(this.dir, "vulns", `${safeId(v.vuln.id)}.json`), v);
  }
}

function safeId(id: string): string {
  return id.replace(/[^\w.-]/g, "_");
}

/** The OSV base URL: SKIM_OSV_URL (tests, mirrors) or the public API. */
export function osvBaseUrl(): string {
  return (process.env.SKIM_OSV_URL?.trim() || OSV_URL).replace(/\/+$/, "");
}

async function request(url: string, init: RequestInit): Promise<unknown> {
  let res: Response;
  try {
    res = await fetch(url, { ...init, signal: AbortSignal.timeout(TIMEOUT_MS) });
  } catch (err) {
    throw new OsvError(`OSV request to ${url} failed: ${err instanceof Error ? err.message : String(err)}`);
  }
  const text = await res.text();
  if (!res.ok) throw new OsvError(`OSV request to ${url} failed with HTTP ${res.status}: ${text.slice(0, 300)}`);
  try {
    return JSON.parse(text);
  } catch {
    throw new OsvError(`OSV response from ${url} is not JSON: ${text.slice(0, 300)}`);
  }
}

/** Network calls made by one audit run. */
export interface OsvStats {
  batchRequests: number;
  vulnRequests: number;
}

/**
 * Vulnerability ids for each package: cached query results unless refresh, the rest through
 * POST /v1/querybatch (1000 per batch, following next_page_token), stored in the cache.
 */
export async function queryPackages(cache: OsvCache, packages: readonly PackageQuery[], refresh: boolean, stats: OsvStats): Promise<QueryResult[]> {
  const out = new Map<string, QueryResult>();
  const key = (q: PackageQuery) => `${q.ecosystem}\0${q.name}\0${q.version}`;
  const todo: PackageQuery[] = [];
  for (const q of packages) {
    if (out.has(key(q)) || todo.some((t) => key(t) === key(q))) continue;
    const hit = refresh ? null : cache.query(q);
    if (hit) out.set(key(q), hit);
    else todo.push(q);
  }
  const base = osvBaseUrl();
  for (let i = 0; i < todo.length; i += BATCH) {
    let pending = todo.slice(i, i + BATCH).map((q) => ({ q, ids: new Set<string>(), token: undefined as string | undefined }));
    while (pending.length > 0) {
      stats.batchRequests++;
      const body = {
        queries: pending.map((p) => ({ package: { ecosystem: p.q.ecosystem, name: p.q.name }, version: p.q.version, ...(p.token ? { page_token: p.token } : {}) })),
      };
      const parsed = BatchSchema.safeParse(await request(`${base}/v1/querybatch`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) }));
      if (!parsed.success || parsed.data.results.length !== pending.length) throw new OsvError(`unexpected OSV querybatch response from ${base}`);
      const fetchedAt = new Date().toISOString();
      const again: typeof pending = [];
      parsed.data.results.forEach((r, j) => {
        const p = pending[j]!;
        for (const v of r.vulns ?? []) p.ids.add(v.id);
        if (r.next_page_token) again.push({ ...p, token: r.next_page_token });
        else {
          const result: QueryResult = { ...p.q, ids: [...p.ids].sort(), fetchedAt };
          cache.putQuery(result);
          out.set(key(p.q), result);
        }
      });
      pending = again;
    }
  }
  return packages.map((q) => out.get(key(q))!);
}

/** Full records for the ids: cached unless refresh, else GET /v1/vulns/<id>. */
export async function fetchVulns(cache: OsvCache, ids: readonly string[], refresh: boolean, stats: OsvStats): Promise<Map<string, CachedVuln>> {
  const out = new Map<string, CachedVuln>();
  const base = osvBaseUrl();
  for (const id of [...new Set(ids)].sort()) {
    const hit = refresh ? null : cache.vuln(id);
    if (hit) {
      out.set(id, hit);
      continue;
    }
    stats.vulnRequests++;
    const parsed = VulnSchema.safeParse(await request(`${base}/v1/vulns/${encodeURIComponent(id)}`, { method: "GET" }));
    if (!parsed.success) throw new OsvError(`unexpected OSV record for ${id} from ${base}`);
    const v = { vuln: parsed.data, fetchedAt: new Date().toISOString() };
    cache.putVuln(v);
    out.set(id, v);
  }
  return out;
}

// ---------------------------------------------------------------- severity

const CVSS3: Record<string, Record<string, number>> = {
  AV: { N: 0.85, A: 0.62, L: 0.55, P: 0.2 },
  AC: { L: 0.77, H: 0.44 },
  UI: { N: 0.85, R: 0.62 },
  C: { H: 0.56, L: 0.22, N: 0 },
  I: { H: 0.56, L: 0.22, N: 0 },
  A: { H: 0.56, L: 0.22, N: 0 },
};

/** CVSS v3.x base score of a vector, or null when it is not a complete v3 vector. */
export function cvss3Score(vector: string): number | null {
  if (!/^CVSS:3\.[01]\//.test(vector)) return null;
  const m = Object.fromEntries(vector.split("/").slice(1).map((p) => p.split(":") as [string, string]));
  const changed = m.S === "C";
  const pr = { N: 0.85, L: changed ? 0.68 : 0.62, H: changed ? 0.5 : 0.27 }[m.PR as "N" | "L" | "H"];
  const get = (k: string) => CVSS3[k]?.[m[k] ?? ""];
  const [av, ac, ui, c, i, a] = ["AV", "AC", "UI", "C", "I", "A"].map(get);
  if ([av, ac, ui, c, i, a, pr].some((x) => x === undefined) || (m.S !== "U" && m.S !== "C")) return null;
  const iss = 1 - (1 - c!) * (1 - i!) * (1 - a!);
  const impact = changed ? 7.52 * (iss - 0.029) - 3.25 * (iss - 0.02) ** 15 : 6.42 * iss;
  if (impact <= 0) return 0;
  const exploit = 8.22 * av! * ac! * pr! * ui!;
  const raw = Math.min(changed ? 1.08 * (impact + exploit) : impact + exploit, 10);
  return Math.ceil(Math.round(raw * 100000) / 10000) / 10;
}

export type VulnSeverity = { level: "critical" | "high" | "moderate" | "low" | "unknown"; source: string };

/** Severity from database_specific.severity (GitHub, PyPA), else the CVSS v3 vector. */
export function severityOf(v: OsvVuln): VulnSeverity {
  const db = v.database_specific?.severity;
  if (typeof db === "string") {
    const s = db.toLowerCase();
    if (s === "critical" || s === "high" || s === "low") return { level: s, source: `database_specific.severity ${db}` };
    if (s === "moderate" || s === "medium") return { level: "moderate", source: `database_specific.severity ${db}` };
  }
  for (const s of v.severity ?? []) {
    const score = s.type.startsWith("CVSS_V3") ? cvss3Score(s.score) : null;
    if (score === null) continue;
    const level = score >= 9 ? "critical" : score >= 7 ? "high" : score >= 4 ? "moderate" : "low";
    return { level, source: `CVSS ${score.toFixed(1)}` };
  }
  return { level: "unknown", source: "no severity in the OSV record" };
}

/** Versions that fix the vulnerability for this package, from the affected ranges. */
export function fixedVersions(v: OsvVuln, q: PackageQuery): string[] {
  const same = (a: string | undefined, b: string) => (a ?? "").toLowerCase() === b.toLowerCase();
  const out = new Set<string>();
  for (const a of v.affected ?? []) {
    if (!same(a.package?.ecosystem, q.ecosystem) || !same(a.package?.name, q.name)) continue;
    for (const r of a.ranges ?? []) for (const e of r.events) if (e.fixed) out.add(e.fixed);
  }
  return [...out].sort();
}
