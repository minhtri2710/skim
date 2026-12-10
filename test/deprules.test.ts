import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { buildGraph, toDot, toMermaid } from "../src/graph/graph.ts";
import type { FindingFact } from "../src/model.ts";
import { Session } from "../src/ops.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

function write(root: string, file: string, text: string): void {
  mkdirSync(dirname(join(root, file)), { recursive: true });
  writeFileSync(join(root, file), text);
}

/** The app fixture plus a package.json, an orphan, a test file and two extra installed packages. */
function fixture(rules: string): string {
  const root = mkdtempSync(join(tmpdir(), "skim-deprules-"));
  tmps.push(root);
  cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  write(root, ".skim-rules.yaml", `${readFileSync(join(FIXTURE, ".skim-rules.yaml"), "utf8")}${rules}`);
  write(
    root,
    "package.json",
    JSON.stringify({ name: "app", dependencies: { express: "4", pg: "8", "old-lib": "1", "untyped-lib": "1" }, devDependencies: { "prisma-lite": "1", "@types/express": "4", "@types/pg": "8" } }),
  );
  write(root, "node_modules/old-lib/package.json", JSON.stringify({ name: "old-lib", version: "1.0.0", deprecated: "use new-lib", types: "index.d.ts" }));
  write(root, "node_modules/old-lib/index.d.ts", "export declare const legacy: number;\n");
  write(root, "node_modules/untyped-lib/package.json", JSON.stringify({ name: "untyped-lib", version: "1.0.0", main: "index.js" }));
  write(root, "src/util/legacy.ts", 'import { legacy } from "old-lib";\nimport untyped from "untyped-lib";\nexport const both = [legacy, untyped];\n');
  write(root, "src/util/unused.ts", "export const nothing = 0;\n");
  write(root, "src/db.test.ts", 'import { PrismaClient } from "prisma-lite";\nexport const client = new PrismaClient();\n');
  return root;
}

async function findings(root: string, family: string): Promise<string[]> {
  const store = openDatabase(":memory:");
  await indexAt(root, store);
  return (await runChecks(loadWorkspace(root), store))
    .filter((f: FindingFact) => f.ruleId === family || f.ruleId.startsWith(`${family}:`))
    .map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine} ${f.message}`)
    .sort();
}

describe("dependency rules", async () => {
  const defaults = fixture("");
  const configured = fixture(`orphans:
  severity: warning
allowed:
  - { from: { path: "^src/(routes|consumers|server)" }, to: { path: "^src/" } }
  - { from: { path: "^src/" }, to: { package: "express|pg|prisma-lite|kafka-lite" } }
  - { from: { path: "^src/(ui|domain|util)/" }, to: { path: "^src/(util|domain)/" } }
  - { from: { path: "^src/util/legacy" }, to: { package: "old-lib|untyped-lib" } }
reachable:
  - { name: ui-not-to-format, from: { path: "^src/ui/" }, to: { path: "^src/util/format[.]ts$" }, allowed: false }
  - { name: ui-not-to-events, from: { path: "^src/ui/" }, to: { path: "^src/events[.]ts$" }, allowed: false }
deprecated: null
undeclared: null
devInProd: null
typesMissing: null
`);

  test("orphans: a module with no imports and no importers, not entry files, test files or entry points", async () => {
    expect(await findings(configured, "orphans")).toEqual([
      "orphans src/util/unused.ts:1 src/util/unused.ts imports no project module or package, no module imports it, and it has no entry point",
    ]);
    expect(await findings(defaults, "orphans")).toEqual([]);
  });

  test("allowed: only imports matching no allowed rule", async () => {
    expect(await findings(configured, "allowed")).toEqual(["allowed src/ui/view.ts:1 src/ui/view.ts imports src/db.ts, which no allowed rule permits"]);
    expect(await findings(defaults, "allowed")).toEqual([]);
  });

  test("reachable: a transitive import path is flagged with its chain; an unreachable target is not", async () => {
    const out = await findings(configured, "reachable");
    expect(out).toEqual([
      'reachable:ui-not-to-format src/ui/view.ts:2 src/ui/view.ts reaches src/util/format.ts through 2 imports, which rule "ui-not-to-format" forbids',
    ]);
  });

  test("deprecated: the installed package.json deprecated notice; packages without one are quiet", async () => {
    expect(await findings(defaults, "deprecated")).toEqual(["deprecated src/util/legacy.ts:1 src/util/legacy.ts imports the deprecated package old-lib: use new-lib"]);
    expect(await findings(configured, "deprecated")).toEqual([]);
  });

  test("undeclared: imports missing from the nearest package.json", async () => {
    expect(await findings(defaults, "undeclared")).toEqual(["undeclared src/events.ts:1 src/events.ts imports kafka-lite, which package.json does not declare"]);
  });

  test("dev-in-prod: non-test code importing a devDependency; test files may", async () => {
    expect(await findings(defaults, "dev-in-prod")).toEqual(["dev-in-prod src/db.ts:2 src/db.ts imports prisma-lite, declared only in devDependencies of package.json"]);
  });

  test("types:missing: a package with neither bundled types nor @types; @types/express counts as types", async () => {
    expect(await findings(defaults, "types")).toEqual([
      "types:missing src/util/legacy.ts:2 untyped-lib has no type declarations, so calls and effects through it may be missed; install @types/untyped-lib if it exists",
    ]);
  });
});

describe("graph export", async () => {
  const session = new Session(FIXTURE, openDatabase(":memory:"));
  await session.refresh();

  test("dot output is deterministic, has balanced braces and quoted node ids", () => {
    const g = buildGraph(session, "module", undefined, 2);
    const dot = toDot(g);
    expect(toDot(buildGraph(session, "module", undefined, 2))).toBe(dot);
    expect(dot.split("{").length).toBe(dot.split("}").length);
    for (const line of dot.split("\n").filter((l) => l.includes("->") || l.includes("[label="))) expect(line).toMatch(/^ {2}"[^"]+"( -> "[^"]+")?/);
    expect(dot).toContain('"src/util/money.ts" -> "src/util/format.ts";');
  });

  test("mermaid output starts with graph and a focus keeps only nodes within depth", () => {
    const g = buildGraph(session, "module", "src/db.ts", 1);
    expect(g.nodes.map((n) => n.id)).toEqual(["src/consumers/payment.ts", "src/db.ts", "src/routes/orders.ts", "src/routes/webhooks.ts", "src/ui/view.ts"]);
    const mermaid = toMermaid(g);
    expect(mermaid).toStartWith("graph LR\n");
    expect(mermaid).toContain("n0 --> n1");
  });

  test("symbol and project levels", () => {
    expect(buildGraph(session, "symbol", "src/db.ts:saveOrder", 1).edges).toEqual([{ from: "src/routes/orders.ts#callback@9", to: "src/db.ts#saveOrder", weight: 1 }]);
    expect(buildGraph(session, "project", undefined, 2)).toEqual({ level: "project", focus: null, depth: null, nodes: [{ id: "", label: "(root)", group: "" }], edges: [] });
  });
});
