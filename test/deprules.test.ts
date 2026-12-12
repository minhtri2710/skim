import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { buildGraph, toDot, toMermaid } from "../src/graph/graph.ts";
import type { FindingFact } from "../src/model.ts";
import { Session } from "../src/ops.ts";
import { runChecks } from "../src/rules/check.ts";
import { loadRulesConfig } from "../src/rules/config.ts";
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

/** The app fixture plus a package.json, an unimported file, a test file and two extra installed packages. */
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
  write(root, "node_modules/untyped-lib/data.json", "{}\n");
  write(root, "src/util/legacy.ts", 'import { legacy } from "old-lib";\nimport untyped from "untyped-lib";\nimport data from "untyped-lib/data.json" with { type: "json" };\nexport const both = [legacy, untyped, data];\n');
  write(root, "src/util/unused.ts", "export const nothing = 0;\n");
  write(root, "src/db.test.ts", 'import { PrismaClient } from "prisma-lite";\nexport const client = new PrismaClient();\n');
  write(root, "src/seed.config.ts", 'import { PrismaClient } from "prisma-lite";\nexport default new PrismaClient();\n');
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
  const configured = fixture(`allowed:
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

  test("allowed: only imports matching no allowed rule", async () => {
    expect(await findings(configured, "allowed")).toEqual(["allowed src/ui/view.ts:1 src/ui/view.ts imports src/db.ts (local), which no allowed rule permits"]);
    expect(await findings(defaults, "allowed")).toEqual([]);
  });

  test("reachable: a transitive import path is flagged with its chain; an unreachable target is not", async () => {
    const out = await findings(configured, "reachable");
    expect(out).toEqual([
      'reachable:ui-not-to-format src/ui/view.ts:2 src/ui/view.ts reaches src/util/format.ts through 2 imports (src/ui/view.ts -> src/util/money.ts -> src/util/format.ts), which rule "ui-not-to-format" forbids',
    ]);
  });

  test("deprecated: the installed package.json deprecated notice; packages without one are quiet", async () => {
    expect(await findings(defaults, "deprecated")).toEqual(["deprecated src/util/legacy.ts:1 src/util/legacy.ts imports the deprecated package old-lib: use new-lib"]);
    expect(await findings(configured, "deprecated")).toEqual([]);
  });

  test("undeclared: imports missing from the nearest package.json", async () => {
    expect(await findings(defaults, "undeclared")).toEqual(["undeclared src/events.ts:1 src/events.ts imports kafka-lite, which package.json does not declare"]);
  });

  test("dev-in-prod: non-test code importing a devDependency; test files and tool config may", async () => {
    expect(await findings(defaults, "dev-in-prod")).toEqual(["dev-in-prod src/db.ts:2 src/db.ts imports prisma-lite, declared only in devDependencies of package.json"]);
  });

  test("types:missing: a package with neither bundled types nor @types; @types/express counts as types; its data files need none", async () => {
    expect(await findings(defaults, "types")).toEqual([
      "types:missing src/util/legacy.ts:2 untyped-lib has no type declarations, so calls and effects through it may be missed; install @types/untyped-lib if it exists",
    ]);
  });
});

/** A small project for the dependency-cruiser conditions: pathNot, dependencyTypes, via and back-references. */
function archFixture(rules: string): string {
  const root = mkdtempSync(join(tmpdir(), "skim-deprules-arch-"));
  tmps.push(root);
  write(root, ".skim-rules.yaml", `undeclared: null\ndevInProd: null\ntypesMissing: null\nunusedExport: null\nunusedFile: null\nunusedDependency: null\nnoCircular: null\n${rules}`);
  write(
    root,
    "package.json",
    JSON.stringify({ name: "arch", dependencies: { lodash: "4" }, devDependencies: { "vitest-lite": "1" }, peerDependencies: { "react-lite": "1" }, optionalDependencies: { "fsevents-lite": "1" } }),
  );
  write(root, "src/models.ts", "export interface Model { x: number }\nexport const VALUE = 1;\n");
  write(root, "src/ui/typed.ts", 'import { Model } from "../models";\nexport const f = (m: Model) => m.x;\n');
  write(root, "src/ui/valued.ts", 'import { VALUE } from "../models";\nexport const v = VALUE;\n');
  write(root, "src/dev.ts", 'import { tool } from "vitest-lite";\nexport const t = tool;\n');
  write(root, "src/dev.test.ts", 'import { tool } from "vitest-lite";\nexport const t = tool;\n');
  write(
    root,
    "src/load.ts",
    'import { readFileSync } from "node:fs";\nimport { h } from "react-lite";\nimport { watch } from "fsevents-lite";\nimport pad from "left-pad";\nimport { map } from "lodash";\nexport const later = () => import("./models");\nexport const all = [readFileSync, h, watch, pad, map];\n',
  );
  write(root, "src/features/a/index.ts", 'import { u } from "./util";\nimport { b } from "../b/index";\nexport const a = [u, b];\n');
  write(root, "src/features/a/util.ts", "export const u = 1;\n");
  write(root, "src/features/b/index.ts", "export const b = 2;\n");
  write(root, "src/entry.ts", 'import { x } from "./mid/x";\nimport { d } from "./direct";\nexport const e = [x, d];\n');
  write(root, "src/other.ts", 'import { d } from "./direct";\nexport const o = d;\n');
  write(root, "src/mid/x.ts", 'import { db } from "../db";\nexport const x = db;\n');
  write(root, "src/direct.ts", 'import { db } from "./db";\nexport const d = db;\n');
  write(root, "src/db.ts", "export const db = 0;\n");
  write(root, "src/cyc/a.ts", 'import { b } from "./b";\nexport const a = () => b;\n');
  write(root, "src/cyc/b.ts", 'import { a } from "./a";\nexport const b = () => a;\n');
  write(root, "src/cyc/c.ts", 'import { hub } from "./hub";\nexport const c = () => hub;\n');
  write(root, "src/cyc/hub.ts", 'import { c } from "./c";\nexport const hub = () => c;\n');
  return root;
}

describe("dependency-cruiser conditions", async () => {
  const root = archFixture(`forbidden:
  - name: ui-no-models
    from: { path: "^src/ui/" }
    to: { path: "^src/models[.]ts$", dependencyTypesNot: [type-only] }
  - name: no-dev
    from: { path: "^src/", pathNot: "[.]test[.]ts$" }
    to: { dependencyTypes: [npm-dev] }
  - name: no-cross-feature
    from: { path: "^src/features/([^/]+)/" }
    to: { path: "^src/features/", pathNot: "^src/features/$1/" }
  - name: no-hub-cycle
    from: { path: "^src/cyc/" }
    to: { circular: true, via: "hub" }
reachable:
  - { name: db-via-mid, from: { path: "^src/(entry|other)[.]ts$" }, to: { path: "^src/db[.]ts$", via: "^src/mid/" }, allowed: false }
`);

  test("extraction classifies every import edge once with dependency-cruiser's types", async () => {
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const types = (file: string) =>
      store
        .listEdges("imports")
        .filter((e) => e.provenance.file === file)
        .map((e) => `${e.toId} ${(e.dependencyTypes ?? []).join(",")}`);
    expect(types("src/load.ts")).toEqual([
      "ext:fsevents-lite#<module> npm-optional",
      "ext:left-pad#<module> npm-no-pkg",
      "ext:lodash#<module> npm",
      "ext:node:fs#<module> core",
      "ext:react-lite#<module> npm-peer",
      "src/models.ts#<module> local,dynamic-import",
    ]);
    expect(types("src/ui/typed.ts")).toEqual(["src/models.ts#<module> local,type-only"]);
    expect(types("src/ui/valued.ts")).toEqual(["src/models.ts#<module> local"]);
    expect(types("src/dev.ts")).toEqual(["ext:vitest-lite#<module> npm-dev"]);
  });

  test("dependencyTypesNot: [type-only] exempts an import used only as a type", async () => {
    expect(await findings(root, "forbidden:ui-no-models")).toEqual([
      'forbidden:ui-no-models src/ui/valued.ts:1 src/ui/valued.ts imports src/models.ts (local), which rule "ui-no-models" forbids',
    ]);
  });

  test("dependencyTypes: [npm-dev] flags production code; from.pathNot exempts the test file", async () => {
    expect(await findings(root, "forbidden:no-dev")).toEqual(['forbidden:no-dev src/dev.ts:1 src/dev.ts imports vitest-lite (npm-dev), which rule "no-dev" forbids']);
  });

  test("$1 in to.pathNot forbids cross-feature imports and allows same-feature ones", async () => {
    expect(await findings(root, "forbidden:no-cross-feature")).toEqual([
      'forbidden:no-cross-feature src/features/a/index.ts:2 src/features/a/index.ts imports src/features/b/index.ts (local), which rule "no-cross-feature" forbids',
    ]);
  });

  test("circular with via: only the import closing a cycle through a matching module", async () => {
    expect(await findings(root, "forbidden:no-hub-cycle")).toEqual([
      'forbidden:no-hub-cycle src/cyc/c.ts:1 src/cyc/c.ts imports src/cyc/hub.ts (local) in the cycle src/cyc/c.ts -> src/cyc/hub.ts -> src/cyc/c.ts, which rule "no-hub-cycle" forbids',
    ]);
  });

  test("reachable with via: only paths through the via module, named in full", async () => {
    expect(await findings(root, "reachable")).toEqual([
      'reachable:db-via-mid src/entry.ts:1 src/entry.ts reaches src/db.ts through 2 imports (src/entry.ts -> src/mid/x.ts -> src/db.ts), which rule "db-via-mid" forbids',
    ]);
  });

  test("an unknown dependency type fails validation with the valid list", () => {
    const bad = archFixture("forbidden:\n  - { name: x, from: { path: a }, to: { dependencyTypes: [npm-prod] } }\n");
    expect(() => loadRulesConfig(bad)).toThrow(/forbidden\.0\.to\.dependencyTypes\.0: unknown dependency type "npm-prod"; use one of local, npm, npm-dev/);
  });
});

/** A project with tsconfig paths, #subpath imports, a bundled and a doubly declared package, an exotic require and an orphan. */
describe("dependency-cruiser parity: aliased, npm-bundled, exotic-require, couldNotResolve, moreThanOneDependencyType, orphan", async () => {
  const rules = `exoticRequireStrings: [want]
forbidden:
  - { name: no-alias, from: { path: "^src/" }, to: { dependencyTypes: [aliased] } }
  - { name: resolvable, from: { path: "^src/" }, to: { couldNotResolve: true } }
  - { name: one-field, from: { path: "^src/" }, to: { moreThanOneDependencyType: true } }
  - { name: no-orphans, from: { orphan: true, pathNot: "[.]d[.]ts$" } }
`;
  const root = mkdtempSync(join(tmpdir(), "skim-deprules-parity-"));
  tmps.push(root);
  write(root, ".skim-rules.yaml", `undeclared: null\ndevInProd: null\ntypesMissing: null\nunusedExport: null\nunusedFile: null\nunusedDependency: null\nnoCircular: null\n${rules}`);
  write(
    root,
    "package.json",
    JSON.stringify({
      name: "parity",
      dependencies: { lodash: "4", "bundled-lib": "1" },
      devDependencies: { lodash: "4" },
      bundleDependencies: ["bundled-lib"],
      imports: { "#internal/*": "./src/internal/*.ts" },
    }),
  );
  write(root, "tsconfig.json", JSON.stringify({ compilerOptions: { module: "ESNext", moduleResolution: "Bundler", allowJs: true, noEmit: true, paths: { "@app/*": ["./src/*"] } }, include: ["src"] }));
  write(root, "src/a.ts", 'import { x } from "@app/lib/x";\nimport { y } from "#internal/y";\nimport { map } from "lodash";\nimport b from "bundled-lib";\nimport { z } from "./nope";\nimport { w } from "./lib/w";\nexport const all = [x, y, map, b, z, w];\n');
  write(root, "src/c.ts", 'declare function want(s: string): unknown;\nexport const c = want("./lib/w");\n');
  write(root, "src/lib/x.ts", "export const x = 1;\n");
  write(root, "src/lib/w.ts", "export const w = 1;\n");
  write(root, "src/internal/y.ts", "export const y = 1;\n");
  write(root, "src/lonely.ts", "export const alone = 1;\n");

  test("extraction adds aliased, npm-bundled and exotic-require to the edge types", async () => {
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const types = (file: string) =>
      store
        .listEdges("imports")
        .filter((e) => e.provenance.file === file)
        .map((e) => `${e.toId} ${(e.dependencyTypes ?? []).join(",")}`);
    expect(types("src/a.ts")).toEqual([
      "ext:bundled-lib#<module> npm,npm-bundled",
      "ext:lodash#<module> npm,npm-dev",
      "src/internal/y.ts#<module> local,aliased",
      "src/lib/w.ts#<module> local",
      "src/lib/x.ts#<module> local,aliased",
      "unresolved:./nope unknown",
    ]);
    expect(types("src/c.ts")).toEqual(["src/lib/w.ts#<module> local,exotic-require"]);
  });

  test("dependencyTypes: [aliased] flags tsconfig paths and #subpath imports, not relative ones", async () => {
    expect(await findings(root, "forbidden:no-alias")).toEqual([
      'forbidden:no-alias src/a.ts:1 src/a.ts imports src/lib/x.ts (local, aliased), which rule "no-alias" forbids',
      'forbidden:no-alias src/a.ts:2 src/a.ts imports src/internal/y.ts (local, aliased), which rule "no-alias" forbids',
    ]);
  });

  test("couldNotResolve: true flags only the import that resolves to nothing", async () => {
    expect(await findings(root, "forbidden:resolvable")).toEqual(['forbidden:resolvable src/a.ts:5 src/a.ts imports ./nope (unknown), which rule "resolvable" forbids']);
  });

  test("moreThanOneDependencyType: true flags a package in two dependency fields; npm-bundled does not count", async () => {
    expect(await findings(root, "forbidden:one-field")).toEqual(['forbidden:one-field src/a.ts:3 src/a.ts imports lodash (npm, npm-dev), which rule "one-field" forbids']);
  });

  test("from.orphan flags files with neither imports nor importers", async () => {
    expect(await findings(root, "forbidden:no-orphans")).toEqual([
      'forbidden:no-orphans src/lonely.ts:1 src/lonely.ts is an orphan (no imports and no importers), which rule "no-orphans" forbids',
    ]);
  });

  test("an orphan rule takes no to, and any other rule needs one", () => {
    const dir = mkdtempSync(join(tmpdir(), "skim-deprules-orphan-"));
    tmps.push(dir);
    write(dir, ".skim-rules.yaml", "forbidden:\n  - { name: a, from: { orphan: true }, to: { path: x } }\n  - { name: b, from: { path: x } }\n");
    expect(() => loadRulesConfig(dir)).toThrow(/forbidden\.0\.to: an orphan has no imports; drop to\n {2}forbidden\.1\.to: set to, or from\.orphan: true/);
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
