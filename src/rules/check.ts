import type { FindingFact } from "../model.ts";
import { CallGraph } from "../slice/graph.ts";
import { SourceView } from "../slice/source.ts";
import type { Store } from "../store/db.ts";
import { cycleFindings, forbiddenFindings, layerFindings } from "./arch.ts";
import { loadRulesConfig } from "./config.ts";
import { idempotencyFindings } from "./idempotency.ts";

/** Evaluates every rule on the current index and replaces the stored findings in one transaction. */
export function runChecks(root: string, store: Store): FindingFact[] {
  const config = loadRulesConfig(root);
  const graph = new CallGraph(store);
  const findings = [
    ...forbiddenFindings(store, config),
    ...layerFindings(store, config),
    ...cycleFindings(store, config),
    ...idempotencyFindings(graph, new SourceView(root), config),
  ];
  store.transaction(() => {
    store.deleteAllFindings();
    for (const f of findings) store.upsertFinding(f);
  });
  return store.listFindings();
}
