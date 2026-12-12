import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { symbolId, type EdgeFact, type EdgeKind, type SymbolFact } from "../src/model.ts";
import { CallGraph, type Direction } from "../src/slice/graph.ts";
import { neighborhood, searchSymbols } from "../src/slice/query.ts";
import { displayTarget } from "../src/slice/target.ts";
import { openDatabase, type Store } from "../src/store/db.ts";
import { indexAt } from "./helpers.ts";

const CALL_KINDS = new Set<EdgeKind>(["calls", "instantiates", "references", "handles-route", "consumes-queue"]);
const byId = (a: { id: string }, b: { id: string }) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

/** One step of the call graph computed from a full scan of the store: the oracle for the indexed lookups. */
function scanNeighbors(store: Store, id: string, direction: Direction): [string, boolean, EdgeFact][] {
  const symbols = new Set(store.listSymbols().map((s) => s.id));
  const edges = store.listEdges();
  /** Symbols reached from start over overrides edges: toward bases (up) or toward implementations (down). */
  const closure = (start: string, toward: "up" | "down"): string[] => {
    const seen = new Set<string>();
    const queue = [start];
    while (queue.length > 0) {
      const at = queue.shift()!;
      for (const e of edges) {
        if (e.kind !== "overrides") continue;
        const next = toward === "up" ? (e.fromId === at ? e.toId : null) : e.toId === at ? e.fromId : null;
        if (next !== null && !seen.has(next)) {
          seen.add(next);
          queue.push(next);
        }
      }
    }
    return [...seen].sort();
  };
  const found = new Map<string, [string, boolean, EdgeFact]>();
  const add = (to: string, dispatch: boolean, e: EdgeFact) => {
    if (to !== id && symbols.has(to) && !found.has(to)) found.set(to, [to, dispatch, e]);
  };
  if (direction === "callees") {
    for (const e of edges) {
      if (e.fromId !== id || !CALL_KINDS.has(e.kind)) continue;
      add(e.toId, false, e);
      for (const impl of closure(e.toId, "down")) add(impl, true, e);
    }
  } else {
    for (const e of edges) if (e.toId === id && CALL_KINDS.has(e.kind)) add(e.fromId, false, e);
    if (direction === "dependents") for (const e of edges) if (e.toId === id && e.kind === "reads") add(e.fromId, false, e);
    for (const base of closure(id, "up")) for (const e of edges) if (e.toId === base && CALL_KINDS.has(e.kind)) add(e.fromId, true, e);
  }
  return [...found.values()].sort((a, b) => byId({ id: a[0] }, { id: b[0] }));
}

/** Symbol search computed from a full scan of the store: the oracle for the search index. */
function scanSearch(store: Store, query: string): string[] {
  const q = query.toLowerCase();
  const rank = (s: SymbolFact) => (s.name.toLowerCase() === q ? 0 : s.name.toLowerCase().startsWith(q) ? 1 : s.id.toLowerCase().includes(q) ? 2 : null);
  return store
    .listSymbols()
    .filter((s) => s.kind !== "module" && rank(s) !== null)
    .sort((a, b) => rank(a)! - rank(b)! || byId(a, b))
    .map((s) => s.id);
}

const fixtures = await Promise.all(
  ["app", "poly", "typed"].map(async (name) => {
    const store = openDatabase(":memory:");
    await indexAt(join(import.meta.dir, "fixtures", name), store);
    return { name, store };
  }),
);

describe("indexed call graph", () => {
  test("every symbol's neighbors in every direction match a full scan of the facts", () => {
    for (const { name, store } of fixtures) {
      const graph = new CallGraph(store);
      for (const s of store.listSymbols()) {
        for (const d of ["callers", "callees", "dependents"] as const) {
          const got = graph.neighbors(s.id, d).map((n) => [n.id, n.dispatch, n.edge] as const);
          expect([name, s.id, d, got]).toEqual([name, s.id, d, scanNeighbors(store, s.id, d)]);
        }
      }
    }
  });

  test("dispatch follows overrides edges transitively in both directions", () => {
    const store = openDatabase(":memory:");
    const file = "src/a.ts";
    const prov = { source: "ast" as const, file, startLine: 1, endLine: 1, confidence: 1, detail: "" };
    const range = { startLine: 1, startCol: 1, endLine: 1, endCol: 2 };
    const [base, mid, leaf, caller] = ["Base.run", "Mid.run", "Leaf.run", "main"].map((q) => symbolId(file, q)) as [string, string, string, string];
    store.transaction(() => {
      store.upsertProject({ name: "", path: "." });
      store.upsertFile({ path: file, project: "", language: "typescript", contentHash: "c", merkleHash: "m" });
      for (const id of [base, mid, leaf, caller]) store.upsertSymbol({ id, kind: "method", name: id.slice(id.indexOf("#") + 1), file, range, exported: false, signature: "", bodyHash: "", decorators: [] });
      store.upsertEdge({ fromId: caller, toId: base, kind: "calls", provenance: { ...prov, startLine: 7 } });
      store.upsertEdge({ fromId: mid, toId: base, kind: "overrides", provenance: prov });
      store.upsertEdge({ fromId: leaf, toId: mid, kind: "overrides", provenance: prov });
    });
    const graph = new CallGraph(store);
    expect(graph.neighbors(caller, "callees").map((n) => [n.id, n.dispatch])).toEqual([
      [base, false],
      [leaf, true],
      [mid, true],
    ]);
    expect(graph.neighbors(leaf, "callers").map((n) => [n.id, n.dispatch, n.edge.provenance.startLine])).toEqual([[caller, true, 7]]);
    expect(graph.basesOf(leaf)).toEqual([base, mid]);
    expect(neighborhood(graph, caller, "callees", 2).map((h) => [h.target, h.depth, h.via?.dispatch])).toEqual([
      ["src/a.ts:Base.run", 1, false],
      ["src/a.ts:Leaf.run", 1, true],
      ["src/a.ts:Mid.run", 1, true],
    ]);
    for (const id of [base, mid, leaf, caller]) for (const d of ["callers", "callees"] as const) expect(graph.neighbors(id, d).map((n) => [n.id, n.dispatch, n.edge] as const)).toEqual(scanNeighbors(store, id, d));
  });
});

describe("symbol search index", () => {
  test("exact, prefix and substring matches rank like a full scan, ties by id, for any query text", () => {
    for (const { name, store } of fixtures) {
      for (const q of ["save", "SAVE", "order", "notify", "run", "s", "e", "Store", "py/app", ".java#", "#<", "a*b", "?", "[", "%", "_", "zzz-none"]) {
        expect([name, q, searchSymbols(store, q, Number.MAX_SAFE_INTEGER).map((h) => h.target)]).toEqual([name, q, scanSearch(store, q).map(displayTarget)]);
      }
    }
  });

  test("the index follows symbol updates and file deletion", () => {
    const store = openDatabase(":memory:");
    const range = { startLine: 1, startCol: 1, endLine: 1, endCol: 2 };
    const sym = (name: string): SymbolFact => ({ id: symbolId("src/x.ts", "fn"), kind: "function", name, file: "src/x.ts", range, exported: true, signature: "", bodyHash: "", decorators: [] });
    store.upsertProject({ name: "", path: "." });
    store.upsertFile({ path: "src/x.ts", project: "", language: "typescript", contentHash: "c", merkleHash: "m" });
    store.upsertSymbol(sym("Alpha"));
    store.upsertSymbol(sym("Beta"));
    expect(searchSymbols(store, "alpha", 10)).toEqual([]);
    expect(searchSymbols(store, "beta", 10).map((h) => h.target)).toEqual(["src/x.ts:fn"]);
    store.deleteFactsForFile("src/x.ts");
    expect(searchSymbols(store, "fn", 10)).toEqual([]);
    expect(store.db.query("SELECT count(*) AS n FROM symbol_search").get()).toEqual({ n: 0 });
  });
});
