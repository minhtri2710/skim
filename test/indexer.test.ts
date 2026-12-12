import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, spyOn, test } from "bun:test";
import { isStale, RACY_MS } from "../src/index/indexer.ts";
import * as treesitter from "../src/lang/treesitter.ts";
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

/** Sets the mtime of every file under root to secondsAgo in the past (older than the racy margin). */
function age(root: string, files: readonly string[], secondsAgo: number): void {
  const t = Date.now() / 1000 - secondsAgo;
  for (const f of files) utimesSync(join(root, f), t, t);
}

describe("stat-first refresh", () => {
  test("a warm refresh reads no file whose size and mtime match, and leaves the same rows", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    const first = await indexAt(root, store);
    age(root, first.read, 60);
    // the mtimes moved: every file is read once more, but none changed
    const touched = await indexAt(root, store);
    expect(touched.read).toEqual(first.read);
    expect(touched.reextracted).toEqual([]);
    const before = JSON.stringify(store.dump());
    const warm = await indexAt(root, store);
    expect(warm.read).toEqual([]);
    expect(warm.reextracted).toEqual([]);
    expect(JSON.stringify(store.dump())).toBe(before);
    expect(before).toBe(await dumpJson(root));
  });

  test("a file modified within the racy margin of its last read is re-hashed even when size and mtime match", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    const pricing = join(root, "src/domain/pricing.ts");
    const { mtime } = statSync(pricing);
    await indexAt(root, store);
    // same size, same mtime, other content: only the content hash can tell
    writeFileSync(pricing, readFileSync(pricing, "utf8").replace("const VAT_RATE = 0.2;", "const VAT_RATE = 0.3;"));
    utimesSync(pricing, mtime, mtime);
    expect(Date.now() - mtime.getTime()).toBeLessThan(RACY_MS);
    const report = await indexAt(root, store);
    expect(report.read).toContain("src/domain/pricing.ts");
    expect(report.reextracted).toEqual(["src/domain/pricing.ts", "src/routes/orders.ts", "src/server.ts"]);
    expect(JSON.stringify(store.dump())).toBe(await dumpJson(root));
  });

  test("touching a file reads it without re-extracting, and the next refresh trusts it again", async () => {
    const root = copyFixture();
    const store = openDatabase(":memory:");
    const first = await indexAt(root, store);
    age(root, first.read, 60);
    await indexAt(root, store);
    age(root, ["src/db.ts"], 30);
    const touched = await indexAt(root, store);
    expect(touched.read).toEqual(["src/db.ts"]);
    expect(touched.reextracted).toEqual([]);
    expect((await indexAt(root, store)).read).toEqual([]);
  });

  test("a warm refresh of tree-sitter files loads no grammar; an edited one loads them and matches a rebuild", async () => {
    const root = mkdtempSync(join(tmpdir(), "skim-index-poly-"));
    tmps.push(root);
    cpSync(join(import.meta.dir, "fixtures", "poly"), root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
    const store = openDatabase(":memory:");
    const first = await indexAt(root, store);
    age(root, first.read, 60);
    await indexAt(root, store);
    const before = JSON.stringify(store.dump());
    const loads = spyOn(treesitter, "loadGrammars");
    try {
      const warm = await indexAt(root, store);
      expect(warm.reextracted).toEqual([]);
      expect(loads).not.toHaveBeenCalled();
      expect(JSON.stringify(store.dump())).toBe(before);
      const service = join(root, "py/app/service.py");
      writeFileSync(service, `${readFileSync(service, "utf8")}\n\ndef added():\n    return 1\n`);
      const edited = await indexAt(root, store);
      expect(edited.reextracted).toContain("py/app/service.py");
      expect(loads).toHaveBeenCalled();
    } finally {
      loads.mockRestore();
    }
    expect(store.getSymbol("py/app/service.py#added")?.kind).toBe("function");
    expect(JSON.stringify(store.dump())).toBe(await dumpJson(root));
  });

  test("cached imports are re-resolved when the file listing changes", async () => {
    const root = copyFixture();
    writeFileSync(join(root, "src/late.ts"), 'import { extra } from "./extra";\nexport const late = () => extra();\n');
    const store = openDatabase(":memory:");
    const first = await indexAt(root, store);
    age(root, first.read, 60);
    await indexAt(root, store);
    // late.ts is trusted from its stat, but the module it imports now exists
    writeFileSync(join(root, "src/extra.ts"), "export const extra = () => 1;\n");
    const report = await indexAt(root, store);
    expect(report.read).toEqual(["src/extra.ts"]);
    expect(report.reextracted).toEqual(["src/extra.ts", "src/late.ts"]);
    expect(store.listEdges("imports").some((e) => e.fromId === "src/late.ts#<module>" && e.toId === "src/extra.ts#<module>")).toBe(true);
    expect(JSON.stringify(store.dump())).toBe(await dumpJson(root));
  });
});

describe("package lookups", () => {
  // every name lookup among package siblings is one map access: a scan of the package per lookup took 8.6 s here
  test("1000 Java classes of one package index in under 4 seconds, resolving same-package calls", async () => {
    const root = mkdtempSync(join(tmpdir(), "skim-java-pkg-"));
    tmps.push(root);
    mkdirSync(join(root, "src/p"), { recursive: true });
    const n = 1000;
    for (let i = 0; i < n; i++) {
      const next = (i + 1) % n;
      writeFileSync(
        join(root, `src/p/C${i}.java`),
        `package p;\npublic class C${i} {\n  private C${next} other = new C${next}();\n  public int run${i}(int x) { StringBuilder sb = new StringBuilder(String.valueOf(x)); java.util.List<String> l = new java.util.ArrayList<String>(); l.add(sb.toString()); return other.run${next}(helper(x)); }\n  int helper(int y) { return Util.twice(y); }\n}\n`,
      );
    }
    writeFileSync(join(root, "src/p/Util.java"), "package p;\npublic class Util {\n  static int twice(int y) { return 2 * y; }\n}\n");
    const store = openDatabase(":memory:");
    const t = performance.now();
    await indexAt(root, store);
    expect(performance.now() - t).toBeLessThan(4000);
    const calls = store.edgesFrom("src/p/C7.java#C7.run7").map((e) => `${e.kind} ${e.toId}`);
    // java.lang names need no import and java.util.List is fully qualified: both resolve as external types
    expect(calls).toEqual([
      "calls ext:java.lang#String.valueOf",
      "instantiates ext:java.lang#StringBuilder",
      "calls ext:java.lang#StringBuilder.toString",
      "calls ext:java.util#List.add",
      "calls src/p/C7.java#C7.helper",
      "calls src/p/C8.java#C8.run8",
    ]);
    expect(store.edgesFrom("src/p/C7.java#C7.helper").map((e) => e.toId)).toEqual(["src/p/Util.java#Util.twice"]);
    // the stat cache holds imports only: siblings follow from the listing, and storing them is quadratic in package size
    expect(store.listFileStats().every((s) => s.deps.length === 0)).toBe(true);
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
