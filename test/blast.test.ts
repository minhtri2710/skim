import { cpSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { parseDiff } from "../src/blast/git.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");
let repo: string;
let base: string;
// the CLI's own temp dir, so the worktree leak check sees only this file's runs
let tmp: string;

function sh(args: string[], cwd = repo): string {
  const r = Bun.spawnSync(args, { cwd, stdout: "pipe", stderr: "pipe", env: { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" } });
  if (r.exitCode !== 0) throw new Error(`${args.join(" ")}: ${r.stderr.toString()}`);
  return r.stdout.toString().trim();
}

function blast(...extra: string[]) {
  const r = Bun.spawnSync(["bun", CLI, "blast", "--root", repo, "--json", ...extra], { stdout: "pipe", stderr: "pipe", env: { ...process.env, TMPDIR: tmp } });
  const out = r.stdout.toString();
  const stderr = r.stderr.toString();
  if (r.exitCode === 3 && !extra.includes("nope")) throw new Error(stderr);
  return { code: r.exitCode, report: out ? JSON.parse(out).data : null, stderr };
}

function edit(file: string, from: string, to: string): void {
  const path = join(repo, file);
  const text = readFileSync(path, "utf8");
  if (!text.includes(from)) throw new Error(`${from} not in ${file}`);
  writeFileSync(path, text.replace(from, to));
}

const worktrees = () => readdirSync(tmp).filter((d) => d.startsWith("skim-worktree-"));

beforeAll(() => {
  repo = mkdtempSync(join(tmpdir(), "skim-blast-"));
  tmp = mkdtempSync(join(tmpdir(), "skim-blast-tmp-"));
  cpSync(FIXTURE, repo, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  writeFileSync(join(repo, ".gitignore"), ".skim/\nnode_modules/\n");
  sh(["git", "init", "-q", "-b", "main"]);
  sh(["git", "add", "-A"]);
  sh(["git", "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "base"]);
  sh(["git", "checkout", "-q", "-b", "feature"]);
  base = sh(["git", "rev-parse", "HEAD"]);
});

afterAll(() => {
  rmSync(repo, { recursive: true, force: true });
  rmSync(tmp, { recursive: true, force: true });
});

function reset(): void {
  sh(["git", "checkout", "-q", "--", "."]);
}

describe("blast", () => {
  test("no change is SAFE", () => {
    const before = worktrees();
    const r = blast("--base", "HEAD");
    expect(r.code).toBe(0);
    expect(r.report.classification).toBe("SAFE");
    expect(r.report.symbols).toEqual([]);
    expect(worktrees()).toEqual(before);
    expect(existsSync(join(repo, ".skim", `base-${base}.db`))).toBe(true);
    expect(sh(["git", "worktree", "list"]).split("\n")).toHaveLength(1);
  });

  test("a comment-only edit is SAFE", () => {
    edit("src/db.ts", "export async function saveOrder", "// persists an order\nexport async function saveOrder");
    edit("src/domain/pricing.ts", "  const net = subtotal(items);", "  // net before VAT\n  const net = subtotal(items);");
    const r = blast("--base", "HEAD");
    reset();
    expect(r.code).toBe(0);
    expect(r.report.classification).toBe("SAFE");
    expect(r.report.symbols).toEqual([]);
  });

  test("changing pricing internals is WATCH: it reaches the POST /orders entry point but breaks no contract", () => {
    edit("src/domain/pricing.ts", "const VAT_RATE = 0.2;", "const VAT_RATE = 0.21;");
    const r = blast("--base", "HEAD");
    reset();
    expect(r.code).toBe(1);
    expect(r.report.classification).toBe("WATCH");
    const vat = r.report.symbols.find((s: { target: string }) => s.target === "src/domain/pricing.ts:VAT_RATE");
    expect(vat.change).toBe("modified");
    expect(vat.lines).toBe("src/domain/pricing.ts:9");
    expect(vat.entryPoints.map((e: { detail: string }) => e.detail)).toEqual(["http POST /orders"]);
    expect(vat.entryPoints[0].path).toEqual(["src/routes/orders.ts:callback@9", "src/domain/pricing.ts:totalCents", "src/domain/pricing.ts:VAT_RATE"]);
    expect(r.report.symbols.every((s: { classification: string }) => s.classification !== "BREAKING")).toBe(true);
  });

  test("changing an unused, effect-free function is SAFE", () => {
    edit("src/domain/pricing.ts", "export function subtotal", "export function unusedHelper(x: number): number {\n  return x;\n}\n\nexport function subtotal");
    sh(["git", "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qam", "helper"]);
    edit("src/domain/pricing.ts", "  return x;", "  return x * 2;");
    const r = blast("--base", "HEAD");
    reset();
    sh(["git", "reset", "-q", "--hard", base]);
    expect(r.code).toBe(0);
    expect(r.report.symbols.map((s: { target: string; classification: string }) => [s.target, s.classification])).toEqual([
      ["src/domain/pricing.ts:unusedHelper", "SAFE"],
    ]);
  });

  test("changing the saveOrder signature is BREAKING with exit 2", () => {
    edit("src/db.ts", "export async function saveOrder(order: Order): Promise<Order> {", "export async function saveOrder(order: Order, tx?: string): Promise<Order> {");
    const r = blast("--base", "HEAD");
    reset();
    expect(r.code).toBe(2);
    expect(r.report.classification).toBe("BREAKING");
    const save = r.report.symbols.find((s: { target: string }) => s.target === "src/db.ts:saveOrder");
    expect(save.classification).toBe("BREAKING");
    expect(save.signature).toEqual({ before: "(order: Order) => Promise<Order>", after: "(order: Order, tx?: string) => Promise<Order>" });
    expect(save.externalDependents).toEqual(["src/routes/orders.ts:callback@9"]);
  });

  test("changing an interface used only as a type in another file is BREAKING", () => {
    edit("src/domain/pricing.ts", "  quantity: number;", "  quantity: number;\n  discount: number;");
    const r = blast("--base", "HEAD");
    reset();
    expect(r.code).toBe(2);
    const item = r.report.symbols.find((s: { target: string }) => s.target === "src/domain/pricing.ts:LineItem");
    expect(item.classification).toBe("BREAKING");
    expect(item.externalDependents).toEqual(["src/routes/orders.ts:callback@9"]);
  });

  test("removing a webhook route is BREAKING; committed heads are compared commit to commit", () => {
    edit("src/routes/webhooks.ts", 'webhooksRouter.post("/webhooks/stripe/refunds", handleRefund);', "");
    sh(["git", "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-qam", "drop refunds"]);
    reset();
    const r = blast("--base", "main", "--head", "HEAD");
    sh(["git", "reset", "-q", "--hard", base]);
    expect(r.code).toBe(2);
    expect(r.report.entryPoints).toEqual([
      { classification: "BREAKING", change: "removed", kind: "webhook", detail: "POST /webhooks/stripe/refunds", target: "src/routes/webhooks.ts:handleRefund" },
    ]);
  });

  test("the default base is the merge-base with main and its index is cached", () => {
    edit("src/db.ts", "export async function saveOrder(order: Order): Promise<Order> {", "export async function saveOrder(order: Order, tx?: string): Promise<Order> {");
    const cache = join(repo, ".skim", `base-${base}.db`);
    const r = blast();
    const builtAt = statSync(cache).mtimeMs;
    const again = blast();
    reset();
    expect(r.report.base).toBe(base);
    expect(r.code).toBe(2);
    expect(again.report).toEqual(r.report);
    expect(statSync(cache).mtimeMs).toBe(builtAt);
    expect(readdirSync(join(repo, ".skim")).filter((f) => f.endsWith(".partial"))).toEqual([]);
  });

  test("an unknown ref fails with exit 3 and leaves no worktree", () => {
    const before = worktrees();
    const r = blast("--base", "nope");
    expect(r.code).toBe(3);
    expect(r.stderr).toContain('unknown git revision "nope"');
    expect(worktrees()).toEqual(before);
  });
});

describe("diff parsing", () => {
  test("hunks map to old and new line ranges, including pure deletions and added files", () => {
    const text = [
      "diff --git a/app/src/a.ts b/app/src/a.ts",
      "--- a/app/src/a.ts",
      "+++ b/app/src/a.ts",
      "@@ -3 +3,2 @@ x",
      "@@ -10,2 +11,0 @@ y",
      "diff --git a/app/src/new.ts b/app/src/new.ts",
      "--- /dev/null",
      "+++ b/app/src/new.ts",
      "@@ -0,0 +1,4 @@",
      "diff --git a/other/x.ts b/other/x.ts",
      "--- a/other/x.ts",
      "+++ b/other/x.ts",
      "@@ -1 +1 @@",
    ].join("\n");
    const toLogical = (p: string) => (p.startsWith("app/") ? p.slice(4) : null);
    expect(parseDiff(text, toLogical)).toEqual([
      { oldPath: "src/a.ts", newPath: "src/a.ts", oldRanges: [{ start: 3, end: 3 }, { start: 10, end: 11 }], newRanges: [{ start: 3, end: 4 }, { start: 11, end: 11 }] },
      { oldPath: null, newPath: "src/new.ts", oldRanges: [], newRanges: [{ start: 1, end: 4 }] },
    ]);
  });
});
