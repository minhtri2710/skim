import { blastRadius, type BlastReport } from "../blast/blast.ts";
import { diff, indexRevision, pathMap, revisionLabel, type FileDiff, type Revision } from "../blast/git.ts";
import { repoOf, type Repo } from "../git.ts";
import type { FindingFact } from "../model.ts";
import { runChecks } from "../rules/check.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";

/** The session state a change analysis reads (a Session satisfies it). */
interface ChangeContext {
  readonly root: string;
  readonly store: Store;
  readonly workspace: Workspace;
}

export interface FindingDiff {
  /** Findings of head that base does not have. */
  introduced: FindingFact[];
  /** Findings of base that head no longer has. */
  resolved: FindingFact[];
  /** Pairs with a new id but the same rule, file and message: the code moved, the finding did not change. */
  moved: number;
}

/**
 * Findings are matched by id first. An id covers the location, so an unmatched head finding whose rule, file
 * and message equal an unmatched base finding is the same finding on shifted lines, not a new one.
 */
export function diffFindings(base: readonly FindingFact[], head: readonly FindingFact[]): FindingDiff {
  const key = (f: FindingFact) => `${f.ruleId}\0${f.location.file}\0${f.message}`;
  const baseIds = new Set(base.map((f) => f.id));
  const headIds = new Set(head.map((f) => f.id));
  const leftBase = base.filter((f) => !headIds.has(f.id));
  const pool = new Map<string, number>();
  for (const f of leftBase) pool.set(key(f), (pool.get(key(f)) ?? 0) + 1);
  const consumed = new Map<string, number>();
  const introduced: FindingFact[] = [];
  for (const f of head) {
    if (baseIds.has(f.id)) continue;
    const k = key(f);
    if ((pool.get(k) ?? 0) > (consumed.get(k) ?? 0)) consumed.set(k, (consumed.get(k) ?? 0) + 1);
    else introduced.push(f);
  }
  const moved = [...consumed.values()].reduce((n, x) => n + x, 0);
  const resolved = leftBase.filter((f) => {
    const k = key(f);
    const left = consumed.get(k) ?? 0;
    if (left === 0) return true;
    consumed.set(k, left - 1);
    return false;
  });
  return { introduced, resolved, moved };
}

export interface Change {
  repo: Repo;
  base: string;
  head: Revision;
  diffs: FileDiff[];
  report: BlastReport;
  /** Findings of the head revision (for the working tree: the current rules on the current index). */
  headFindings: FindingFact[];
  findings: FindingDiff;
}

/** Stores of base and head; the working tree is the session's own index. Closes cached stores afterwards. */
async function withStores<T>(session: ChangeContext, repo: Repo, base: string, head: Revision, fn: (base: Store, head: Store) => Promise<T>): Promise<T> {
  const ws = session.workspace;
  const baseStore = await indexRevision(ws, repo, { kind: "commit", sha: base }, "base");
  let headStore: Store | undefined;
  try {
    headStore = head.kind === "worktree" ? session.store : await indexRevision(ws, repo, head, "head");
    return await fn(baseStore, headStore);
  } finally {
    baseStore.close();
    if (headStore !== undefined && headStore !== session.store) headStore.close();
  }
}

/**
 * Blast radius of one change, and with withFindings the finding diff; base (and committed or staged head)
 * indexes and findings come from the per-revision cache.
 */
export async function analyzeChange(session: ChangeContext, base: string, head: Revision, withFindings: boolean): Promise<Change> {
  const repo = repoOf(session.root);
  const diffs = diff(repo, pathMap(session.workspace, repo), base, head);
  return withStores(session, repo, base, head, async (baseStore, headStore) => {
    const report = blastRadius(baseStore, headStore, diffs, base, revisionLabel(head));
    if (!withFindings) return { repo, base, head, diffs, report, headFindings: [], findings: { introduced: [], resolved: [], moved: 0 } };
    const headFindings = head.kind === "worktree" ? await runChecks(session.workspace, session.store) : headStore.listFindings();
    return { repo, base, head, diffs, report, headFindings, findings: diffFindings(baseStore.listFindings(), headFindings) };
  });
}

/** Findings of the base revision (rules of that revision, run on its sources). */
export async function baseFindings(session: ChangeContext, base: string): Promise<FindingFact[]> {
  const store = await indexRevision(session.workspace, repoOf(session.root), { kind: "commit", sha: base }, "base");
  try {
    return store.listFindings();
  } finally {
    store.close();
  }
}
