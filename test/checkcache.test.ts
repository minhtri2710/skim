import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { stringify } from "yaml";
import { runChecks } from "../src/rules/check.ts";
import { patternFindings } from "../src/rules/pattern.ts";
import { taintFindings } from "../src/rules/taint.ts";
import { scanFindings } from "../src/scan/run.ts";
import { loadStatementGrammars, SourceView } from "../src/slice/source.ts";
import { openDatabase, type Store } from "../src/store/db.ts";
import { loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const root = mkdtempSync(join(tmpdir(), "skim-checkcache-"));
afterAll(() => rmSync(root, { recursive: true, force: true }));

function write(file: string, text: string): void {
  mkdirSync(dirname(join(root, file)), { recursive: true });
  writeFileSync(join(root, file), text);
}

const rules = (message: string, taint: object[] = []) => stringify({ patterns: [{ id: "no-eval", language: "typescript", severity: "warning", pattern: "eval($X)", message }], taint });

cpSync(join(import.meta.dir, "fixtures", "app", "tsconfig.json"), join(root, "tsconfig.json"));
write(".skim-rules.yaml", rules("eval of $X"));
write("src/routes.ts", 'import { run } from "./exec";\n\nexport function handler(req: { query: { cmd: string } }) {\n  run(req.query.cmd);\n}\n');
write("src/exec.ts", 'import { exec } from "child_process";\n\nexport function run(cmd: string) {\n  exec(cmd);\n}\n');
write("src/other.ts", "export function other(code: string) {\n  return eval(code);\n}\n");
write("py/app.py", 'from flask import request\n\ndef find(cursor):\n    cursor.execute(f"SELECT * FROM u WHERE n = {request.args.get(\'n\')}")\n');
write("Dockerfile", "FROM node:latest\nUSER app\n");

const store = openDatabase(":memory:");

/** Runs the cached phases once, counting compiler project loads; returns the files each phase analyzed. */
async function phases(s: Store) {
  const ws = loadWorkspace(root);
  const source = new SourceView(ws, await loadStatementGrammars());
  let loads = 0;
  const loaded = source.loaded.bind(source);
  source.loaded = (file) => {
    loads++;
    return loaded(file);
  };
  const taint = await taintFindings(ws, s, source, ws.config);
  const pattern = await patternFindings(ws, s, source, ws.config);
  const scan = scanFindings(ws, s);
  return {
    analyzed: { taint: [...taint.analyzed].sort(), pattern: [...pattern.analyzed].sort(), scan: [...scan.analyzed].sort() },
    findings: [...taint.findings, ...pattern.findings, ...scan.findings].map((f) => f.id).sort(),
    loads,
  };
}

/** Every finding of a check from a fresh index, with no cached results. */
async function uncached(): Promise<string> {
  const fresh = openDatabase(":memory:");
  await indexAt(root, fresh);
  const out = JSON.stringify(await runChecks(loadWorkspace(root), fresh));
  fresh.close();
  return out;
}

async function check(): Promise<string> {
  await indexAt(root, store);
  return JSON.stringify(await runChecks(loadWorkspace(root), store));
}

const cachedFiles = (phase: "taint" | "pattern" | "scan") => store.listCheckCache(phase).map((r) => r.file);

describe("check cache", () => {
  test("a cold check analyzes every file and matches an uncached run", async () => {
    await indexAt(root, store);
    const cold = await phases(store);
    expect(cold.analyzed.taint).toEqual(["py/app.py", "src/exec.ts", "src/other.ts", "src/routes.ts"]);
    // the built-in pack has Python rules
    expect(cold.analyzed.pattern).toEqual(["py/app.py", "src/exec.ts", "src/other.ts", "src/routes.ts"]);
    expect(cold.analyzed.scan).toContain("Dockerfile");
    expect(cold.loads).toBeGreaterThan(0);
    const all = await check();
    const rulesFound = (JSON.parse(all) as { ruleId: string }[]).map((f) => f.ruleId);
    expect(rulesFound).toEqual(expect.arrayContaining(["taint:command-injection", "taint:sql-injection", "pattern:no-eval", "iac:docker-latest"]));
    expect(all).toBe(await uncached());
  });

  test("a warm check reads every result from the cache without loading a compiler project", async () => {
    const before = await phases(store);
    await indexAt(root, store);
    const warm = await phases(store);
    expect(warm.analyzed).toEqual({ taint: [], pattern: [], scan: [] });
    expect(warm.loads).toBe(0);
    expect(warm.findings).toEqual(before.findings);
    expect(await check()).toBe(await uncached());
  });

  test("an edit re-analyzes the file, and for taint the files that import it", async () => {
    write("src/exec.ts", readFileSync(join(root, "src/exec.ts"), "utf8").replace("export function", "// runs a command\nexport function"));
    await indexAt(root, store);
    const after = await phases(store);
    expect(after.analyzed).toEqual({ taint: ["src/exec.ts", "src/routes.ts"], pattern: ["src/exec.ts"], scan: ["src/exec.ts"] });
    expect(await check()).toBe(await uncached());
  });

  test("a pattern rule change invalidates the pattern phase only; a taint rule change the taint phase only", async () => {
    write(".skim-rules.yaml", rules("eval called on $X"));
    await indexAt(root, store);
    const pattern = await phases(store);
    // the rules file is itself a scanned file whose text changed
    expect(pattern.analyzed).toEqual({ taint: [], pattern: ["py/app.py", "src/exec.ts", "src/other.ts", "src/routes.ts"], scan: [".skim-rules.yaml"] });
    expect(await check()).toBe(await uncached());

    write(".skim-rules.yaml", rules("eval called on $X", [{ id: "code-injection", sinks: [{ language: "typescript", pattern: "^run$" }] }]));
    await indexAt(root, store);
    const taint = await phases(store);
    expect(taint.analyzed).toEqual({ taint: ["py/app.py", "src/exec.ts", "src/other.ts", "src/routes.ts"], pattern: [], scan: [".skim-rules.yaml"] });
    expect(await check()).toBe(await uncached());
  });

  test("a deleted file's cached results are dropped", async () => {
    expect(cachedFiles("taint")).toContain("src/other.ts");
    rmSync(join(root, "src/other.ts"));
    await indexAt(root, store);
    const after = await phases(store);
    expect(after.analyzed.taint).toEqual([]);
    for (const phase of ["taint", "pattern", "scan"] as const) expect(cachedFiles(phase)).not.toContain("src/other.ts");
    expect(await check()).toBe(await uncached());
  });
});
