import type { EdgeFact, EdgeKind, EffectFact, EntryPointFact, SymbolFact } from "../model.ts";
import type { Store } from "../store/db.ts";

/** Edge kinds along which control flows from one symbol into another. */
const CALL_KINDS: ReadonlySet<EdgeKind> = new Set(["calls", "instantiates", "references", "handles-route", "consumes-queue"]);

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

function push<K, V>(map: Map<K, V[]>, key: K, value: V): void {
  const list = map.get(key);
  if (list) list.push(value);
  else map.set(key, [value]);
}

/** In-memory call graph over the stored facts, with interface dispatch through "overrides" edges. */
export class CallGraph {
  private readonly symbols = new Map<string, SymbolFact>();
  private readonly out = new Map<string, EdgeFact[]>();
  private readonly in = new Map<string, EdgeFact[]>();
  private readonly readers = new Map<string, EdgeFact[]>();
  private readonly overriddenBy = new Map<string, string[]>();
  private readonly overridesOf = new Map<string, string[]>();
  private readonly effects = new Map<string, EffectFact[]>();
  private readonly entries = new Map<string, EntryPointFact[]>();

  constructor(store: Store) {
    for (const s of store.listSymbols()) this.symbols.set(s.id, s);
    for (const e of store.listEdges()) {
      if (e.kind === "overrides") {
        push(this.overriddenBy, e.toId, e.fromId);
        push(this.overridesOf, e.fromId, e.toId);
      } else if (e.kind === "reads") {
        push(this.readers, e.toId, e);
      } else if (CALL_KINDS.has(e.kind)) {
        push(this.out, e.fromId, e);
        push(this.in, e.toId, e);
      }
    }
    for (const e of store.listEffects()) push(this.effects, e.symbolId, e);
    for (const e of store.listEntryPoints()) push(this.entries, e.symbolId, e);
  }

  symbol(id: string): SymbolFact | undefined {
    return this.symbols.get(id);
  }

  effectsOf(id: string): readonly EffectFact[] {
    return this.effects.get(id) ?? [];
  }

  /** Every entry point, sorted by symbol id, kind and detail. */
  allEntryPoints(): EntryPointFact[] {
    return [...this.entries.values()].flat().sort((a, b) => {
      const ka = `${a.symbolId}\u0000${a.kind}\u0000${a.detail}`;
      const kb = `${b.symbolId}\u0000${b.kind}\u0000${b.detail}`;
      return ka < kb ? -1 : ka > kb ? 1 : 0;
    });
  }

  entryPointsOf(id: string): readonly EntryPointFact[] {
    return this.entries.get(id) ?? [];
  }

  private closure(start: string, step: Map<string, string[]>): string[] {
    const seen = new Set<string>();
    const queue = [...(step.get(start) ?? [])];
    while (queue.length > 0) {
      const id = queue.shift()!;
      if (seen.has(id)) continue;
      seen.add(id);
      queue.push(...(step.get(id) ?? []));
    }
    return [...seen].sort();
  }

  /** Members a symbol implements or overrides, transitively, sorted. */
  basesOf(id: string): string[] {
    return this.closure(id, this.overridesOf);
  }

  /** Project symbols one step away, sorted by id; dispatch targets follow overrides edges transitively. */
  neighbors(id: string, direction: Direction): Neighbor[] {
    const found = new Map<string, Neighbor>();
    const add = (n: Neighbor) => {
      if (n.id !== id && this.symbols.has(n.id) && !found.has(n.id)) found.set(n.id, n);
    };
    if (direction === "callees") {
      for (const edge of this.out.get(id) ?? []) {
        add({ id: edge.toId, edge, dispatch: false });
        for (const impl of this.closure(edge.toId, this.overriddenBy)) add({ id: impl, edge, dispatch: true });
      }
    } else {
      for (const edge of this.in.get(id) ?? []) add({ id: edge.fromId, edge, dispatch: false });
      if (direction === "dependents") for (const edge of this.readers.get(id) ?? []) add({ id: edge.fromId, edge, dispatch: false });
      for (const base of this.closure(id, this.overridesOf)) {
        for (const edge of this.in.get(base) ?? []) add({ id: edge.fromId, edge, dispatch: true });
      }
    }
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
