import { loadProject, type Project } from "../src/extract/program.ts";
import { indexWorkspace, type IndexReport } from "../src/index/indexer.ts";
import type { Store } from "../src/store/db.ts";
import { discoverFiles, loadWorkspace } from "../src/workspace/workspace.ts";

/** Indexes the workspace at root into store. */
export function indexAt(root: string, store: Store): Promise<IndexReport> {
  return indexWorkspace(loadWorkspace(root), store);
}

/** The TypeScript project of the single-project workspace at root. */
export function projectAt(root: string): Project {
  const ws = loadWorkspace(root);
  const p = ws.projects[0]!;
  return loadProject(p, discoverFiles(ws, p));
}
