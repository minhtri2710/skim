import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { isStale } from "../src/index/indexer.ts";
import { stronglyConnectedComponents } from "../src/index/merkle.ts";
import { open, openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const tmps: string[] = [];

function copyFixture(): string {
  const dir = mkdtempSync(join(tmpdir(), "skim-index-"));
  tmps.push(dir);
  cpSync(FIXTURE, dir, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  return dir;
}

afterEach(() => {
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

const dumpJson = async (root: string, store = openDatabase(":memory:")) => {
  await indexAt(root, store);
  return JSON.stringify(store.dump());
};

describe("indexer", () => {
  test("indexing the same tree twice re-extracts nothing and leaves byte-identical tables", async () => {
    const root = copyFixture();
    const store = open(root);
    const first = await indexAt(root, store);
    expect(first.reextracted).toHaveLength(11);
    const before = JSON.stringify(store.dump());
    const second = await indexAt(root, store);
    expect(second.reextracted).toEqual([]);
    expect(second.removed).toEqual([]);
    expect(JSON.stringify(store.dump())).toBe(before);
    expect(await isStale(loadWorkspace(root), store)).toBe(false);
    store.close();
    // a fresh database over the same tree produces the same rows
    expect(await dumpJson(root)).toBe(before);
  });

  test("editing a file re-extracts it and its Merkle dependents only, matching a full rebuild", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const pricing = join(root, "src/domain/pricing.ts");
    writeFileSync(pricing, readFileSync(pricing, "utf8").replace("const VAT_RATE = 0.2;", "const VAT_RATE = 0.21;"));
    expect(await isStale(loadWorkspace(root), store)).toBe(true);
    const report = await indexAt(root, store);
    expect(report.reextracted).toEqual(["src/domain/pricing.ts", "src/routes/orders.ts", "src/server.ts"]);
    expect(JSON.stringify(store.dump())).toBe(await dumpJson(root));
  });

  test("editing a file in an import cycle re-extracts the whole cycle and its dependents", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    writeFileSync(join(root, "src/util/format.ts"), readFileSync(join(root, "src/util/format.ts"), "utf8") + "\n// edited\n");
    expect((await indexAt(root, store)).reextracted).toEqual([
      "src/domain/pricing.ts",
      "src/routes/orders.ts",
      "src/server.ts",
      "src/ui/view.ts",
      "src/util/format.ts",
      "src/util/money.ts",
    ]);
  });

  test("deleting a file removes its facts", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    rmSync(join(root, "src/ui/view.ts"));
    const report = await indexAt(root, store);
    expect(report.removed).toEqual(["src/ui/view.ts"]);
    expect(report.reextracted).toEqual([]);
    const d = store.dump();
    expect(d.files.some((f) => f.path === "src/ui/view.ts")).toBe(false);
    expect(d.symbols.some((s) => String(s.file) === "src/ui/view.ts")).toBe(false);
    expect(d.edges.some((e) => String(e.from_id).startsWith("src/ui/view.ts#"))).toBe(false);
    expect(JSON.stringify(d)).toBe(await dumpJson(root));
  });

  test("entry points registered in another file than the handler survive edits to either file", async () => {
    const root = copyFixture();
    writeFileSync(
      join(root, "src/routes/admin.ts"),
      'import { Router } from "express";\nimport { handleRefund } from "./webhooks";\nexport const admin = Router();\nadmin.post("/admin/refund-hook", handleRefund);\n',
    );
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const adminEntry = () => store.listEntryPoints().filter((e) => e.detail === "POST /admin/refund-hook");
    expect(adminEntry()).toHaveLength(1);
    const webhooks = join(root, "src/routes/webhooks.ts");
    writeFileSync(webhooks, readFileSync(webhooks, "utf8") + "\n// edited\n");
    expect((await indexAt(root, store)).reextracted).toEqual(["src/routes/admin.ts", "src/routes/webhooks.ts", "src/server.ts"]);
    expect(adminEntry()).toHaveLength(1);
    rmSync(join(root, "src/routes/admin.ts"));
    await indexAt(root, store);
    expect(adminEntry()).toHaveLength(0);
    expect(JSON.stringify(store.dump())).toBe(await dumpJson(root));
  });

  test("edges to symbols outside the index are stored as text targets", async () => {
    const store = openDatabase(":memory:");
    await indexAt(FIXTURE, store);
    const targets = store.listEdges().map((e) => e.toId);
    expect(targets).toContain("ext:prisma-lite#Delegate.create");
    expect(store.db.query("PRAGMA foreign_key_check").all()).toEqual([]);
  });

  test("a failure during the update keeps the previous index", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const before = JSON.stringify(store.dump());
    writeFileSync(join(root, "src/domain/pricing.ts"), "export const broken = 1;\n");
    const upsert = store.upsertEdge.bind(store);
    store.upsertEdge = () => {
      throw new Error("disk full");
    };
    await expect(indexAt(root, store)).rejects.toThrow("disk full");
    store.upsertEdge = upsert;
    expect(JSON.stringify(store.dump())).toBe(before);
  });
});

describe("strongly connected components", () => {
  test("cycles are grouped and emitted dependencies first", async () => {
    const edges = new Map([
      ["a", ["b"]],
      ["b", ["c"]],
      ["c", ["b", "d"]],
      ["d", []],
    ]);
    expect(stronglyConnectedComponents(["a", "b", "c", "d"], edges)).toEqual([["d"], ["b", "c"], ["a"]]);
  });
});
