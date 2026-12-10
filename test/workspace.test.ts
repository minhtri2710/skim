import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, test } from "bun:test";
import { isStale } from "../src/index/indexer.ts";
import { outline } from "../src/nav/outline.ts";
import { Session } from "../src/ops.ts";
import { runChecks } from "../src/rules/check.ts";
import { openDatabase } from "../src/store/db.ts";
import { discoverFiles, loadWorkspace } from "../src/workspace/workspace.ts";
import { indexAt } from "./helpers.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const tmps: string[] = [];

afterEach(() => {
  for (const d of tmps.splice(0)) rmSync(d, { recursive: true, force: true });
});

function tmp(): string {
  const dir = mkdtempSync(join(tmpdir(), "skim-ws-"));
  tmps.push(dir);
  return dir;
}

function copyFixture(to: string): void {
  cpSync(FIXTURE, to, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
}

/** <dir>/root holds the workspace file; project "alpha" lies outside it (../alpha), project "beta" inside. */
function twoProjects(): string {
  const dir = tmp();
  const root = join(dir, "root");
  mkdirSync(root);
  copyFixture(join(dir, "alpha"));
  copyFixture(join(root, "beta"));
  writeFileSync(join(root, "skim.workspace.yaml"), "projects:\n  - { name: beta, path: beta }\n  - { name: alpha, path: ../alpha }\n");
  return root;
}

function sh(cwd: string, args: string[]): void {
  const r = Bun.spawnSync(args, { cwd, stdout: "pipe", stderr: "pipe", env: { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" } });
  if (r.exitCode !== 0) throw new Error(r.stderr.toString());
}

describe("workspace", () => {
  test("two projects index into one store with paths prefixed by project name, and reindex re-extracts nothing", async () => {
    const root = twoProjects();
    const store = openDatabase(":memory:");
    const first = await indexAt(root, store);
    const single = await indexAt(FIXTURE, openDatabase(":memory:"));
    expect(first.reextracted).toEqual([...single.reextracted.map((f) => `alpha/${f}`), ...single.reextracted.map((f) => `beta/${f}`)]);
    expect(store.listProjects()).toEqual([
      { name: "alpha", path: "../alpha" },
      { name: "beta", path: "beta" },
    ]);
    const files = store.listFiles();
    expect(files.every((f) => f.path.startsWith(`${f.project}/`) && f.language === "typescript")).toBe(true);
    expect(store.getSymbol("alpha/src/db.ts#saveOrder")?.file).toBe("alpha/src/db.ts");
    expect(store.listEdges().some((e) => e.fromId.startsWith("beta/") && e.toId.startsWith("alpha/"))).toBe(false);

    const second = await indexAt(root, store);
    expect(second.reextracted).toEqual([]);
    expect(second.removed).toEqual([]);
    expect(await isStale(loadWorkspace(root), store)).toBe(false);
    const fresh = openDatabase(":memory:");
    await indexAt(root, fresh);
    expect(JSON.stringify(fresh.dump())).toBe(JSON.stringify(store.dump()));
  });

  test("findings and reads use logical paths", async () => {
    const root = twoProjects();
    const store = openDatabase(":memory:");
    const session = new Session(root, store);
    await session.refresh();
    const findings = (await runChecks(session.workspace, store)).map((f) => `${f.ruleId} ${f.location.file}`);
    expect(findings).toContain("idempotency alpha/src/routes/webhooks.ts");
    expect(findings).toContain("idempotency beta/src/routes/webhooks.ts");
    const data = outline(session, "beta/src/db.ts").data;
    expect(data.format === "code" ? data.symbols.map((s) => s.target) : []).toContain("beta/src/db.ts:saveOrder");
    expect(outline(session, join(root, "..", "alpha", "src", "db.ts")).data.file).toBe("alpha/src/db.ts");
  });

  test("removing a project from the workspace file drops its facts", async () => {
    const root = twoProjects();
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    writeFileSync(join(root, "skim.workspace.yaml"), "projects:\n  - { name: beta, path: beta }\n");
    const report = await indexAt(root, store);
    expect(report.removed.every((f) => f.startsWith("alpha/"))).toBe(true);
    expect(store.listProjects().map((p) => p.name)).toEqual(["beta"]);
    expect(store.listSymbols().some((s) => s.file.startsWith("alpha/"))).toBe(false);
  });

  test("exclude regexes in .skim-rules.yaml apply to logical paths", async () => {
    const root = twoProjects();
    writeFileSync(join(root, ".skim-rules.yaml"), 'exclude: ["^alpha/src/ui/", "^beta/"]\n');
    const store = openDatabase(":memory:");
    await indexAt(root, store);
    const files = store.listFiles().map((f) => f.path);
    expect(files.some((f) => f.startsWith("beta/"))).toBe(false);
    expect(files).not.toContain("alpha/src/ui/view.ts");
    expect(files).toContain("alpha/src/db.ts");
  });

  test("invalid workspace files fail with the offending field", async () => {
    const root = tmp();
    writeFileSync(join(root, "skim.workspace.yaml"), "projects:\n  - { name: a, path: . }\n  - { name: a, path: . }\n");
    expect(() => loadWorkspace(root)).toThrow(/duplicate project name "a"/);
    writeFileSync(join(root, "skim.workspace.yaml"), "projects:\n  - { name: a, path: missing }\n");
    expect(() => loadWorkspace(root)).toThrow(/is not a directory/);
  });

  test("inside git, discovery lists tracked and untracked files but not ignored ones", async () => {
    const root = tmp();
    copyFixture(root);
    writeFileSync(join(root, ".gitignore"), "node_modules/\n.skim/\nsrc/generated.ts\n");
    sh(root, ["git", "init", "-q"]);
    sh(root, ["git", "add", "-A"]);
    writeFileSync(join(root, "src/generated.ts"), "export const g = 1;\n");
    writeFileSync(join(root, "src/untracked.ts"), "export const u = 1;\n");
    const ws = loadWorkspace(root);
    const files = discoverFiles(ws, ws.projects[0]!);
    expect(files).toContain("src/untracked.ts");
    expect(files).toContain("src/db.ts");
    expect(files).not.toContain("src/generated.ts");
    expect(files.some((f) => f.includes("node_modules/"))).toBe(false);
  });

  test("outside git, the walk skips dependency and build directories", async () => {
    const root = tmp();
    copyFixture(root);
    mkdirSync(join(root, "dist"));
    writeFileSync(join(root, "dist/out.js"), "export const x = 1;\n");
    const ws = loadWorkspace(root);
    const files = discoverFiles(ws, ws.projects[0]!);
    expect(files).toContain("src/db.ts");
    expect(files.some((f) => f.startsWith("dist/") || f.includes("node_modules/"))).toBe(false);
  });
});
