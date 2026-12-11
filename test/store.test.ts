import { Database } from "bun:sqlite";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, test } from "bun:test";
import { findingId, moduleId, symbolId, type Provenance } from "../src/model.ts";
import { openDatabase, SchemaMismatchError, type Store } from "../src/store/db.ts";
import { SCHEMA_VERSION } from "../src/store/schema.ts";

const prov: Provenance = { source: "ast", file: "src/db.ts", startLine: 3, endLine: 3, confidence: 1, detail: "call" };
const save = symbolId("src/db.ts", "saveOrder");
const route = symbolId("src/routes/orders.ts", "createOrder");

function writeFacts(store: Store): void {
  store.transaction(() => {
    store.upsertProject({ name: "", path: "." });
    store.upsertFile({ path: "src/db.ts", project: "", language: "typescript", contentHash: "c1", merkleHash: "m1" });
    store.upsertFile({ path: "src/routes/orders.ts", project: "", language: "typescript", contentHash: "c2", merkleHash: "m2" });
    const range = { startLine: 1, startCol: 1, endLine: 5, endCol: 2 };
    store.upsertSymbol({ id: moduleId("src/db.ts"), kind: "module", name: "<module>", file: "src/db.ts", range, exported: false, signature: "", bodyHash: "h0", decorators: [] });
    store.upsertSymbol({ id: save, kind: "function", name: "saveOrder", file: "src/db.ts", range, exported: true, signature: "(o: Order) => Promise<void>", bodyHash: "h1", decorators: [] });
    store.upsertSymbol({ id: route, kind: "route-handler", name: "createOrder", file: "src/routes/orders.ts", range, exported: false, signature: "", bodyHash: "h2", decorators: [] });
    store.upsertEdge({ fromId: route, toId: save, kind: "calls", provenance: { ...prov, file: "src/routes/orders.ts" } });
    store.upsertEdge({ fromId: save, toId: "ext:prisma-lite#create", kind: "calls", provenance: prov });
    store.upsertEffect({ symbolId: save, kind: "db-write", target: "order", operation: "insert", idempotent: false, callSite: { startLine: 3, startCol: 3, endLine: 3, endCol: 30 }, provenance: prov });
    store.upsertEntryPoint({ symbolId: route, kind: "http", retryable: false, detail: "POST /orders", provenance: { ...prov, file: "src/routes/orders.ts" } });
    const location = { file: "src/routes/orders.ts", startLine: 1, endLine: 5 };
    const id = findingId("idempotency", location, [save, route]);
    store.upsertFinding({ id, ruleId: "idempotency", severity: "error", message: "unguarded write", location, evidence: { path: [route, save] } });
    store.upsertVerdict({ findingId: id, inputHash: "h", model: "m", verdict: "confirmed", probability: 0.9 });
  });
}

describe("store", () => {
  test("upserting the same facts twice leaves identical rows", () => {
    const store = openDatabase(":memory:");
    writeFacts(store);
    const first = JSON.stringify(store.dump());
    writeFacts(store);
    const second = store.dump();
    expect(JSON.stringify(second)).toBe(first);
    expect(second.symbols).toHaveLength(3);
    expect(second.edges).toHaveLength(2);
    expect(second.effects).toHaveLength(1);
    expect(store.edgesTo(save).map((e) => e.fromId)).toEqual([route]);
    expect(store.effectsOf(save)[0]?.provenance).toEqual(prov);
  });

  test("deleteFactsForFile cascades to symbols, edges, effects and entry points", () => {
    const store = openDatabase(":memory:");
    writeFacts(store);
    store.deleteFactsForFile("src/db.ts");
    const d = store.dump();
    expect(d.files.map((f) => f.path)).toEqual(["src/routes/orders.ts"]);
    expect(d.symbols.map((s) => s.id)).toEqual([route]);
    // The route's edge to saveOrder survives: to_id is not a foreign key.
    expect(d.edges.map((e) => [e.from_id, e.to_id])).toEqual([[route, save]]);
    expect(d.effects).toHaveLength(0);
    expect(d.entry_points).toHaveLength(1);
  });

  test("deleteFactsForFile removes entry points and edges the file derived for symbols of other files", () => {
    const store = openDatabase(":memory:");
    writeFacts(store);
    store.upsertEntryPoint({ symbolId: save, kind: "http", retryable: false, detail: "POST /save", provenance: { ...prov, file: "src/routes/orders.ts" } });
    store.upsertEdge({ fromId: save, toId: "src/iface.ts#Repo.save", kind: "overrides", provenance: { ...prov, file: "src/routes/orders.ts" } });
    store.deleteFactsForFile("src/routes/orders.ts");
    expect(store.listEntryPoints()).toEqual([]);
    expect(store.listEdges("overrides")).toEqual([]);
    expect(store.getSymbol(save)?.id).toBe(save);
  });

  test("a failing transaction leaves previous facts intact", () => {
    const store = openDatabase(":memory:");
    writeFacts(store);
    const before = JSON.stringify(store.dump());
    expect(() =>
      store.transaction(() => {
        store.deleteFactsForFile("src/db.ts");
        throw new Error("crash");
      }),
    ).toThrow("crash");
    expect(JSON.stringify(store.dump())).toBe(before);
  });

  test("mismatched user_version fails fast", () => {
    const dir = mkdtempSync(join(tmpdir(), "skim-store-"));
    try {
      const path = join(dir, "skim.db");
      openDatabase(path).close();
      const raw = new Database(path);
      raw.run(`PRAGMA user_version = ${SCHEMA_VERSION + 1}`);
      raw.close();
      expect(() => openDatabase(path)).toThrow(SchemaMismatchError);
      expect(() => openDatabase(path)).toThrow(/delete the \.skim directory/);
      const older = new Database(path);
      older.run(`PRAGMA user_version = ${SCHEMA_VERSION}`);
      older.run("DROP TABLE refs");
      older.close();
      expect(() => openDatabase(path)).toThrow(/lacks table\(s\) refs/);
      const other = join(dir, "other.db");
      openDatabase(other).close();
      const altered = new Database(other);
      altered.run("ALTER TABLE edges DROP COLUMN dependency_types");
      altered.close();
      expect(() => openDatabase(other)).toThrow(/table\(s\) edges have other columns/);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("reopening a v1 database keeps its facts", () => {
    const dir = mkdtempSync(join(tmpdir(), "skim-store-"));
    try {
      const path = join(dir, "skim.db");
      const store = openDatabase(path);
      writeFacts(store);
      const before = JSON.stringify(store.dump());
      store.close();
      const reopened = openDatabase(path);
      expect(JSON.stringify(reopened.dump())).toBe(before);
      reopened.close();
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
