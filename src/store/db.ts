import { Database } from "bun:sqlite";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import type {
  DependencyType,
  EdgeFact,
  EdgeKind,
  EffectFact,
  EffectKind,
  EntryPointFact,
  EntryPointKind,
  FileFact,
  FindingFact,
  ProjectFact,
  Provenance,
  ProvenanceSource,
  RefFact,
  RefKind,
  RouteFact,
  ServiceFact,
  Severity,
  SymbolFact,
  SymbolKind,
  VerdictFact,
  VerdictValue,
} from "../model.ts";
import type { Language } from "../lang/registry.ts";
import { DDL, SCHEMA_TABLES, SCHEMA_VERSION, TABLES, type TableName } from "./schema.ts";

export const SKIM_DIR = ".skim";

type Row = Record<string, string | number>;

interface ProvenanceRow {
  prov_source: string;
  prov_file: string;
  prov_start_line: number;
  prov_end_line: number;
  prov_confidence: number;
  prov_detail: string;
}

function provenanceParams(p: Provenance) {
  return {
    prov_source: p.source,
    prov_file: p.file,
    prov_start_line: p.startLine,
    prov_end_line: p.endLine,
    prov_confidence: p.confidence,
    prov_detail: p.detail,
  };
}

function toProvenance(r: ProvenanceRow): Provenance {
  return {
    source: r.prov_source as ProvenanceSource,
    file: r.prov_file,
    startLine: r.prov_start_line,
    endLine: r.prov_end_line,
    confidence: r.prov_confidence,
    detail: r.prov_detail,
  };
}

const PROV_COLS = "prov_source, prov_file, prov_start_line, prov_end_line, prov_confidence, prov_detail";
const PROV_VALS = "$prov_source, $prov_file, $prov_start_line, $prov_end_line, $prov_confidence, $prov_detail";
const PROV_SET =
  "prov_source = excluded.prov_source, prov_file = excluded.prov_file, prov_start_line = excluded.prov_start_line, " +
  "prov_end_line = excluded.prov_end_line, prov_confidence = excluded.prov_confidence, prov_detail = excluded.prov_detail";

interface FileRow {
  path: string;
  project: string;
  language: string;
  content_hash: string;
  merkle_hash: string;
}

function toFile(r: FileRow): FileFact {
  return { path: r.path, project: r.project, language: r.language as Language, contentHash: r.content_hash, merkleHash: r.merkle_hash };
}

/** What the indexer last saw of a file on disk (see file_stats in schema.ts). */
export interface FileStat {
  path: string;
  size: number;
  mtimeMs: number;
  checkedMs: number;
  depsKey: string;
  deps: string[];
}

interface FileStatRow {
  path: string;
  size: number;
  mtime_ms: number;
  checked_ms: number;
  deps_key: string;
  deps: string;
}

/** A reference or a non-import edge reduced to what a use of its target needs (see Store.listUses). */
export interface Use {
  source: "ref" | "edge";
  fromId: string;
  toId: string;
  /** RefKind for a reference, EdgeKind for an edge. */
  kind: string;
  /** The file the use is in. */
  file: string;
}

/** Check phases whose per-file results are cached (see check_cache in schema.ts). */
export type CheckPhase = "taint" | "pattern" | "scan";

export interface CheckCacheRow {
  file: string;
  inputHash: string;
  /** JSON array of the file's results. */
  results: string;
}

interface SymbolRow {
  id: string;
  kind: string;
  name: string;
  file: string;
  start_line: number;
  start_col: number;
  end_line: number;
  end_col: number;
  exported: number;
  signature: string;
  body_hash: string;
  decorators: string;
}

interface EdgeRow extends ProvenanceRow {
  from_id: string;
  to_id: string;
  kind: string;
  dependency_types: string;
}

interface RefRow extends ProvenanceRow {
  from_id: string;
  to_id: string;
  kind: string;
  start_line: number;
  start_col: number;
  end_line: number;
  end_col: number;
}

interface EffectRow extends ProvenanceRow {
  symbol_id: string;
  kind: string;
  target: string;
  operation: string;
  idempotent: number;
  start_line: number;
  start_col: number;
  end_line: number;
  end_col: number;
}

interface EntryPointRow extends ProvenanceRow {
  symbol_id: string;
  kind: string;
  retryable: number;
  detail: string;
}

interface ComponentRow extends ProvenanceRow {
  service: string;
  owner: string;
  system: string;
  lifecycle: string;
  provides_apis: string;
  consumes_apis: string;
}

interface RouteRow extends ProvenanceRow {
  service: string;
  method: string;
  path: string;
  handler_id: string;
  api: string;
  deprecated: number;
  schema_hash: string;
}

interface FindingRow {
  id: string;
  rule_id: string;
  severity: string;
  message: string;
  file: string;
  start_line: number;
  end_line: number;
  evidence: string;
}

interface VerdictRow {
  finding_id: string;
  input_hash: string;
  model: string;
  verdict: string;
  probability: number;
}

function toSymbol(r: SymbolRow): SymbolFact {
  return {
    id: r.id,
    kind: r.kind as SymbolKind,
    name: r.name,
    file: r.file,
    range: { startLine: r.start_line, startCol: r.start_col, endLine: r.end_line, endCol: r.end_col },
    exported: r.exported === 1,
    signature: r.signature,
    bodyHash: r.body_hash,
    decorators: r.decorators === "" ? [] : r.decorators.split(","),
  };
}

function toEdge(r: EdgeRow): EdgeFact {
  const kind = r.kind as EdgeKind;
  if (kind !== "imports") return { fromId: r.from_id, toId: r.to_id, kind, provenance: toProvenance(r) };
  const dependencyTypes = r.dependency_types === "" ? [] : (r.dependency_types.split(",") as DependencyType[]);
  return { fromId: r.from_id, toId: r.to_id, kind, dependencyTypes, provenance: toProvenance(r) };
}

function toRef(r: RefRow): RefFact {
  return {
    fromId: r.from_id,
    toId: r.to_id,
    kind: r.kind as RefKind,
    range: { startLine: r.start_line, startCol: r.start_col, endLine: r.end_line, endCol: r.end_col },
    provenance: toProvenance(r),
  };
}

function toEffect(r: EffectRow): EffectFact {
  return {
    symbolId: r.symbol_id,
    kind: r.kind as EffectKind,
    target: r.target,
    operation: r.operation,
    idempotent: r.idempotent === 1,
    callSite: { startLine: r.start_line, startCol: r.start_col, endLine: r.end_line, endCol: r.end_col },
    provenance: toProvenance(r),
  };
}

function toEntryPoint(r: EntryPointRow): EntryPointFact {
  return {
    symbolId: r.symbol_id,
    kind: r.kind as EntryPointKind,
    retryable: r.retryable === 1,
    detail: r.detail,
    provenance: toProvenance(r),
  };
}

function toRoute(r: RouteRow): RouteFact {
  return {
    service: r.service,
    method: r.method,
    path: r.path,
    handlerId: r.handler_id,
    api: r.api,
    deprecated: r.deprecated === 1,
    schemaHash: r.schema_hash,
    provenance: toProvenance(r),
  };
}

function toFinding(r: FindingRow): FindingFact {
  return {
    id: r.id,
    ruleId: r.rule_id,
    severity: r.severity as Severity,
    message: r.message,
    location: { file: r.file, startLine: r.start_line, endLine: r.end_line },
    evidence: JSON.parse(r.evidence),
  };
}

function toVerdict(r: VerdictRow): VerdictFact {
  return {
    findingId: r.finding_id,
    inputHash: r.input_hash,
    model: r.model,
    verdict: r.verdict as VerdictValue,
    probability: r.probability,
  };
}

const SYMBOL_ORDER = "ORDER BY file, start_line, start_col, id";
const EDGE_ORDER = "ORDER BY from_id, to_id, kind, prov_start_line";
const REF_ORDER = "ORDER BY prov_file, start_line, start_col, to_id";
const EFFECT_ORDER = "ORDER BY symbol_id, start_line, start_col, kind, target, operation";
const ENTRY_ORDER = "ORDER BY symbol_id, kind, detail";
/** Kinds an edge query filters on at most (the call graph's five); fewer repeat the first. */
const EDGE_KIND_SLOTS = 5;
const EDGES_FROM = `SELECT * FROM edges WHERE from_id = ? ${EDGE_ORDER}`;
const EDGES_TO = `SELECT * FROM edges WHERE to_id = ? ${EDGE_ORDER}`;
const EDGES_FROM_KINDS = `SELECT * FROM edges WHERE from_id = ? AND kind IN (?, ?, ?, ?, ?) ${EDGE_ORDER}`;
const EDGES_TO_KINDS = `SELECT * FROM edges WHERE to_id = ? AND kind IN (?, ?, ?, ?, ?) ${EDGE_ORDER}`;
const ROUTE_ORDER = "ORDER BY service, method, path, prov_file, prov_start_line";

/** Deterministic ORDER BY for full-table dumps, by primary key. */
const DUMP_ORDER: Record<TableName, string> = {
  projects: "ORDER BY name",
  files: "ORDER BY path",
  symbols: "ORDER BY id",
  edges: EDGE_ORDER,
  refs: REF_ORDER,
  effects: EFFECT_ORDER,
  entry_points: ENTRY_ORDER,
  services: "ORDER BY name",
  components: "ORDER BY service",
  routes: ROUTE_ORDER,
  findings: "ORDER BY id",
  verdicts: "ORDER BY finding_id",
};

/** The kinds as EDGE_KIND_SLOTS parameters, the first repeated in the slots left over. */
function kindSlots(kinds: readonly EdgeKind[]): EdgeKind[] {
  if (kinds.length === 0 || kinds.length > EDGE_KIND_SLOTS) throw new Error(`an edge query takes 1 to ${EDGE_KIND_SLOTS} kinds, got ${kinds.length}`);
  return Array.from({ length: EDGE_KIND_SLOTS }, (_, i) => kinds[i] ?? kinds[0]!);
}

export class SchemaMismatchError extends Error {}

export class Store {
  readonly db: Database;

  constructor(db: Database) {
    this.db = db;
    db.run("PRAGMA foreign_keys = ON");
    db.run("PRAGMA journal_mode = WAL");
    // the index is a cache rebuilt from the sources: in WAL mode, NORMAL keeps it consistent after a crash and may
    // only lose the last commits on power loss, without an fsync per transaction
    db.run("PRAGMA synchronous = NORMAL");
    db.run("PRAGMA temp_store = MEMORY");
    initSchema(db);
  }

  close(): void {
    this.db.close();
  }

  /** Runs fn in one transaction (a savepoint when nested); rolls back on throw. */
  transaction<T>(fn: () => T): T {
    return this.db.transaction(fn)();
  }

  /** Checks foreign keys when the current transaction commits instead of at each statement: rows may then arrive in any order. */
  deferForeignKeys(): void {
    this.db.run("PRAGMA defer_foreign_keys = ON");
  }

  /** Row counts of every table. */
  counts(): Record<TableName, number> {
    const out = {} as Record<TableName, number>;
    for (const table of TABLES) out[table] = this.db.query<{ n: number }, []>(`SELECT count(*) AS n FROM ${table}`).get()?.n ?? 0;
    return out;
  }

  upsertProject(p: ProjectFact): void {
    this.db
      .query("INSERT INTO projects (name, path) VALUES ($name, $path) ON CONFLICT (name) DO UPDATE SET path = excluded.path")
      .run({ name: p.name, path: p.path });
  }

  /** Removes a project; its files cascade, and their facts cascade from them. */
  deleteProject(name: string): void {
    for (const f of this.listFiles().filter((f) => f.project === name)) this.deleteFactsForFile(f.path);
    this.db.query("DELETE FROM projects WHERE name = $name").run({ name });
  }

  listProjects(): ProjectFact[] {
    return this.db.query<ProjectFact, []>("SELECT name, path FROM projects ORDER BY name").all();
  }

  upsertFile(f: FileFact): void {
    this.db
      .query(
        `INSERT INTO files (path, project, language, content_hash, merkle_hash) VALUES ($path, $project, $language, $content_hash, $merkle_hash)
         ON CONFLICT (path) DO UPDATE SET project = excluded.project, language = excluded.language,
           content_hash = excluded.content_hash, merkle_hash = excluded.merkle_hash`,
      )
      .run({ path: f.path, project: f.project, language: f.language, content_hash: f.contentHash, merkle_hash: f.merkleHash });
  }

  upsertSymbol(s: SymbolFact): void {
    const row = this.db
      .query<{ rowid: number }, Record<string, string | number>>(
        `INSERT INTO symbols (id, kind, name, file, start_line, start_col, end_line, end_col, exported, signature, body_hash, decorators)
         VALUES ($id, $kind, $name, $file, $start_line, $start_col, $end_line, $end_col, $exported, $signature, $body_hash, $decorators)
         ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, name = excluded.name, file = excluded.file,
           start_line = excluded.start_line, start_col = excluded.start_col, end_line = excluded.end_line,
           end_col = excluded.end_col, exported = excluded.exported, signature = excluded.signature,
           body_hash = excluded.body_hash, decorators = excluded.decorators
         RETURNING rowid`,
      )
      .get({
        id: s.id,
        kind: s.kind,
        name: s.name,
        file: s.file,
        start_line: s.range.startLine,
        start_col: s.range.startCol,
        end_line: s.range.endLine,
        end_col: s.range.endCol,
        exported: s.exported ? 1 : 0,
        signature: s.signature,
        body_hash: s.bodyHash,
        decorators: s.decorators.join(","),
      })!;
    this.db
      .query("INSERT OR REPLACE INTO symbol_search (rowid, name, id) VALUES ($rowid, $name, $id)")
      .run({ rowid: row.rowid, name: s.name.toLowerCase(), id: s.id.toLowerCase() });
  }

  /**
   * Symbols other than modules whose lowercased name matches the GLOB pattern name or whose lowercased id matches
   * the pattern id, unordered.
   */
  searchSymbols(name: string, id: string): SymbolFact[] {
    return this.db
      .query<SymbolRow, { name: string; id: string }>(
        `SELECT s.* FROM symbols s WHERE s.rowid IN (
           SELECT rowid FROM symbol_search WHERE name GLOB $name UNION SELECT rowid FROM symbol_search WHERE id GLOB $id
         ) AND s.kind <> 'module'`,
      )
      .all({ name, id })
      .map(toSymbol);
  }

  upsertEdge(e: EdgeFact): void {
    this.db
      .query(
        `INSERT INTO edges (from_id, to_id, kind, dependency_types, ${PROV_COLS}) VALUES ($from_id, $to_id, $kind, $dependency_types, ${PROV_VALS})
         ON CONFLICT (from_id, to_id, kind, prov_start_line) DO UPDATE SET dependency_types = excluded.dependency_types, ${PROV_SET}`,
      )
      .run({ from_id: e.fromId, to_id: e.toId, kind: e.kind, dependency_types: (e.dependencyTypes ?? []).join(","), ...provenanceParams(e.provenance) });
  }

  upsertRef(r: RefFact): void {
    this.db
      .query(
        `INSERT INTO refs (from_id, to_id, kind, start_line, start_col, end_line, end_col, ${PROV_COLS})
         VALUES ($from_id, $to_id, $kind, $start_line, $start_col, $end_line, $end_col, ${PROV_VALS})
         ON CONFLICT (prov_file, start_line, start_col, to_id) DO UPDATE SET from_id = excluded.from_id, kind = excluded.kind,
           end_line = excluded.end_line, end_col = excluded.end_col, ${PROV_SET}`,
      )
      .run({
        from_id: r.fromId,
        to_id: r.toId,
        kind: r.kind,
        start_line: r.range.startLine,
        start_col: r.range.startCol,
        end_line: r.range.endLine,
        end_col: r.range.endCol,
        ...provenanceParams(r.provenance),
      });
  }

  /** Every occurrence of a symbol, by file and position. */
  refsTo(toId: string): RefFact[] {
    return this.db.query<RefRow, { id: string }>(`SELECT * FROM refs WHERE to_id = $id ${REF_ORDER}`).all({ id: toId }).map(toRef);
  }

  listRefs(): RefFact[] {
    return this.db.query<RefRow, []>(`SELECT * FROM refs ${REF_ORDER}`).all().map(toRef);
  }

  /** Distinct targets of the references whose provenance detail is detail, unordered. */
  refTargets(detail: string): string[] {
    return this.db.query<{ to_id: string }, [string]>("SELECT DISTINCT to_id FROM refs WHERE prov_detail = ?").all(detail).map((r) => r.to_id);
  }

  /**
   * Every reference and every edge other than imports as a use of its target: the few columns the unused rules
   * read, without building full facts (the two largest tables). Unordered: callers collect them into sets.
   */
  listUses(): Use[] {
    return this.db
      .query<Use, []>(
        `SELECT 'ref' AS source, from_id AS fromId, to_id AS toId, kind, prov_file AS file FROM refs
         UNION ALL SELECT 'edge', from_id, to_id, kind, prov_file FROM edges WHERE kind <> 'imports'`,
      )
      .all();
  }

  upsertEffect(e: EffectFact): void {
    this.db
      .query(
        `INSERT INTO effects (symbol_id, kind, target, operation, idempotent, start_line, start_col, end_line, end_col, ${PROV_COLS})
         VALUES ($symbol_id, $kind, $target, $operation, $idempotent, $start_line, $start_col, $end_line, $end_col, ${PROV_VALS})
         ON CONFLICT (symbol_id, start_line, start_col, kind, target, operation) DO UPDATE SET
           idempotent = excluded.idempotent, end_line = excluded.end_line, end_col = excluded.end_col, ${PROV_SET}`,
      )
      .run({
        symbol_id: e.symbolId,
        kind: e.kind,
        target: e.target,
        operation: e.operation,
        idempotent: e.idempotent ? 1 : 0,
        start_line: e.callSite.startLine,
        start_col: e.callSite.startCol,
        end_line: e.callSite.endLine,
        end_col: e.callSite.endCol,
        ...provenanceParams(e.provenance),
      });
  }

  upsertEntryPoint(e: EntryPointFact): void {
    this.db
      .query(
        `INSERT INTO entry_points (symbol_id, kind, retryable, detail, ${PROV_COLS})
         VALUES ($symbol_id, $kind, $retryable, $detail, ${PROV_VALS})
         ON CONFLICT (symbol_id, kind, detail) DO UPDATE SET retryable = excluded.retryable, ${PROV_SET}`,
      )
      .run({
        symbol_id: e.symbolId,
        kind: e.kind,
        retryable: e.retryable ? 1 : 0,
        detail: e.detail,
        ...provenanceParams(e.provenance),
      });
  }

  upsertFinding(f: FindingFact): void {
    this.db
      .query(
        `INSERT INTO findings (id, rule_id, severity, message, file, start_line, end_line, evidence)
         VALUES ($id, $rule_id, $severity, $message, $file, $start_line, $end_line, $evidence)
         ON CONFLICT (id) DO UPDATE SET rule_id = excluded.rule_id, severity = excluded.severity,
           message = excluded.message, file = excluded.file, start_line = excluded.start_line,
           end_line = excluded.end_line, evidence = excluded.evidence`,
      )
      .run({
        id: f.id,
        rule_id: f.ruleId,
        severity: f.severity,
        message: f.message,
        file: f.location.file,
        start_line: f.location.startLine,
        end_line: f.location.endLine,
        evidence: JSON.stringify(f.evidence),
      });
  }

  upsertVerdict(v: VerdictFact): void {
    this.db
      .query(
        `INSERT INTO verdicts (finding_id, input_hash, model, verdict, probability)
         VALUES ($finding_id, $input_hash, $model, $verdict, $probability)
         ON CONFLICT (finding_id) DO UPDATE SET input_hash = excluded.input_hash, model = excluded.model,
           verdict = excluded.verdict, probability = excluded.probability`,
      )
      .run({
        finding_id: v.findingId,
        input_hash: v.inputHash,
        model: v.model,
        verdict: v.verdict,
        probability: v.probability,
      });
  }

  /**
   * Removes the file row; its symbols cascade, and their edges, effects and entry points cascade from them.
   * Entry points the file registers for handlers declared elsewhere, and edges it derives between symbols of
   * other files (Go interface implementations), are owned by the file through provenance.
   */
  deleteFactsForFile(path: string): void {
    this.db.query("DELETE FROM entry_points WHERE prov_file = $path").run({ path });
    this.db.query("DELETE FROM edges WHERE prov_file = $path").run({ path });
    this.db.query("DELETE FROM refs WHERE prov_file = $path").run({ path });
    this.db.query("DELETE FROM files WHERE path = $path").run({ path });
  }

  /** Replaces the services, routes and link edges of the workspace (inside the caller's transaction). */
  replaceLinks(services: readonly ServiceFact[], routes: readonly RouteFact[], links: readonly EdgeFact[]): void {
    this.db.run("DELETE FROM edges WHERE kind IN ('calls-route', 'publishes-to')");
    this.db.run("DELETE FROM routes");
    this.db.run("DELETE FROM components");
    this.db.run("DELETE FROM services");
    for (const s of services) {
      this.db.query("INSERT INTO services (name, dir, manifest) VALUES ($name, $dir, $manifest)").run({ name: s.name, dir: s.dir, manifest: s.manifest });
      const c = s.component;
      if (c === null) continue;
      this.db
        .query(
          `INSERT INTO components (service, owner, system, lifecycle, provides_apis, consumes_apis, ${PROV_COLS})
           VALUES ($service, $owner, $system, $lifecycle, $provides_apis, $consumes_apis, ${PROV_VALS})`,
        )
        .run({
          service: s.name,
          owner: c.owner,
          system: c.system,
          lifecycle: c.lifecycle,
          provides_apis: JSON.stringify(c.providesApis),
          consumes_apis: JSON.stringify(c.consumesApis),
          ...provenanceParams(c.provenance),
        });
    }
    for (const r of routes) {
      this.db
        .query(
          `INSERT INTO routes (service, method, path, handler_id, api, deprecated, schema_hash, ${PROV_COLS})
           VALUES ($service, $method, $path, $handler_id, $api, $deprecated, $schema_hash, ${PROV_VALS})
           ON CONFLICT (service, method, path, prov_file, prov_start_line) DO NOTHING`,
        )
        .run({
          service: r.service,
          method: r.method,
          path: r.path,
          handler_id: r.handlerId,
          api: r.api,
          deprecated: r.deprecated ? 1 : 0,
          schema_hash: r.schemaHash,
          ...provenanceParams(r.provenance),
        });
    }
    for (const e of links) this.upsertEdge(e);
  }

  listServices(): ServiceFact[] {
    const components = new Map(this.db.query<ComponentRow, []>("SELECT * FROM components").all().map((r) => [r.service, r]));
    return this.db
      .query<{ name: string; dir: string; manifest: string }, []>("SELECT name, dir, manifest FROM services ORDER BY name")
      .all()
      .map((s) => {
        const c = components.get(s.name);
        return {
          ...s,
          component: c
            ? { owner: c.owner, system: c.system, lifecycle: c.lifecycle, providesApis: JSON.parse(c.provides_apis) as string[], consumesApis: JSON.parse(c.consumes_apis) as string[], provenance: toProvenance(c) }
            : null,
        };
      });
  }

  listRoutes(): RouteFact[] {
    return this.db.query<RouteRow, []>(`SELECT * FROM routes ${ROUTE_ORDER}`).all().map(toRoute);
  }

  deleteAllFindings(): void {
    this.db.run("DELETE FROM findings");
  }

  getFile(path: string): FileFact | null {
    const r = this.db.query<FileRow, { path: string }>("SELECT * FROM files WHERE path = $path").get({ path });
    return r ? toFile(r) : null;
  }

  listFiles(): FileFact[] {
    return this.db.query<FileRow, []>("SELECT * FROM files ORDER BY path").all().map(toFile);
  }

  listFileStats(): FileStat[] {
    return this.db
      .query<FileStatRow, []>("SELECT * FROM file_stats ORDER BY path")
      .all()
      .map((r) => ({ path: r.path, size: r.size, mtimeMs: r.mtime_ms, checkedMs: r.checked_ms, depsKey: r.deps_key, deps: JSON.parse(r.deps) as string[] }));
  }

  /** Records a stat of an indexed file (its files row must exist). */
  upsertFileStat(s: FileStat): void {
    this.db
      .query(
        `INSERT INTO file_stats (path, size, mtime_ms, checked_ms, deps_key, deps) VALUES ($path, $size, $mtime_ms, $checked_ms, $deps_key, $deps)
         ON CONFLICT (path) DO UPDATE SET size = excluded.size, mtime_ms = excluded.mtime_ms, checked_ms = excluded.checked_ms,
           deps_key = excluded.deps_key, deps = excluded.deps`,
      )
      .run({ path: s.path, size: s.size, mtime_ms: s.mtimeMs, checked_ms: s.checkedMs, deps_key: s.depsKey, deps: JSON.stringify(s.deps) });
  }

  listCheckCache(phase: CheckPhase): CheckCacheRow[] {
    return this.db
      .query<CheckCacheRow, { phase: string }>("SELECT file, input_hash AS inputHash, results FROM check_cache WHERE phase = $phase ORDER BY file")
      .all({ phase });
  }

  upsertCheckCache(phase: CheckPhase, r: CheckCacheRow): void {
    this.db
      .query(
        `INSERT INTO check_cache (phase, file, input_hash, results) VALUES ($phase, $file, $input_hash, $results)
         ON CONFLICT (phase, file) DO UPDATE SET input_hash = excluded.input_hash, results = excluded.results`,
      )
      .run({ phase, file: r.file, input_hash: r.inputHash, results: r.results });
  }

  deleteCheckCache(phase: CheckPhase, file: string): void {
    this.db.query("DELETE FROM check_cache WHERE phase = $phase AND file = $file").run({ phase, file });
  }

  getSymbol(id: string): SymbolFact | null {
    const r = this.db.query<SymbolRow, { id: string }>("SELECT * FROM symbols WHERE id = $id").get({ id });
    return r ? toSymbol(r) : null;
  }

  /** The symbols among ids that exist, unordered. */
  symbolsWithIds(ids: readonly string[]): SymbolFact[] {
    if (ids.length === 0) return [];
    return this.db
      .query<SymbolRow, { ids: string }>("SELECT * FROM symbols WHERE id IN (SELECT value FROM json_each($ids))")
      .all({ ids: JSON.stringify(ids) })
      .map(toSymbol);
  }

  listSymbols(file?: string): SymbolFact[] {
    const rows =
      file === undefined
        ? this.db.query<SymbolRow, []>(`SELECT * FROM symbols ${SYMBOL_ORDER}`).all()
        : this.db.query<SymbolRow, { file: string }>(`SELECT * FROM symbols WHERE file = $file ${SYMBOL_ORDER}`).all({ file });
    return rows.map(toSymbol);
  }

  /** Edges from a symbol, of the given kinds (every kind when omitted). */
  edgesFrom(fromId: string, kinds?: readonly EdgeKind[]): EdgeFact[] {
    return kinds === undefined ? this.edgesAt(EDGES_FROM, [fromId]) : this.edgesAt(EDGES_FROM_KINDS, [fromId, ...kindSlots(kinds)]);
  }

  /** Edges to a target, of the given kinds (every kind when omitted). */
  edgesTo(toId: string, kinds?: readonly EdgeKind[]): EdgeFact[] {
    return kinds === undefined ? this.edgesAt(EDGES_TO, [toId]) : this.edgesAt(EDGES_TO_KINDS, [toId, ...kindSlots(kinds)]);
  }

  /** A fixed edge query: db.query prepares each statement text once and reuses it; the (id, kind) indexes answer it. */
  private edgesAt(sql: string, params: string[]): EdgeFact[] {
    return this.db.query<EdgeRow, string[]>(sql).all(...params).map(toEdge);
  }

  listEdges(kind?: EdgeKind): EdgeFact[] {
    const rows =
      kind === undefined
        ? this.db.query<EdgeRow, []>(`SELECT * FROM edges ${EDGE_ORDER}`).all()
        : this.db.query<EdgeRow, { kind: string }>(`SELECT * FROM edges WHERE kind = $kind ${EDGE_ORDER}`).all({ kind });
    return rows.map(toEdge);
  }

  effectsOf(symbolId: string): EffectFact[] {
    return this.db
      .query<EffectRow, { id: string }>(`SELECT * FROM effects WHERE symbol_id = $id ${EFFECT_ORDER}`)
      .all({ id: symbolId })
      .map(toEffect);
  }

  listEffects(): EffectFact[] {
    return this.db.query<EffectRow, []>(`SELECT * FROM effects ${EFFECT_ORDER}`).all().map(toEffect);
  }

  entryPointsOf(symbolId: string): EntryPointFact[] {
    return this.db
      .query<EntryPointRow, { id: string }>(`SELECT * FROM entry_points WHERE symbol_id = $id ${ENTRY_ORDER}`)
      .all({ id: symbolId })
      .map(toEntryPoint);
  }

  listEntryPoints(): EntryPointFact[] {
    return this.db.query<EntryPointRow, []>(`SELECT * FROM entry_points ${ENTRY_ORDER}`).all().map(toEntryPoint);
  }

  listFindings(): FindingFact[] {
    return this.db
      .query<FindingRow, []>("SELECT * FROM findings ORDER BY file, start_line, rule_id, id")
      .all()
      .map(toFinding);
  }

  getVerdict(findingId: string): VerdictFact | null {
    const r = this.db
      .query<VerdictRow, { id: string }>("SELECT * FROM verdicts WHERE finding_id = $id")
      .get({ id: findingId });
    return r ? toVerdict(r) : null;
  }

  /** Every row of every table in primary-key order; used to check index idempotency. */
  dump(): Record<TableName, Row[]> {
    const out = {} as Record<TableName, Row[]>;
    for (const table of TABLES) {
      out[table] = this.db.query<Row, []>(`SELECT * FROM ${table} ${DUMP_ORDER[table]}`).all();
    }
    return out;
  }
}

/** Column names per table of the current DDL, from a scratch in-memory database (computed once). */
let ddlColumns: Map<string, string> | undefined;
function columnsOf(db: Database): Map<string, string> {
  return new Map(SCHEMA_TABLES.map((t) => [t, db.query<{ name: string }, []>(`PRAGMA table_info(${t})`).all().map((c) => c.name).join(",")]));
}

function initSchema(db: Database): void {
  const version = db.query<{ user_version: number }, []>("PRAGMA user_version").get()?.user_version ?? 0;
  const present = new Set(db.query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE type = 'table'").all().map((r) => r.name));
  const tables = db.query<{ n: number }, []>("SELECT count(*) AS n FROM sqlite_master WHERE type = 'table'").get()?.n ?? 0;
  if (version === 0 && tables === 0) {
    db.transaction(() => db.run(DDL))();
    return;
  }
  const missing = SCHEMA_TABLES.filter((t) => !present.has(t));
  let why: string | undefined;
  if (version !== SCHEMA_VERSION) why = `index schema version ${version} does not match skim schema version ${SCHEMA_VERSION}`;
  else if (missing.length > 0) why = `index lacks table(s) ${missing.join(", ")} of this skim build`;
  else {
    if (!ddlColumns) {
      const scratch = new Database(":memory:");
      scratch.run(DDL);
      ddlColumns = columnsOf(scratch);
      scratch.close();
    }
    const stored = columnsOf(db);
    const changed = SCHEMA_TABLES.filter((t) => stored.get(t) !== ddlColumns!.get(t));
    if (changed.length > 0) why = `index table(s) ${changed.join(", ")} have other columns than this skim build`;
  }
  if (why === undefined) return;
  throw new SchemaMismatchError(`${why}; delete the ${SKIM_DIR} directory and re-run skim index`);
}

/** Opens a database file (or ":memory:") and creates schema v1 when it is empty. */
export function openDatabase(path: string): Store {
  return new Store(new Database(path, { create: true, strict: true }));
}

/** Opens <root>/.skim/skim.db, the one index of the workspace at root. */
export function open(root: string): Store {
  const dir = join(root, SKIM_DIR);
  mkdirSync(dir, { recursive: true });
  return openDatabase(join(dir, "skim.db"));
}
