import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { AMBIGUOUS_CONFIDENCE, SYNTAX_CONFIDENCE } from "../src/lang/syntax.ts";
import type { EdgeFact } from "../src/model.ts";
import { openDatabase } from "../src/store/db.ts";
import { indexAt } from "./helpers.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "poly");
const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

function copy(): string {
  const dir = mkdtempSync(join(tmpdir(), "skim-poly-"));
  tmps.push(dir);
  cpSync(FIXTURE, dir, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  return dir;
}

const store = openDatabase(":memory:");
await indexAt(FIXTURE, store);
const edges = store.listEdges();
const edge = (from: string, to: string, kind: EdgeFact["kind"] = "calls") => edges.find((e) => e.fromId === from && e.toId === to && e.kind === kind);

describe("tree-sitter languages", () => {
  test("files are recorded with their language; unsupported languages with language and hash only", () => {
    const files = new Map(store.listFiles().map((f) => [f.path, f.language]));
    expect(files.get("py/app/db.py")).toBe("python");
    expect(files.get("go/store/store.go")).toBe("go");
    expect(files.get("java/src/main/java/com/shop/App.java")).toBe("java");
    expect(files.get("kt/Main.kt")).toBe("kotlin");
    expect(store.listSymbols("kt/Main.kt")).toEqual([]);
    expect(files.has("README.md")).toBe(false);
  });

  test("symbols with qualified names, kinds and exports", () => {
    const sym = (id: string) => {
      const s = store.getSymbol(id);
      return s && [s.kind, s.exported];
    };
    expect(sym("py/app/db.py#Repo")).toEqual(["class", true]);
    expect(sym("py/app/db.py#Repo.save")).toEqual(["method", true]);
    expect(sym("py/app/db.py#Repo._validate")).toEqual(["method", false]);
    expect(sym("py/app/util.py#helper@9")).toEqual(["function", true]);
    expect(sym("go/store/store.go#Store.Put")).toEqual(["method", true]);
    expect(sym("go/store/store.go#Store.log")).toEqual(["method", false]);
    expect(sym("java/src/main/java/com/shop/repo/OrderRepo.java#OrderRepo.save")).toEqual(["method", true]);
    expect(sym("java/src/main/java/com/shop/repo/OrderRepo.java#OrderRepo.check")).toEqual(["method", false]);
  });

  test("imports resolve to project files (python relative, go module path, java package) or external modules", () => {
    expect(edge("py/app/service.py#<module>", "py/app/db.py#<module>", "imports")).toBeDefined();
    expect(edge("py/app/service.py#<module>", "py/app/util.py#<module>", "imports")).toBeDefined();
    expect(edge("py/app/service.py#<module>", "ext:json#<module>", "imports")).toBeDefined();
    expect(edge("go/main.go#<module>", "go/store/store.go#<module>", "imports")?.provenance.detail).toBe("example.com/shop/store");
    expect(edge("go/main.go#<module>", "ext:fmt#<module>", "imports")).toBeDefined();
    expect(edge("java/src/main/java/com/shop/App.java#<module>", "java/src/main/java/com/shop/repo/OrderRepo.java#<module>", "imports")).toBeDefined();
  });

  test("calls resolve by name with syntax provenance: same file, package, imports, then ext:", () => {
    const calls: [string, string][] = [
      ["py/app/service.py#place_order", "py/app/db.py#open_repo"],
      ["py/app/service.py#place_order", "py/app/util.py#normalize"],
      ["py/app/service.py#place_order", "ext:json#dumps"],
      ["py/app/db.py#Repo.save", "py/app/db.py#Repo._validate"],
      ["go/main.go#main", "go/util.go#greet"],
      ["go/main.go#main", "go/store/store.go#New"],
      ["go/main.go#main", "ext:fmt#Println"],
      ["go/store/store.go#Store.Put", "go/store/store.go#Store.log"],
      ["java/src/main/java/com/shop/App.java#App.main", "java/src/main/java/com/shop/repo/OrderRepo.java#OrderRepo.save"],
      ["java/src/main/java/com/shop/App.java#App.run", "java/src/main/java/com/shop/App.java#App.helper"],
    ];
    for (const [from, to] of calls) {
      const e = edge(from, to);
      expect(e ? [from, to, e.provenance.source, e.provenance.confidence] : [from, to, "missing"]).toEqual([from, to, "syntax", SYNTAX_CONFIDENCE]);
    }
    expect(edge("py/app/db.py#open_repo", "py/app/db.py#Repo", "instantiates")).toBeDefined();
    expect(edge("java/src/main/java/com/shop/App.java#App.main", "java/src/main/java/com/shop/repo/OrderRepo.java#OrderRepo", "instantiates")).toBeDefined();
  });

  test("rust, ruby, php, c#, c++ and bash: imports to project files and calls across them", () => {
    const expected: [string, string, EdgeFact["kind"]][] = [
      ["rs/src/main.rs#<module>", "rs/src/store.rs#<module>", "imports"],
      ["rs/src/main.rs#main", "rs/src/store.rs#Store.put", "calls"],
      ["rs/src/store.rs#Store.put", "rs/src/store.rs#Store.log", "calls"],
      ["rb/lib/shop.rb#<module>", "rb/lib/shop/store.rb#<module>", "imports"],
      ["rb/lib/shop.rb#Shop.App.run", "rb/lib/shop/store.rb#Shop.Store.put", "calls"],
      ["php/src/App.php#<module>", "php/src/Models/Store.php#<module>", "imports"],
      ["php/src/App.php#App.run", "php/src/Models/Store.php#Store", "instantiates"],
      ["php/src/App.php#App.run", "php/src/Models/Store.php#Store.put", "calls"],
      ["cs/Shop/App.cs#<module>", "cs/Shop/Models/Store.cs#<module>", "imports"],
      ["cs/Shop/App.cs#App.Run", "cs/Shop/Models/Store.cs#Store.Put", "calls"],
      ["cpp/src/main.cpp#<module>", "cpp/src/store.h#<module>", "imports"],
      ["cpp/src/main.cpp#main", "cpp/src/store.h#Store.put", "calls"],
      ["sh/run.sh#<module>", "sh/lib.sh#<module>", "imports"],
      ["sh/run.sh#main", "sh/lib.sh#greet", "calls"],
    ];
    for (const [from, to, kind] of expected) expect([from, to, kind, edge(from, to, kind)?.provenance.source]).toEqual([from, to, kind, "syntax"]);
  });

  test("an ambiguous name gets an edge to every candidate at the lower confidence", () => {
    const root = copy();
    writeFileSync(join(root, "py/app/service.py"), readFileSync(join(root, "py/app/service.py"), "utf8") + "\n\nclass A:\n    def run(self):\n        pass\n\n\nclass B:\n    def run(self):\n        pass\n\n\ndef go(x):\n    x.run()\n");
    const s = openDatabase(":memory:");
    return indexAt(root, s).then(() => {
      const runs = s.edgesFrom("py/app/service.py#go").filter((e) => e.kind === "calls");
      expect(runs.map((e) => [e.toId, e.provenance.confidence])).toEqual([
        ["py/app/service.py#A.run", AMBIGUOUS_CONFIDENCE],
        ["py/app/service.py#B.run", AMBIGUOUS_CONFIDENCE],
      ]);
    });
  });

  test("ids are stable across runs and an edit re-extracts the file and its importers only", async () => {
    const root = copy();
    const a = openDatabase(":memory:");
    await indexAt(root, a);
    const b = openDatabase(":memory:");
    await indexAt(root, b);
    expect(JSON.stringify(b.dump())).toBe(JSON.stringify(a.dump()));
    expect((await indexAt(root, a)).reextracted).toEqual([]);
    writeFileSync(join(root, "py/app/util.py"), readFileSync(join(root, "py/app/util.py"), "utf8") + "\n# edited\n");
    expect((await indexAt(root, a)).reextracted).toEqual(["py/app/service.py", "py/app/util.py"]);
    writeFileSync(join(root, "go/store/store.go"), readFileSync(join(root, "go/store/store.go"), "utf8") + "\n// edited\n");
    expect((await indexAt(root, a)).reextracted).toEqual(["go/main.go", "go/store/store.go", "go/util.go"]);
    const fresh = openDatabase(":memory:");
    await indexAt(root, fresh);
    expect(JSON.stringify(a.dump())).toBe(JSON.stringify(fresh.dump()));
  });
});
