import type { FindingFact } from "../model.ts";
import { CallGraph } from "../slice/graph.ts";
import { SourceView } from "../slice/source.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { allowedFindings, cycleFindings, forbiddenFindings, layerFindings, orphanFindings, reachableFindings } from "./arch.ts";
import { idempotencyFindings } from "./idempotency.ts";
import { packageFindings } from "./packages.ts";

/** Evaluates every rule on the current index and replaces the stored findings in one transaction. */
export function runChecks(ws: Workspace, store: Store): FindingFact[] {
  const config = ws.config;
  const graph = new CallGraph(store);
  const findings = [
    ...forbiddenFindings(store, config),
    ...layerFindings(store, config),
    ...cycleFindings(store, config),
    ...orphanFindings(store, config),
    ...allowedFindings(store, config),
    ...reachableFindings(store, config),
    ...packageFindings(store, ws, config),
    ...idempotencyFindings(graph, new SourceView(ws), config),
  ];
  store.transaction(() => {
    store.deleteAllFindings();
    for (const f of findings) store.upsertFinding(f);
  });
  return store.listFindings();
}
