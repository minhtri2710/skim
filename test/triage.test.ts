import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, test } from "bun:test";
import { check, Session, triage } from "../src/ops.ts";
import { codeownersPattern } from "../src/rules/owners.ts";
import { loadTriage, serializeTriage, TRIAGE_FILE } from "../src/rules/triage.ts";
import { openDatabase } from "../src/store/db.ts";

const FIXTURE = join(import.meta.dir, "fixtures", "app");
const CLI = join(import.meta.dir, "..", "src", "cli.ts");
const GIT_ENV = { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_NOSYSTEM: "1" };
const tmps: string[] = [];
afterAll(() => {
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});

function git(cwd: string, args: string[], author = "Ada"): void {
  const r = Bun.spawnSync(["git", "-c", `user.name=${author}`, "-c", `user.email=${author.toLowerCase()}@example.com`, ...args], { cwd, env: GIT_ENV, stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(r.stderr.toString());
}

/** The app fixture committed by Ada; Bo then rewrites most of src/ui/view.ts. */
function repo(codeowners: string | null): string {
  const root = mkdtempSync(join(tmpdir(), "skim-triage-"));
  tmps.push(root);
  cpSync(FIXTURE, root, { recursive: true, filter: (src) => !/\/\.skim(\/|$)/.test(src) });
  if (codeowners !== null) writeFileSync(join(root, "CODEOWNERS"), codeowners);
  git(root, ["init", "-q"]);
  git(root, ["add", "-A"]);
  git(root, ["commit", "-qm", "init"]);
  const view = readFileSync(join(root, "src/ui/view.ts"), "utf8").split("\n");
  writeFileSync(join(root, "src/ui/view.ts"), [view[0], ...view.slice(1).map((l) => (l.trim() === "" ? l : `${l} `))].join("\n"));
  git(root, ["commit", "-qam", "bo"], "Bo");
  return root;
}

async function session(root: string): Promise<Session> {
  const s = new Session(root, openDatabase(":memory:"));
  await s.refresh();
  return s;
}

function cli(root: string, args: string[]) {
  const r = Bun.spawnSync(["bun", CLI, ...args, "--root", root], { cwd: root, env: GIT_ENV, stdout: "pipe", stderr: "pipe" });
  return { code: r.exitCode, out: r.stdout.toString(), err: r.stderr.toString() };
}

const brief = (fs: { ruleId: string; location: { file: string }; risk: number; owner: { owners: string[]; source: string } | null }[]) =>
  fs.map((f) => `${f.risk} ${f.ruleId} ${f.location.file} ${f.owner ? `${f.owner.owners.join(",")}/${f.owner.source}` : "-"}`);

describe("owners and risk", () => {
  test("CODEOWNERS patterns follow gitignore rules", () => {
    expect(codeownersPattern("*.ts").test("a/b/c.ts")).toBe(true);
    expect(codeownersPattern("/src/routes/").test("src/routes/x/y.ts")).toBe(true);
    expect(codeownersPattern("/src/routes/").test("lib/src/routes/y.ts")).toBe(false);
    expect(codeownersPattern("docs/*").test("docs/a.md")).toBe(true);
    expect(codeownersPattern("docs/*").test("docs/sub/a.md")).toBe(false);
    expect(codeownersPattern("apps/**/api").test("apps/x/y/api/z.ts")).toBe(true);
    expect(codeownersPattern("consumers").test("src/consumers/payment.ts")).toBe(true);
  });

  test("findings sort by risk; the last matching CODEOWNERS rule wins, an ownerless rule unowns, else git blame", async () => {
    const root = repo("# owners\n*.ts @org/web\n/src/routes/ @org/api # api team\n/src/util/\n");
    const p = await check(await session(root), { hideRejected: false });
    // equal risk breaks ties by finding id
    expect(brief(p.data.findings).slice(2)).toEqual(["50 forbidden:ui-not-to-db src/ui/view.ts @org/web/codeowners", "30 no-circular src/util/format.ts -"]);
    expect(brief(p.data.findings).slice(0, 2).sort()).toEqual([
      "100 idempotency src/consumers/payment.ts @org/web/codeowners",
      "100 idempotency src/routes/webhooks.ts @org/api/codeowners",
    ]);
    expect(p.data.findings[0]!.id < p.data.findings[1]!.id).toBe(true);
    expect(p.data.findings.find((f) => f.location.file === "src/routes/webhooks.ts")!.owner!.detail).toBe("CODEOWNERS:3");
    expect(p.data.findings.find((f) => f.reachable)!.ruleId).toBe("idempotency");

    const blamed = await check(await session(repo(null)), { hideRejected: false });
    expect(brief(blamed.data.findings).slice(2)).toEqual(["50 forbidden:ui-not-to-db src/ui/view.ts Bo/blame", "30 no-circular src/util/format.ts Ada/blame"]);
    expect(blamed.data.findings[2]!.owner!.detail).toMatch(/^\d+ of \d+ committed lines$/);
    expect(brief((await check(await session(root), { hideRejected: false, owner: "@ORG/web", minRisk: 60 })).data.findings)).toEqual([
      "100 idempotency src/consumers/payment.ts @org/web/codeowners",
    ]);
  });

  test("owner and risk do not change finding ids", async () => {
    const a = await check(await session(repo("*.ts @org/web\n")), { hideRejected: false });
    const b = await check(await session(repo(null)), { hideRejected: false });
    expect(a.data.findings.map((f) => f.id).sort()).toEqual(b.data.findings.map((f) => f.id).sort());
  });
});

describe("triage", () => {
  test("a false-positive is hidden, shown with --all, excluded from the exit code, and reopened", async () => {
    const root = repo(null);
    const before = cli(root, ["check", "--json"]);
    expect(before.code).toBe(1);
    const errors = (JSON.parse(before.out) as { data: { findings: { id: string; severity: string; ruleId: string }[] } }).data.findings.filter((f) => f.severity === "error");
    for (const f of errors) {
      const r = cli(root, ["triage", f.id.slice(0, 10), "false-positive", "--note", `guarded upstream: ${f.ruleId}`, "--by", "ada"]);
      expect(r.code).toBe(0);
    }
    const after = cli(root, ["check", "--json"]);
    expect(after.code).toBe(0);
    const open = JSON.parse(after.out) as { caveats: string[]; data: { findings: { severity: string }[]; hidden: { triaged: number } } };
    expect(open.data.findings.map((f) => f.severity)).toEqual(["warning"]);
    expect(open.data.hidden.triaged).toBe(3);
    const all = JSON.parse(cli(root, ["check", "--all", "--json"]).out) as { data: { findings: { triage: { status: string; by?: string } | null }[] } };
    expect(all.data.findings.map((f) => f.triage?.status ?? "open")).toEqual(["false-positive", "false-positive", "false-positive", "open"]);
    const sarif = JSON.parse(cli(root, ["check", "--all", "--format", "sarif"]).out) as { runs: { results: { suppressions?: { kind: string; justification: string }[] }[] }[] };
    expect(sarif.runs[0]!.results.filter((r) => r.suppressions?.[0]?.kind === "external")).toHaveLength(3);

    expect(cli(root, ["triage", errors[0]!.id.slice(0, 10), "open"]).code).toBe(0);
    expect(cli(root, ["check"]).code).toBe(1);
    expect(loadTriage(root).size).toBe(2);
  }, 30_000); // eight CLI processes

  test("the triage file round-trips byte-identically and stays sorted by id", async () => {
    const root = repo(null);
    const s = await session(root);
    const ids = (await check(s, { hideRejected: false })).data.findings.map((f) => f.id);
    for (const [i, id] of [...ids].reverse().entries()) {
      await triage(s, { prefix: id.slice(0, 8), status: i % 2 === 0 ? "accepted-risk" : "wont-fix", note: i === 0 ? 'quotes " and: colons # not a comment\nnewline' : "", ...(i === 1 ? { by: "Bo Ek" } : {}) });
    }
    const text = readFileSync(join(root, TRIAGE_FILE), "utf8");
    expect(serializeTriage(loadTriage(root).values())).toBe(text);
    expect([...loadTriage(root).keys()]).toEqual([...ids].sort());
    expect(loadTriage(root).get(ids[ids.length - 1]!)!.note).toBe('quotes " and: colons # not a comment\nnewline');
  });

  test("ambiguous or unknown prefixes, unknown statuses and invalid files are errors", async () => {
    const root = repo(null);
    const s = await session(root);
    await expect(triage(s, { prefix: "zzzz", status: "fixed", note: "" })).rejects.toThrow("no finding id starts with zzzz");
    await expect(triage(s, { prefix: "abcd", status: "maybe", note: "" })).rejects.toThrow('unknown triage status "maybe"');
    writeFileSync(join(root, TRIAGE_FILE), "- id: abc\n  status: fixed\n  note: ''\n");
    expect(() => loadTriage(root)).toThrow(`invalid ${TRIAGE_FILE}: 0.id`);
  });
});
