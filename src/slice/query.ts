import type { SymbolFact } from "../model.ts";
import type { Store } from "../store/db.ts";
import type { CallGraph, Direction, Reached } from "./graph.ts";
import { displayTarget } from "./target.ts";

export interface QueryHit {
  target: string;
  kind: string;
  depth: number;
  /** Edge kind and line of the step that reached this symbol. */
  via: { kind: string; line: number; dispatch: boolean } | null;
  path: string[];
}

export function neighborhood(graph: CallGraph, start: string, direction: Direction, depth: number): QueryHit[] {
  return queryHits(graph, start, graph.traverse(start, direction, depth));
}

/** The symbols a traversal from start reached, nearest first. */
export function queryHits(graph: CallGraph, start: string, reached: readonly Reached[]): QueryHit[] {
  return reached
    .filter((r) => r.id !== start)
    .map((r) => ({
      target: displayTarget(r.id),
      kind: graph.symbol(r.id)!.kind,
      depth: r.depth,
      via: r.via ? { kind: r.via.edge.kind, line: r.via.edge.provenance.startLine, dispatch: r.via.dispatch } : null,
      path: r.path.map(displayTarget),
    }))
    .sort((a, b) => a.depth - b.depth || (a.target < b.target ? -1 : a.target > b.target ? 1 : 0));
}

export interface SymbolHit {
  target: string;
  kind: string;
  lines: string;
  exported: boolean;
  signature: string;
}

const MATCH_RANK = { exact: 0, prefix: 1, substring: 2 } as const;

/** q as a literal inside a GLOB pattern. */
function globLiteral(q: string): string {
  return q.replace(/[*?[]/g, (c) => `[${c}]`);
}

/** Symbols whose name, qualified name or path matches the query (case-insensitive), best matches first. */
export function searchSymbols(store: Store, query: string, limit: number): SymbolHit[] {
  const q = query.toLowerCase();
  const rank = (s: SymbolFact): number | null => {
    const name = s.name.toLowerCase();
    if (name === q) return MATCH_RANK.exact;
    if (name.startsWith(q)) return MATCH_RANK.prefix;
    return s.id.toLowerCase().includes(q) ? MATCH_RANK.substring : null;
  };
  // the index narrows to candidates (a name prefix or an id substring); rank decides, as for any symbol
  return store
    .searchSymbols(`${globLiteral(q)}*`, `*${globLiteral(q)}*`)
    .map((s) => ({ s, r: rank(s) }))
    .filter((x): x is { s: SymbolFact; r: number } => x.r !== null)
    .sort((a, b) => a.r - b.r || (a.s.id < b.s.id ? -1 : a.s.id > b.s.id ? 1 : 0))
    .slice(0, limit)
    .map(({ s }) => symbolHit(s));
}

export function symbolHit(s: SymbolFact): SymbolHit {
  return { target: displayTarget(s.id), kind: s.kind, lines: `${s.range.startLine}-${s.range.endLine}`, exported: s.exported, signature: s.signature };
}
