import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { indexWorkspace } from "../src/index/indexer.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { projectAt } from "./helpers.ts";

const root = mkdtempSync(join(tmpdir(), "skim-programs-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));
const write = (rel: string, text: string) => {
  mkdirSync(dirname(join(root, rel)), { recursive: true });
  writeFileSync(join(root, rel), text);
};

// two programs: the server calls into shared code that the web program also owns a caller of
const options = { strict: true, target: "ES2022", module: "ESNext", moduleResolution: "Bundler", types: [] };
write("server/tsconfig.json", JSON.stringify({ compilerOptions: options, include: ["**/*.ts", "../shared/**/*.ts"] }));
write("web/tsconfig.json", JSON.stringify({ compilerOptions: { ...options, lib: ["ES2022", "DOM"] }, include: ["**/*.ts", "../shared/**/*.ts"] }));
write("shared/run.ts", "export function run(cmd: string) {\n  eval(cmd);\n}\n");
write("server/api.ts", 'import { run } from "../shared/run";\nexport function handler(req: { query: { cmd: string } }) {\n  run(req.query.cmd);\n}\n');
write("web/page.ts", 'import { run } from "../shared/run";\nexport function page(req: { query: { q: string } }) {\n  return run(req.query.q);\n}\n');

describe("one tsconfig program at a time", () => {
  test("a released program is created again on its next use, with equal facts", () => {
    const project = projectAt(root);
    expect(project.configs.length).toBe(2);
    expect(project.programIndex("server/api.ts")).not.toBe(project.programIndex("web/page.ts"));
    const before = project.program("server/api.ts");
    const text = project.sourceFile("server/api.ts").text;
    project.releaseProgram("server/api.ts");
    expect(project.program("server/api.ts")).not.toBe(before);
    expect(project.sourceFile("server/api.ts").text).toBe(text);
  });

  test("index and check release each program after its files; both programs see the shared callee; output equals a fresh run", async () => {
    const store = openDatabase(":memory:");
    await indexWorkspace(loadWorkspace(root), store);
    const first = await runChecks(loadWorkspace(root), store);
    expect(first.filter((f) => f.ruleId.startsWith("taint:")).map((f) => `${f.ruleId} ${f.location.file}:${f.location.startLine} from ${(f.evidence as { source: { at: string } }).source.at}`).sort()).toEqual([
      "taint:code-injection shared/run.ts:2 from server/api.ts:3",
      "taint:code-injection shared/run.ts:2 from web/page.ts:3",
    ]);
    // every edge into the shared file resolved, from both programs
    expect(store.listEdges("calls").filter((e) => e.toId === "shared/run.ts#run").map((e) => e.provenance.file).sort()).toEqual(["server/api.ts", "web/page.ts"]);
    const fresh = openDatabase(":memory:");
    await indexWorkspace(loadWorkspace(root), fresh);
    expect(JSON.stringify(fresh.dump().edges)).toBe(JSON.stringify(store.dump().edges));
    expect(JSON.stringify(await runChecks(loadWorkspace(root), fresh))).toBe(JSON.stringify(first));
  });
});
