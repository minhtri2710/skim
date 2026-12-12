import type { EdgeFact, EdgeKind, EffectFact, EntryPointFact, SymbolFact } from "../model.ts";
import type { Store } from "../store/db.ts";

/** Edge kinds along which control flows from one symbol into another. */
const CALL_KINDS: readonly EdgeKind[] = ["calls", "instantiates", "references", "handles-route", "consumes-queue"];

/** "dependents": callers plus readers of variables, i.e. everything whose behavior depends on a symbol. */
export type Direction = "callees" | "callers" | "dependents";

interface Neighbor {
  id: string;
  edge: EdgeFact;
  /** True when the step goes through interface/abstract dispatch ("overrides" edges). */
  dispatch: boolean;
}

export interface Reached {
  id: string;
  depth: number;
  /** Symbol ids from the start to this node, in traversal order. */
  path: string[];
  /** The edge used to reach this node; null for the start. */
  via: Neighbor | null;
}

interface EffectPath {
  effect: EffectFact;
  /** Call path from the start symbol to the symbol performing the effect. */
  path: string[];
}

/** Memoized lookup: computes a key's value once. */
function memo<V>(map: Map<string, V>, key: string, load: () => V): V {
  let v = map.get(key);
  if (v === undefined) {
    v = load();
    map.set(key, v);
  }
  return v;
}

/**
 * Call graph over the stored facts, with interface dispatch through "overrides" edges. Facts are read from the
 * store on first use, per symbol, through its indexes, so a query reads only the neighborhood it visits; the store
 * must not change while the graph is in use.
 */
export class CallGraph {
  private readonly symbols = new Map<string, SymbolFact | null>();
  private readonly out = new Map<string, EdgeFact[]>();
  private readonly in = new Map<string, EdgeFact[]>();
  private readonly readers = new Map<string, EdgeFact[]>();
  private readonly overriddenBy = new Map<string, string[]>();
  private readonly overridesOf = new Map<string, string[]>();
  private readonly effects = new Map<string, EffectFact[]>();
  private readonly entries = new Map<string, EntryPointFact[]>();
  private allEntries: EntryPointFact[] | undefined;

  constructor(private readonly store: Store) {}

  symbol(id: string): SymbolFact | undefined {
    return memo(this.symbols, id, () => this.store.getSymbol(id)) ?? undefined;
  }

  /** Loads the symbols among ids that are not loaded yet, in one query. */
  private loadSymbols(ids: Iterable<string>): void {
    const missing = [...new Set(ids)].filter((id) => !this.symbols.has(id));
    if (missing.length === 0) return;
    for (const id of missing) this.symbols.set(id, null);
    for (const s of this.store.symbolsWithIds(missing)) this.symbols.set(s.id, s);
  }

  effectsOf(id: string): readonly EffectFact[] {
    return memo(this.effects, id, () => this.store.effectsOf(id));
  }

  /** Every entry point, sorted by symbol id, kind and detail. */
  allEntryPoints(): EntryPointFact[] {
    this.allEntries ??= this.store.listEntryPoints().sort((a, b) => {
      const ka = `${a.symbolId}\u0000${a.kind}\u0000${a.detail}`;
      const kb = `${b.symbolId}\u0000${b.kind}\u0000${b.detail}`;
      return ka < kb ? -1 : ka > kb ? 1 : 0;
    });
    return [...this.allEntries];
  }

  entryPointsOf(id: string): readonly EntryPointFact[] {
    return memo(this.entries, id, () => this.store.entryPointsOf(id));
  }

  private callsFrom(id: string): EdgeFact[] {
    return memo(this.out, id, () => this.store.edgesFrom(id, CALL_KINDS));
  }

  private callsTo(id: string): EdgeFact[] {
    return memo(this.in, id, () => this.store.edgesTo(id, CALL_KINDS));
  }

  private readsOf(id: string): EdgeFact[] {
    return memo(this.readers, id, () => this.store.edgesTo(id, ["reads"]));
  }

  private implementations(id: string): string[] {
    return memo(this.overriddenBy, id, () => this.store.edgesTo(id, ["overrides"]).map((e) => e.fromId));
  }

  private overridden(id: string): string[] {
    return memo(this.overridesOf, id, () => this.store.edgesFrom(id, ["overrides"]).map((e) => e.toId));
  }

  private closure(start: string, step: (id: string) => string[]): string[] {
    const seen = new Set<string>();
    const queue = [...step(start)];
    while (queue.length > 0) {
      const id = queue.shift()!;
      if (seen.has(id)) continue;
      seen.add(id);
      queue.push(...step(id));
    }
    return [...seen].sort();
  }

  /** Members a symbol implements or overrides, transitively, sorted. */
  basesOf(id: string): string[] {
    return this.closure(id, (x) => this.overridden(x));
  }

  /** Project symbols one step away, sorted by id; dispatch targets follow overrides edges transitively. */
  neighbors(id: string, direction: Direction): Neighbor[] {
    const candidates: Neighbor[] = [];
    if (direction === "callees") {
      for (const edge of this.callsFrom(id)) {
        candidates.push({ id: edge.toId, edge, dispatch: false });
        for (const impl of this.closure(edge.toId, (x) => this.implementations(x))) candidates.push({ id: impl, edge, dispatch: true });
      }
    } else {
      for (const edge of this.callsTo(id)) candidates.push({ id: edge.fromId, edge, dispatch: false });
      if (direction === "dependents") for (const edge of this.readsOf(id)) candidates.push({ id: edge.fromId, edge, dispatch: false });
      for (const base of this.basesOf(id)) {
        for (const edge of this.callsTo(base)) candidates.push({ id: edge.fromId, edge, dispatch: true });
      }
    }
    this.loadSymbols(candidates.map((n) => n.id));
    const found = new Map<string, Neighbor>();
    for (const n of candidates) if (n.id !== id && this.symbols.get(n.id) && !found.has(n.id)) found.set(n.id, n);
    return [...found.values()].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  }

  /** Breadth-first traversal; nodes for which stopAt returns true are reported but not expanded. */
  traverse(start: string, direction: Direction, depth: number, stopAt?: (id: string) => boolean): Reached[] {
    const reached = new Map<string, Reached>([[start, { id: start, depth: 0, path: [start], via: null }]]);
    let frontier = [start];
    for (let d = 1; d <= depth && frontier.length > 0; d++) {
      const next: string[] = [];
      for (const id of frontier) {
        if (id !== start && stopAt?.(id)) continue;
        const from = reached.get(id)!;
        for (const n of this.neighbors(id, direction)) {
          if (reached.has(n.id)) continue;
          reached.set(n.id, { id: n.id, depth: d, path: [...from.path, n.id], via: n });
          next.push(n.id);
        }
      }
      frontier = next;
    }
    return [...reached.values()];
  }

  /** Effects of the symbol and of everything it calls, each with the shortest call path. */
  transitiveEffects(start: string, depth: number): EffectPath[] {
    return this.traverse(start, "callees", depth).flatMap((r) => this.effectsOf(r.id).map((effect) => ({ effect, path: r.path })));
  }

  shortestPath(from: string, to: string, depth: number): Reached | null {
    return this.traverse(from, "callees", depth).find((r) => r.id === to) ?? null;
  }
}
