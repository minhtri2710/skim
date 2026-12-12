import { sha256, type FindingFact } from "../model.ts";
import type { CheckPhase, Store } from "../store/db.ts";

/** Bump when a cached phase's output changes for unchanged input, so every file is analyzed again once. */
const CHECK_CACHE_VERSION = 1;

/** Findings of a per-file phase, and the files it analyzed because their results were not cached. */
export interface PhaseFindings {
  findings: FindingFact[];
  analyzed: string[];
}

/**
 * Per-file results of one check phase. A file's results are reused while its input hash is unchanged: the
 * phase's settings with the file's content hash, or its Merkle hash where results depend on the files it imports.
 * Rows of files the phase did not visit this run are dropped on save.
 */
export class CheckCache<T> {
  private readonly key: string;
  private readonly rows: Map<string, { inputHash: string; results: string }>;
  private readonly visited = new Set<string>();
  private readonly fresh: { file: string; inputHash: string; results: readonly T[] }[] = [];
  /** Files whose results were computed this run, in visiting order. */
  readonly analyzed: string[] = [];

  constructor(
    private readonly store: Store,
    private readonly phase: CheckPhase,
    settings: unknown,
  ) {
    this.key = sha256(JSON.stringify([CHECK_CACHE_VERSION, settings]));
    this.rows = new Map(store.listCheckCache(phase).map((r) => [r.file, r]));
  }

  private inputHash(fileHash: string): string {
    return sha256(`${this.key}:${fileHash}`);
  }

  /** The cached results of a file, or undefined when they must be computed (and set). */
  get(file: string, fileHash: string): T[] | undefined {
    this.visited.add(file);
    const row = this.rows.get(file);
    return row && row.inputHash === this.inputHash(fileHash) ? (JSON.parse(row.results) as T[]) : undefined;
  }

  set(file: string, fileHash: string, results: readonly T[]): void {
    this.visited.add(file);
    this.analyzed.push(file);
    this.fresh.push({ file, inputHash: this.inputHash(fileHash), results });
  }

  save(): void {
    this.store.transaction(() => {
      for (const f of this.fresh) this.store.upsertCheckCache(this.phase, { file: f.file, inputHash: f.inputHash, results: JSON.stringify(f.results) });
      for (const file of this.rows.keys()) if (!this.visited.has(file)) this.store.deleteCheckCache(this.phase, file);
    });
  }
}
