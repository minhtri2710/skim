import { isTypeScriptFamily, languageOf } from "../lang/registry.ts";
import type { SourceView } from "../slice/source.ts";
import type { CallGraph } from "../slice/graph.ts";
import type { Store } from "../store/db.ts";
import type { Workspace } from "../workspace/workspace.ts";
import type { EvidenceSource } from "../output/packet.ts";

/** What navigation packets read: the refreshed index and the workspace (a Session satisfies it). */
export interface NavContext {
  readonly store: Store;
  readonly workspace: Workspace;
  readonly graph: CallGraph;
  readonly source: SourceView;
}

export const AST: EvidenceSource = { source: "ast", confidence: 1 };
/** Symbols of tree-sitter files: names and ranges are exact, their resolution is not. */
export const SYNTAX: EvidenceSource = { source: "syntax", confidence: 1 };

export function symbolEvidence(file: string): EvidenceSource {
  return isTypeScriptFamily(languageOf(file)) ? AST : SYNTAX;
}
