import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { check, Session } from "../src/ops.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

const json = (v: unknown) => JSON.stringify(v, null, 2);

function workspace(files: Record<string, string>): string {
  const root = mkdtempSync(join(tmpdir(), "skim-unused-"));
  tmps.push(root);
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(join(root, path, ".."), { recursive: true });
    writeFileSync(join(root, path), text);
  }
  return root;
}

async function unused(root: string): Promise<string[]> {
  const store = openDatabase(":memory:");
  await indexAt(root, store);
  return (await runChecks(loadWorkspace(root), store))
    .filter((f: FindingFact) => f.ruleId.startsWith("unused:"))
    .map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine}${f.ruleId === "unused:dependency" ? ` ${(f.evidence as { package: string }).package}` : ""}`)
    .sort();
}

const BASE: Record<string, string> = {
  "tsconfig.json": json({ compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler", target: "ESNext", noEmit: true } }),
  "package.json": json({
    name: "app",
    main: "dist/index.js",
    scripts: { lint: "eslint src", build: "tsc -p ." },
    dependencies: { express: "4", "left-pad": "1" },
    devDependencies: { eslint: "9", typescript: "5", "@types/express": "4" },
  }),
  "node_modules/eslint/package.json": json({ name: "eslint", bin: { eslint: "bin/eslint.js" } }),
  "node_modules/typescript/package.json": json({ name: "typescript", bin: { tsc: "bin/tsc", tsserver: "bin/tsserver" } }),
  "src/index.ts": 'import express from "express";\nimport { used } from "./lib";\nimport type { Shape } from "./shapes";\n\nexport const app = express();\nexport function area(s: Shape): number {\n  return used(s.size);\n}\n',
  "src/lib.ts": "export function used(n: number): number {\n  return n * 2;\n}\n\nexport function neverCalled(): number {\n  return 1;\n}\n",
  "src/shapes.ts": "export interface Shape {\n  size: number;\n}\n\nexport interface Orphaned {\n  size: number;\n}\n",
  "src/dead.ts": "export const forgotten = 1;\n",
  "src/lib.test.ts": 'import { used } from "./lib";\nexport const checked = used(2);\n',
  "py/app/__main__.py": "from app import util\nutil.run()\n",
  "py/app/util.py": "def run():\n    pass\n",
  "py/app/stale.py": "def old():\n    pass\n",
};

describe("unused rules", () => {
  test("unused files, exports and dependencies; type-only uses, script binaries and test files count", async () => {
    expect(await unused(workspace(BASE))).toEqual([
      "unused:dependency package.json:10 left-pad",
      "unused:export src/lib.ts:5",
      "unused:export src/shapes.ts:5",
      "unused:file py/app/stale.py:1",
      "unused:file src/dead.ts:1",
    ]);
  });

  test("entries in .skim-rules.yaml make a file reachable; null turns a rule off", async () => {
    const root = workspace({ ...BASE, ".skim-rules.yaml": 'entries: ["^src/dead[.]ts$", "^py/app/stale[.]py$"]\nunusedDependency: null\nunusedExport: null\n' });
    expect(await unused(root)).toEqual([]);
  });

  test("a package.json bin is an entry file and a re-export is a use", async () => {
    const root = workspace({
      ...BASE,
      "package.json": json({ name: "app", bin: { app: "./src/run.ts" }, dependencies: {} }),
      "src/run.ts": 'import { neverCalled } from "./barrel";\nneverCalled();\n',
      "src/barrel.ts": 'export { neverCalled } from "./lib";\n',
    });
    expect(await unused(root)).toEqual(["unused:export src/shapes.ts:5", "unused:file py/app/stale.py:1", "unused:file src/dead.ts:1"]);
  });

  test("python scripts and migrations are entries; CSS imports, the JSX runtime, scoped CLIs and config subpaths are uses", async () => {
    const root = workspace({
      ...BASE,
      "tsconfig.json": json({ compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler", target: "ESNext", noEmit: true, jsx: "react-jsx" } }),
      "package.json": json({
        name: "app",
        main: "dist/index.js",
        scripts: { lint: "biome check src", build: "tsc -p ." },
        dependencies: { express: "4", "left-pad": "1", react: "19", tailwindcss: "4" },
        devDependencies: { typescript: "5", "@types/express": "4", "@biomejs/biome": "2", "@acme/prettier-plugin": "1" },
      }),
      ".prettierrc.json": json({ plugins: ["@acme/prettier-plugin/sorted"] }),
      "src/style.css": '@import "tailwindcss";\n',
      "src/main.tsx": "export const View = () => <div />;\n",
      "py/tool.py": 'def main():\n    pass\n\n\nif __name__ == "__main__":\n    main()\n',
      "py/alembic/env.py": "def run():\n    pass\n",
      "py/alembic/versions/001_init.py": 'revision = "001"\n',
    });
    expect(await unused(root)).toEqual([
      "unused:dependency package.json:10 left-pad",
      "unused:export src/lib.ts:5",
      "unused:export src/shapes.ts:5",
      "unused:file py/app/stale.py:1",
      "unused:file src/dead.ts:1",
    ]);
  });
});

describe("unused class and enum members", () => {
  const MEMBERS: Record<string, string> = {
    "tsconfig.json": BASE["tsconfig.json"]!,
    "package.json": json({ name: "members", private: true }),
    "src/main.ts": [
      'import { Billing, type Charger } from "./billing";',
      'import { Color } from "./color";',
      'import { Bag } from "./bag";',
      'import { OrdersController } from "./orders";',
      "",
      "const c: Charger = new Billing();",
      "c.charge(1);",
      "export const red = Color.Red;",
      'export const bag = new Bag().get("a");',
      "export const ctl = new OrdersController();",
      "",
    ].join("\n"),
    "src/billing.ts": [
      "export interface Charger {",
      "  charge(n: number): void;",
      "}",
      "",
      "export class Billing implements Charger {",
      "  charge(n: number): void {",
      "    this.log(n);",
      "  }",
      "",
      "  private log(n: number): void {",
      "    console.log(n);",
      "  }",
      "",
      "  private stale(): void {}",
      "}",
      "",
    ].join("\n"),
    "src/color.ts": "export enum Color {\n  Red,\n  Green,\n}\n",
    "src/bag.ts": [
      "export class Bag {",
      "  private a = 1;",
      "  private b = 2;",
      "  get(key: string): number {",
      "    return (this as Record<string, number>)[key] ?? 0;",
      "  }",
      "}",
      "",
    ].join("\n"),
    "src/orders.ts": [
      'import { Get } from "@nestjs/common";',
      "",
      "export class OrdersController {",
      '  @Get(":id")',
      "  find(): string {",
      '    return "x";',
      "  }",
      "}",
      "",
    ].join("\n"),
    "java/src/App.java": [
      "public class App {",
      "  private final Repo repo = new Repo();",
      "",
      "  public static void main(String[] args) {",
      "    new App().start();",
      "  }",
      "",
      "  void start() {",
      "    repo.load();",
      "  }",
      "",
      "  private void orphan() {}",
      "}",
      "",
    ].join("\n"),
    "java/src/Repo.java": "class Repo {\n  void load() {}\n}\n",
    "py/__main__.py": "from svc import Svc, Dyn\nSvc().run()\nDyn().get('x')\n",
    "py/svc.py": [
      "class Svc:",
      "    def run(self):",
      "        return self._helper()",
      "",
      "    def _helper(self):",
      "        return 1",
      "",
      "    def _dead(self):",
      "        return 2",
      "",
      "",
      "class Dyn:",
      "    def get(self, name):",
      "        return getattr(self, name)",
      "",
      "    def _hidden(self):",
      "        return 3",
      "",
    ].join("\n"),
    "cs/Worker.cs": "public class Worker {\n  public void Run() { Step(); }\n  private void Step() {}\n  private void Gone() {}\n}\n",
    "kt/Job.kt": "class Job {\n  fun run() { step() }\n  private fun step() {}\n  private fun gone() {}\n}\n",
  };

  test("unused private methods and enum members; interface dispatch, decorators and typed-field calls are uses", async () => {
    expect(await unused(workspace(MEMBERS))).toEqual([
      "unused:class-member cs/Worker.cs:4",
      "unused:class-member java/src/App.java:12",
      "unused:class-member kt/Job.kt:4",
      "unused:class-member py/svc.py:8",
      "unused:class-member src/billing.ts:14",
      "unused:enum-member src/color.ts:3",
    ]);
  });

  test("public members of a class a package exposes are API, unless the package is private", async () => {
    const files = (pkg: Record<string, unknown>) => ({
      "tsconfig.json": BASE["tsconfig.json"]!,
      "package.json": json({ name: "calc", main: "src/index.ts", ...pkg }),
      "src/index.ts": "export class Calc {\n  add(a: number): number {\n    return a + 1;\n  }\n\n  reset(): void {}\n}\n\nexport const two = new Calc().add(1);\n",
    });
    expect(await unused(workspace(files({})))).toEqual([]);
    expect(await unused(workspace(files({ private: true })))).toEqual(["unused:class-member src/index.ts:6"]);
  });

  test("a class read by a computed member name is skipped with a caveat; null turns the rules off", async () => {
    const root = workspace(MEMBERS);
    const session = new Session(root, openDatabase(":memory:"));
    await session.refresh();
    const packet = await check(session, { all: true, hideRejected: false });
    expect(packet.data.findings.some((f) => f.location.file === "src/bag.ts" || (f.location.file === "py/svc.py" && f.location.startLine > 11))).toBe(false);
    const caveat = packet.caveats.find((c) => c.startsWith("unused members not checked"));
    expect(caveat).toContain("src/bag.ts:Bag");
    expect(caveat).toContain("py/svc.py:Dyn");
    const off = workspace({ ...MEMBERS, ".skim-rules.yaml": "unusedClassMember: null\nunusedEnumMember: null\n" });
    expect(await unused(off)).toEqual([]);
  });
});

describe("unused exports in Go and Python, and framework entry files", () => {
  test("go: exported names no other package uses, except in libraries, tests, main and generated code; python: public names no other file uses", async () => {
    const root = workspace({
      "go.mod": "module ex.com/app\n\ngo 1.21\n",
      "lib/a.go": "package lib\n\ntype Thing struct{ N int }\n\nfunc Used() int { return 1 }\nfunc Unused() int { return 2 }\nfunc local() {}\nfunc ByName() {}\n",
      "lib/b.go": "package lib\n\nfunc InPackageOnly() int { return Used() }\n",
      "lib/a_test.go": "package lib\n\nimport \"testing\"\n\nfunc TestUsed(t *testing.T) {}\nfunc Helper() {}\n",
      "lib/gen.go": "// Code generated by stringer. DO NOT EDIT.\n\npackage lib\n\nfunc Generated() {}\n",
      "cmd/app/main.go": 'package main\n\nimport "ex.com/app/lib"\n\nfunc main() { _ = lib.Used(); var t lib.Thing; _ = t; f := "ByName"; _ = f }\nfunc Helper() {}\n',
      "pylib/go.mod": "module ex.com/pylib\n\ngo 1.21\n",
      "pylib/api/api.go": "package api\n\nfunc Public() {}\n",
      "pylib/internal/x/x.go": "package x\n\nfunc Hidden() {}\n",
      "py/app/__main__.py": "from app.util import run, Config\nrun(Config())\n",
      "py/app/util.py": "__all__ = ['listed']\n\n\ndef run(c):\n    pass\n\n\ndef stale():\n    pass\n\n\ndef listed():\n    pass\n\n\nclass Config:\n    pass\n\n\nclass Old:\n    pass\n\n\ndef _private():\n    pass\n\n\n@functools.cache\ndef job():\n    pass\n\n\ndef hook():\n    pass\n",
      Procfile: 'worker: python -c "from app.util import hook; hook()"\n',
    });
    expect((await unused(root)).filter((f) => f.startsWith("unused:export"))).toEqual([
      "unused:export lib/a.go:6",
      "unused:export lib/b.go:3",
      "unused:export py/app/util.py:20",
      "unused:export py/app/util.py:8",
      "unused:export pylib/internal/x/x.go:3",
    ]);
  });

  test("framework pages, routes, configs, stories, migrations and seeds are entry files", async () => {
    const files = [
      "web/app/page.tsx",
      "web/app/blog/[slug]/layout.tsx",
      "web/app/api/users/route.ts",
      "web/app/(shop)/loading.tsx",
      "web/app/error.tsx",
      "web/src/middleware.ts",
      "web/pages/about.tsx",
      "web/pages/api/hello.ts",
      "web/vite.config.ts",
      "web/vitest.config.mts",
      "web/jest.setup.ts",
      "web/playwright.config.ts",
      "web/tailwind.config.js",
      "web/postcss.config.cjs",
      "web/.eslintrc.cjs",
      "web/eslint.config.mjs",
      "web/babel.config.js",
      "web/next.config.mjs",
      "web/nuxt.config.ts",
      "web/src/Button.stories.tsx",
      "web/.storybook/main.ts",
      "web/prisma/seed.ts",
      "web/migrations/20240101-create-users.js",
      "web/db/seeders/20240101-users.js",
    ];
    const root = workspace({
      "tsconfig.json": json({ compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler", target: "ESNext", noEmit: true, jsx: "preserve", allowJs: true } }),
      "package.json": json({ name: "web", private: true }),
      ...Object.fromEntries(files.map((f) => [f, "export default {};\n"])),
      "web/app/components/orphan.tsx": "export default {};\n",
    });
    expect((await unused(root)).filter((f) => f.startsWith("unused:file"))).toEqual(["unused:file web/app/components/orphan.tsx:1"]);
  });
});

describe("tool configs read statically", () => {
  test("setup, preset and entry files configs name are entries; packages configs import or name are used, comments are not", async () => {
    const pkg = json({
      name: "mono",
      private: true,
      devDependencies: {
        "@nx/esbuild": "20",
        "@nx/eslint-plugin": "20",
        "@vitejs/plugin-react": "4",
        autoprefixer: "10",
        "babel-loader": "9",
        "is-odd": "3",
        "jest-environment-jsdom": "29",
        "left-pad": "1",
        "postcss-nested": "6",
        tailwindcss: "4",
        "ts-jest": "29",
        vite: "6",
      },
    });
    const root = workspace({
      // the root configs are outside the tsconfig program, so no import edge names their packages
      "tsconfig.json": json({ compilerOptions: { strict: true, module: "ESNext", moduleResolution: "Bundler", target: "ESNext", noEmit: true, allowJs: true }, include: ["src", "apps"] }),
      "package.json": pkg,
      "vite.config.ts": [
        'import { defineConfig } from "vite";',
        'import react from "@vitejs/plugin-react";',
        'import { resolve } from "node:path";',
        '// built with "left-pad" once',
        "export default defineConfig({ plugins: [react()], build: { rollupOptions: { input: { admin: resolve(__dirname, \"src/admin-entry.ts\") } } } });",
      ].join("\n"),
      "postcss.config.cjs": '/* require("is-odd") */\nconst nested = require("postcss-nested");\nmodule.exports = { plugins: { tailwindcss: {}, autoprefixer: {} } };\n',
      "rollup.config.mjs": 'export default { input: "src/bundle-main.ts" };\n',
      ".eslintrc.json": json({ plugins: ["@nx"] }),
      "apps/api/project.json": json({ name: "api", targets: { build: { executor: "@nx/esbuild:esbuild" } } }),
      "apps/web/jest.config.ts": 'export default { preset: "./jest.preset.js", globalSetup: "<rootDir>/support/global-setup.ts", testEnvironment: "jsdom", transform: { "^.+\\\\.tsx?$": "ts-jest" } };\n',
      "apps/web/jest.preset.js": "module.exports = {};\n",
      "apps/web/support/global-setup.ts": "export default async function setup(): Promise<void> {}\n",
      "apps/web/support/orphan.ts": "export const orphan = 1;\n",
      "apps/web/webpack.config.js": 'module.exports = { entry: "./src/boot.ts", module: { rules: [{ test: /\\.ts$/, loader: "babel" }] } };\n',
      "apps/web/src/boot.ts": "export const boot = 1;\n",
      "src/admin-entry.ts": "export const admin = 1;\n",
      "src/bundle-main.ts": "export const bundle = 1;\n",
    });
    const line = (name: string) => pkg.split("\n").findIndex((l) => l.includes(`"${name}"`)) + 1;
    expect(await unused(root)).toEqual([`unused:dependency package.json:${line("is-odd")} is-odd`, `unused:dependency package.json:${line("left-pad")} left-pad`, "unused:file apps/web/support/orphan.ts:1"]);
  });
});
