import type { FindingFact } from "../model.ts";
import { CallGraph } from "../slice/graph.ts";
import { loadStatementGrammars, SourceView } from "../slice/source.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import { allowedFindings, cycleFindings, forbiddenFindings, layerFindings, reachableFindings } from "./arch.ts";
import { idempotencyFindings } from "./idempotency.ts";
import { packageFindings } from "./packages.ts";
import { patternFindings } from "./pattern.ts";
import { taintFindings } from "./taint.ts";
import { unusedFindings } from "./unused.ts";
import { scanFindings } from "../scan/run.ts";
import { vulnFindings } from "../scan/audit.ts";
import { serviceFindings } from "./services.ts";

/**
 * Evaluates every rule on the current index and replaces the stored findings in one transaction. Vulnerability
 * findings come from the OSV cache under cacheRoot (the workspace's own .skim; skim audit fills it), never the network.
 * graph is the call graph of the store's current facts (a session passes the one it keeps).
 */
export async function runChecks(ws: Workspace, store: Store, cacheRoot: string = ws.root, graph: CallGraph = new CallGraph(store)): Promise<FindingFact[]> {
  const config = ws.config;
  const source = new SourceView(ws, await loadStatementGrammars());
  const taint = await taintFindings(ws, store, source, config);
  const idempotency = idempotencyFindings(graph, source, config);
  const patterns = await patternFindings(ws, store, source, config);
  // the rules that read statements through the compiler are done: free its programs before the rest run
  source.release();
  const findings = [
    ...forbiddenFindings(store, config),
    ...layerFindings(store, config),
    ...cycleFindings(store, config),
    ...allowedFindings(store, config),
    ...reachableFindings(store, config),
    ...packageFindings(store, ws, config),
    ...unusedFindings(ws, store, config),
    ...idempotency,
    ...taint.findings,
    ...patterns.findings,
    ...scanFindings(ws, store).findings,
    ...vulnFindings(ws, store, graph, cacheRoot),
    ...serviceFindings(ws, store, config),
  ];
  store.transaction(() => {
    store.deleteAllFindings();
    for (const f of findings) store.upsertFinding(f);
  });
  return store.listFindings();
}
