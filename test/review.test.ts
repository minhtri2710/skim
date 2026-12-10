import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import type { FindingFact } from "../src/model.ts";
import { renderMarkdown } from "../src/output/markdown.ts";
import { diffFindings } from "../src/review/change.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");
const GIT_ENV = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
let repo: string;

function sh(args: string[]): string {
  const r = Bun.spawnSync(args, { cwd: repo, stdout: "pipe", stderr: "pipe", env: GIT_ENV });
  if (r.exitCode !== 0) throw new Error(`${args.join(" ")}: ${r.stderr.toString()}`);
  return r.stdout.toString().trim();
}

function skim(args: string[], env: Record<string, string> = {}) {
  const r = Bun.spawnSync(["bun", CLI, ...args, "--root", repo], { cwd: repo, stdout: "pipe", stderr: "pipe", env: { ...GIT_ENV, ...env } });
  return { code: r.exitCode, out: r.stdout.toString(), err: r.stderr.toString() };
}

const DISPUTES = `import { Router } from "express";
import { prisma } from "../db";

export const disputesRouter = Router();

disputesRouter.post("/webhooks/disputes", async (req, res) => {
  await prisma.payment.create({ data: { id: req.body.id } });
  res.status(200).send();
});
`;

beforeAll(() => {
  repo = mkdtempSync(join(tmpdir(), "skim-review-"));
  cpSync(FIXTURE, repo, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  writeFileSync(join(repo, ".gitignore"), ".skim/\nnode_modules/\n");
  sh(["git", "init", "-q", "-b", "main"]);
  sh(["git", "add", "-A"]);
  sh(["git", "-c", "user.email=t@t", "-c", "user.name=t", "commit", "-q", "-m", "base"]);
  const db = join(repo, "src/db.ts");
  writeFileSync(db, readFileSync(db, "utf8").replace("saveOrder(order: Order): Promise<Order>", "saveOrder(order: Order, tx?: string): Promise<Order>"));
  writeFileSync(join(repo, "src/routes/disputes.ts"), DISPUTES);
});

afterAll(() => rmSync(repo, { recursive: true, force: true }));

describe("review", () => {
  test("lists the untracked file's outline, the changed signature and the introduced finding", () => {
    const r = skim(["review", "--json"]);
    expect(r.code).toBe(2);
    const data = JSON.parse(r.out).data;
    expect(data.untracked.map((u: { file: string }) => u.file)).toEqual(["src/routes/disputes.ts"]);
    expect(data.untracked[0].outline.join("\n")).toContain("entry: webhook POST /webhooks/disputes; effect: db-write insert payment");
    const save = data.symbols.find((s: { target: string }) => s.target === "src/db.ts:saveOrder");
    expect(save.signature).toEqual({ before: "(order: Order) => Promise<Order>", after: "(order: Order, tx?: string) => Promise<Order>" });
    expect(data.findings.introduced.map((f: FindingFact) => [f.ruleId, f.location.file, f.location.startLine])).toEqual([["idempotency", "src/routes/disputes.ts", 7]]);
    expect(data.findings.resolved).toEqual([]);
  });

  test("--staged reviews the git index only and leaves refs, index and working tree alone", () => {
    sh(["git", "add", "src/routes/disputes.ts"]);
    const status = sh(["git", "status", "--porcelain"]);
    const head = sh(["git", "rev-parse", "HEAD"]);
    const r = skim(["review", "--staged", "--json"]);
    const data = JSON.parse(r.out).data;
    expect(data.classification).toBe("WATCH");
    expect(data.symbols.map((s: { target: string }) => s.target)).not.toContain("src/db.ts:saveOrder");
    expect(data.untracked).toEqual([]);
    expect(data.findings.introduced.map((f: FindingFact) => f.location.file)).toEqual(["src/routes/disputes.ts"]);
    expect(r.code).toBe(1);
    expect(sh(["git", "status", "--porcelain"])).toBe(status);
    expect(sh(["git", "rev-parse", "HEAD"])).toBe(head);
    expect(sh(["git", "worktree", "list"]).split("\n")).toHaveLength(1);
    sh(["git", "reset", "-q", "src/routes/disputes.ts"]);
  });

  test("--format markdown renders headings and escaped list items", () => {
    const r = skim(["review", "--format", "markdown"]);
    expect(r.out).toStartWith("### review of the working tree against ");
    expect(r.out).toContain("#### Introduced findings (1)");
    expect(r.out).toContain("  - signature: (order: Order) =\\> Promise\\<Order\\>");
  });
});

describe("check --new-since and ci", () => {
  test("check --new-since shows only the newly introduced idempotency finding", () => {
    const all = JSON.parse(skim(["check", "--json"]).out).data.findings as FindingFact[];
    const r = skim(["check", "--new-since", "HEAD", "--json"]);
    expect(r.code).toBe(1);
    const fresh = JSON.parse(r.out).data.findings as FindingFact[];
    expect(all.length).toBeGreaterThan(fresh.length);
    expect(fresh.map((f) => [f.ruleId, f.location.file])).toEqual([["idempotency", "src/routes/disputes.ts"]]);
  });

  test("ci exits with the larger of the blast and check codes, writes SARIF and appends the step summary", () => {
    const summary = join(repo, "summary.md");
    writeFileSync(summary, "previous step\n");
    const r = skim(["ci", "--base", "HEAD", "--sarif", "out/skim.sarif"], { GITHUB_STEP_SUMMARY: summary });
    expect(r.code).toBe(2);
    const sarif = JSON.parse(readFileSync(join(repo, "out/skim.sarif"), "utf8")) as { runs: { results: { ruleId: string; locations: { physicalLocation: { artifactLocation: { uri: string } } }[] }[] }[] };
    expect(sarif.runs[0]!.results.map((x) => [x.ruleId, x.locations[0]!.physicalLocation.artifactLocation.uri])).toEqual([["idempotency", "src/routes/disputes.ts"]]);
    const md = readFileSync(summary, "utf8");
    expect(md).toStartWith("previous step\n## skim: BREAKING, 1 new finding");
    expect(md).toContain("### check: 1 new findings");
  });

  test("ci on an unchanged tree is SAFE with no new findings and exit 0", () => {
    const stash = join(repo, "..", `${repo.split("/").pop()}-stash`);
    cpSync(join(repo, "src"), stash, { recursive: true });
    sh(["git", "checkout", "-q", "--", "."]);
    rmSync(join(repo, "src/routes/disputes.ts"));
    const r = skim(["ci", "--base", "HEAD", "--sarif", "out/clean.sarif"]);
    cpSync(stash, join(repo, "src"), { recursive: true });
    rmSync(stash, { recursive: true, force: true });
    expect(r.code).toBe(0);
    expect(JSON.parse(readFileSync(join(repo, "out/clean.sarif"), "utf8")).runs[0].results).toEqual([]);
  });

  test("an unknown base fails with exit 3", () => {
    const r = skim(["ci", "--base", "nope", "--sarif", "out/nope.sarif"]);
    expect(r.code).toBe(3);
    expect(existsSync(join(repo, "out/nope.sarif"))).toBe(false);
  });
});

describe("finding diff", () => {
  const f = (id: string, line: number, message = "m"): FindingFact => ({
    id,
    ruleId: "idempotency",
    severity: "error",
    message,
    location: { file: "a.ts", startLine: line, endLine: line },
    evidence: {},
  });

  test("a finding that only moved lines is neither introduced nor resolved", () => {
    expect(diffFindings([f("a", 3), f("b", 9, "other")], [f("a2", 5), f("c", 12, "new")])).toEqual({
      introduced: [f("c", 12, "new")],
      resolved: [f("b", 9, "other")],
      moved: 1,
    });
  });

  test("markdown escapes text and fences numbered source lines", () => {
    const md = renderMarkdown({ title: "t <x>", sections: [{ title: "S", lines: ["1| const a = `b`;"] }], evidence: [], caveats: [], next: [], data: null });
    expect(md).toBe("### t \\<x\\>\n\n#### S\n\n```\n1| const a = `b`;\n```\n");
  });
});
