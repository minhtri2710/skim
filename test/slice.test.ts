import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { CallGraph } from "../src/slice/graph.ts";
import { backwardSlice, forwardSlice } from "../src/slice/slice.ts";
import { loadStatementGrammars, SourceView } from "../src/slice/source.ts";
import { displayTarget, parseTarget, resolveTarget, TargetError } from "../src/slice/target.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const ROOT = join(import.meta.dir, "fixtures", "app");
const store = openDatabase(":memory:");
const WS = loadWorkspace(ROOT);
await indexAt(ROOT, store);
const graph = new CallGraph(store);
const source = new SourceView(WS, await loadStatementGrammars());
const ORDERS = "src/routes/orders.ts#callback@9";

describe("targets", () => {
  test("parse names, lines and ranges", async () => {
    expect(parseTarget("src/db.ts:saveOrder", WS)).toEqual({ file: "src/db.ts", name: "saveOrder" });
    expect(parseTarget("./src/db.ts:8", WS)).toEqual({ file: "src/db.ts", lines: { start: 8, end: 8 } });
    expect(parseTarget(`${ROOT}/src/db.ts:7-9`, WS)).toEqual({ file: "src/db.ts", lines: { start: 7, end: 9 } });
    expect(() => parseTarget("src/db.ts", WS)).toThrow(TargetError);
  });

  test("lines resolve to the innermost symbol and printed targets resolve back to the same symbol", async () => {
    expect(resolveTarget(store, WS, "src/db.ts:8").symbol.id).toBe("src/db.ts#saveOrder");
    expect(resolveTarget(store, WS, "src/consumers/payment.ts:10").symbol.id).toBe("src/consumers/payment.ts#startPaymentConsumer.callback@8");
    expect(resolveTarget(store, WS, "src/db.ts:2").symbol.id).toBe("src/db.ts#<module>");
    for (const s of store.listSymbols()) expect(resolveTarget(store, WS, displayTarget(s.id)).symbol.id).toBe(s.id);
  });

  test("unknown names fail with candidates", async () => {
    expect(() => resolveTarget(store, WS, "src/db.ts:saveOrdr")).toThrow(/candidates: src\/db\.ts:saveOrder/);
  });
});

describe("graph", () => {
  test("transitive effects keep the call path as evidence", async () => {
    const effects = graph.transitiveEffects(ORDERS, 10).map((e) => [e.effect.kind, e.effect.operation, e.path.map(displayTarget)]);
    expect(effects).toContainEqual(["db-write", "insert", ["src/routes/orders.ts:callback@9", "src/db.ts:saveOrder"]]);
    expect(effects).toContainEqual(["queue-publish", "publish", ["src/routes/orders.ts:callback@9", "src/events.ts:publishOrderCreated"]]);
  });

  test("interface calls dispatch to implementations in both directions", async () => {
    expect(graph.neighbors(ORDERS, "callees").find((n) => n.id === "src/clients/notify.ts#HttpNotifier.notify")?.dispatch).toBe(true);
    expect(graph.neighbors("src/clients/notify.ts#HttpNotifier.notify", "callers").map((n) => n.id)).toEqual([ORDERS]);
  });

  test("depth limits traversal", async () => {
    const ids = graph.traverse(ORDERS, "callees", 1).map((r) => r.id);
    expect(ids).toContain("src/domain/pricing.ts#totalCents");
    expect(ids).not.toContain("src/util/money.ts#toCents");
  });
});

describe("slices", () => {
  test("forward slice from POST /orders reaches the write and publish and prunes pure pricing", async () => {
    const slice = forwardSlice(graph, source, ORDERS, 12, false);
    const targets = slice.entries.map((e) => e.target);
    expect(targets).toEqual([
      "src/routes/orders.ts:callback@9",
      "src/clients/notify.ts:HttpNotifier.notify",
      "src/db.ts:saveOrder",
      "src/events.ts:publishOrderCreated",
    ]);
    const kinds = slice.entries.flatMap((e) => e.effects.map((f) => `${f.kind} ${f.operation}`));
    expect(kinds).toEqual(expect.arrayContaining(["db-write insert", "queue-publish publish"]));
    expect(targets.some((t) => t.startsWith("src/domain/pricing.ts"))).toBe(false);
    const save = slice.entries.find((e) => e.target === "src/db.ts:saveOrder")!;
    expect(save.path).toEqual(["src/routes/orders.ts:callback@9", "src/db.ts:saveOrder"]);
    expect(save.snippet).toContain("prisma.order.create");
  });

  test("backward slice walks callers up to entry points", async () => {
    const slice = backwardSlice(graph, source, "src/util/money.ts#toCents", 12);
    const byTarget = new Map(slice.entries.map((e) => [e.target, e]));
    expect(byTarget.get("src/routes/orders.ts:callback@9")?.reason).toBe("entry point: http POST /orders");
    expect(byTarget.get("src/domain/pricing.ts:totalCents")?.depth).toBe(1);
    // traversal stops at the entry point instead of continuing to the module that registers it
    expect(byTarget.has("src/routes/orders.ts:<module>")).toBe(false);
  });

  test("slices are deterministic", async () => {
    expect(JSON.stringify(forwardSlice(graph, source, ORDERS, 12, true))).toBe(JSON.stringify(forwardSlice(graph, source, ORDERS, 12, true)));
  });
});

describe("intra slice", () => {
  const sliceOf = (target: string) => {
    const { symbol, lines } = resolveTarget(store, WS, target);
    return source.lineSlices(symbol, lines!.start)[0]!;
  };

  test("prisma create args depend on the variable built from req.body and the guarding if", async () => {
    const s = sliceOf("src/routes/webhooks.ts:16");
    expect(s.lines.map((l) => [l.startLine, l.reason])).toEqual([
      [12, "param"],
      [13, "data"],
      [14, "data"],
      [15, "control"],
      [16, "sink"],
    ]);
    expect(s.lines.find((l) => l.startLine === 13)?.text).toContain("req.body");
    expect(s.inputs).toEqual(["prisma"]);
  });

  test("early-return guards before the sink and transitive definitions are included", async () => {
    const s = sliceOf("src/routes/orders.ts:16");
    expect(s.lines.map((l) => [l.startLine, l.endLine, l.reason])).toEqual([
      [9, 9, "param"],
      [10, 10, "data"],
      [11, 11, "data"],
      [12, 12, "guard"],
      [13, 13, "guard"],
      [15, 15, "data"],
      [16, 16, "sink"],
    ]);
  });

  test("forward slices with effects carry the intra slice of each effect", async () => {
    const consumer = "src/consumers/payment.ts#startPaymentConsumer.callback@8";
    const fx = forwardSlice(graph, source, consumer, 4, true).entries[0]!.effects[0]!;
    expect(fx.intra?.lines.map((l) => l.reason)).toEqual(["param", "data", "sink"]);
  });
});

describe("flow map", () => {
  test("per-statement nodes with reads, writes and calls", async () => {
    const nodes = source.flow(store.getSymbol(ORDERS)!);
    expect(nodes.map((n) => [n.kind, n.startLine, n.depth])).toEqual([
      ["entry", 9, 0],
      ["action", 10, 1],
      ["action", 11, 1],
      ["decision", 12, 1],
      ["return", 13, 2],
      ["action", 15, 1],
      ["action", 16, 1],
      ["action", 17, 1],
      ["action", 18, 1],
      ["return", 19, 1],
    ]);
    expect(nodes[0]!.writes).toEqual(["req", "res"]);
    expect(nodes[1]).toMatchObject({ reads: ["req.body.items"], writes: ["items"] });
    expect(nodes[3]).toMatchObject({ reads: ["items.length"] });
    expect(nodes[5]).toMatchObject({ writes: ["order"], calls: ["crypto.randomUUID", "totalCents"] });
    expect(nodes[6]).toMatchObject({ reads: ["order", "saveOrder"], calls: ["saveOrder"] });
  });
});
