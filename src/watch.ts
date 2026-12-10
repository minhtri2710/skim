import { statSync } from "node:fs";
import { dirname, join } from "node:path";
import type { IndexReport } from "./index/indexer.ts";
import type { Session } from "./ops.ts";
import { RULES_FILE } from "./rules/config.ts";
import { discoverFiles, loadWorkspace, WORKSPACE_FILE } from "./workspace/workspace.ts";

export const DEFAULT_INTERVAL_MS = 500;
export const MIN_INTERVAL_MS = 100;
/** Quiet time after the last seen change before reindexing, so a burst of saves reindexes once. */
const DEBOUNCE_MS = 300;
/** Ticks between rediscoveries (git ls-files or a walk); in between only the known paths are stat'ed. */
const REDISCOVER_EVERY = 10;

export interface Watcher {
  /** Stops polling and resolves once a running reindex has finished. */
  stop(): Promise<void>;
}

/**
 * Absolute paths polled every tick: the discovered files (the same discovery and excludes as indexing),
 * every directory holding one (adding or removing a file changes its directory's mtime), the project
 * roots, and the workspace and rules files.
 */
function watchedPaths(root: string): string[] {
  const ws = loadWorkspace(root);
  const paths = new Set<string>([ws.root, join(ws.root, WORKSPACE_FILE), join(ws.root, RULES_FILE)]);
  for (const p of ws.projects) {
    paths.add(p.root);
    for (const f of discoverFiles(ws, p)) {
      const abs = join(p.root, f);
      paths.add(abs);
      for (let d = dirname(abs); d.length > p.root.length && !paths.has(d); d = dirname(d)) paths.add(d);
    }
  }
  return [...paths];
}

type Snapshot = Map<string, string>;

function snapshot(paths: readonly string[]): Snapshot {
  const out: Snapshot = new Map();
  for (const p of paths) {
    try {
      const s = statSync(p);
      out.set(p, `${s.size}:${s.mtimeMs}`);
    } catch {
      out.set(p, "missing");
    }
  }
  return out;
}

function sameSnapshot(a: Snapshot, b: Snapshot): boolean {
  if (a.size !== b.size) return false;
  for (const [k, v] of a) if (b.get(k) !== v) return false;
  return true;
}

function names(files: readonly string[]): string {
  const shown = files.slice(0, 10).join(", ");
  return files.length > 10 ? `${shown}, +${files.length - 10} more` : shown;
}

export function watchSummary(r: IndexReport): string {
  const parts = [`${r.reextracted.length} re-extracted${r.reextracted.length > 0 ? ` (${names(r.reextracted)})` : ""}`];
  if (r.removed.length > 0) parts.push(`${r.removed.length} removed (${names(r.removed)})`);
  return `reindexed ${r.scanned} files: ${parts.join(", ")}; ${r.symbols} symbols, ${r.edges} edges`;
}

/**
 * Keeps the index of a session current by polling, not file system events (on macOS FSEvents drops
 * events and lags under load). Indexes once at start, then each tick compares (path, size, mtimeMs) of the watched paths
 * with the previous tick; a change reindexes incrementally after DEBOUNCE_MS without further changes,
 * where the Merkle hashes decide what is re-extracted. Summaries and errors go to log.
 */
export function startWatch(session: Session, intervalMs: number, log: (line: string) => void): Watcher {
  let paths = watchedPaths(session.root);
  let base = snapshot(paths);
  let stopped = false;
  let wake: (() => void) | undefined;
  const sleep = (ms: number) =>
    new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, ms);
      wake = () => {
        clearTimeout(timer);
        resolve();
      };
    });
  let lastError = "";
  const done = (async () => {
    let tick = 0;
    let dirtyAt: number | null = Number.NEGATIVE_INFINITY;
    let first = true;
    while (!stopped) {
      await sleep(dirtyAt === null ? intervalMs : Math.max(0, Math.min(intervalMs, dirtyAt + DEBOUNCE_MS - Date.now())));
      if (stopped) break;
      tick++;
      try {
        if (tick % REDISCOVER_EVERY === 0) paths = watchedPaths(session.root);
        const next = snapshot(paths);
        if (!sameSnapshot(base, next)) {
          base = next;
          dirtyAt = Date.now();
        }
        if (dirtyAt !== null && Date.now() - dirtyAt >= DEBOUNCE_MS) {
          dirtyAt = null;
          // the baseline is taken before reindexing, so edits made while it runs trigger another round
          paths = watchedPaths(session.root);
          base = snapshot(paths);
          const report = await session.refresh();
          if (first || report.reextracted.length > 0 || report.removed.length > 0) log(watchSummary(report));
          first = false;
        }
        lastError = "";
      } catch (err) {
        const message = err instanceof Error ? err.message : String(err);
        if (message !== lastError) log(`error: ${message}`);
        lastError = message;
      }
    }
  })();
  return {
    async stop() {
      stopped = true;
      wake?.();
      await done;
    },
  };
}
