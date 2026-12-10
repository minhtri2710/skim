import { currentVerdict, type VerdictState } from "../decide/decide.ts";
import type { FindingFact, Severity, SymbolFact } from "../model.ts";
import type { CallGraph } from "../slice/graph.ts";
import { DEFAULT_DEPTH } from "../slice/slice.ts";
import type { SourceView } from "../slice/source.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { Owners, type Owner } from "./owners.ts";
import { symbolAt } from "./taint.ts";
import { loadTriage, type TriageEntry } from "./triage.ts";

/** A finding with what routing and prioritizing need; none of it is part of the finding id. */
export type AssessedFinding = FindingFact & {
  verdict: VerdictState;
  owner: Owner | null;
  /** 0-100: severity weight x reachability x confidence. */
  risk: number;
  reachable: boolean;
  triage: Omit<TriageEntry, "id"> | null;
};

const SEVERITY_WEIGHT: Record<Severity, number> = { error: 1, warning: 0.6, note: 0.3 };
const UNREACHED = 0.5;


/** Lowest provenance confidence named in the evidence (the finding's own and its effect's); 1 when none is. */
function evidenceConfidence(f: FindingFact): number {
  const e = f.evidence as { provenance?: { confidence?: number }; effect?: { provenance?: { confidence?: number } } };
  return Math.min(1, e.provenance?.confidence ?? 1, e.effect?.provenance?.confidence ?? 1);
}

/**
 * Owner, risk and triage for each finding, sorted by risk (highest first), then id. Reachable: the evidence says so
 * (vulnerabilities), or the backward slice from the innermost symbol at the finding reaches an entry point.
 * Confidence is P(real) of a current decision verdict when there is one.
 */
export function assess(
  findings: readonly FindingFact[],
  ctx: { ws: Workspace; store: Store; graph: CallGraph; source: SourceView; decisionEnabled: boolean },
): AssessedFinding[] {
  const owners = new Owners(ctx.ws);
  const triage = loadTriage(ctx.ws.root);
  const symbols = new Map<string, SymbolFact[]>();
  const reachableFrom = new Map<string, boolean>();
  const isEntry = (id: string) => ctx.graph.entryPointsOf(id).length > 0;
  const reachable = (f: FindingFact): boolean => {
    const stated = (f.evidence as { reachability?: string }).reachability;
    if (stated !== undefined) return stated === "reachable";
    let list = symbols.get(f.location.file);
    if (!list) symbols.set(f.location.file, (list = ctx.store.listSymbols(f.location.file)));
    const s = symbolAt(list, f.location.startLine);
    if (!s) return false;
    if (!reachableFrom.has(s.id)) reachableFrom.set(s.id, ctx.graph.traverse(s.id, "callers", DEFAULT_DEPTH, isEntry).some((r) => isEntry(r.id)));
    return reachableFrom.get(s.id)!;
  };
  return findings
    .map((f) => {
      const verdict = ctx.decisionEnabled ? currentVerdict(f, ctx.store, ctx.ws, ctx.source) : null;
      const confidence = verdict && !verdict.stale ? verdict.probability : evidenceConfidence(f);
      const reach = reachable(f);
      const t = triage.get(f.id);
      return {
        ...f,
        verdict,
        owner: owners.of(f.location.file),
        risk: Math.round(100 * SEVERITY_WEIGHT[f.severity] * (reach ? 1 : UNREACHED) * confidence),
        reachable: reach,
        triage: t ? { status: t.status, note: t.note, ...(t.by !== undefined ? { by: t.by } : {}) } : null,
      };
    })
    .sort((a, b) => b.risk - a.risk || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}
