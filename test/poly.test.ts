import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { TYPED_CONFIDENCE } from "../src/lang/syntax.ts";
import type { EdgeFact } from "../src/model.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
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
  test("files are recorded with their language", () => {
    const files = new Map(store.listFiles().map((f) => [f.path, f.language]));
    expect(files.get("py/app/db.py")).toBe("python");
    expect(files.get("go/store/store.go")).toBe("go");
    expect(files.get("java/src/main/java/com/shop/App.java")).toBe("java");
    expect(files.get("lua/main.lua")).toBe("lua");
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

  test("calls resolve through scopes and declared or inferred types with scope provenance", () => {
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
      expect(e ? [from, to, e.provenance.source, e.provenance.confidence] : [from, to, "missing"]).toEqual([from, to, "scope", TYPED_CONFIDENCE]);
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
    for (const [from, to, kind] of expected) expect([from, to, kind, edge(from, to, kind)?.provenance.source]).toEqual([from, to, kind, kind === "imports" ? "syntax" : "scope"]);
  });

  test("lua: module tables are classes, require resolves to project files, calls resolve through the returned table", () => {
    const sym = (id: string) => {
      const s = store.getSymbol(id);
      return s && [s.kind, s.exported];
    };
    expect(sym("lua/main.lua#run")).toEqual(["function", false]);
    expect(sym("lua/shop/orders.lua#M")).toEqual(["class", true]);
    expect(sym("lua/shop/orders.lua#M.total")).toEqual(["method", true]);
    expect(sym("lua/shop/util.lua#util.log")).toEqual(["method", true]);
    const expected: [string, string, EdgeFact["kind"]][] = [
      ["lua/main.lua#<module>", "lua/shop/orders.lua#<module>", "imports"],
      ["lua/main.lua#<module>", "lua/shop/util.lua#<module>", "imports"],
      ["lua/main.lua#<module>", "lua/main.lua#run", "calls"],
      ["lua/main.lua#run", "lua/shop/orders.lua#M.total", "calls"],
      ["lua/main.lua#run", "lua/shop/util.lua#util.log", "calls"],
      ["lua/shop/orders.lua#M.total", "lua/shop/orders.lua#M.round", "calls"],
    ];
    for (const [from, to, kind] of expected) {
      const e = edge(from, to, kind);
      expect([from, to, kind, e?.provenance.source, e?.provenance.confidence]).toEqual([from, to, kind, kind === "imports" ? "syntax" : "scope", kind === "imports" ? 0.9 : TYPED_CONFIDENCE]);
    }
  });

  test("kotlin, swift, scala, dart and elixir: symbols, imports to project files and calls through declared types", () => {
    const sym = (id: string) => {
      const s = store.getSymbol(id);
      return s && [s.kind, s.exported];
    };
    expect(sym("kt/src/main/kotlin/com/shop/App.kt#App.helper")).toEqual(["method", false]);
    expect(sym("swift/Sources/Shop/App.swift#App.helper")).toEqual(["method", false]);
    expect(sym("scala/src/main/scala/com/shop/App.scala#Main")).toEqual(["class", true]);
    expect(sym("dart/lib/app.dart#App._helper")).toEqual(["method", false]);
    expect(sym("ex/lib/shop/app.ex#Shop.App.helper")).toEqual(["method", false]);
    const kt = "kt/src/main/kotlin/com/shop/";
    const sc = "scala/src/main/scala/com/shop/";
    const expected: [string, string, EdgeFact["kind"]][] = [
      [`${kt}App.kt#<module>`, `${kt}store/OrderStore.kt#<module>`, "imports"],
      [`${kt}App.kt#App.run`, `${kt}store/OrderStore.kt#OrderStore.save`, "calls"],
      [`${kt}App.kt#App.run`, `${kt}App.kt#App.helper`, "calls"],
      [`${kt}App.kt#main`, `${kt}store/OrderStore.kt#OrderStore`, "instantiates"],
      ["swift/Sources/Shop/App.swift#<module>", "swift/Sources/Store/OrderStore.swift#<module>", "imports"],
      ["swift/Sources/Shop/App.swift#App.run", "swift/Sources/Store/OrderStore.swift#OrderStore.save", "calls"],
      ["swift/Sources/Shop/App.swift#main", "swift/Sources/Shop/App.swift#App.run", "calls"],
      [`${sc}App.scala#<module>`, `${sc}store/OrderStore.scala#<module>`, "imports"],
      [`${sc}App.scala#App.run`, `${sc}store/OrderStore.scala#OrderStore.save`, "calls"],
      [`${sc}App.scala#Main.main`, `${sc}App.scala#App.run`, "calls"],
      ["dart/lib/app.dart#<module>", "dart/lib/store.dart#<module>", "imports"],
      ["dart/lib/app.dart#<module>", "ext:dart:convert#<module>", "imports"],
      ["dart/lib/app.dart#App.run", "dart/lib/store.dart#OrderStore.save", "calls"],
      ["dart/lib/app.dart#App.run", "dart/lib/app.dart#App._helper", "calls"],
      ["ex/lib/shop/app.ex#<module>", "ex/lib/shop/store.ex#<module>", "imports"],
      ["ex/lib/shop/app.ex#Shop.App.run", "ex/lib/shop/store.ex#Shop.Store.save", "calls"],
      ["ex/lib/shop/app.ex#Shop.App.run", "ex/lib/shop/app.ex#Shop.App.helper", "calls"],
      ["ex/lib/shop/app.ex#Shop.App.helper", "ext:Logger#info", "calls"],
    ];
    for (const [from, to, kind] of expected) {
      const e = edge(from, to, kind);
      expect([from, to, kind, e?.provenance.source, e?.provenance.confidence]).toEqual([from, to, kind, kind === "imports" ? "syntax" : "scope", kind === "imports" ? 0.9 : TYPED_CONFIDENCE]);
    }
    // an Elixir definition head is not a call
    expect(edges.filter((e) => e.fromId.startsWith("ex/") && e.kind === "calls" && e.toId.endsWith("#Shop.App.run"))).toEqual([]);
  });

  test("a call on a receiver of unknown type with several same-name candidates stays unresolved", () => {
    const root = copy();
    writeFileSync(join(root, "py/app/service.py"), readFileSync(join(root, "py/app/service.py"), "utf8") + "\n\nclass A:\n    def run(self):\n        pass\n\n\nclass B:\n    def run(self):\n        pass\n\n\ndef go(x):\n    x.run()\n");
    const s = openDatabase(":memory:");
    return indexAt(root, s).then(() => {
      const runs = s.edgesFrom("py/app/service.py#go").filter((e) => e.kind === "calls");
      expect(runs.map((e) => [e.toId, e.provenance.source])).toEqual([["unresolved:run", "scope"]]);
    });
  });

  test("a call picks the overload with its number of arguments", async () => {
    const root = mkdtempSync(join(tmpdir(), "skim-poly-"));
    tmps.push(root);
    mkdirSync(join(root, "p"));
    writeFileSync(join(root, "p/Repo.java"), "package p;\npublic interface Repo {\n  Object findAll();\n  Object findAll(int page);\n}\n");
    writeFileSync(join(root, "p/Ctl.java"), "package p;\nclass Ctl {\n  private Repo repo;\n  Object a(int page) { return repo.findAll(page); }\n  Object b() { return repo.findAll(); }\n}\n");
    const s = openDatabase(":memory:");
    await indexAt(root, s);
    const callees = (id: string) => s.edgesFrom(id).filter((e) => e.kind === "calls").map((e) => e.toId);
    expect(callees("p/Ctl.java#Ctl.a")).toEqual(["p/Repo.java#Repo.findAll@4"]);
    expect(callees("p/Ctl.java#Ctl.b")).toEqual(["p/Repo.java#Repo.findAll"]);
  });

  test("a JVM test source set sees its package in the main source set without imports", async () => {
    const root = mkdtempSync(join(tmpdir(), "skim-poly-"));
    tmps.push(root);
    const write = (rel: string, text: string) => {
      mkdirSync(join(root, rel, ".."), { recursive: true });
      writeFileSync(join(root, rel), text);
    };
    write("svc/src/main/java/p/Pet.java", "package p;\npublic class Pet { public void setName(String n) {} }\n");
    write("svc/src/test/java/p/PetTests.java", 'package p;\nclass PetTests { void t() { Pet pet = new Pet(); pet.setName("x"); } }\n');
    const s = openDatabase(":memory:");
    await indexAt(root, s);
    expect(s.edgesFrom("svc/src/test/java/p/PetTests.java#PetTests.t").map((e) => [e.kind, e.toId]).sort()).toEqual([
      ["calls", "svc/src/main/java/p/Pet.java#Pet.setName"],
      ["instantiates", "svc/src/main/java/p/Pet.java#Pet"],
    ]);
    write("svc/src/main/java/p/Pet.java", "package p;\npublic class Pet { public void rename(String n) {} }\n");
    expect((await indexAt(root, s)).reextracted).toEqual(["svc/src/main/java/p/Pet.java", "svc/src/test/java/p/PetTests.java"]);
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

describe("effects and entry points of python, go and java", async () => {
  const effects = store.listEffects().map((e) => [e.symbolId, e.kind, e.operation, e.idempotent, e.target, e.provenance.source]);
  const entries = store.listEntryPoints().map((e) => [e.symbolId, e.kind, e.retryable, e.detail]);
  const findings = (await runChecks(loadWorkspace(FIXTURE), store)).filter((f) => f.ruleId === "idempotency");
  const findingAt = (file: string) => findings.filter((f) => f.location.file === file).map((f) => f.location.startLine);

  test("sinks are classified from receiver types and imports, receivers and SQL literals", () => {
    expect(effects).toEqual([
      ["go/hooks/hooks.go#handlePayment", "db-write", "insert", false, "payments", "scope"],
      ["go/hooks/hooks.go#handlePayment", "http-out", "get", true, "https://ledger.example.com/sync", "scope"],
      ["java/src/main/java/com/shop/PaymentController.java#PaymentController.create", "db-write", "upsert", true, "orders", "scope"],
      ["java/src/main/java/com/shop/PaymentController.java#PaymentController.onPayment", "db-write", "insert", false, "ledger", "scope"],
      ["py/app/db.py#Repo.save", "db-write", "insert", false, "orders", "scope"],
      ["py/hooks/stripe.py#list_payments", "db-read", "select", true, "payments", "scope"],
      ["py/hooks/stripe.py#record_payment", "db-write", "insert", false, "payments", "scope"],
      ["py/hooks/tasks.py#notify", "http-out", "post", false, "https://hooks.example.com/notify", "scope"],
      ["py/hooks/views.py#refund_webhook", "db-write", "upsert", true, "Payment", "syntax"],
    ]);
  });

  test("FastAPI, Django urls, celery, net/http and Spring entry points", () => {
    expect(entries).toEqual([
      ["go/hooks/hooks.go#handlePayment", "webhook", true, "POST /webhooks/payment"],
      ["java/src/main/java/com/shop/PaymentController.java#PaymentController.create", "http", false, "POST /api/orders"],
      ["java/src/main/java/com/shop/PaymentController.java#PaymentController.onPayment", "queue", true, "kafka:payments.captured"],
      ["py/hooks/stripe.py#list_payments", "http", false, "GET /payments"],
      ["py/hooks/stripe.py#stripe_webhook", "webhook", true, "POST /webhooks/stripe"],
      ["py/hooks/tasks.py#notify", "queue", true, "celery:notify"],
      ["py/hooks/views.py#refund_webhook", "webhook", true, "ALL /webhooks/refund"],
    ]);
    expect(edge("go/hooks/hooks.go#Register", "go/hooks/hooks.go#handlePayment", "handles-route")).toBeDefined();
  });

  test("idempotency: unguarded inserts behind retryable entry points are found, upserts are not", () => {
    expect(findingAt("py/hooks/stripe.py")).toEqual([21]);
    expect(findingAt("go/hooks/hooks.go")).toEqual([15]);
    expect(findingAt("java/src/main/java/com/shop/PaymentController.java")).toEqual([20]);
    expect(findingAt("py/hooks/views.py")).toEqual([]);
  });

  test("custom effects and entry points from .skim-rules.yaml go through the same matcher", async () => {
    const root = copy();
    writeFileSync(
      join(root, ".skim-rules.yaml"),
      [
        "effects:",
        "  - { language: python, module: '^stripe$', member: '^create$', kind: http-out, operation: charge }",
        "entryPoints:",
        "  - { language: python, pattern: decorator, name: '^consumer\\.handler$', kind: queue, retryable: true }",
      ].join("\n"),
    );
    writeFileSync(
      join(root, "py/hooks/billing.py"),
      "import stripe\nfrom bus import consumer\n\n\n@consumer.handler('invoices')\ndef on_invoice(msg):\n    stripe.Charge.create(amount=msg['amount'])\n",
    );
    const s = openDatabase(":memory:");
    await indexAt(root, s);
    expect(s.listEffects().filter((e) => e.symbolId === "py/hooks/billing.py#on_invoice").map((e) => [e.kind, e.operation, e.idempotent])).toEqual([
      ["http-out", "charge", false],
    ]);
    expect(s.listEntryPoints().filter((e) => e.symbolId === "py/hooks/billing.py#on_invoice").map((e) => [e.kind, e.retryable, e.detail])).toEqual([
      ["queue", true, "consumer.handler invoices"],
    ]);
    const finding = (await runChecks(loadWorkspace(root), s)).find((f) => f.location.file === "py/hooks/billing.py");
    expect(finding?.location.startLine).toBe(7);
  });
});
