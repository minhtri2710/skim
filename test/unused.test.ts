import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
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
